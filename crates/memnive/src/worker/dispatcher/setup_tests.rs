use super::super::{
    super::{WorkerClient, WorkerConnection, runtime, storage::Storage},
    CoreDispatcher,
};
use crate::{integration::test_support, platform::PlatformPaths};
use serde_json::{Value, json};
use std::{ffi::OsString, path::Path, sync::mpsc, thread};
use uuid::Uuid;

fn request(method: &str, params: Value) -> Value {
    let id = Uuid::now_v7();
    let mut request = json!({"jsonrpc":"2.0","id":id,"requestId":id,"method":method});
    request["params"] = params;
    request
}

async fn connect(client: &WorkerClient, kind: &str) -> WorkerConnection {
    let mut connection = client.connect().await.unwrap();
    let hello = connection
        .request(request(
            "system.hello",
            json!({
                "protocolVersion":1,"connectionKind":kind,"client":{"kind":"cli"},
            }),
        ))
        .await
        .unwrap()
        .value;
    assert_eq!(hello["result"]["connectionKind"], kind, "{hello}");
    connection
}

async fn call(connection: &mut WorkerConnection, method: &str, params: Value) -> Value {
    let response = connection
        .request(request(method, params))
        .await
        .unwrap()
        .value;
    assert_eq!(response["result"]["ok"], true, "{method}: {response}");
    assert!(
        memnive_protocol::contract::operation_output(method, &response["result"]["value"]),
        "{response}"
    );
    response["result"]["value"].clone()
}

fn dispatch(home: &Path) -> (WorkerClient, thread::JoinHandle<()>) {
    let bin = test_support::fake_claude(home);
    dispatch_with_environment(
        home,
        vec![(
            test_support::path_variable().into(),
            test_support::fake_path(&bin).into(),
        )],
    )
}

fn dispatch_with_environment(
    home: &Path,
    environment: Vec<(OsString, OsString)>,
) -> (WorkerClient, thread::JoinHandle<()>) {
    let paths = PlatformPaths::for_home(home).unwrap();
    crate::platform::ensure_private_directory(&paths.root).unwrap();
    let (send, receive) = mpsc::channel();
    let client = WorkerClient::new(send);
    let runtime_client = client.clone();
    // Exercise the actual dispatcher and request admission with an embedded
    // connection. Platform ownership and socket startup have separate tests.
    let thread = thread::spawn(move || {
        let mut dispatcher = CoreDispatcher::new(&paths, Storage::open(&paths));
        dispatcher.test_environment = Some(environment);
        runtime::dispatch(&mut dispatcher, &runtime_client, &receive, None);
    });
    (client, thread)
}

#[cfg(any(unix, windows))]
#[tokio::test]
async fn invalid_worker_environment_fails_integration_and_history_on_a_live_connection() {
    let home = tempfile::tempdir().unwrap();
    let (client, thread) = dispatch_with_environment(
        home.path(),
        vec![(
            "CODEX_HOME".into(),
            crate::process_environment::invalid_value(),
        )],
    );
    let mut admin = connect(&client, "global-admin").await;
    for (method, params) in [
        ("admin.integration.list", json!({})),
        ("admin.history.scan", json!({"version":3})),
        (
            "admin.history.import",
            json!({"version":3,"mappings":{},"expectedConfigRevision":0}),
        ),
    ] {
        let request = request(method, params);
        let request_id = request["requestId"].clone();
        let response = admin.request(request).await.unwrap();
        assert!(!response.closed, "{method}");
        let error = &response.value["error"];
        assert_eq!(error["data"]["requestId"], request_id);
        assert_eq!(error["data"]["code"], "FAILED_PRECONDITION");
        assert_eq!(error["data"]["reason"], "PROCESS_ENVIRONMENT_INVALID");
        assert_eq!(
            error["data"]["values"],
            json!({"variableName":"CODEX_HOME"})
        );
        assert!(error["message"].as_str().unwrap().contains("CODEX_HOME"));
    }
    assert_eq!(
        call(&mut admin, "admin.worker.status", json!({})).await["state"],
        "ready"
    );
    stop(&client, thread).await;
}

async fn stop(client: &WorkerClient, thread: thread::JoinHandle<()>) {
    client.stop();
    tokio::task::spawn_blocking(|| thread.join().unwrap())
        .await
        .unwrap();
}

#[tokio::test]
async fn integration_list_returns_degraded_and_ready_rows_through_worker_contract() {
    let home = tempfile::tempdir().unwrap();
    let (client, thread) = dispatch(home.path());
    let mut admin = connect(&client, "global-admin").await;
    for agent in ["gemini", "agy"] {
        call(
            &mut admin,
            "admin.integration.add",
            json!({"adapterId":agent, "components":["mcp"]}),
        )
        .await;
    }
    let path = home.path().join(".gemini").join("settings.json");
    std::fs::write(&path, "{invalid").unwrap();
    let listing = call(&mut admin, "admin.integration.list", json!({})).await;
    let rows = listing["items"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    let gemini = rows
        .iter()
        .find(|row| row["adapterId"] == "gemini")
        .unwrap();
    let agy = rows.iter().find(|row| row["adapterId"] == "agy").unwrap();
    assert_eq!(gemini["state"], "degraded");
    assert_eq!(agy["state"], "ready");
    let tested = admin
        .request(request(
            "admin.integration.test",
            json!({"integrationId":gemini["integrationId"]}),
        ))
        .await
        .unwrap()
        .value;
    assert_eq!(tested["result"]["error"]["details"]["path"], json!(path));

    std::fs::remove_file(path).unwrap();
    let listing = call(&mut admin, "admin.integration.list", json!({})).await;
    let rows = listing["items"].as_array().unwrap();
    let missing = rows
        .iter()
        .find(|row| row["adapterId"] == "gemini")
        .unwrap();
    assert_eq!(missing["state"], "modified");
    assert_eq!(missing["components"], json!(["mcp"]));
    let id = gemini["integrationId"].as_str().unwrap();
    assert!(rows.iter().any(|row| row == agy));
    let tested = admin
        .request(request(
            "admin.integration.test",
            json!({"integrationId":id}),
        ))
        .await
        .unwrap()
        .value;
    assert!(
        tested["result"]["error"]["details"]["remediation"]
            .as_str()
            .unwrap()
            .contains("memnive connect remove gemini")
    );
    stop(&client, thread).await;
}

#[tokio::test]
async fn integration_and_config_requests_use_worker_state() {
    let home = tempfile::tempdir().unwrap();
    let (client, thread) = dispatch(home.path());
    test_support::fake_mcp_server(&home.path().join("bin"));
    let mut admin = connect(&client, "global-admin").await;
    let mut system = connect(&client, "system-read").await;
    let denied = system
        .request(request("admin.integration.list", json!({})))
        .await
        .unwrap()
        .value;
    assert_eq!(denied["error"]["data"]["code"], "SCOPE_DENIED");
    let add =
        json!({"adapterId":"claude-code","components":["mcp","hook","instructions","permissions"]});
    let mut preview = add.clone();
    preview["dryRun"] = json!(true);
    assert_eq!(
        call(&mut admin, "admin.integration.add", preview).await["status"],
        "planned"
    );
    assert!(!home.path().join(".claude.json").exists());
    assert!(!home.path().join(".memnive/integrations.v1.json").exists());
    let added = call(&mut admin, "admin.integration.add", add).await;
    assert_eq!(added["status"], "installed");
    let id = &added["integrationId"];
    let listing = call(&mut admin, "admin.integration.list", json!({})).await;
    assert_eq!(listing["items"][0]["integrationId"], *id);
    assert_eq!(listing["items"][0]["target"], "user");
    assert_eq!(listing["items"][0]["state"], "ready");
    assert!(
        listing["items"][0]["components"]
            .as_array()
            .unwrap()
            .contains(&json!("permissions"))
    );
    assert_eq!(
        call(
            &mut admin,
            "admin.integration.test",
            json!({"integrationId":id})
        )
        .await["status"],
        "tested"
    );
    for action in ["remove", "add"] {
        call(
            &mut admin,
            "admin.integration.update",
            json!({"integrationId":id,"component":"instructions","action":action}),
        )
        .await;
        assert_eq!(
            home.path().join(".claude/CLAUDE.md").exists(),
            action == "add"
        );
        if action == "remove" {
            let refresh = call(
                &mut admin,
                "admin.integration.update",
                json!({"integrationId":id,"action":"refresh"}),
            )
            .await;
            assert_eq!(refresh["changePlan"]["changes"], json!([]));
            assert!(!home.path().join(".claude/CLAUDE.md").exists());
        }
    }
    assert_eq!(
        call(
            &mut admin,
            "admin.integration.remove",
            json!({"integrationId":id})
        )
        .await["status"],
        "removed"
    );
    assert_eq!(
        call(&mut admin, "admin.integration.list", json!({})).await["items"],
        json!([])
    );
    let claude: Value =
        serde_json::from_slice(&std::fs::read(home.path().join(".claude.json")).unwrap()).unwrap();
    assert!(claude["mcpServers"].get("memnive").is_none());

    let scope = call(
        &mut admin,
        "admin.scope.create",
        json!({"name":"synthetic"}),
    )
    .await;
    call(
        &mut admin,
        "admin.scope.update",
        json!({"scopeId":scope["scopeId"],"allowEmbedding":true}),
    )
    .await;
    let revision = call(&mut admin, "admin.config.get", json!({"key":"revision"})).await["value"]
        .as_u64()
        .unwrap();
    let diff = json!({"configPatch":{"revision":revision,"waitHours":2},"dryRun":true});
    let preview = call(&mut admin, "admin.config.init", diff).await;
    assert_eq!(preview["status"], "planned");
    assert_eq!(preview["configRevision"], revision);
    assert_eq!(
        call(&mut admin, "admin.config.get", json!({"key":"waitHours"})).await["value"],
        1
    );
    let applied = call(
        &mut admin,
        "admin.config.init",
        json!({"configPatch":{"revision":revision,"waitHours":2}}),
    )
    .await;
    assert_eq!(applied["configRevision"], revision + 1);
    assert_eq!(
        call(&mut admin, "admin.config.get", json!({"key":"waitHours"})).await["value"],
        2
    );
    let stale = admin
        .request(request(
            "admin.config.init",
            json!({"configPatch":{"revision":revision,"waitHours":5}}),
        ))
        .await
        .unwrap()
        .value;
    assert_eq!(stale["error"]["data"]["code"], "CONFLICT");
    let forbidden = admin
        .request(request(
            "admin.config.init",
            json!({"configPatch":{"scopePermissions":{}}}),
        ))
        .await
        .unwrap()
        .value;
    assert_eq!(forbidden["error"]["data"]["code"], "INVALID_ARGUMENT");
    let reset = call(&mut admin, "admin.config.reset", json!({})).await;
    assert_eq!(reset["configRevision"], revision + 2);
    assert_eq!(
        call(&mut admin, "admin.config.get", json!({"key":"waitHours"})).await["value"],
        1
    );
    assert_eq!(
        call(&mut admin, "admin.scope.show", scope).await["allowEmbedding"],
        true
    );
    stop(&client, thread).await;
}

#[cfg(unix)]
#[tokio::test]
async fn integration_does_not_block_dispatch_and_cancels_on_disconnect_or_stop() {
    use std::time::Duration;
    for disconnect in [true, false] {
        let home = tempfile::tempdir().unwrap();
        let (client, thread) = dispatch(home.path());
        let executable = home.path().join("bin/claude");
        std::fs::write(
            executable,
            "#!/bin/sh\n: > \"$HOME/test-version-started\"\nexec /bin/sleep 30\n",
        )
        .unwrap();
        let mut owner = connect(&client, "global-admin").await;
        let mut other = connect(&client, "global-admin").await;
        let pending = tokio::spawn(async move {
            owner
                .request(request(
                    "admin.integration.add",
                    json!({
                        "adapterId":"claude-code","components":["mcp","hook","instructions"],
                    }),
                ))
                .await
        });
        tokio::time::timeout(Duration::from_secs(5), async {
            while !home.path().join("test-version-started").exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let response = tokio::time::timeout(
            Duration::from_secs(2),
            call(&mut other, "admin.config.get", json!({"key":"revision"})),
        )
        .await
        .unwrap();
        assert_eq!(response["value"], 0);
        if disconnect {
            pending.abort();
            let listing = tokio::time::timeout(
                Duration::from_secs(5),
                call(&mut other, "admin.integration.list", json!({})),
            )
            .await
            .unwrap();
            assert_eq!(listing["items"], json!([]));
        }
        tokio::time::timeout(Duration::from_secs(5), stop(&client, thread))
            .await
            .unwrap();
        assert!(!home.path().join(".claude/settings.json").exists());
        assert!(!home.path().join(".memnive/integrations.v1.json").exists());
    }
}
