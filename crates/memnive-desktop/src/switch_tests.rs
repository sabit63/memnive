use super::*;
use memnive::WorkerSettings;
use std::{fs, os::unix::fs::PermissionsExt};

async fn remote(state: &DesktopState, mut body: Value) -> Value {
    body["schemaVersion"] = json!(1);
    state
        .dispatch("", "/api/dashboard/remote", "POST", body, None)
        .await
}

async fn wait_for(path: &Path) {
    timeout(Duration::from_secs(5), async {
        while !path.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

async fn switching(home: &Path) -> (DesktopState, Value) {
    let paths = PlatformPaths::for_home(home).unwrap();
    let settings: WorkerSettings = serde_json::from_value(json!({
        "schemaVersion":1,"offline":true,
        "upstream":{"host":"localhost","port":1,"registrationId":"018f47a2-1234-7123-8123-123456789abc","token":"a".repeat(64)}
    })).unwrap();
    WorkerSettings::replace(&paths, Some(&settings)).unwrap();
    let executable = home.join("memnive");
    fs::write(
        &executable,
        r#"#!/bin/sh
if [ "$5" = --expected ]; then
    : > "$2/started"
    read -r line
    : > "$2/eof"
    echo '{"failure":"CANCELLED"}'
else
    echo '{"expected":"reviewed","plan":{"pending":{"captures":0,"forgets":0}}}'
fi
"#,
    )
    .unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
    let state = DesktopState::new(paths, executable);
    let plan = remote(&state, json!({"action":"plan","operation":"leave"})).await;
    let id = &plan["body"]["job"]["id"];
    timeout(Duration::from_secs(5), async {
        loop {
            let status = remote(&state, json!({"action":"status"})).await;
            if status["body"]["job"]["state"] != "planning" {
                assert_eq!(status["body"]["job"]["state"], "planned", "{status}");
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let run = remote(&state, json!({"action":"run","jobId":id})).await;
    assert_eq!(run["body"]["job"]["state"], "running", "{run}");
    wait_for(&home.join("started")).await;
    (state, json!({"action":"cancel","jobId":id}))
}

#[tokio::test]
async fn cancellation_reaches_the_child_even_when_status_cannot_be_read() {
    let home = tempfile::tempdir().unwrap();
    let (state, cancel) = switching(home.path()).await;
    fs::write(state.client.paths.root.join("worker.v1.json"), "{").unwrap();
    assert_eq!(remote(&state, cancel).await["status"], 500);
    wait_for(&home.path().join("eof")).await;
}

#[tokio::test]
async fn reload_and_cancel_abandon_admin_requests_while_waiting_for_a_switch() {
    let home = tempfile::tempdir().unwrap();
    let (state, cancel) = switching(home.path()).await;
    for operation in ["admin.history.import", "admin.scope.create"] {
        for reload in [false, true] {
            let body = json!({"schemaVersion":1,"operation":operation,"input":{},"expectedConfigRevision":0});
            let request = state.request("/api/dashboard/admin", "POST", body, Some("waiting"));
            tokio::pin!(request);
            tokio::select! {
                biased;
                reply = &mut request => panic!("request did not wait: {reply}"),
                () = std::future::ready(()) => (),
            }
            if reload {
                state
                    .page_generation
                    .send_modify(|generation| *generation += 1);
            } else {
                state.cancel("waiting");
            }
            let response = timeout(Duration::from_secs(1), request).await.unwrap();
            assert_eq!(response["status"], 499, "{response}");
        }
    }
    assert_eq!(remote(&state, cancel).await["status"], 200);
    wait_for(&home.path().join("eof")).await;
}
