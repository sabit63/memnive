use memnive::{
    RuntimeError, Worker,
    ipc::{self, LocalStream},
};
use memnive_protocol::frame::{FrameDecoder, encode_frame};
use serde_json::{Value, json};
use std::{task::Poll, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use uuid::Uuid;

fn request(method: &str, params: &Value) -> Value {
    json!({"jsonrpc":"2.0","id":"request-日本語🙂","requestId":Uuid::now_v7().to_string(),"method":method,"params":params})
}
fn hello(kind: &str) -> Value {
    request(
        "system.hello",
        &json!({"protocolVersion":1,"connectionKind":kind,"client":{"kind":"cli"}}),
    )
}
async fn response(stream: &mut Box<dyn LocalStream>) -> Value {
    tokio::time::timeout(Duration::from_secs(5), async {
        let mut decoder = FrameDecoder::default();
        let mut bytes = [0; 4096];
        loop {
            let count = stream.read(&mut bytes).await.unwrap();
            assert_ne!(count, 0, "unexpected EOF");
            let mut values = decoder.push(&bytes[..count]).unwrap();
            if !values.is_empty() {
                assert_eq!(values.len(), 1);
                return values.remove(0);
            }
        }
    })
    .await
    .unwrap()
}
#[tokio::test]
async fn embedded_and_ipc_share_handshake_dispatch_and_denial() {
    let (home, mut worker) = crate::worker_fixture::started_worker(None).await;
    worker.listen().await.unwrap();
    worker.listen().await.unwrap();
    let endpoint = ipc::WorkerEndpoint::for_home(home.path()).unwrap();
    let mut socket = ipc::connect(endpoint.address()).await.unwrap();
    let mut embedded = worker.connect().await.unwrap();
    let greeting = hello("system-read");
    // A fragmented hello exercises the actual Worker, not an echo listener.
    for part in encode_frame(&greeting).unwrap().chunks(3) {
        socket.write_all(part).await.unwrap();
    }
    let mut wire = response(&mut socket).await;
    let local = embedded.request(greeting).await.unwrap();
    assert!(!local.closed);
    let connection_id = wire["result"]["connectionId"].as_str().unwrap();
    assert_eq!(Uuid::parse_str(connection_id).unwrap().get_version_num(), 7);
    wire["result"]["connectionId"] = local.value["result"]["connectionId"].clone();
    assert_eq!(wire, local.value);
    for input in [
        request("system.job.summary", &json!({})),
        request("system.integrity", &json!({"full":false})),
        request("system.integrity", &json!({"full":null})),
        request("memory.unknown", &json!({})),
        request("not.registered", &json!({})),
        request("system.status", &json!({})),
        hello("global-admin"),
    ] {
        socket
            .write_all(&encode_frame(&input).unwrap())
            .await
            .unwrap();
        let wire = response(&mut socket).await;
        assert_eq!(wire, embedded.request(input).await.unwrap().value);
    }
    // Failure on one peer does not poison the Worker or another connection.
    let invalid = json!({"jsonrpc":"2.0","unexpected":true});
    socket
        .write_all(&encode_frame(&invalid).unwrap())
        .await
        .unwrap();
    assert_eq!(response(&mut socket).await["error"]["code"], -32600);
    let mut byte = [0];
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(5), socket.read(&mut byte))
            .await
            .unwrap()
            .unwrap(),
        0
    );
    assert!(
        embedded
            .request(request("system.status", &json!({})))
            .await
            .unwrap()
            .value["result"]["ok"]
            .as_bool()
            .unwrap()
    );
    worker.shutdown().await.unwrap();
    assert!(matches!(
        embedded
            .request(request("system.integrity", &json!({})))
            .await,
        Err(RuntimeError::Stopped)
    ));
    Worker::start_initialized(home.path(), None)
        .await
        .unwrap()
        .shutdown()
        .await
        .unwrap();
    #[cfg(unix)]
    {
        let paths = memnive::platform::PlatformPaths::for_home(home.path()).unwrap();
        assert!(!std::path::Path::new(&paths.worker_endpoint).exists());
    }
}
#[tokio::test]
async fn usage_reads_require_the_administrative_connection_kind() {
    let (_home, worker) = crate::worker_fixture::started_worker(None).await;
    let mut global = worker.connect().await.unwrap();
    global.request(hello("global-admin")).await.unwrap();
    let scopes = global
        .request(request("admin.scope.list", &json!({})))
        .await
        .unwrap()
        .value;
    assert_eq!(scopes["result"]["value"]["items"], json!([]));
    let created = global
        .request(request("admin.scope.create", &json!({"name":"global"})))
        .await
        .unwrap()
        .value;
    let input = created["result"]["value"].clone();
    let usage = global
        .request(request("admin.usage.show", &input))
        .await
        .unwrap()
        .value;
    assert_eq!(usage["result"]["value"], json!({"items":[]}), "{usage}");
    let invalid = global
        .request(request("admin.usage.show", &json!({"extra":true})))
        .await
        .unwrap()
        .value;
    assert_eq!(
        invalid["error"]["data"]["code"], "INVALID_ARGUMENT",
        "{invalid}"
    );
    for kind in ["scoped", "system-read"] {
        let mut peer = worker.connect().await.unwrap();
        let mut greeting = hello(kind);
        if kind == "scoped" {
            greeting["params"]["memoryAccess"] = json!({"readScopes":["global"],"writeScopes":[]});
        }
        assert!(
            peer.request(greeting)
                .await
                .unwrap()
                .value
                .get("error")
                .is_none()
        );
        let rejected = peer
            .request(request("admin.usage.show", &input))
            .await
            .unwrap()
            .value;
        assert_eq!(
            rejected["error"]["data"]["code"], "SCOPE_DENIED",
            "{kind}: {rejected}"
        );
    }
    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn usage_intervals_validates_bounds_and_reports_unknown_scopes() {
    let (_home, worker) = crate::worker_fixture::started_worker(None).await;
    let mut dashboard = worker.connect().await.unwrap();
    let mut greeting = hello("system-read");
    greeting["params"]["client"]["kind"] = json!("dashboard");
    assert!(
        dashboard
            .request(greeting)
            .await
            .unwrap()
            .value
            .get("error")
            .is_none()
    );
    let method = "admin.usage.intervals";
    let envelope = |op, input| {
        request(
            "dashboard.admin.execute.v1",
            &json!({"schemaVersion":1,"operation":op,"input":input}),
        )
    };
    let start = "2026-11-01T00:00:00Z";
    let end = "2026-11-02T00:00:00Z";
    let bounds = json!([start, end]);
    let valid = dashboard
        .request(envelope(method, json!({"bounds":bounds})))
        .await
        .unwrap()
        .value;
    assert_eq!(
        valid["result"]["result"]["value"],
        json!({"items":[]}),
        "{valid}"
    );
    for input in [
        json!({"bounds":[end,start]}),
        json!({"bounds":[start,"unparsable"]}),
        json!({"bounds":["2026-11-01T00:00:00.0001Z",end]}),
        json!({"bounds":["2026-11-01T00:00:00.0000000001Z",end]}),
    ] {
        let invalid = dashboard
            .request(envelope(method, input.clone()))
            .await
            .unwrap()
            .value;
        assert_eq!(
            invalid["error"]["data"]["code"], "INVALID_ARGUMENT",
            "{input}: {invalid}"
        );
        assert_eq!(invalid["error"]["code"], -32602);
    }
    let unknown = Uuid::new_v4();
    for (op, input) in [
        ("admin.usage.show", json!({"scopeId":unknown})),
        (method, json!({"scopeId":unknown,"bounds":bounds})),
    ] {
        let response = dashboard.request(envelope(op, input)).await.unwrap().value;
        assert_eq!(response["error"]["data"]["code"], "NOT_FOUND", "{response}");
        assert_eq!(response["error"]["code"], -32002);
    }
    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn usage_intervals_requires_a_readable_dashboard_envelope() {
    let (_home, worker) = crate::worker_fixture::started_worker(None).await;
    let method = "admin.usage.intervals";
    let input = json!({"bounds":["1970-01-01T00:00:00Z","1970-01-01T00:00:01Z"]});
    let envelope = json!({"schemaVersion":1,"operation":method,"input":input});
    for (client, kind) in [
        ("cli", "scoped"),
        ("cli", "system-read"),
        ("cli", "global-admin"),
        ("mcp", "scoped"),
        ("hook", "scoped"),
        ("dashboard", "scoped"),
        ("dashboard", "system-read"),
        ("dashboard", "global-admin"),
    ] {
        let mut peer = worker.connect().await.unwrap();
        let mut greeting = hello(kind);
        greeting["params"]["client"]["kind"] = json!(client);
        let greeting = peer.request(greeting).await.unwrap().value;
        assert!(
            greeting.get("error").is_none(),
            "{client}/{kind}: {greeting}"
        );
        let direct = peer.request(request(method, &input)).await.unwrap().value;
        assert_eq!(
            direct["error"]["data"]["code"], "SCOPE_DENIED",
            "{client}/{kind}: {direct}"
        );
        if client != "dashboard" || kind == "global-admin" {
            let denied = peer
                .request(request("dashboard.admin.execute.v1", &envelope))
                .await
                .unwrap()
                .value;
            assert_eq!(
                denied["error"]["data"]["code"], "SCOPE_DENIED",
                "{client}/{kind}: {denied}"
            );
        }
    }
    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn connection_capacity_is_bounded_and_released_on_drop() {
    let (_home, worker) = crate::worker_fixture::started_worker(None).await;
    let mut peers = Vec::new();
    for _ in 0..64 {
        let mut peer = worker.connect().await.unwrap();
        peer.request(hello("system-read")).await.unwrap();
        peers.push(peer);
    }
    let mut pending = Box::pin(worker.connect());
    std::future::poll_fn(|cx| {
        assert!(matches!(pending.as_mut().poll(cx), Poll::Pending));
        Poll::Ready(())
    })
    .await;
    drop(peers.pop());
    let peer = tokio::time::timeout(Duration::from_secs(5), pending)
        .await
        .unwrap()
        .unwrap();
    drop(peer);
    // Shutdown does not depend on dropping all embedded connections first.
    tokio::time::timeout(Duration::from_secs(5), worker.shutdown())
        .await
        .unwrap()
        .unwrap();
    drop(peers);
}
#[tokio::test]
async fn shutdown_closes_partial_frames_and_idle_connections() {
    let (home, mut worker) = crate::worker_fixture::started_worker(None).await;
    worker.listen().await.unwrap();
    let endpoint = ipc::WorkerEndpoint::for_home(home.path()).unwrap();
    let idle_peer = ipc::connect(endpoint.address()).await.unwrap();
    let mut peer = ipc::connect(endpoint.address()).await.unwrap();
    peer.write_all(&[0, 0, 0, 100, b'{']).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), worker.shutdown())
        .await
        .unwrap()
        .unwrap();
    for mut peer in [idle_peer, peer] {
        let mut byte = [0];
        let result = tokio::time::timeout(Duration::from_secs(5), peer.read(&mut byte))
            .await
            .unwrap();
        // Linux may reset a socket closed with unread input (including an
        // unaccepted peer). Both outcomes prove closure without a response.
        match result {
            Ok(0) => {}
            Err(error) if error.kind() == std::io::ErrorKind::ConnectionReset => {}
            result => panic!("expected closed connection, got {result:?}"),
        }
    }
    Worker::start_initialized(home.path(), None)
        .await
        .unwrap()
        .shutdown()
        .await
        .unwrap();
}
