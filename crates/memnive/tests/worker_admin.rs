use memnive::{Worker, WorkerConnection};
use serde_json::{Value, json};
use uuid::Uuid;
fn request(method: &str, input: &Value) -> Value {
    json!({"jsonrpc":"2.0","id":1,"requestId":Uuid::now_v7(),"method":method,"params":input})
}
async fn call(peer: &mut WorkerConnection, method: &str, input: Value) -> Value {
    peer.request(request(method, &input)).await.unwrap().value
}
async fn connect(worker: &Worker, kind: &str, client: &str) -> WorkerConnection {
    let mut peer = worker.connect().await.unwrap();
    let result = call(
        &mut peer,
        "system.hello",
        json!({"protocolVersion":1,"connectionKind":kind,"client":{"kind":client}}),
    )
    .await;
    assert!(result.get("result").is_some(), "{result}");
    peer
}

#[tokio::test]
async fn bundle_restore_after_restart_quarantines_unreadable_delivery_with_broken_database() {
    use std::{fs, path::Path};

    let (home, worker) = crate::worker_fixture::started_worker(None).await;
    let paths = memnive::platform::PlatformPaths::for_home(home.path()).unwrap();
    let mut peer = connect(&worker, "global-admin", "cli").await;
    let backup = call(&mut peer, "admin.backup.create", json!({"kind":"manual"})).await;
    let id = &backup["result"]["value"]["backupId"];
    assert!(id.is_string(), "{backup}");
    drop(peer);
    worker.shutdown().await.unwrap();

    let pending = "capture/remote-save-pending.v1.json";
    fs::write(&paths.database, b"broken database").unwrap();
    fs::write(paths.root.join(pending), b"unreadable delivery").unwrap();
    let worker = Worker::start_initialized(home.path(), None).await.unwrap();
    let mut peer = connect(&worker, "global-admin", "cli").await;
    let method = "admin.backup.restore";
    let preview = call(&mut peer, method, json!({"backupId":id,"dryRun":true})).await;
    let plan = &preview["result"]["value"];
    assert_eq!(plan["status"], "planned", "{preview}");
    let restored = call(
        &mut peer,
        method,
        json!({
            "backupId":id,"confirmedBackupId":id,"expectedConfigRevision":plan["configRevision"],
            "confirmedManifestDigest":plan["manifestDigest"]
        }),
    )
    .await;
    let result = &restored["result"]["value"];
    assert_eq!(result["status"], "restored", "{restored}");
    let archive = Path::new(result["notices"][0]["values"]["path"].as_str().unwrap());
    assert_eq!(
        fs::read(archive.join("memory.sqlite3")).unwrap(),
        b"broken database"
    );
    assert_eq!(
        fs::read(archive.join(pending)).unwrap(),
        b"unreadable delivery"
    );
    assert!(!paths.root.join(pending).exists());
    drop(peer);
    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn worker_start_pins_idle_lifetime_until_explicit_stop() {
    let (_home, worker) =
        crate::worker_fixture::started_worker(Some(std::time::Duration::from_millis(50))).await;
    let mut peer = connect(&worker, "global-admin", "cli").await;
    let start = call(&mut peer, "admin.worker.start", json!({})).await;
    assert_eq!(start["result"]["value"]["state"], "ready", "{start}");
    drop(peer);
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(worker.status().await.unwrap().state, "ready");
    let mut peer = connect(&worker, "global-admin", "cli").await;
    assert_eq!(
        call(&mut peer, "admin.worker.stop", json!({})).await["result"]["ok"],
        true
    );
    worker.wait_until_stopped().await;
    worker.shutdown().await.unwrap();
}
#[tokio::test]
async fn worker_start_rejects_dashboard_admin() {
    let (_home, worker) = crate::worker_fixture::started_worker(None).await;
    let mut wrong = connect(&worker, "global-admin", "dashboard").await;
    assert_eq!(
        call(&mut wrong, "admin.worker.start", json!({})).await["error"]["data"]["code"],
        "SCOPE_DENIED"
    );
    worker.shutdown().await.unwrap();
}
