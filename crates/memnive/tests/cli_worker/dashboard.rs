use super::{home_command, stop_worker};
use memnive::{WorkerSettings, dashboard_client::SystemConnection, platform::PlatformPaths};
use serde_json::{Value, json};
use std::{fs, os::unix::fs::PermissionsExt, process::Stdio, time::Duration};

fn registered(offline: bool) -> (tempfile::TempDir, SystemConnection, WorkerSettings) {
    let home = tempfile::tempdir().unwrap();
    memnive::host_setup::bootstrap(home.path()).unwrap();
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    let settings: WorkerSettings = serde_json::from_value(json!({
        "schemaVersion":1,"offline":offline,
        "upstream":{"host":"127.0.0.1","port":1,"registrationId":uuid::Uuid::now_v7(),"token":"a".repeat(64)}
    })).unwrap();
    WorkerSettings::replace(&paths, Some(&settings)).unwrap();
    let client = SystemConnection::new(paths, env!("CARGO_BIN_EXE_memnive").into());
    (home, client, settings)
}

async fn send(client: &SystemConnection, mut body: Value) -> Value {
    body["schemaVersion"] = json!(1);
    client.remote(&body, ()).await.unwrap()
}

async fn finished(client: &SystemConnection) -> Value {
    tokio::time::timeout(Duration::from_secs(45), async {
        loop {
            let state = send(client, json!({"action":"status"})).await;
            if !matches!(state["job"]["state"].as_str(), Some("running" | "planning")) {
                return state;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap()
}

async fn plan(client: &SystemConnection, operation: &str) -> Value {
    let start = send(client, json!({"action":"plan","operation":operation})).await;
    assert_eq!(start["job"]["state"], "planning");
    finished(client).await
}

async fn run(client: &SystemConnection, planned: &Value) -> Value {
    assert_eq!(planned["job"]["state"], "planned", "{planned}");
    let start = send(client, json!({"action":"run","jobId":planned["job"]["id"]})).await;
    assert_eq!(start["job"]["state"], "running");
    finished(client).await
}

#[tokio::test]
async fn offline_keeps_server_pins_until_leave_with_a_stopped_worker() {
    use memnive::platform::{directories::match_key, persona};
    let (home, client, _) = registered(false);
    let path = client.paths.root.join("config.json");
    let mut config: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let key = match_key(home.path()).unwrap();
    config["personaDirectories"] = json!({&key:"yuki"});
    fs::write(&path, config.to_string()).unwrap();

    let result = run(&client, &plan(&client, "offline").await).await;
    assert_eq!(result["mode"], "offline", "{result}");
    stop_worker(home.path());
    let status = persona::resolve(&client.paths, home.path()).unwrap();
    assert_eq!(status.selected.as_deref(), Some("yuki"));
    assert_eq!(status.reason, persona::Reason::Disabled);

    let result = run(&client, &plan(&client, "leave").await).await;
    assert_eq!(result["mode"], "standalone", "{result}");
    assert!(
        persona::directory_selections(&client.paths)
            .unwrap()
            .is_empty()
    );
    assert!(!client.paths.worker_endpoint.exists());
}

#[tokio::test]
async fn leave_checks_the_discarded_contents_and_keeps_the_database() {
    let (_home, client, old) = registered(true);
    let database = &client.paths.database;
    fs::create_dir_all(database.parent().unwrap()).unwrap();
    fs::write(database, b"original").unwrap();
    let status = finished(&client).await;
    assert_eq!(status["mode"], "offline");
    assert!(!status.to_string().contains(old.registration().unwrap()));
    assert!(!status.to_string().contains(&"a".repeat(64)));
    let store = memnive::capture::Store::upstream(&client.paths, &old).unwrap();
    drop(store.prepare_switch().unwrap());
    let queue = client
        .paths
        .root
        .join(format!("capture-{}/pending", old.registration().unwrap()));
    let enqueue = |sequence: u64, body: &[u8]| {
        let entry = queue.join(format!(
            "{}-{sequence:020}-{}.json",
            "b".repeat(64),
            uuid::Uuid::now_v7()
        ));
        fs::write(&entry, body).unwrap();
        fs::set_permissions(&entry, fs::Permissions::from_mode(0o600)).unwrap();
        entry
    };
    let first = enqueue(1, b"first");
    let planned = plan(&client, "leave").await;
    assert_eq!(
        planned["job"]["plan"]["pending"]["captures"], 1,
        "{planned}"
    );
    assert_eq!(planned["destination"], status["destination"]);
    assert_eq!(fs::read(database).unwrap(), b"original");
    fs::remove_file(first).unwrap();
    let entry = enqueue(2, b"other");
    let rejected = run(&client, &planned).await;
    assert_eq!(rejected["job"]["failure"], "PLAN_CHANGED", "{rejected}");
    assert_eq!(fs::read(&entry).unwrap(), b"other");
    let result = run(&client, &plan(&client, "leave").await).await;
    assert_eq!(result["mode"], "standalone", "{result}");
    assert!(result.get("job").is_none());
    assert_eq!(fs::read(database).unwrap(), b"original");
}

#[tokio::test]
async fn busy_cancel_and_cli_changes_are_observable_after_planning() {
    let (home, client, _) = registered(true);
    let lock = WorkerSettings::lock_remote(&client.paths).unwrap();
    let busy = plan(&client, "leave").await;
    assert_eq!(busy["job"]["failure"], "BUSY", "{busy}");
    drop(lock);
    let planned = plan(&client, "leave").await;
    let cancel = send(
        &client,
        json!({"action":"cancel","jobId":planned["job"]["id"]}),
    )
    .await;
    assert!(cancel.get("job").is_none());
    assert_eq!(
        client
            .remote(
                &json!({"schemaVersion":1,"action":"run","jobId":planned["job"]["id"]}),
                ()
            )
            .await
            .unwrap_err()
            .status,
        409
    );
    let planned = plan(&client, "leave").await;
    let cli = home_command(home.path(), &["remote", "leave", "--yes", "--json"])
        .output()
        .unwrap();
    assert!(cli.status.success());
    let result = run(&client, &planned).await;
    assert_eq!(result["job"]["failure"], "PLAN_CHANGED", "{result}");
    assert_eq!(result["mode"], "standalone");
}

#[test]
fn eof_before_commit_cancels_leave() {
    let (home, client, _) = registered(true);
    let before = client.destination().unwrap();
    let mut child = home_command(home.path(), &["__remote", "leave"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let _pipe = child.stdin.take();
    let output = child.wait_with_output().unwrap();
    let plan: Value = serde_json::from_slice(&output.stdout).unwrap();
    let output = home_command(
        home.path(),
        &[
            "__remote",
            "leave",
            "--expected",
            plan["expected"].as_str().unwrap(),
        ],
    )
    .stdin(Stdio::null())
    .output()
    .unwrap();
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["failure"], "CANCELLED", "{result}");
    assert_eq!(before, client.destination().unwrap());
}

#[tokio::test]
async fn running_job_waits_for_existing_requests_and_can_be_cancelled() {
    let (_home, client, _) = registered(true);
    let planned = plan(&client, "leave").await;
    let request = client.wait_for_switch().await;
    let id = &planned["job"]["id"];
    let started = send(&client, json!({"action":"run","jobId":id})).await;
    assert_eq!(started["job"]["state"], "running");
    assert_eq!(
        client
            .remote(
                &json!({"schemaVersion":1,"action":"plan","operation":"leave"}),
                ()
            )
            .await
            .unwrap_err()
            .status,
        409
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(20), client.wait_for_switch())
            .await
            .is_err()
    );
    send(&client, json!({"action":"cancel","jobId":id})).await;
    let stopped = finished(&client).await;
    assert!(stopped.get("job").is_none());
    assert_eq!(stopped["destination"], planned["destination"]);
    drop(request);
}

#[tokio::test]
async fn upload_plans_wait_for_in_flight_requests_and_allow_cancellation() {
    let (home, client, _) = registered(true);
    let child = home.path().join("child");
    fs::write(
        &child,
        r#"#!/bin/sh
: > "$2/$4.started"
echo '{"expected":"plan","plan":{"pending":{"captures":0,"forgets":0},"databaseAllowed":true}}'
"#,
    )
    .unwrap();
    fs::set_permissions(&child, fs::Permissions::from_mode(0o700)).unwrap();
    let client = SystemConnection::new(client.paths.clone(), child);
    for transfer in ["memories", "database"] {
        let started = home.path().join(format!("{transfer}.started"));
        // Hold the same guard as a long Dashboard request through its reply.
        let request = client.wait_for_switch().await;
        let (active, exited) = tokio::sync::oneshot::channel::<()>();
        let plan =
            json!({"schemaVersion":1,"action":"plan","operation":"online","transfer":transfer});
        let state = client.remote(&plan, active).await.unwrap();
        let next = client.wait_for_switch();
        tokio::pin!(next);
        assert!(
            tokio::time::timeout(Duration::from_millis(20), &mut next)
                .await
                .is_err()
        );
        assert!(!started.exists(), "upload child ran during the request");
        if transfer == "memories" {
            let cancelled = send(
                &client,
                json!({"action":"cancel","jobId":state["job"]["id"]}),
            )
            .await;
            assert!(cancelled.get("job").is_none());
        } else {
            drop(request);
        }
        // Cancellation clears the job before its task has necessarily exited.
        tokio::time::timeout(Duration::from_secs(5), exited)
            .await
            .unwrap()
            .unwrap_err();
        let _next = tokio::time::timeout(Duration::from_secs(5), next)
            .await
            .unwrap();
        let done = send(&client, json!({"action":"status"})).await;
        if transfer == "database" {
            assert!(started.exists());
            assert_eq!(done["job"]["state"], "planned", "{done}");
        } else {
            assert!(!started.exists(), "cancelled upload child ran");
            assert!(done.get("job").is_none());
        }
    }
}

fn damage_upstream_forget(client: &SystemConnection) -> std::path::PathBuf {
    let old = WorkerSettings::read(&client.paths).unwrap().unwrap();
    let store = memnive::capture::Store::upstream(&client.paths, &old).unwrap();
    drop(store.prepare_switch().unwrap());
    let forget = client
        .paths
        .root
        .join(format!("capture-{}/forget", old.registration().unwrap()));
    fs::create_dir(&forget).unwrap();
    fs::set_permissions(&forget, fs::Permissions::from_mode(0o700)).unwrap();
    let damaged = forget.join(format!("{}.json", "b".repeat(64)));
    fs::write(&damaged, "{").unwrap();
    fs::set_permissions(&damaged, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(store.pending().is_err());
    damaged
}

#[tokio::test]
async fn offline_status_skips_damaged_upstream_counts_but_leave_refuses_to_discard() {
    let (_home, client, _) = registered(true);
    let damaged = damage_upstream_forget(&client);
    let state = send(&client, json!({"action":"status"})).await;
    assert_eq!(state["mode"], "offline");
    assert!(state.get("pending").is_none());
    let leave = plan(&client, "leave").await;
    assert_eq!(leave["job"]["state"], "failed", "{leave}");
    assert!(damaged.exists());
}

#[tokio::test]
async fn offline_status_rejects_insecure_upstream_forget_directory() {
    let (_home, client, old) = registered(true);
    let store = memnive::capture::Store::upstream(&client.paths, &old).unwrap();
    drop(store.prepare_switch().unwrap());
    let forget = client
        .paths
        .root
        .join(format!("capture-{}/forget", old.registration().unwrap()));
    fs::create_dir(&forget).unwrap();
    fs::set_permissions(&forget, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        store.pending().unwrap_err().kind(),
        std::io::ErrorKind::PermissionDenied
    );
    let status = client
        .remote(&json!({"schemaVersion":1,"action":"status"}), ())
        .await;
    assert_eq!(status.unwrap_err().status, 500);
}

#[tokio::test]
async fn online_status_requires_valid_active_queue_counts() {
    let (_home, client, _) = registered(false);
    damage_upstream_forget(&client);
    let status = client
        .remote(&json!({"schemaVersion":1,"action":"status"}), ())
        .await;
    assert_eq!(status.unwrap_err().status, 500);
}

#[tokio::test]
async fn offline_plan_needs_neither_a_worker_nor_a_server() {
    let (_home, client, settings) = registered(false);
    let before = client.destination().unwrap();
    let _request = client.wait_for_switch().await;
    let planned = plan(&client, "offline").await;
    assert_eq!(planned["job"]["state"], "planned", "{planned}");
    assert_eq!(planned["mode"], "online");
    assert_eq!(planned["destination"], before);
    assert_eq!(
        planned["job"]["plan"]["pending"],
        json!({"captures":0,"forgets":0})
    );
    assert!(
        !planned
            .to_string()
            .contains(settings.registration().unwrap())
    );
    assert!(!planned.to_string().contains(&"a".repeat(64)));
    assert!(!client.paths.database.exists());
    assert!(!client.paths.worker_lock.exists());
}

// Scope the override to this home's CLI children without mutating the test process.
fn remote_wrapper(paths: &PlatformPaths, variable: &str, ms: u64) -> std::path::PathBuf {
    let wrapper = paths.home.join("remote-wrapper");
    let binary = env!("CARGO_BIN_EXE_memnive").replace('\'', "'\\''");
    fs::write(
        &wrapper,
        format!("#!/bin/sh\nexport NODE_ENV=test {variable}={ms}\nexec '{binary}' \"$@\"\n"),
    )
    .unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o700)).unwrap();
    wrapper
}

#[tokio::test]
async fn unreachable_upstream_allows_offline_with_new_pending_captures() {
    use memnive::capture::{Content, PermissionSource, Record, Store};
    let server = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    for dir in [&server, &home] {
        memnive::host_setup::bootstrap(dir.path()).unwrap();
    }
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    let wrapper = remote_wrapper(&paths, "MEMNIVE_INTERNAL_DRAIN_TIMEOUT_MS", 500);
    let client = SystemConnection::new(paths.clone(), wrapper.clone());
    let port = std::net::TcpListener::bind(("127.0.0.1", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let admin = |args: &[&str]| {
        super::admin_output(
            home_command(server.path(), args)
                .arg("--json")
                .current_dir(server.path()),
            0,
        )["data"]
            .clone()
    };
    admin(&["install", "--agent", "gemini", "--yes"]);
    let init = admin(&["init", "--scope-name", "work", "--yes"]);
    let log = init["access"]["captureScope"].as_str().unwrap();
    admin(&[
        "admin", "scope", "update", log, "--name", "archive", "--yes",
    ]);
    admin(&["remote", "serve", "--port", &port.to_string()]);
    let code = admin(&["remote", "code"]);
    let registered = WorkerSettings::join(
        &paths,
        "127.0.0.1".into(),
        port,
        code["code"].as_str().unwrap().into(),
    )
    .await
    .unwrap();
    WorkerSettings::replace(&paths, Some(&registered)).unwrap();
    let online = plan(&client, "online").await;
    assert_eq!(online["job"]["plan"]["kept"]["captures"], 0, "{online}");
    WorkerSettings::invalidate_database_id(&PlatformPaths::for_home(server.path()).unwrap())
        .unwrap();
    let rejected = run(&client, &online).await;
    assert_eq!(rejected["job"]["failure"], "PLAN_CHANGED", "{rejected}");
    assert_eq!(rejected["destination"], online["destination"]);
    let online = plan(&client, "online").await;
    let connected = run(&client, &online).await;
    assert_eq!(connected["mode"], "online", "{connected}");
    assert!(connected.get("job").is_none(), "{connected}");
    let second = SystemConnection::new(paths.clone(), wrapper);
    let download = download_plan(&second).await;
    stop_worker(server.path());
    let planned = plan(&client, "offline").await;
    assert_eq!(planned["mode"], "online");
    assert_eq!(
        planned["job"]["plan"]["pending"]["captures"], 0,
        "{planned}"
    );
    fs::write(paths.root.join("directories.v1.json"), "{").unwrap();
    let access = memnive_protocol::access::MemoryAccess {
        read_scopes: vec!["archive".into()],
        capture_scope: Some("archive".into()),
        ..Default::default()
    };
    let queued = Store::for_home(home.path())
        .unwrap()
        .enqueue(
            PermissionSource::MemniveDirectories,
            &json!({"client":{"adapterId":"personal:directory"},"memoryAccess":access}),
            &Record {
                source: "claude-code".into(),
                directory: home.path().canonicalize().unwrap().to_str().unwrap().into(),
                session: "pending".into(),
                turn: "turn".into(),
                body: Content::User {
                    content: "held".into(),
                },
            },
        )
        .unwrap();
    assert_eq!(queued["status"], "queued");
    let blocked = run(&second, &download).await;
    assert_eq!(blocked["job"]["failure"], "PENDING", "{blocked}");
    assert_eq!(blocked["mode"], "online");
    let result = run(&client, &planned).await;
    assert_eq!(result["mode"], "offline", "{result}");
    assert_eq!(result["pending"]["captures"], 1, "{result}");
    assert!(result.get("job").is_none(), "{result}");
    assert_ne!(result["destination"], planned["destination"]);
    stop_worker(home.path());
}

fn standalone() -> (tempfile::TempDir, SystemConnection) {
    let home = tempfile::tempdir().unwrap();
    memnive::host_setup::bootstrap(home.path()).unwrap();
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    let client = SystemConnection::new(paths, env!("CARGO_BIN_EXE_memnive").into());
    (home, client)
}

async fn serve_plan(client: &SystemConnection, port: u16) -> Value {
    let start = send(
        client,
        json!({"action":"plan","operation":"serve","port":port}),
    )
    .await;
    assert_eq!(start["job"]["state"], "planning");
    finished(client).await
}

async fn device_admin(client: &SystemConnection, operation: &str, input: Value) -> Value {
    let mut envelope = json!({"schemaVersion":1,"operation":operation,"input":input});
    if operation != "admin.remote.devices" {
        envelope["expectedConfigRevision"] = json!(0);
    }
    let reply = client
        .admin(&client.destination().unwrap(), envelope)
        .await
        .unwrap();
    assert_eq!(reply["result"]["ok"], true);
    reply["result"]["value"].clone()
}

fn free_port() -> u16 {
    std::net::TcpListener::bind(("0.0.0.0", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

#[tokio::test]
async fn dashboard_serves_registers_revokes_and_keeps_remaining_devices() {
    let (home, client) = standalone();
    let port = free_port();
    let plan_serve = serve_plan(&client, port).await;
    assert_eq!(plan_serve["mode"], "standalone");
    assert_eq!(plan_serve["job"]["plan"], json!({"port":port,"devices":0}));
    assert!(!client.paths.worker_lock.exists());
    let server = run(&client, &plan_serve).await;
    assert_eq!(server["mode"], "server", "{server}");
    assert_eq!(server["port"], port);
    assert!(server.get("job").is_none());
    let terminal = tempfile::tempdir().unwrap();
    memnive::host_setup::bootstrap(terminal.path()).unwrap();
    let paths = PlatformPaths::for_home(terminal.path()).unwrap();
    let register = async || {
        let issued = device_admin(&client, "admin.remote.code", json!({})).await;
        let code = issued["code"].as_str().unwrap();
        assert!(!finished(&client).await.to_string().contains(code));
        WorkerSettings::join(&paths, "127.0.0.1".into(), port, code.into())
            .await
            .unwrap()
    };
    let first = register().await;
    let devices = device_admin(&client, "admin.remote.devices", json!({})).await;
    assert_eq!(devices["items"].as_array().unwrap().len(), 1);
    assert_eq!(
        devices["items"][0]["registrationId"],
        first.registration().unwrap()
    );
    device_admin(
        &client,
        "admin.remote.revoke",
        json!({"registrationId":first.registration()}),
    )
    .await;
    assert_eq!(
        device_admin(&client, "admin.remote.devices", json!({})).await["items"],
        json!([])
    );
    let stop = plan(&client, "unserve").await;
    assert_eq!(stop["job"]["plan"], json!({"port":port,"devices":0}));
    let second = register().await;
    assert!(
        !finished(&client)
            .await
            .to_string()
            .contains(second.registration().unwrap())
    );
    let stopped = run(&client, &stop).await;
    assert_eq!(stopped["mode"], "standalone", "{stopped}");
    assert!(stopped.get("job").is_none());
    assert!(stopped.get("host").is_none());
    let again = serve_plan(&client, free_port()).await;
    assert_eq!(again["job"]["plan"]["devices"], 1, "{again}");
    stop_worker(home.path());
}

#[tokio::test]
async fn occupied_port_refuses_plan_and_restores_the_running_worker() {
    let (home, client) = standalone();
    let cli = |args: &[&str]| {
        super::admin_output(home_command(home.path(), args).arg("--json"), 0)["data"].clone()
    };
    let before = cli(&["worker", "start", "--yes"]);
    let port = free_port();
    let planned = serve_plan(&client, port).await;
    let _occupied = std::net::TcpListener::bind(("0.0.0.0", port)).unwrap();
    assert_eq!(before["processId"], cli(&["worker", "status"])["processId"]);
    let refused = run(&client, &planned).await;
    assert_eq!(refused["job"]["failure"], "PORT_UNAVAILABLE", "{refused}");
    assert_eq!(refused["destination"], planned["destination"]);
    assert_eq!(refused["mode"], "standalone");
    let restored = cli(&["worker", "status"]);
    assert_eq!(restored["state"], "ready");
    let refused = serve_plan(&client, port).await;
    assert_eq!(refused["job"]["failure"], "PORT_UNAVAILABLE", "{refused}");
    assert_eq!(
        restored["processId"],
        cli(&["worker", "status"])["processId"]
    );
    stop_worker(home.path());
}

#[tokio::test]
async fn cli_change_invalidates_the_server_plan() {
    let (home, client) = standalone();
    let port = free_port();
    let planned = serve_plan(&client, port).await;
    super::admin_output(
        &mut home_command(
            home.path(),
            &["remote", "serve", "--port", &port.to_string(), "--json"],
        ),
        0,
    );
    let refused = run(&client, &planned).await;
    assert_eq!(refused["job"]["failure"], "PLAN_CHANGED", "{refused}");
    assert_eq!(refused["mode"], "server");
    stop_worker(home.path());
}

#[tokio::test]
async fn unserve_requires_server_and_eof_cancels_before_commit() {
    let (home, client) = standalone();
    let body = json!({"schemaVersion":1,"action":"plan","operation":"unserve"});
    assert_eq!(client.remote(&body, ()).await.unwrap_err().status, 409);
    let server = WorkerSettings::serve(4123).unwrap();
    WorkerSettings::replace(&client.paths, Some(&server)).unwrap();
    let body = json!({"schemaVersion":1,"action":"plan","operation":"serve","port":4123});
    assert_eq!(client.remote(&body, ()).await.unwrap_err().status, 409);
    let before = client.destination().unwrap();
    let planned = plan(&client, "unserve").await;
    assert_eq!(planned["job"]["plan"], json!({"port":4123,"devices":0}));
    assert!(!client.paths.worker_lock.exists());
    let output = home_command(home.path(), &["__remote", "unserve"])
        .output()
        .unwrap();
    let plan: Value = serde_json::from_slice(&output.stdout).unwrap();
    let output = home_command(
        home.path(),
        &[
            "__remote",
            "unserve",
            "--expected",
            plan["expected"].as_str().unwrap(),
        ],
    )
    .stdin(Stdio::null())
    .output()
    .unwrap();
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["failure"], "CANCELLED", "{result}");
    assert_eq!(client.destination().unwrap(), before);
    WorkerSettings::replace(&client.paths, Some(&server)).unwrap();
    let stale = run(&client, &planned).await;
    assert_eq!(stale["job"]["failure"], "PLAN_CHANGED", "{stale}");
}

#[tokio::test]
async fn failed_server_start_restores_standalone_settings_and_worker() {
    let (home, client) = standalone();
    super::admin_output(
        &mut home_command(home.path(), &["worker", "start", "--yes", "--json"]),
        0,
    );
    let planned = serve_plan(&client, free_port()).await;
    // Only a server opens the device registry on startup.
    let ledger = client.paths.root.join("worker-devices.v1.json");
    fs::write(&ledger, "{").unwrap();
    fs::set_permissions(ledger, fs::Permissions::from_mode(0o600)).unwrap();
    let result = run(&client, &planned).await;
    assert_eq!(result["job"]["failure"], "FAILED", "{result}");
    assert_eq!(result["mode"], "standalone");
    assert_eq!(result["destination"], planned["destination"]);
    let status = super::admin_output(
        &mut home_command(home.path(), &["worker", "status", "--json"]),
        0,
    );
    assert_eq!(status["data"]["state"], "ready");
    stop_worker(home.path());
}

async fn join(client: &SystemConnection, host: &str, port: u16, code: &str) -> Value {
    let start = send(
        client,
        json!({"action":"join","host":host,"port":port,"code":code}),
    )
    .await;
    assert_eq!(start["job"]["operation"], "join");
    assert_eq!(start["job"]["state"], "running");
    assert!(!start.to_string().contains(code));
    let state = finished(client).await;
    assert!(!state.to_string().contains(code));
    state
}

#[tokio::test]
async fn join_keeps_the_code_off_the_command_line_and_rejects_invalid_hosts() {
    let (home, client) = standalone();
    let wrapper = home.path().join("wrapper");
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_memnive"), home.path().join("memnive")).unwrap();
    fs::write(
        &wrapper,
        r#"#!/bin/sh
printf '%s\n' "$@" > "$2/arguments"
exec "$2/memnive" "$@"
"#,
    )
    .unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o700)).unwrap();
    let client = SystemConnection::new(client.paths.clone(), wrapper);
    let secret = "not-a-public-value";
    let state = join(&client, "invalid/host", 1234, secret).await;
    assert_eq!(state["job"]["failure"], "UPSTREAM_UNREACHABLE", "{state}");
    let args = fs::read_to_string(home.path().join("arguments")).unwrap();
    assert!(args.contains("__remote\njoin\n"));
    assert!(!args.contains(secret));
    assert_eq!(state["mode"], "standalone");
}

async fn download_plan(client: &SystemConnection) -> Value {
    let start = send(
        client,
        json!({"action":"plan","operation":"offline","transfer":"download"}),
    )
    .await;
    assert_eq!(start["job"]["transfer"], "download");
    finished(client).await
}

#[tokio::test]
async fn join_registers_offline_and_download_checks_both_databases() {
    let (server_home, server) = standalone();
    let (home, client) = standalone();
    let port = free_port();
    let started = run(&server, &serve_plan(&server, port).await).await;
    assert_eq!(started["mode"], "server", "{started}");
    let wrong = join(&client, "127.0.0.1", port, "incorrect").await;
    assert_eq!(wrong["job"]["failure"], "CODE_REJECTED", "{wrong}");
    assert_eq!(wrong["mode"], "standalone");
    let issued = device_admin(&server, "admin.remote.code", json!({})).await;
    let registered = join(&client, "127.0.0.1", port, issued["code"].as_str().unwrap()).await;
    assert_eq!(registered["mode"], "offline", "{registered}");
    assert!(registered.get("job").is_none());
    assert!(!client.paths.worker_lock.exists());
    assert!(!client.paths.database.exists());
    let body =
        json!({"schemaVersion":1,"action":"join","host":"localhost","port":port,"code":"again"});
    assert_eq!(client.remote(&body, ()).await.unwrap_err().status, 409);
    let online = run(&client, &plan(&client, "online").await).await;
    assert_eq!(online["mode"], "online", "{online}");
    let planned = download_plan(&client).await;
    assert_eq!(planned["job"]["plan"]["unuploaded"], 0, "{planned}");
    seed(&client.paths, "before", false);
    let stale = run(&client, &planned).await;
    assert_eq!(stale["job"]["failure"], "PLAN_CHANGED", "{stale}");
    let planned = download_plan(&client).await;
    assert_eq!(planned["job"]["plan"]["unuploaded"], 1, "{planned}");
    WorkerSettings::invalidate_database_id(&server.paths).unwrap();
    let stale = run(&client, &planned).await;
    assert_eq!(stale["job"]["failure"], "PLAN_CHANGED", "{stale}");
    assert_eq!(stale["destination"], online["destination"]);
    stop_worker(home.path());
    stop_worker(server_home.path());
}

#[tokio::test]
async fn online_plan_survives_an_unreadable_database_handover_receipt() {
    let (server_home, server) = standalone();
    let (home, client) = standalone();
    let port = free_port();
    let started = run(&server, &serve_plan(&server, port).await).await;
    assert_eq!(started["mode"], "server", "{started}");
    let issued = device_admin(&server, "admin.remote.code", json!({})).await;
    let registered = join(&client, "127.0.0.1", port, issued["code"].as_str().unwrap()).await;
    assert_eq!(registered["mode"], "offline", "{registered}");

    let planned = plan(&client, "online").await;
    assert_eq!(planned["job"]["plan"]["databaseAllowed"], true, "{planned}");
    fs::write(client.paths.root.join("worker-handover.v1.json"), "{").unwrap();
    let planned = plan(&client, "online").await;
    assert_eq!(planned["job"]["state"], "planned", "{planned}");
    assert_eq!(
        planned["job"]["plan"]["databaseAllowed"], false,
        "{planned}"
    );
    let online = run(&client, &planned).await;
    assert_eq!(online["mode"], "online", "{online}");
    assert!(online.get("job").is_none());

    stop_worker(home.path());
    stop_worker(server_home.path());
}

fn seed(paths: &PlatformPaths, name: &str, large: bool) -> memnive_core::ScopeId {
    use memnive_core::{Cancel, Core, EnvironmentId, EnvironmentInfo, SaveInput};
    let dir = paths.database.parent().unwrap();
    fs::create_dir_all(dir).unwrap();
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
    let core = Core::open(&paths.database).unwrap();
    let cancel = Cancel::new();
    let environment_id = EnvironmentId::from_bytes([8; 16]);
    core.register_environment(
        environment_id,
        &EnvironmentInfo {
            name: "Other".into(),
            os: "Linux".into(),
            os_version: "1".into(),
        },
        &cancel,
    )
    .unwrap();
    let scope_id = core.create_scope(name, &[], &[], &cancel).unwrap();
    let save = |body| {
        core.save(
            &SaveInput {
                scope_id,
                environment_id,
                body,
                speaker: None,
                source_tag: None,
                conversation_id: None,
                time_zone: Some("UTC".into()),
                occurred_at: Some(12345),
                dedupe_key: None,
            },
            &cancel,
        )
        .unwrap();
    };
    save(format!("private memory {name}"));
    if large {
        // The compressed snapshot must span at least two chunks.
        for _ in 0..3 {
            let mut bytes = vec![0; 400_000];
            getrandom::fill(&mut bytes).unwrap();
            save(memnive::encoding::hex(&bytes));
        }
    }
    scope_id
}

async fn pause_requests(
    port: u16,
    inspect: fn(&[u8]) -> Option<(u64, bool)>,
) -> (
    u16,
    tokio::sync::mpsc::UnboundedReceiver<(u64, u64, tokio::sync::oneshot::Sender<()>)>,
) {
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, TcpStream},
        sync::{mpsc, oneshot},
    };
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let proxy = listener.local_addr().unwrap().port();
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((mut local, _)) = listener.accept().await {
            let tx = tx.clone();
            tokio::spawn(async move {
                let mut upstream = TcpStream::connect(("127.0.0.1", port)).await?;
                let (mut input, mut output) = local.split();
                let (mut replies, mut requests) = upstream.split();
                let forward = async {
                    let mut first = None;
                    while let Ok(n) = input.read_u32().await {
                        let mut frame = vec![0; n as usize];
                        input.read_exact(&mut frame).await?;
                        if let Some((offset, pause)) = inspect(&frame) {
                            let start = *first.get_or_insert(offset);
                            if pause {
                                let (release, wait) = oneshot::channel::<()>();
                                if tx.send((start, offset, release)).is_ok() {
                                    let _ = wait.await;
                                }
                            }
                        }
                        requests.write_u32(n).await?;
                        requests.write_all(&frame).await?;
                    }
                    Ok::<_, std::io::Error>(())
                };
                tokio::select! {
                    result = forward => result,
                    result = tokio::io::copy(&mut replies,&mut output) => result.map(drop),
                }
            });
        }
    });
    (proxy, rx)
}

#[tokio::test]
async fn download_reports_progress_and_keeps_a_partial_copy_only_for_dashboard_cancel() {
    use tokio::time::timeout;
    let (server_home, server) = standalone();
    let (home, client) = standalone();
    let remote = seed(&server.paths, "after", true);
    let log = seed(&server.paths, "archive", false);
    let path = server.paths.root.join("config.json");
    let mut config: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    config["scopePermissions"] =
        json!({(log.to_string()):{"logOf":remote.to_string(),"allowCapture":true}});
    fs::write(path, config.to_string()).unwrap();
    seed(&client.paths, "before", false);
    let port = free_port();
    let started = run(&server, &serve_plan(&server, port).await).await;
    assert_eq!(started["mode"], "server", "{started}");

    // Pause the second chunk request without depending on disk or loopback speed.
    let (proxy, mut rx) =
        pause_requests(port, |frame| match serde_json::from_slice(frame).ok()? {
            memnive_protocol::relay::SnapshotRequest::Chunk { offset, .. } => {
                Some((offset, offset == 1024 * 1024))
            }
            _ => None,
        })
        .await;
    let issued = device_admin(&server, "admin.remote.code", json!({})).await;
    let registered = join(
        &client,
        "127.0.0.1",
        proxy,
        issued["code"].as_str().unwrap(),
    )
    .await;
    assert_eq!(registered["mode"], "offline", "{registered}");
    let online = run(&client, &plan(&client, "online").await).await;
    assert_eq!(online["mode"], "online", "{online}");
    let old = WorkerSettings::read(&client.paths).unwrap().unwrap();
    let dir = client
        .paths
        .root
        .join(format!("download-{}", old.registration().unwrap()));
    let deadline = Duration::from_secs(45);

    let cli = tokio::process::Command::from(home_command(
        home.path(),
        &["remote", "offline", "--download", "--yes", "--json"],
    ))
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .kill_on_drop(true)
    .spawn()
    .unwrap();
    let (_, _, hold) = timeout(deadline, rx.recv()).await.unwrap().unwrap();
    assert_eq!(
        // SAFETY: the PID is the running CLI child waiting for its second chunk.
        unsafe { libc::kill(cli.id().unwrap() as libc::pid_t, libc::SIGINT) },
        0
    );
    let output = timeout(deadline, cli.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    drop(hold);
    assert_eq!(output.status.code(), Some(130));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("Creating and compressing upstream snapshot…\nDownloaded 0/"),
        "{stderr}"
    );
    assert!(!dir.exists());

    for resume in [false, true] {
        let planned = download_plan(&client).await;
        assert_eq!(planned["job"]["plan"]["unuploaded"], 1, "{planned}");
        let id = &planned["job"]["id"];
        send(&client, json!({"action":"run","jobId":id})).await;
        let (start, offset, hold) = timeout(deadline, rx.recv()).await.unwrap().unwrap();
        assert_eq!(start, if resume { offset } else { 0 });
        let state = timeout(deadline, async {
            loop {
                let state = send(&client, json!({"action":"status"})).await;
                if state["job"]["progress"]["done"] == offset {
                    break state;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(state["job"]["progress"]["stage"], "transferring");
        assert!(!state.to_string().contains("private memory"));
        if resume {
            use memnive::capture::{Content, PermissionSource, Record, Store};
            fs::write(client.paths.root.join("directories.v1.json"), "{").unwrap();
            let access = memnive_protocol::access::MemoryAccess {
                read_scopes: vec!["archive".into()],
                capture_scope: Some("archive".into()),
                ..Default::default()
            };
            let queued = Store::for_home(home.path())
                .unwrap()
                .enqueue(
                    PermissionSource::MemniveDirectories,
                    &json!({"client":{"adapterId":"personal:directory"},"memoryAccess":access}),
                    &Record {
                        source: "claude-code".into(),
                        directory: home.path().canonicalize().unwrap().to_str().unwrap().into(),
                        session: "download-resume".into(),
                        turn: "turn".into(),
                        body: Content::User {
                            content: "captured during download".into(),
                        },
                    },
                )
                .unwrap();
            assert_eq!(queued["status"], "queued", "{queued}");
            drop(hold);
            let done = finished(&client).await;
            assert_eq!(done["mode"], "offline", "{done}");
            let queued = Store::for_home(home.path()).unwrap().pending().unwrap();
            assert_eq!(queued.captures, 1);
            assert!(done.get("job").is_none());
            assert!(!dir.exists());
        } else {
            send(&client, json!({"action":"cancel","jobId":id})).await;
            let cancelled = finished(&client).await;
            drop(hold);
            assert_eq!(cancelled["mode"], "online", "{cancelled}");
            assert!(cancelled.get("job").is_none());
            assert_eq!(fs::metadata(dir.join("snapshot.gz")).unwrap().len(), offset);
            let status = super::admin_output(
                &mut home_command(home.path(), &["worker", "status", "--json"]),
                0,
            );
            assert_eq!(status["data"]["state"], "ready");
        }
    }
    let backups = super::admin_output(
        &mut home_command(home.path(), &["admin", "backup", "ls", "--json"]),
        0,
    );
    assert_eq!(
        backups["data"]["items"][0]["kind"], "pre-restore",
        "{backups}"
    );
    stop_worker(home.path());
    let core = memnive_core::Core::open(&client.paths.database).unwrap();
    let page = core
        .export_memories(remote, 10, None, &memnive_core::Cancel::new())
        .unwrap();
    assert!(
        page.memories
            .iter()
            .any(|m| m.body == "private memory after")
    );
    stop_worker(server_home.path());
}

#[tokio::test]
async fn dashboard_allows_serving_but_refuses_download_with_personas() {
    let (_home, device, _) = registered(false);
    let (server_home, server) = standalone();
    for client in [&device, &server] {
        let persona = client.paths.root.join("personas/mira");
        fs::create_dir_all(&persona).unwrap();
        fs::write(persona.join("persona.db"), []).unwrap();
    }
    let download = download_plan(&device).await;
    assert_eq!(download["job"]["failure"], "PERSONAS_PRESENT", "{download}");
    assert_eq!(download["mode"], "online");
    let serve = run(&server, &serve_plan(&server, free_port()).await).await;
    assert_eq!(serve["mode"], "server", "{serve}");
    stop_worker(server_home.path());
}

#[tokio::test]
async fn download_refuses_local_pending_before_contacting_the_server() {
    let (_home, client, _) = registered(false);
    let queue = client.paths.root.join("capture/pending");
    fs::create_dir_all(&queue).unwrap();
    for dir in [&queue, queue.parent().unwrap()] {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let file = queue.join(format!(
        "{}-{:020}-{}.json",
        "b".repeat(64),
        1,
        uuid::Uuid::now_v7()
    ));
    fs::write(&file, "queued").unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    let state = download_plan(&client).await;
    assert_eq!(state["job"]["failure"], "LOCAL_PENDING", "{state}");
    assert_eq!(state["mode"], "online");
    assert!(file.exists());
}

#[tokio::test]
async fn download_streams_progress_before_exit_and_keeps_the_gate_until_eof() {
    let (home, client, _) = registered(false);
    let child = home.path().join("child");
    fs::write(
        &child,
        r#"#!/bin/sh
if [ "$5" != --expected ]; then
    echo '{"expected":"plan","plan":{"pending":{"captures":0,"forgets":0},"unuploaded":1}}'
else
    echo '{"progress":{"stage":"transferring","done":100,"total":200}}'
    read -r line
    echo '{"failure":"CANCELLED"}'
fi
"#,
    )
    .unwrap();
    fs::set_permissions(&child, fs::Permissions::from_mode(0o700)).unwrap();
    let client = SystemConnection::new(client.paths.clone(), child);
    let planned = download_plan(&client).await;
    let id = &planned["job"]["id"];
    send(&client, json!({"action":"run","jobId":id})).await;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let state = send(&client, json!({"action":"status"})).await;
            if state["job"]["progress"]["done"] == 100 {
                assert_eq!(state["job"]["state"], "running");
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(20), client.wait_for_switch())
            .await
            .is_err()
    );
    send(&client, json!({"action":"cancel","jobId":id})).await;
    assert!(finished(&client).await.get("job").is_none());
}

mod upload;

#[tokio::test]
async fn upload_passes_choices_on_stdin_and_keeps_rejections_until_dismissed() {
    let (home, client, _) = registered(true);
    let child = home.path().join("child");
    fs::write(&child,r#"#!/bin/sh
[ "$4" = memories ] || exit 1
if [ "$5" != --expected ]; then
    echo '{"expected":"plan","plan":{"pending":{"captures":0,"forgets":0},"kept":{"captures":0,"forgets":0},"databaseAllowed":true,"memories":{"resend":true,"scopes":[{"scopeId":"0194c000-0000-4000-8000-000000000001","name":"work","count":1}],"targets":[],"created":[{"scopeId":"0194c000-0000-4000-8000-000000000001","name":"work","allowCapture":false,"allowGeneration":true,"allowEmbedding":true}],"existing":[]}}}'
else
    read -r choices
    [ "$choices" = '{"0194c000-0000-4000-8000-000000000001":"new"}' ] || exit 1
    echo '{"progress":{"stage":"transferring","done":1,"total":1}}'
    echo '{"progress":{"stage":"switching"}}'
    echo '{"mode":"online","rejected":[{"reason":"conflict","count":1}]}'
fi
"#).unwrap();
    fs::set_permissions(&child, fs::Permissions::from_mode(0o700)).unwrap();
    let client = SystemConnection::new(client.paths.clone(), child);
    for dismiss in [false, true] {
        let planned = send(
            &client,
            json!({"action":"plan","operation":"online","transfer":"memories"}),
        )
        .await;
        assert!(planned["job"].get("rejected").is_none());
        let planned = finished(&client).await;
        assert_eq!(planned["job"]["state"], "planned", "{planned}");
        let id = &planned["job"]["id"];
        send(&client,json!({"action":"run","jobId":id,"destinations":{"0194c000-0000-4000-8000-000000000001":"new"}})).await;
        let done = finished(&client).await;
        assert_eq!(done["job"]["state"], "finished", "{done}");
        assert_eq!(
            done["job"]["rejected"],
            json!([{"reason":"conflict","count":1}])
        );
        assert!(done["job"].get("progress").is_none());
        if dismiss {
            let state = send(&client, json!({"action":"cancel","jobId":id})).await;
            assert!(state.get("job").is_none());
        }
    }
}
