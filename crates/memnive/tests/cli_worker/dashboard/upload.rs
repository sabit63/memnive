use super::*;
use memnive_core::{
    Cancel, ConversationId, Core, EnvironmentId, EnvironmentInfo, SaveInput, ScopeId,
};

async fn serve(server: &SystemConnection) -> u16 {
    let port = free_port();
    let state = run(server, &serve_plan(server, port).await).await;
    assert_eq!(state["mode"], "server", "{state}");
    port
}

async fn register(server: &SystemConnection, client: &SystemConnection, port: u16) {
    let issued = device_admin(server, "admin.remote.code", json!({})).await;
    let state = join(client, "127.0.0.1", port, issued["code"].as_str().unwrap()).await;
    assert_eq!(state["mode"], "offline", "{state}");
}

fn admin(home: &tempfile::TempDir, args: &[&str]) -> Value {
    super::super::admin_output(home_command(home.path(), args).arg("--json"), 0)["data"].take()
}

async fn review(client: &SystemConnection, transfer: &str) -> Value {
    send(
        client,
        json!({"action":"plan","operation":"online","transfer":transfer}),
    )
    .await;
    let state = finished(client).await;
    assert_eq!(state["job"]["state"], "planned", "{state}");
    assert_eq!(state["job"]["transfer"], transfer);
    assert!(!state.to_string().contains("private memory"));
    state
}

async fn start(client: &SystemConnection, state: &Value, destinations: Value) {
    let running = send(
        client,
        json!({"action":"run","jobId":state["job"]["id"],"destinations":destinations}),
    )
    .await;
    assert_eq!(running["job"]["state"], "running");
}

fn pair(paths: &PlatformPaths) -> (ScopeId, ScopeId) {
    let main = seed(paths, "local", false);
    let log = seed(paths, "archive", false);
    let path = paths.root.join("config.json");
    let mut config: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    config["scopePermissions"] = json!({
        (main.to_string()):{"allowGeneration":true},
        (log.to_string()):{"logOf":main.to_string(),"allowCapture":true,"allowEmbedding":true}
    });
    fs::write(path, config.to_string()).unwrap();
    (main, log)
}

fn add(paths: &PlatformPaths, scope_id: ScopeId, n: usize, conflict: Option<u8>) {
    let core = Core::open(&paths.database).unwrap();
    let flag = Cancel::new();
    let environment_id = EnvironmentId::from_bytes([conflict.unwrap_or(8); 16]);
    core.register_environment(
        environment_id,
        &EnvironmentInfo {
            name: "Other".into(),
            os: "Linux".into(),
            os_version: "1".into(),
        },
        &flag,
    )
    .unwrap();
    let rows = (0..n)
        .map(|i| SaveInput {
            scope_id,
            environment_id,
            body: format!("private memory added {i}"),
            speaker: None,
            source_tag: None,
            conversation_id: conflict.map(|_| ConversationId::from_bytes([7; 16])),
            time_zone: Some("UTC".into()),
            occurred_at: Some(12345),
            dedupe_key: None,
        })
        .collect::<Vec<_>>();
    for batch in rows.chunks(100) {
        assert!(
            core.save_many(batch, &flag)
                .unwrap()
                .iter()
                .all(|r| matches!(r, memnive_core::SaveManyOutcome::Saved(_)))
        );
    }
}

fn count(paths: &PlatformPaths, id: ScopeId) -> usize {
    let core = Core::open(&paths.database).unwrap();
    let mut total = 0;
    let mut after = None;
    loop {
        let page = core.export_memories(id, 16, after, &Cancel::new()).unwrap();
        total += page.memories.len();
        after = page.next;
        if after.is_none() {
            return total;
        }
    }
}

#[tokio::test]
async fn online_skips_damaged_upstream_counts() {
    let (host, server) = standalone();
    let (home, client) = standalone();
    register(&server, &client, serve(&server).await).await;
    let damaged = damage_upstream_forget(&client);
    let planned = plan(&client, "online").await;
    assert_eq!(planned["job"]["state"], "planned", "{planned}");
    assert!(planned["job"]["plan"].get("kept").is_none());
    send(
        &client,
        json!({"action":"run","jobId":planned["job"]["id"]}),
    )
    .await;
    // The active queue is checked strictly as soon as the settings change.
    tokio::time::timeout(Duration::from_secs(45), async {
        let _guard = client.wait_for_switch().await;
        while damaged.exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let online = finished(&client).await;
    assert_eq!(online["mode"], "online", "{online}");
    assert!(online.get("job").is_none());
    stop_worker(home.path());
    stop_worker(host.path());
}

#[tokio::test]
async fn memories_recheck_destinations_and_reuse_both_halves_of_a_pair() {
    let (host, server) = standalone();
    let (home, client) = standalone();
    let (main, log) = pair(&client.paths);
    let port = serve(&server).await;
    register(&server, &client, port).await;
    let create = || {
        admin(
            &host,
            &["admin", "scope", "create", "--name", "existing", "--yes"],
        )
    };
    let target = create();
    let blocked = review(&client, "database").await;
    assert_eq!(blocked["job"]["plan"]["databaseAllowed"], false);
    assert!(blocked["job"]["plan"].get("database").is_none());
    let stale = review(&client, "memories").await;
    let other = seed(&client.paths, "other", false);
    start(&client, &stale, json!({(main.to_string()):"new"})).await;
    assert_eq!(finished(&client).await["job"]["failure"], "PLAN_CHANGED");
    let stale = review(&client, "memories").await;
    let choices =
        |target: &Value| json!({(main.to_string()):"new",(other.to_string()):target["scopeId"]});
    admin(
        &host,
        &[
            "admin",
            "scope",
            "delete",
            "existing",
            "--confirm",
            "existing",
        ],
    );
    start(&client, &stale, choices(&target)).await;
    assert_eq!(finished(&client).await["job"]["failure"], "PLAN_CHANGED");
    assert_eq!(admin(&host, &["admin", "scope", "ls"])["items"], json!([]));
    assert!(
        !client
            .paths
            .root
            .join("worker-transfers.v1.sqlite")
            .exists()
    );
    let target = create();
    let planned = review(&client, "memories").await;
    let data = &planned["job"]["plan"]["memories"];
    assert_eq!(data["resend"], true);
    assert_eq!(data["targets"].as_array().unwrap().len(), 1);
    let scopes = data["scopes"].as_array().unwrap();
    assert_eq!(scopes.len(), 2);
    assert_eq!(
        scopes.iter().find(|s| s["name"] == "local").unwrap()["count"],
        2
    );
    add(&client.paths, log, 1, None);
    start(&client, &planned, choices(&target)).await;
    assert_eq!(finished(&client).await["job"]["failure"], "PLAN_CHANGED");
    let planned = review(&client, "memories").await;
    start(&client, &planned, choices(&target)).await;
    let done = finished(&client).await;
    assert_eq!(done["mode"], "online", "{done}");
    assert!(done.get("job").is_none());
    let show = |name| admin(&host, &["admin", "scope", "show", name]);
    let created = show("local");
    let archive = show("archive");
    assert_eq!(archive["logOf"], created["scopeId"]);
    assert_eq!(archive["allowCapture"], true);
    assert_eq!(
        run(&client, &plan(&client, "offline").await).await["mode"],
        "offline"
    );
    stop_worker(home.path());
    add(&client.paths, log, 1, None);
    let again = review(&client, "memories").await;
    let data = &again["job"]["plan"]["memories"];
    assert_eq!(data["resend"], false);
    assert_eq!(data["scopes"].as_array().unwrap().len(), 1);
    assert_eq!(data["scopes"][0]["count"], 1);
    assert_eq!(data["scopes"][0]["target"]["scopeId"], created["scopeId"]);
    let done = run(&client, &again).await;
    assert_eq!(done["mode"], "online", "{done}");
    stop_worker(home.path());
    stop_worker(host.path());
    for (scope, n) in [(created, 1), (archive, 3), (target, 1)] {
        assert_eq!(
            count(
                &server.paths,
                scope["scopeId"].as_str().unwrap().parse().unwrap()
            ),
            n
        );
    }
}

#[tokio::test]
async fn memories_recheck_permissions_for_scopes_created_by_upload() {
    let (host, server) = standalone();
    let (home, client) = standalone();
    let (main, log) = pair(&client.paths);
    let port = serve(&server).await;
    register(&server, &client, port).await;

    let stale = review(&client, "memories").await;
    let stale_created = stale["job"]["plan"]["memories"]["created"]
        .as_array()
        .unwrap();
    assert_eq!(stale_created.len(), 2);
    assert_eq!(stale_created[0]["scopeId"], main.to_string());
    assert_eq!(stale_created[0]["allowGeneration"], true);
    assert_eq!(stale_created[1]["scopeId"], log.to_string());
    assert_eq!(stale_created[1]["logOf"], main.to_string());

    let path = client.paths.root.join("config.json");
    let mut config: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    config["scopePermissions"][main.to_string()]["allowGeneration"] = json!(false);
    fs::write(path, config.to_string()).unwrap();
    start(&client, &stale, json!({(main.to_string()):"new"})).await;
    assert_eq!(finished(&client).await["job"]["failure"], "PLAN_CHANGED");
    assert_eq!(admin(&host, &["admin", "scope", "ls"])["items"], json!([]));

    let planned = review(&client, "memories").await;
    let created = planned["job"]["plan"]["memories"]["created"]
        .as_array()
        .unwrap();
    assert_eq!(created.len(), 2);
    assert_eq!(created[0]["allowGeneration"], false);
    assert_eq!(created[1]["logOf"], main.to_string());
    start(&client, &planned, json!({(main.to_string()):"new"})).await;
    let done = finished(&client).await;
    assert_eq!(done["mode"], "online", "{done}");

    let server_main = admin(&host, &["admin", "scope", "show", "local"]);
    let server_log = admin(&host, &["admin", "scope", "show", "archive"]);
    assert_eq!(server_main["allowGeneration"], false);
    assert_eq!(server_log["logOf"], server_main["scopeId"]);
    // Only a log Scope reports whether it captures.
    assert_eq!(created[1]["allowCapture"], server_log["allowCapture"]);
    for (created, server_scope) in [(&created[0], &server_main), (&created[1], &server_log)] {
        for permission in ["allowGeneration", "allowEmbedding"] {
            assert_eq!(
                created[permission], server_scope[permission],
                "{permission}"
            );
        }
    }

    stop_worker(home.path());
    stop_worker(host.path());
    assert_eq!(
        count(
            &server.paths,
            server_main["scopeId"].as_str().unwrap().parse().unwrap()
        ),
        1
    );
    assert_eq!(
        count(
            &server.paths,
            server_log["scopeId"].as_str().unwrap().parse().unwrap()
        ),
        1
    );
}

#[tokio::test]
async fn unusable_long_destination_can_be_reselected_without_creating_scopes_or_sending_memories() {
    let (host, server) = standalone();
    let (home, client) = standalone();
    let (main, _) = pair(&client.paths);
    let target = seed(&server.paths, &"x".repeat(54), false);
    let port = serve(&server).await;
    register(&server, &client, port).await;

    let planned = review(&client, "memories").await;
    start(
        &client,
        &planned,
        json!({(main.to_string()):target.to_string()}),
    )
    .await;
    let rejected = finished(&client).await;
    assert_eq!(
        rejected["job"]["failure"], "DESTINATION_UNUSABLE",
        "{rejected}"
    );
    assert_eq!(
        admin(&host, &["admin", "scope", "ls"])["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    let retry = review(&client, "memories").await;
    start(&client, &retry, json!({(main.to_string()):"new"})).await;
    let done = finished(&client).await;
    assert_eq!(done["mode"], "online", "{done}");
    assert!(done.get("job").is_none());
    let local = admin(&host, &["admin", "scope", "show", "local"]);
    let archive = admin(&host, &["admin", "scope", "show", "archive"]);
    stop_worker(home.path());
    stop_worker(host.path());
    assert_eq!(count(&server.paths, target), 1);
    assert_eq!(
        count(
            &server.paths,
            local["scopeId"].as_str().unwrap().parse().unwrap()
        ),
        1
    );
    assert_eq!(
        count(
            &server.paths,
            archive["scopeId"].as_str().unwrap().parse().unwrap()
        ),
        1
    );
}

#[tokio::test]
async fn rejected_memories_leave_a_dismissible_finished_job() {
    let (host, server) = standalone();
    let (home, client) = standalone();
    let target = seed(&server.paths, "destination", false);
    let local = seed(&client.paths, "local", false);
    add(&server.paths, target, 1, Some(8));
    add(&client.paths, local, 1, Some(9));
    let port = serve(&server).await;
    register(&server, &client, port).await;
    let planned = review(&client, "memories").await;
    start(
        &client,
        &planned,
        json!({(local.to_string()):target.to_string()}),
    )
    .await;
    let done = finished(&client).await;
    assert_eq!(done["mode"], "online", "{done}");
    assert_eq!(done["job"]["state"], "finished");
    assert_eq!(done["job"]["rejected"][0]["count"], 1);
    assert!(!done.to_string().contains("private memory"));
    let cleared = send(
        &client,
        json!({"action":"cancel","jobId":done["job"]["id"]}),
    )
    .await;
    assert!(cleared.get("job").is_none());
    stop_worker(home.path());
    stop_worker(host.path());
}

#[tokio::test]
async fn cancel_at_a_batch_boundary_keeps_the_worker_and_only_retries_the_remainder() {
    let (host, server) = standalone();
    let (home, client) = standalone();
    let local = seed(&client.paths, "local", false);
    add(&client.paths, local, 129, None);
    let port = serve(&server).await;
    let (proxy, mut rx) = pause_requests(port, |frame| {
        let value: Value = serde_json::from_slice(frame).ok()?;
        (value["action"]["type"] == "import").then_some((0, true))
    })
    .await;
    register(&server, &client, proxy).await;
    admin(&home, &["worker", "start", "--yes"]);
    let planned = review(&client, "memories").await;
    start(&client, &planned, json!({(local.to_string()):"new"})).await;
    let (_, _, hold) = tokio::time::timeout(Duration::from_secs(45), rx.recv())
        .await
        .unwrap()
        .unwrap();
    drop(rx);
    let id = &planned["job"]["id"];
    send(&client, json!({"action":"cancel","jobId":id})).await;
    // Let EOF reach the child while its first batch is still awaiting acknowledgement.
    tokio::time::sleep(Duration::from_millis(150)).await;
    drop(hold);
    let cancelled = finished(&client).await;
    assert_eq!(cancelled["mode"], "offline", "{cancelled}");
    assert!(cancelled.get("job").is_none());
    assert_eq!(admin(&home, &["worker", "status"])["state"], "ready");
    let remaining = review(&client, "memories").await;
    let scope = &remaining["job"]["plan"]["memories"]["scopes"][0];
    assert_eq!(scope["count"], 2, "{remaining}");
    let target = scope["target"]["scopeId"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(run(&client, &remaining).await["mode"], "online");
    stop_worker(home.path());
    stop_worker(host.path());
    assert_eq!(count(&server.paths, target), 130);
}

#[tokio::test]
async fn cancel_abandons_an_unacknowledged_import_and_restarts_the_worker() {
    let (host, server) = standalone();
    let (home, client) = standalone();
    let wrapper = remote_wrapper(
        &client.paths,
        "MEMNIVE_INTERNAL_UPLOAD_CANCEL_GRACE_MS",
        300,
    );
    let client = SystemConnection::new(client.paths, wrapper);
    let local = seed(&client.paths, "local", false);
    add(&client.paths, local, 129, None);
    let port = serve(&server).await;
    let (proxy, mut rx) = pause_requests(port, |frame| {
        let value: Value = serde_json::from_slice(frame).ok()?;
        (value["action"]["type"] == "import").then_some((0, true))
    })
    .await;
    register(&server, &client, proxy).await;
    admin(&home, &["worker", "start", "--yes"]);
    let planned = review(&client, "memories").await;
    start(&client, &planned, json!({(local.to_string()):"new"})).await;
    let (_, _, hold) = tokio::time::timeout(Duration::from_secs(45), rx.recv())
        .await
        .unwrap()
        .unwrap();

    send(
        &client,
        json!({"action":"cancel","jobId":planned["job"]["id"]}),
    )
    .await;
    // Well before the silence limit that would end the wait without a cancel.
    let cancelled = tokio::time::timeout(Duration::from_secs(20), finished(&client))
        .await
        .unwrap();
    // The server saves this batch only after the device has given up on its answer.
    drop(hold);
    drop(rx);
    assert_eq!(cancelled["mode"], "offline", "{cancelled}");
    assert!(cancelled.get("job").is_none());
    assert_eq!(admin(&home, &["worker", "status"])["state"], "ready");

    let remaining = review(&client, "memories").await;
    let scope = &remaining["job"]["plan"]["memories"]["scopes"][0];
    // Never retry the 128 originals whose acknowledgement was lost.
    assert_eq!(scope["count"], 2);
    let target = scope["target"]["scopeId"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(run(&client, &remaining).await["mode"], "online");
    stop_worker(home.path());
    stop_worker(host.path());
    // The cancelled 128-row batch is never retried; it is either already committed (130) or dropped before save (2).
    assert!(matches!(count(&server.paths, target), 2 | 130));
}

#[tokio::test]
async fn database_checks_permissions_and_continues_after_a_committed_restore() {
    let (host, server) = standalone();
    let (home, client) = standalone();
    let (main, log) = pair(&client.paths);
    let port = serve(&server).await;
    // The first Worker policy refresh follows the server's restore acknowledgement.
    let (proxy, mut rx) = pause_requests(port, |frame| {
        let value: Value = serde_json::from_slice(frame).ok()?;
        (value["type"] == "worker").then_some((0, true))
    })
    .await;
    register(&server, &client, proxy).await;
    let stale = review(&client, "database").await;
    let path = client.paths.root.join("config.json");
    let mut config: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    config["scopePermissions"][main.to_string()]["allowGeneration"] = json!(false);
    fs::write(path, config.to_string()).unwrap();
    assert_eq!(run(&client, &stale).await["job"]["failure"], "PLAN_CHANGED");
    let planned = review(&client, "database").await;
    let database = &planned["job"]["plan"]["database"];
    assert_eq!(database["memories"], 2);
    assert_eq!(database["vectors"], "rebuilt");
    let archive = database["scopes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "archive")
        .unwrap();
    assert_eq!(archive["logOf"], main.to_string());
    assert_eq!(archive["allowCapture"], true);
    let id = &planned["job"]["id"];
    send(&client, json!({"action":"run","jobId":id})).await;
    let (_, _, hold) = tokio::time::timeout(Duration::from_secs(45), rx.recv())
        .await
        .unwrap()
        .unwrap();
    drop(rx);
    let state = send(&client, json!({"action":"cancel","jobId":id})).await;
    assert_eq!(state["job"]["progress"]["stage"], "verifying", "{state}");
    tokio::time::sleep(Duration::from_millis(150)).await;
    drop(hold);
    let cancelled = finished(&client).await;
    assert_eq!(cancelled["mode"], "offline", "{cancelled}");
    assert!(cancelled.get("job").is_none());
    add(&client.paths, log, 1, None);
    let retry = review(&client, "database").await;
    assert_eq!(retry["job"]["plan"]["databaseAllowed"], true);
    assert_eq!(
        retry["job"]["plan"]["database"],
        json!({"restored":true,"added":1})
    );
    let done = run(&client, &retry).await;
    assert_eq!(done["mode"], "online", "{done}");
    let archive = admin(&host, &["admin", "scope", "show", "archive"]);
    assert_eq!(archive["allowCapture"], true);
    assert_eq!(archive["allowEmbedding"], true);
    assert_eq!(archive["logOf"], main.to_string());
    stop_worker(home.path());
    stop_worker(host.path());
    assert_eq!(count(&server.paths, log), 1);
    assert_eq!(count(&server.paths, main), 1);
}
