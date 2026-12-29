use super::*;
use crate::{
    ipc::{LocalListener, LocalStream},
    platform::WorkerLease,
};
use memnive_protocol::frame::encode_frame;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

async fn read_frame(peer: &mut dyn LocalStream) -> Value {
    let len = peer.read_u32().await.unwrap();
    let mut body = vec![0; len as usize];
    peer.read_exact(&mut body).await.unwrap();
    serde_json::from_slice(&body).unwrap()
}

async fn reply(peer: &mut dyn LocalStream, call: &Value, result: Value) {
    peer.write_all(
        &encode_frame(&json!({"jsonrpc":"2.0","id":call["id"],"result":result})).unwrap(),
    )
    .await
    .unwrap();
}

async fn accept_admin(listener: &mut LocalListener) -> Box<dyn LocalStream> {
    let mut peer = listener.accept().await.unwrap();
    let hello = read_frame(&mut *peer).await;
    assert_eq!(hello["method"], "system.hello");
    assert_eq!(hello["params"]["connectionKind"], "global-admin");
    reply(
        &mut *peer,
        &hello,
        json!({"protocolVersion":1,"connectionKind":"global-admin","connectionId":Uuid::now_v7()}),
    )
    .await;
    peer
}

#[tokio::test]
async fn admin_dispatch_waits_for_pool_and_full_frame_before_marking_sent() {
    let home = tempfile::tempdir().unwrap();
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    let system = SystemConnection::new(paths, PathBuf::new());
    let (client, mut peer) = WorkerIpcClient::test_pair();
    let slot = Arc::new(Mutex::new(Some(client)));
    system
        .clients
        .lock()
        .await
        .insert("global-admin".into(), slot.clone());
    let lock = slot.lock().await;
    let sent = AtomicBool::new(false);
    let destination = system.destination().unwrap();
    // Larger than the duplex buffer, so a partial write must wait for the reader.
    let envelope = json!({"schemaVersion":1,"operation":"admin.scope.create","input":{"name":"x".repeat(16384)}});
    let mut request = std::pin::pin!(system.admin_tracked(&destination, envelope, Some(&sent)));
    tokio::select! {
        biased;
        result = &mut request => panic!("unexpected response: {result:?}"),
        () = std::future::ready(()) => assert!(!sent.load(Ordering::Acquire)),
    }
    drop(lock);
    let (result, ()) = tokio::join!(biased; request, async {
        assert!(!sent.load(Ordering::Acquire));
        let call = read_frame(&mut peer).await;
        assert!(sent.load(Ordering::Acquire));
        reply(&mut peer, &call, json!({"saved":true})).await;
    });
    assert_eq!(result.unwrap()["saved"], true);
}

#[tokio::test]
async fn scoped_pool_reports_busy_when_all_slots_are_in_use() {
    let home = tempfile::tempdir().unwrap();
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    let system = SystemConnection::new(paths, PathBuf::new());
    let mut active = Vec::new();
    for i in 0..16 {
        let slot = Arc::new(Mutex::new(None));
        system
            .clients
            .lock()
            .await
            .insert(format!("scoped:{i}"), slot.clone());
        active.push(slot);
    }
    let error = system
        .read(
            &system.destination().unwrap(),
            "memory.search",
            json!({}),
            Some("extra"),
        )
        .await
        .unwrap_err();
    assert_eq!(error.body()["error"]["code"], 429);
    assert_eq!(system.clients.lock().await.len(), 16);
}

#[test]
fn hello_failures_preserve_validated_metadata_in_http_and_startup_errors() {
    for (code, reason, status) in [
        ("WORKER_UNAVAILABLE", "WORKER_TRANSITION_IN_PROGRESS", 503),
        ("CONFLICT", "PROVIDER_IN_USE", 409),
    ] {
        let error = ConnectError::Application(
            json!({"message":"private detail","data":{"code":code,"reason":reason}}),
        );
        let failure = connection_failure(&error);
        assert_eq!(failure.status, status);
        assert_eq!(failure.body()["error"]["workerReason"], reason);
        if status == 503 {
            assert_eq!(failure.message, Failure::unavailable(true).message);
        }
        let diagnostic = startup_error(error).to_string();
        assert!(
            diagnostic.contains(code) && diagnostic.contains(reason),
            "{diagnostic}"
        );
        assert!(!diagnostic.contains("private detail"));
    }
}

#[tokio::test]
async fn heartbeat_completes_while_search_and_diagnostics_are_waiting() {
    let home = tempfile::tempdir().unwrap();
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    let system = SystemConnection::new(paths, home.path().join("memnive"));
    let destination = system.destination().unwrap();
    let mut clients = system.clients.lock().await;
    let mut install = |key: &str| {
        let (client, peer) = WorkerIpcClient::test_pair();
        clients.insert(key.to_owned(), Arc::new(Mutex::new(Some(client))));
        peer
    };
    let mut search = install("system-read");
    let mut diagnostics = install("system-read-extra");
    let mut health = install("system-health");
    drop(clients);

    tokio::time::timeout(Duration::from_secs(2), async {
        let slow = async {
            let (first, second) = tokio::join!(biased;
                system.read(&destination, "memory.search", json!({"query":"slow"}), None),
                system.request(&destination, "system.diagnose", json!({})),
            );
            first.unwrap();
            second.unwrap();
        };
        let worker = async {
            let first = read_frame(&mut search).await;
            let second = read_frame(&mut diagnostics).await;
            assert_eq!(first["method"], "memory.search");
            assert_eq!(second["method"], "system.diagnose");
            let (status, ()) = tokio::join!(
                system.request(&destination, "system.status", json!({})),
                async {
                    let call = read_frame(&mut health).await;
                    assert_eq!(call["method"], "system.status");
                    reply(&mut health, &call, json!({"ready":true})).await;
                }
            );
            assert_eq!(status.unwrap()["ready"], true);
            reply(&mut search, &first, json!({})).await;
            reply(&mut diagnostics, &second, json!({})).await;
        };
        tokio::join!(slow, worker);
    })
    .await
    .expect("a slow read blocked another read or the heartbeat");
}

#[cfg(feature = "mcp")]
#[tokio::test]
async fn only_device_listing_reconnects_after_losing_the_reply() {
    let home = tempfile::tempdir().unwrap();
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    let system = SystemConnection::new(paths, home.path().join("no-cli-installed"));
    let destination = system.destination().unwrap();
    for (operation, input) in [
        ("admin.remote.code", json!({})),
        (
            "admin.remote.revoke",
            json!({"registrationId":Uuid::now_v7()}),
        ),
        ("admin.remote.devices", json!({})),
    ] {
        let (client, mut peer) = WorkerIpcClient::test_pair();
        system
            .clients
            .lock()
            .await
            .insert("global-admin".into(), Arc::new(Mutex::new(Some(client))));
        let envelope = json!({"schemaVersion":1,"operation":operation,"input":input,"expectedConfigRevision":0});
        let (reply, ()) = tokio::join!(system.admin(&destination, envelope), async move {
            let request = read_frame(&mut peer).await;
            assert_eq!(request["params"]["operation"], operation);
        });
        let failure = reply.unwrap_err();
        assert_eq!(failure.status, 503);
        let expected = if operation == "admin.remote.devices" {
            NOT_INITIALIZED
        } else {
            Failure::unavailable(false).message
        };
        assert_eq!(failure.message, expected, "{operation}");
    }
}

#[tokio::test]
async fn concurrent_long_admin_calls_release_their_own_connections_on_finish_or_cancel() {
    let home = tempfile::tempdir().unwrap();
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    let mut listener = LocalListener::bind(Arc::new(WorkerLease::acquire(&paths).unwrap()))
        .await
        .unwrap();
    let system = Arc::new(SystemConnection::new(paths, home.path().join("memnive")));
    let dispatch = |operation: &'static str| {
        let system = system.clone();
        tokio::spawn(async move {
            system.admin(&system.destination().unwrap(),json!({"schemaVersion":1,"operation":operation,"input":{},"expectedConfigRevision":0})).await
        })
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        let mut pending = Vec::new();
        for operation in [
            "admin.provider.test",
            "admin.history.scan",
            "admin.history.import",
        ] {
            let task = dispatch(operation);
            let mut peer = accept_admin(&mut listener).await;
            let request = read_frame(&mut *peer).await;
            assert_eq!(request["params"]["operation"], operation);
            pending.push((task, peer, request));
        }
        // Ordinary global-admin calls still share one connection and finish while all three are pending.
        let shared_call = dispatch("admin.scope.create");
        let mut shared = accept_admin(&mut listener).await;
        for task in [shared_call, dispatch("admin.scope.create")] {
            let request = read_frame(&mut *shared).await;
            assert_eq!(request["params"]["operation"], "admin.scope.create");
            reply(&mut *shared, &request, json!({"created":true})).await;
            assert_eq!(task.await.unwrap().unwrap()["created"], true);
        }

        for (task, mut peer, request) in pending {
            if request["params"]["operation"] == "admin.history.import" {
                task.abort();
                assert!(task.await.unwrap_err().is_cancelled());
            } else {
                reply(&mut *peer, &request, json!({"finished":true})).await;
                assert_eq!(task.await.unwrap().unwrap()["finished"], true);
            }
            assert_eq!(peer.read(&mut [0]).await.unwrap(), 0);
        }
    })
    .await
    .expect("one long operation blocked another Dashboard request");
}

#[tokio::test]
async fn missing_installation_reports_the_remedy_before_launching() {
    let home = tempfile::tempdir().unwrap();
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    let system = SystemConnection::new(paths, home.path().join("no-cli-installed"));
    let failure = system
        .request(&system.destination().unwrap(), "system.work", json!({}))
        .await
        .unwrap_err();
    assert_eq!(failure.status, 503);
    assert_eq!(failure.message, NOT_INITIALIZED);
}

#[cfg(unix)]
#[tokio::test]
async fn failed_launch_after_destination_change_refuses_the_stale_write() {
    use std::{fs, os::unix::fs::PermissionsExt};

    let home = tempfile::tempdir().unwrap();
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    crate::keys::MemoryKeyStore::for_home(home.path())
        .unwrap()
        .ensure_base_keys()
        .unwrap();
    let launcher = home.path().join("memnive");
    fs::write(
        &launcher,
        r#"#!/bin/sh
umask 077
echo '{"schemaVersion":1,"listenPort":1234}' > "$3/.memnive/worker.v1.json"
exit 1
"#,
    )
    .unwrap();
    fs::set_permissions(&launcher, fs::Permissions::from_mode(0o700)).unwrap();
    let system = SystemConnection::new(paths, launcher);
    let before = system.destination().unwrap();
    let write = json!({"schemaVersion":1,"operation":"admin.scope.create","input":{"name":"stale"},"expectedConfigRevision":0});
    let failure = system.admin(&before, write).await.unwrap_err();
    assert_ne!(before, system.destination().unwrap());
    assert_eq!(failure.status, 412);
}
