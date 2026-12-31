use super::*;
use crate::{
    capture::{Content, PermissionSource, Record, Store},
    platform::directories::DirectoryStore,
    worker::{
        WorkerClient,
        dispatcher::{CoreDispatcher, capture_queue::reconcile_epochs},
        runtime,
        storage::Storage,
    },
};
use memnive_protocol::access::MemoryAccess;
use std::sync::{Arc, mpsc};

pub(super) fn embedded(paths: &PlatformPaths, registry: Arc<Registry>) -> Worker {
    embedded_dispatcher(paths, Some(registry), None)
}

pub(super) fn embedded_terminal(paths: &PlatformPaths, remote: Arc<Client>) -> Worker {
    embedded_dispatcher(paths, None, Some(remote))
}

fn embedded_dispatcher(
    paths: &PlatformPaths,
    registry: Option<Arc<Registry>>,
    remote: Option<Arc<Client>>,
) -> Worker {
    let paths = paths.clone();
    let (sender, rx) = mpsc::channel();
    let client = WorkerClient::new(sender);
    if let Some(remote) = remote {
        assert!(client.relay.set(remote).is_ok());
    }
    let owner = client.clone();
    let (done, stopped) = tokio::sync::watch::channel(false);
    let thread = std::thread::spawn(move || {
        let storage = if registry.is_some() {
            reconcile_epochs(&paths, true).unwrap();
            Storage::open(&paths)
        } else {
            Storage::Unavailable { kind: "Upstream" }
        };
        let mut dispatcher = CoreDispatcher::new(&paths, storage);
        dispatcher.registry = registry;
        dispatcher.set_client(owner.clone());
        runtime::dispatch(&mut dispatcher, &owner, &rx, None);
        let _ = done.send(true);
    });
    Worker {
        client,
        thread: Some(thread),
        lease: None,
        server: None,
        stopped,
    }
}

pub(super) async fn wait(mut ready: impl FnMut() -> bool) {
    timeout(Duration::from_secs(10), async {
        while !ready() {
            sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .unwrap();
}

pub(super) fn configure(paths: &PlatformPaths) -> MemoryAccess {
    let access = MemoryAccess {
        read_scopes: vec!["archive".into()],
        capture_scope: Some("archive".into()),
        ..Default::default()
    };
    DirectoryStore::for_home(&paths.home)
        .unwrap()
        .upsert(None, &paths.home, true, &access)
        .unwrap();
    config::save(&paths.root,"integrations.v1.json",&json!({"schemaVersion":1,"records":[{
        "integrationId":Uuid::now_v7(),"adapterId":"claude-code","adapterVersion":"1",
        "adapterApiVersion":1,"host":"claude_code","hostVersion":"1","target":"user",
        "components":["hook"],"createdAt":"2026-11-12T00:00:00Z",
        "managed":{"hook":{"locator":"user:.claude/settings.json","path":paths.home.join(".claude/settings.json"),
        "fileExisted":false,"managedContentSha256":"a".repeat(64)}}
    }]})).unwrap();
    access
}

pub(super) fn queue(
    paths: &PlatformPaths,
    access: &MemoryAccess,
    turn: &str,
    body: Content,
) -> Value {
    Store::for_home(&paths.home)
        .unwrap()
        .enqueue(
            PermissionSource::MemniveDirectories,
            &json!({"client":{"adapterId":"personal:directory"},"memoryAccess":access}),
            &Record {
                source: "claude-code".into(),
                directory: paths.home.canonicalize().unwrap().to_str().unwrap().into(),
                session: "chat".into(),
                turn: turn.into(),
                body,
            },
        )
        .unwrap()
}

fn saved(paths: &PlatformPaths, scope: &Value) -> Vec<String> {
    let Storage::Available { core, .. } = Storage::open(paths) else {
        panic!("open")
    };
    core.export_memories(
        scope.as_str().unwrap().parse().unwrap(),
        100,
        None,
        &memnive_core::Cancel::new(),
    )
    .unwrap()
    .memories
    .into_iter()
    .map(|m| m.body)
    .collect()
}

pub(super) async fn create_log(server: &Worker) -> Value {
    let mut admin = open(server, "global-admin").await;
    let main = call(&mut admin, "admin.scope.create", json!({"name":"work"})).await;
    let log = call(
        &mut admin,
        "admin.scope.create",
        json!({"logOf":main["scopeId"]}),
    )
    .await;
    call(
        &mut admin,
        "admin.scope.update",
        json!({"scopeId":log["scopeId"],"name":"archive","allowCapture":true}),
    )
    .await;
    log["scopeId"].clone()
}

#[tokio::test]
async fn http_capture_rechecks_the_server_log_even_after_a_positive_session_read() {
    let (_a, a) = home();
    let (_b, b) = home();
    let (_lease, registry) = registry_for(&a);
    register(&b, &registry);
    let server = embedded(&a, registry.clone());
    let log = create_log(&server).await;
    let terminal = Worker::start_initialized(&b.home, None).await.unwrap();
    let mut writer = attached(&terminal, &server, &registry).await;
    let mut hello = scoped("mcp");
    hello["params"]["memoryAccess"] = json!({
        "readScopes":["archive"], "writeScopes":[], "captureScope":"archive"
    });
    assert!(!writer.request(hello).await.unwrap().closed);
    let mut message = json!({
        "session":"a".repeat(64), "event":"b".repeat(64),
        "speaker":"user", "body":"first"
    });
    let saved_id = call(&mut writer, "memory.capture", message.clone()).await;
    assert!(saved_id["id"].is_string());
    assert_eq!(
        call(&mut writer, "session.get", json!({})).await["capture"],
        true
    );
    let mut admin = open(&server, "global-admin").await;
    call(
        &mut admin,
        "admin.scope.update",
        json!({"scopeId":log,"allowCapture":false}),
    )
    .await;
    message["event"] = json!("c".repeat(64));
    message["body"] = json!("second");
    let skipped = call(&mut writer, "memory.capture", message).await;
    assert_eq!(
        skipped,
        json!({"status":"skipped","stored":false,"reason":"captureOff"})
    );
    terminal.shutdown().await.unwrap();
    server.shutdown().await.unwrap();
    assert_eq!(saved(&a, &log), ["first"]);
}

#[tokio::test]
async fn relay_forgets_a_work_original_linked_before_serving_without_exposing_the_reply() {
    let (_a, a) = home();
    let (_b, b) = home();
    let grant = configure(&a);
    let worker = Worker::start_initialized(&a.home, None).await.unwrap();
    let scope = create_log(&worker).await;
    let mut admin = open(&worker, "global-admin").await;
    let seed = json!({"name":"mira","profile":"Evening star","beliefs":[]});
    call(
        &mut admin,
        "admin.persona.create",
        json!({
            "personaId":"mira","seedJson":seed.to_string(),"dryRun":false
        }),
    )
    .await;
    platform::config::select_persona(&a, Some("mira"));
    let store = Store::for_home(&a.home).unwrap();
    for kind in ["UserPromptSubmit", "Stop"] {
        let input = json!({"cwd":a.home,"session_id":"chat","turn_id":"pair",
            "hook_event_name":kind,"prompt":"original","last_assistant_message":"other side"});
        let event = crate::hook::capture_event(crate::hook::Host::ClaudeCode, &input)
            .unwrap()
            .unwrap();
        store.stage_persona(&event).unwrap();
        store
            .enqueue(
                PermissionSource::MemniveDirectories,
                &json!({"client":{"adapterId":"personal:directory"},"memoryAccess":grant}),
                &event.into_record().unwrap(),
            )
            .unwrap();
    }
    wait(|| !store.has_pending().unwrap()).await;
    worker.shutdown().await.unwrap();

    a.check_serve().unwrap();
    Settings::replace(&a, Some(&Settings::serve(12345).unwrap())).unwrap();
    let (_lease, registry) = registry_for(&a);
    register(&b, &registry);
    let server = embedded(&a, registry.clone());
    let terminal = Worker::start_initialized(&b.home, None).await.unwrap();
    let mut remote = attached(&terminal, &server, &registry).await;
    let mut hello = scoped("mcp");
    hello["params"]["client"]["adapterId"] = json!("claude-code");
    hello["params"]["projectPath"] = json!(a.home);
    hello["params"]["memoryAccess"] = json!(grant);
    let mut local = server.connect().await.unwrap();
    assert!(!local.request(hello.clone()).await.unwrap().closed);
    hello["params"]["projectPath"] = json!(b.home);
    assert!(!remote.request(hello).await.unwrap().closed);
    let local_session = call(&mut local, "session.get", json!({})).await;
    let conversation = &local_session["personaConversation"]["id"];
    assert!(conversation.is_string(), "{local_session}");
    assert_eq!(
        call(&mut remote, "session.get", json!({})).await,
        local_session
    );
    let session = call(&mut remote, "session.get", json!({"workOnly":true})).await;
    assert_eq!(
        session["readScopes"],
        json!([{"id":scope,"name":"archive"}])
    );
    assert!(session.get("personaConversation").is_none());
    let found = call(&mut remote, "memory.find", json!({"words":"original"})).await;
    let id = &found["hits"][0]["ref"]["id"];
    let preview = call(
        &mut remote,
        "memory.forget",
        json!({
            "mode":"preview","scope":scope,"targets":[{"kind":"memory","id":id}]
        }),
    )
    .await;
    assert_eq!(preview["notices"][1]["code"], "PERSONA_TURNS", "{preview}");
    assert!(!preview.to_string().contains("other side"));
    assert!(!preview.to_string().contains("mira"));
    call(
        &mut remote,
        "memory.forget",
        json!({
            "mode":"execute","scope":scope,"ids":[id],"confirmation":preview["confirmation"]
        }),
    )
    .await;
    terminal.shutdown().await.unwrap();
    server.shutdown().await.unwrap();
    assert!(saved(&a, conversation).is_empty());
    assert_eq!(saved(&a, &scope), ["other side"]);
}

#[tokio::test]
async fn standalone_epochs_survive_server_round_trip() {
    let (_home, paths) = home();
    let worker = Worker::start_initialized(&paths.home, None).await.unwrap();
    create_log(&worker).await;
    worker.shutdown().await.unwrap();
    let store = Store::for_home(&paths.home).unwrap();
    let epoch = || store.policy().unwrap().scopes[0].scope.epoch.clone();
    let config = || std::fs::read_to_string(paths.root.join("config.json")).unwrap();
    let before = epoch();
    let path = paths.root.join("config.json");
    let mut legacy = platform::config::read_optional(&path).unwrap().unwrap();
    for permission in legacy.scope_permissions.values_mut() {
        permission.capture_epoch = None;
    }
    platform::config::save(&path, &legacy).unwrap();
    reconcile_epochs(&paths, false).unwrap();
    assert!(config().contains(&before));
    reconcile_epochs(&paths, true).unwrap();
    assert!(config().contains(&before));
    reconcile_epochs(&paths, true).unwrap();
    reconcile_epochs(&paths, false).unwrap();
    assert_eq!(epoch(), before);
    assert!(config().contains(&before));
}

fn inject(terminal: &Worker, stream: impl Stream + 'static) {
    let client = terminal.client.relay.get().unwrap();
    *client.capture_stream.lock().unwrap() = Some(Box::new(stream));
    client.refresh.get().unwrap().send(None).unwrap();
}

fn pipe(server: &Worker, registry: &Arc<Registry>) -> tokio::io::DuplexStream {
    let (local, remote) = tokio::io::duplex(65536);
    tokio::spawn(server::serve(
        remote,
        server.client.clone(),
        registry.clone(),
    ));
    local
}

pub(super) fn register(paths: &PlatformPaths, registry: &Registry) {
    let env = Environment::from(&LocalEnvironment::detect(paths).unwrap());
    let code = registry.admin("admin.remote.code", &json!({})).unwrap();
    let Admission::Registered {
        registration_id,
        token,
        ..
    } = registry
        .register(code["code"].as_str().unwrap(), &env, Instant::now())
        .unwrap()
    else {
        panic!("register")
    };
    config::save(&paths.root,"worker.v1.json",&json!({"schemaVersion":1,"upstream":{"host":HOST,"port":1,"registrationId":registration_id,"token":token}})).unwrap();
}

#[tokio::test]
async fn registration_can_stop_before_sending_without_spending_the_code() {
    let (_a, a) = home();
    let (_b, b) = home();
    let (_lease, registry) = registry_for(&a);
    let server = embedded(&a, registry.clone());
    let env = Environment::from(&LocalEnvironment::detect(&b).unwrap());
    let issued = registry.admin("admin.remote.code", &json!({})).unwrap();
    let code = issued["code"].as_str().unwrap();
    let attempt = async |cancel: bool| {
        client::register_on(
            pipe(&server, &registry),
            HOST.into(),
            1,
            code.into(),
            env.clone(),
            || {
                if cancel {
                    Err(io::ErrorKind::Interrupted.into())
                } else {
                    Ok(())
                }
            },
        )
        .await
    };
    assert!(matches!(attempt(true).await, Err(e) if e.kind() == io::ErrorKind::Interrupted));
    assert!(attempt(false).await.is_ok());
    assert!(matches!(attempt(false).await, Err(e) if e.kind() == io::ErrorKind::PermissionDenied));
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn capture_drains_in_order_after_restart_over_tcp() {
    lifecycle(true).await;
}

#[tokio::test]
async fn capture_drains_in_order_after_restart_over_duplex() {
    lifecycle(false).await;
}

fn history_skips_captured_turn(paths: &PlatformPaths) {
    use crate::{
        history::{chunks::Keys, reader},
        platform::capture_since::{CaptureAgent, CaptureSnapshot},
    };
    let home = &paths.home;
    let key = platform::directories::match_key(home).unwrap();
    let root = home.join("projects");
    let project = root.join(
        key.chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect::<String>(),
    );
    std::fs::create_dir_all(&project).unwrap();
    let now = chrono::Utc::now();
    let rows = [
        json!({"cwd":key}),
        json!({"type":"user","sessionId":"chat","promptId":"after","timestamp":now.to_rfc3339(),"message":{"content":"after"}}),
        json!({"type":"system","subtype":"turn_duration","timestamp":now.to_rfc3339()}),
    ];
    std::fs::write(
        project.join("session.jsonl"),
        rows.map(|row| row.to_string()).join("\n") + "\n",
    )
    .unwrap();
    let agent = CaptureAgent::ClaudeCode;
    let input = reader::Input {
        agent,
        root,
        now: now.timestamp_millis() + 1000,
        keys: Keys {
            redaction: [1; 32],
            fingerprint: [2; 32],
        },
        capture: CaptureSnapshot::read(home, &[agent]).unwrap(),
    };
    let mut skipped = 0;
    reader::read_fresh(
        &input,
        &memnive_core::Cancel::new(),
        |_| Ok(true),
        |message| {
            assert_ne!(message["type"], "chunk", "{message}");
            if message["type"] == "issue" && message["reason"] == "AFTER_CAPTURE_START" {
                skipped += 1;
            }
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(skipped, 1);
}

async fn lifecycle(tcp: bool) {
    let (_a, a) = home();
    let (_b, b) = home();
    let grant = configure(&b);
    let store = Store::for_home(&b.home).unwrap();
    let embedded_registry = (!tcp).then(|| registry_for(&a));
    let registry = || &embedded_registry.as_ref().unwrap().1;
    if tcp {
        let port = std::net::TcpListener::bind((HOST, 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        Settings::replace(&a, Some(&Settings::serve(port).unwrap())).unwrap();
    }
    let start = || async {
        if tcp {
            Worker::start_initialized(&a.home, None).await.unwrap()
        } else {
            embedded(&a, registry().clone())
        }
    };
    let attach = |terminal: &Worker, server: &Worker| {
        if !tcp {
            inject(terminal, pipe(server, registry()));
        }
    };
    let server = start().await;
    let log = create_log(&server).await;
    if tcp {
        let port = Settings::read(&a).unwrap().unwrap().listen_port.unwrap();
        let mut admin = open(&server, "global-admin").await;
        let settings = Settings::join(&b, HOST.into(), port, issue(&mut admin).await)
            .await
            .unwrap();
        Settings::replace(&b, Some(&settings)).unwrap();
        let online = settings.online(&b).await.unwrap();
        store
            .change_destination(
                &settings,
                Some(&online),
                &store.prepare_switch().unwrap(),
                false,
            )
            .unwrap();
    } else {
        register(&b, registry());
    }
    let store = Store::for_home(&b.home).unwrap();
    let terminal = Worker::start_initialized(&b.home, None).await.unwrap();
    attach(&terminal, &server);
    wait(|| store.allows_capture("archive")).await;
    assert!(b.root.join("capture-since.v1.json").exists());
    let prompt = |text: &str| {
        queue(
            &b,
            &grant,
            text,
            Content::User {
                content: text.into(),
            },
        )
    };
    server.shutdown().await.unwrap();
    assert_eq!(prompt("first")["status"], "queued");
    assert_eq!(prompt("second")["status"], "queued");
    sleep(Duration::from_millis(400)).await;
    assert_eq!(store.pending_counts().unwrap()["pendingCount"], 2);
    terminal.shutdown().await.unwrap();
    let server = start().await;
    let terminal = Worker::start_initialized(&b.home, None).await.unwrap();
    attach(&terminal, &server);
    wait(|| !store.has_pending().unwrap()).await;
    let mut admin = open(&server, "global-admin").await;
    call(
        &mut admin,
        "admin.scope.update",
        json!({"scopeId":log,"allowCapture":false}),
    )
    .await;
    assert_eq!(prompt("stale")["status"], "queued");
    wait(|| !store.allows_capture("archive") && !store.has_pending().unwrap()).await;
    assert_eq!(prompt("off")["status"], "skipped");
    assert_eq!(store.discarded().unwrap()["CAPTURE_PERMISSION_REVOKED"], 1);
    let mut remote = if tcp {
        terminal.connect().await.unwrap()
    } else {
        attached(&terminal, &server, registry()).await
    };
    let hello = request(
        "system.hello",
        json!({"protocolVersion":1,"client":{"kind":"cli"},"connectionKind":"global-admin"}),
    );
    assert!(!remote.request(hello).await.unwrap().closed);
    call(
        &mut remote,
        "admin.scope.update",
        json!({"scopeId":log,"allowCapture":true}),
    )
    .await;
    assert!(store.allows_capture("archive"));
    assert_eq!(prompt("after")["status"], "queued");
    wait(|| !store.has_pending().unwrap()).await;
    terminal.shutdown().await.unwrap();
    server.shutdown().await.unwrap();
    assert_eq!(saved(&a, &log), ["first", "second", "after"]);
    history_skips_captured_turn(&b);
    assert!(!b.database.exists());
}

#[tokio::test]
async fn refresh_stages_policy_for_startup_registration_if_settings_disappear() {
    let (_a, a) = home();
    let (_b, b) = home();
    let (_lease, registry) = registry_for(&a);
    register(&b, &registry);
    let settings = Settings::read(&b).unwrap().unwrap();
    let registration = settings.registration().unwrap();
    let server = embedded(&a, registry.clone());
    let log = create_log(&server).await;
    let terminal = Worker::start_initialized(&b.home, None).await.unwrap();
    inject(&terminal, pipe(&server, &registry));
    let store = Store::for_home(&b.home).unwrap();
    wait(|| store.allows_capture("archive")).await;

    let remote_policy = b
        .root
        .join("capture")
        .join(format!("policy-{registration}.json"));
    let before = std::fs::read(&remote_policy).unwrap();
    let local_policy = b.root.join("capture/policy.json");
    assert!(!local_policy.exists());
    std::fs::remove_file(b.root.join("worker.v1.json")).unwrap();

    let mut admin = open(&server, "global-admin").await;
    call(
        &mut admin,
        "admin.scope.update",
        json!({"scopeId":log,"allowCapture":false}),
    )
    .await;
    let (done, refreshed) = tokio::sync::oneshot::channel();
    terminal
        .client
        .relay
        .get()
        .unwrap()
        .refresh
        .get()
        .unwrap()
        .send(Some(done))
        .unwrap();
    refreshed.await.unwrap();

    let after = std::fs::read(&remote_policy).unwrap();
    assert_ne!(before, after);
    assert!(!local_policy.exists());
    terminal.shutdown().await.unwrap();
    server.shutdown().await.unwrap();
}

async fn transport(server: &Worker, registry: &Arc<Registry>, tcp: bool) -> Box<dyn Stream> {
    if !tcp {
        return Box::new(pipe(server, registry));
    }
    let listener = tokio::net::TcpListener::bind((HOST, 0)).await.unwrap();
    let local = TcpStream::connect(listener.local_addr().unwrap())
        .await
        .unwrap();
    let (remote, _) = listener.accept().await.unwrap();
    tokio::spawn(server::serve(
        remote,
        server.client.clone(),
        registry.clone(),
    ));
    Box::new(local)
}

#[tokio::test]
async fn lost_capture_reply_over_duplex() {
    lost_capture_reply(false).await;
}

#[tokio::test]
async fn lost_capture_reply_over_tcp() {
    lost_capture_reply(true).await;
}

async fn lost_capture_reply(tcp: bool) {
    let (_a, a) = home();
    let (_b, b) = home();
    let grant = configure(&b);
    let (_lease, registry) = registry_for(&a);
    register(&b, &registry);
    let store = Store::for_home(&b.home).unwrap();
    let mut server = embedded(&a, registry.clone());
    let log = create_log(&server).await;
    for turn in ["retry", "deleted", "duplicate", "marked"] {
        let prompt = || {
            queue(
                &b,
                &grant,
                turn,
                Content::User {
                    content: turn.into(),
                },
            )
        };
        if turn == "duplicate" {
            // Admit both before delivery, then acknowledge only the first one.
            prompt();
            prompt();
            assert_eq!(store.pending_counts().unwrap()["pendingCount"], 2);
        }
        let terminal = Worker::start_initialized(&b.home, None).await.unwrap();
        let mut upstream = transport(&server, &registry, tcp).await;
        let (local, mut proxy) = tokio::io::duplex(65536);
        inject(&terminal, local);
        let lost = tokio::spawn(async move {
            loop {
                let request: Value = read(&mut proxy, 65536).await.unwrap();
                send(&mut upstream, &request).await.unwrap();
                let response: Value = read(&mut upstream, 65536).await.unwrap();
                if response["type"] == "stored" {
                    if turn == "duplicate" {
                        send(&mut proxy, &response).await.unwrap();
                    }
                    return (request, response);
                }
                send(&mut proxy, &response).await.unwrap();
            }
        });
        wait(|| store.allows_capture("archive")).await;
        if turn != "duplicate" {
            prompt();
        }
        let (mut request, reply) = timeout(HANDSHAKE, lost).await.unwrap().unwrap();
        if turn == "duplicate" {
            wait(|| store.pending_counts().unwrap()["pendingCount"] == 1).await;
        }
        terminal.shutdown().await.unwrap();
        server.shutdown().await.unwrap();
        assert!(store.has_pending().unwrap());
        assert!(saved(&a, &log).contains(&turn.to_owned()));
        let online = Settings::read(&b).unwrap().unwrap();
        let offline = online.offline();
        store
            .change_destination(
                &online,
                Some(&offline),
                &store.prepare_switch().unwrap(),
                false,
            )
            .unwrap();
        let local = Store::for_home(&b.home).unwrap();
        let standalone = Worker::start_initialized(&b.home, None).await.unwrap();
        assert!(local.pending().unwrap().empty());
        assert!(store.has_pending().unwrap());
        standalone.shutdown().await.unwrap();
        local
            .change_destination(
                &offline,
                Some(&online),
                &local.prepare_switch().unwrap(),
                false,
            )
            .unwrap();
        server = embedded(&a, registry.clone());
        if matches!(turn, "deleted" | "duplicate") {
            let (_other, other) = home();
            register(&other, &registry);
            let device = Worker::start_initialized(&other.home, None).await.unwrap();
            let mut writer = attached(&device, &server, &registry).await;
            let hello = super::request(
                "system.hello",
                json!({"protocolVersion":1,"connectionKind":"scoped",
                "client":{"kind":"cli"},"memoryAccess":grant}),
            );
            let opened = writer.request(hello).await.unwrap();
            assert!(!opened.closed, "{}", opened.value);
            let preview = call(
                &mut writer,
                "memory.forget",
                json!({"mode":"preview","targets":[{"kind":"memory","id":reply["id"]}]}),
            )
            .await;
            call(
                &mut writer,
                "memory.forget",
                json!({"mode":"execute","scope":preview["scope"],
                "ids":[reply["id"]],"confirmation":preview["confirmation"]}),
            )
            .await;
            device.shutdown().await.unwrap();
            if turn == "deleted" {
                // A retry sent just before expiry reaches the server just afterwards.
                rusqlite::Connection::open(a.root.join("worker-deliveries.v1.sqlite"))
                    .unwrap()
                    .execute(
                        "UPDATE deliveries SET received=? WHERE delivery=?",
                        rusqlite::params![
                            chrono::Utc::now().timestamp_millis()
                                - crate::capture::DELIVERY_RETENTION_MS
                                - 1000,
                            request["delivery"].as_str().unwrap()
                        ],
                    )
                    .unwrap();
            }
        }
        if turn == "marked" {
            let mut admin = open(&server, "global-admin").await;
            call(
                &mut admin,
                "admin.scope.update",
                json!({"scopeId":log,"allowCapture":false}),
            )
            .await;
        }
        let terminal = Worker::start_initialized(&b.home, None).await.unwrap();
        let stream = transport(&server, &registry, tcp).await;
        let client = terminal.client.relay.get().unwrap();
        *client.capture_stream.lock().unwrap() = Some(stream);
        client.refresh.get().unwrap().send(None).unwrap();
        wait(|| !store.has_pending().unwrap()).await;
        if turn == "marked" {
            assert!(!store.allows_capture("archive"));
            assert_eq!(
                queue(&b, &grant, turn, Content::ForgetTurn)["status"],
                "queued"
            );
            store
                .enqueue_stop_only("claude-code", "chat", turn)
                .unwrap();
            wait(|| store.pending_forgets().unwrap() == 0).await;
            let mut wire = transport(&server, &registry, tcp).await;
            negotiate(wire.as_mut()).await.unwrap();
            send(
                &mut wire,
                &Handshake::Worker {
                    registration_id: client.upstream.registration_id.clone(),
                    token: client.upstream.token.clone(),
                    environment: client.environment.clone(),
                },
            )
            .await
            .unwrap();
            assert!(matches!(
                read(&mut wire, 4096).await.unwrap(),
                Admission::Accepted { .. }
            ));
            send(&mut wire, &request).await.unwrap();
            let response: Value = read(&mut wire, 4096).await.unwrap();
            assert_eq!(response["type"], "forgotten");
            // A tombstone must also win when the first Save has never arrived.
            request["delivery"] = json!("a".repeat(64));
            send(
                &mut wire,
                &json!({"type":"forget","deliveries":[request["delivery"]],"inputs":{}}),
            )
            .await
            .unwrap();
            let response: Value = read(&mut wire, 4096).await.unwrap();
            assert_eq!(response["type"], "forgotten");
            send(&mut wire, &request).await.unwrap();
            let response: Value = read(&mut wire, 4096).await.unwrap();
            assert_eq!(response["type"], "forgotten");
        }
        terminal.shutdown().await.unwrap();
    }
    server.shutdown().await.unwrap();
    assert_eq!(saved(&a, &log), ["retry"]);
}

#[tokio::test]
async fn settings_alone_select_policy_and_leave_starts_local_history_cutoff() {
    let (_a, a) = home();
    let (_b, b) = home();
    let (_lease, registry) = registry_for(&a);
    register(&b, &registry);
    let settings = Settings::read(&b).unwrap().unwrap();
    Settings::replace(&b, None).unwrap();
    let worker = Worker::start_initialized(&b.home, None).await.unwrap();
    let log = create_log(&worker).await;
    worker.shutdown().await.unwrap();
    let store = Store::for_home(&b.home).unwrap();
    let local = store.policy().unwrap();
    let mut remote = local.clone();
    remote.scopes[0].allow_capture = false;
    remote.scopes[0].scope.epoch = Uuid::now_v7().to_string();
    store
        .stage_policy(settings.registration().unwrap(), &remote)
        .unwrap();
    assert!(store.policy().unwrap() == local);
    // Simulate termination on either side of the settings replacement.
    Settings::replace(&b, Some(&settings)).unwrap();
    assert!(store.policy().unwrap() == remote);
    store.publish(&remote).unwrap();
    Settings::replace(&b, None).unwrap();
    assert!(store.policy().unwrap() == local);

    let offline = settings.offline();
    Settings::replace(&b, Some(&offline)).unwrap();
    store
        .change_destination(
            &offline,
            Some(&settings),
            &store.prepare_switch().unwrap(),
            false,
        )
        .unwrap();
    let grant = configure(&b);
    assert!(!store.allows_capture("archive"));
    assert!(!b.root.join("capture-since.v1.json").exists());
    let upstream = Store::for_home(&b.home).unwrap();
    upstream
        .change_destination(
            &Settings::read(&b).unwrap().unwrap(),
            None,
            &upstream.prepare_switch().unwrap(),
            false,
        )
        .unwrap();
    assert!(store.policy().unwrap() == local);
    queue(
        &b,
        &grant,
        "after",
        Content::User {
            content: "after".into(),
        },
    );
    let worker = Worker::start_initialized(&b.home, None).await.unwrap();
    wait(|| !store.has_pending().unwrap()).await;
    worker.shutdown().await.unwrap();
    assert_eq!(saved(&b, &log), ["after"]);
    history_skips_captured_turn(&b);
}

#[test]
fn leaving_ignores_unreadable_standalone_policy() {
    let (_a, a) = home();
    let (_b, b) = home();
    let (_lease, registry) = registry_for(&a);
    register(&b, &registry);
    crate::platform::ensure_private_directory(&b.root.join("capture")).unwrap();
    std::fs::write(b.root.join("capture/policy.json"), b"{").unwrap();

    let upstream = Store::for_home(&b.home).unwrap();
    upstream
        .change_destination(
            &Settings::read(&b).unwrap().unwrap(),
            None,
            &upstream.prepare_switch().unwrap(),
            false,
        )
        .unwrap();
}

#[tokio::test]
async fn failed_receipt_blocks_forget_until_the_saved_input_can_be_deleted() {
    use memnive_protocol::relay::{CaptureReply as Response, CaptureRequest as Request};
    let (_a, a) = home();
    let (_b, b) = home();
    let (_lease, registry) = registry_for(&a);
    register(&b, &registry);
    let server = embedded(&a, registry.clone());
    let log = create_log(&server).await;
    server.shutdown().await.unwrap();
    let upstream = Settings::read(&b).unwrap().unwrap().upstream.unwrap();
    let environment = Environment::from(&LocalEnvironment::detect(&b).unwrap());
    let peer = WorkerPeer {
        revoked: registry
            .authenticate(&upstream.registration_id, &upstream.token, &environment)
            .unwrap(),
        registration: upstream.registration_id,
        environment,
    };
    let storage = Storage::open(&a);
    let Storage::Available { core, .. } = &storage else {
        panic!("open")
    };
    let core = core.clone();
    let mut dispatcher = CoreDispatcher::new(&a, storage);
    dispatcher.registry = Some(registry);
    let Response::Policy { mut scopes, .. } = dispatcher
        .relay_capture(&peer, Request::Policy, None, Instant::now())
        .unwrap()
    else {
        panic!("policy")
    };
    let scope = scopes.remove(0);
    let forget = |deliveries| Request::Forget {
        deliveries,
        inputs: Default::default(),
    };
    dispatcher
        .relay_capture(&peer, forget(vec![]), None, Instant::now())
        .unwrap();
    let db = rusqlite::Connection::open(a.root.join("worker-deliveries.v1.sqlite")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER fail_receipt BEFORE INSERT ON deliveries WHEN NEW.input IS NOT NULL
        BEGIN SELECT RAISE(FAIL, 'receipt unavailable'); END;",
    )
    .unwrap();
    let delivery = "a".repeat(64);
    let save = Request::Save {
        persona_turn: None,
        delivery: delivery.clone(),
        scope: scope.id,
        epoch: scope.epoch,
        identity: "b".repeat(64),
        event: "event".into(),
        index: 0,
        speaker: "user".into(),
        content: "pending".into(),
        source: "codex".into(),
        occurred_at: chrono::Utc::now().timestamp_millis(),
        time_zone: "UTC".into(),
    };
    assert!(
        dispatcher
            .relay_capture(&peer, save, None, Instant::now())
            .is_err()
    );
    assert_eq!(
        core.export_memories(
            log.as_str().unwrap().parse().unwrap(),
            10,
            None,
            &memnive_core::Cancel::new()
        )
        .unwrap()
        .memories
        .len(),
        1
    );
    drop(core);
    assert!(
        dispatcher
            .relay_capture(&peer, forget(vec![delivery.clone()]), None, Instant::now())
            .is_err()
    );
    db.execute_batch("DROP TRIGGER fail_receipt").unwrap();
    assert!(matches!(
        dispatcher.relay_capture(&peer, forget(vec![delivery]), None, Instant::now()),
        Ok(Response::Forgotten)
    ));
    drop(dispatcher);
    assert!(saved(&a, &log).is_empty());
}

pub(super) async fn capture_wire(
    server: &Worker,
    registry: &Arc<Registry>,
    terminal: &PlatformPaths,
) -> Box<dyn Stream> {
    let upstream = Settings::read(terminal).unwrap().unwrap().upstream.unwrap();
    let mut wire = transport(server, registry, false).await;
    assert!(compatible(&negotiate(wire.as_mut()).await.unwrap()));
    let hello = Handshake::Worker {
        registration_id: upstream.registration_id,
        token: upstream.token,
        environment: Environment::from(&LocalEnvironment::detect(terminal).unwrap()),
    };
    send(wire.as_mut(), &hello).await.unwrap();
    assert!(matches!(
        read::<Admission>(wire.as_mut(), 4096).await.unwrap(),
        Admission::Accepted { .. }
    ));
    wire
}

#[tokio::test]
async fn failed_receipt_is_retried_when_the_upstream_worker_shuts_down() {
    use memnive_protocol::relay::{CaptureReply as Response, CaptureRequest as Request};
    async fn ask(wire: &mut dyn Stream, request: Request) -> std::io::Result<Response> {
        send(wire, &request).await?;
        timeout(HANDSHAKE, read(wire, 4096)).await?
    }
    let forget = |deliveries| Request::Forget {
        deliveries,
        inputs: Default::default(),
    };
    let (_a, a) = home();
    let (_b, b) = home();
    let port = std::net::TcpListener::bind((HOST, 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    Settings::replace(&a, Some(&Settings::serve(port).unwrap())).unwrap();
    let server = Worker::start_initialized(&a.home, None).await.unwrap();
    let registry = Arc::new(Registry::open(server.lease.as_ref().unwrap()).unwrap());
    let log = create_log(&server).await;
    register(&b, &registry);
    let mut wire = capture_wire(&server, &registry, &b).await;
    let Response::Policy { mut scopes, .. } = ask(wire.as_mut(), Request::Policy).await.unwrap()
    else {
        panic!("policy")
    };
    let scope = scopes.remove(0);
    ask(wire.as_mut(), forget(vec![])).await.unwrap();
    let db = rusqlite::Connection::open(a.root.join("worker-deliveries.v1.sqlite")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER fail_receipt BEFORE INSERT ON deliveries WHEN NEW.input IS NOT NULL
        BEGIN SELECT RAISE(FAIL, 'receipt unavailable'); END;",
    )
    .unwrap();
    let delivery = "c".repeat(64);
    let save = Request::Save {
        persona_turn: None,
        delivery: delivery.clone(),
        scope: scope.id,
        epoch: scope.epoch,
        identity: "b".repeat(64),
        event: "event".into(),
        index: 0,
        speaker: "user".into(),
        content: "pending across shutdown".into(),
        source: "codex".into(),
        occurred_at: chrono::Utc::now().timestamp_millis(),
        time_zone: "UTC".into(),
    };
    assert!(ask(wire.as_mut(), save).await.is_err());
    // The running Worker holds core's lock, so count the rows directly.
    let stored: i64 = rusqlite::Connection::open(&a.database)
        .unwrap()
        .query_row("SELECT count(*) FROM memory_input", [], |row| row.get(0))
        .unwrap();
    assert_eq!(stored, 1);
    db.execute_batch("DROP TRIGGER fail_receipt").unwrap();
    drop((db, wire, registry));
    server.shutdown().await.unwrap();
    assert!(
        crate::capture::Store::local(&a)
            .unwrap()
            .pending_remote_save()
            .unwrap()
            .is_none()
    );

    let server = Worker::start_initialized(&a.home, None).await.unwrap();
    let registry = Arc::new(Registry::open(server.lease.as_ref().unwrap()).unwrap());
    let mut wire = capture_wire(&server, &registry, &b).await;
    assert!(matches!(
        ask(wire.as_mut(), forget(vec![delivery])).await,
        Ok(Response::Forgotten)
    ));
    drop(wire);
    server.shutdown().await.unwrap();
    assert!(saved(&a, &log).is_empty());
}

#[tokio::test]
async fn disconnected_capture_holds_a_request_slot_until_dequeued() {
    let (_a, a) = home();
    let (_b, b) = home();
    let (_lease, registry) = registry_for(&a);
    register(&b, &registry);
    let upstream = Settings::read(&b).unwrap().unwrap().upstream.unwrap();
    let (tx, rx) = mpsc::channel();
    let client = WorkerClient::new(tx);
    let slots = client.pending.available_permits();
    let (mut local, remote) = tokio::io::duplex(65536);
    let task = tokio::spawn(server::serve(remote, client.clone(), registry.clone()));
    negotiate(&mut local).await.unwrap();
    send(
        &mut local,
        &Handshake::Worker {
            registration_id: upstream.registration_id,
            token: upstream.token,
            environment: Environment::from(&LocalEnvironment::detect(&b).unwrap()),
        },
    )
    .await
    .unwrap();
    assert!(matches!(
        read(&mut local, 4096).await.unwrap(),
        Admission::Accepted { .. }
    ));
    send(&mut local, &memnive_protocol::relay::CaptureRequest::Policy)
        .await
        .unwrap();
    let command = timeout(HANDSHAKE, async {
        loop {
            if let Ok(command) = rx.try_recv() {
                break command;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    task.abort();
    let _ = task.await;
    assert_eq!(client.pending.available_permits(), slots - 1);
    drop(command);
    assert_eq!(client.pending.available_permits(), slots);
}

#[tokio::test]
async fn final_switch_check_sees_hook_admissions_and_discard_is_explicit() {
    let (_a, a) = home();
    let (_b, b) = home();
    let (_lease, registry) = registry_for(&a);
    register(&b, &registry);
    let settings = Settings::read(&b).unwrap().unwrap();
    Settings::replace(&b, None).unwrap();
    let grant = configure(&b);
    let worker = Worker::start_initialized(&b.home, None).await.unwrap();
    create_log(&worker).await;
    worker.shutdown().await.unwrap();
    let store = Store::for_home(&b.home).unwrap();
    let local = store.policy().unwrap();
    let mut remote = local.clone();
    remote.scopes[0].scope.epoch = Uuid::now_v7().to_string();
    store
        .stage_policy(settings.registration().unwrap(), &remote)
        .unwrap();
    let offline = settings.offline();
    Settings::replace(&b, Some(&offline)).unwrap();
    let snapshot = store.prepare_switch().unwrap();
    queue(
        &b,
        &grant,
        "concurrent",
        Content::User {
            content: "arrived after drain".into(),
        },
    );
    assert!(store.next(&mut None).unwrap().is_none());
    store
        .change_destination(&offline, Some(&settings), &snapshot, false)
        .unwrap();
    let upstream = Store::for_home(&b.home).unwrap();
    assert!(!store.has_pending().unwrap());
    let entry = upstream.next(&mut None).unwrap().unwrap();
    let crate::capture::Destination::Bound(scope) = entry.scope else {
        panic!("bound")
    };
    assert_eq!(scope.epoch, remote.scopes[0].scope.epoch);
    upstream
        .begin_delivery(&entry.prepared, "sent", 0)
        .unwrap()
        .unwrap();
    queue(&b, &grant, "concurrent", Content::ForgetTurn);
    let before = upstream.prepare_switch().unwrap();
    let err = upstream
        .change_destination(&settings, None, &before, false)
        .unwrap_err();
    assert!(
        err.to_string()
            .contains("1 pending captures and 2 pending forget")
    );
    upstream
        .change_destination(&settings, Some(&offline), &before, false)
        .unwrap();
    assert_eq!(store.pending_forgets().unwrap(), 0);
    assert!(
        upstream
            .change_destination(&offline, None, &before, false)
            .is_err()
    );
    upstream
        .change_destination(&offline, None, &before, true)
        .unwrap();
    assert!(upstream.pending().unwrap().empty());
    assert!(Settings::read(&b).unwrap().is_none());
}

#[tokio::test]
async fn switch_retains_a_late_hook_when_the_upstream_log_is_disabled() {
    let (_a, a) = home();
    let (_b, b) = home();
    let (_lease, registry) = registry_for(&a);
    register(&b, &registry);
    let online = Settings::read(&b).unwrap().unwrap();
    let offline = online.offline();
    Settings::replace(&b, Some(&offline)).unwrap();
    let grant = configure(&b);
    let worker = Worker::start_initialized(&b.home, None).await.unwrap();
    let log = create_log(&worker).await;
    worker.shutdown().await.unwrap();
    let local = Store::for_home(&b.home).unwrap();
    let mut policy = local.policy().unwrap();
    policy.scopes[0].allow_capture = false;
    let snapshot = local.prepare_switch().unwrap();
    queue(
        &b,
        &grant,
        "late",
        Content::User {
            content: "saved later".into(),
        },
    );
    assert!(
        local
            .change_destination(&offline, Some(&online), &snapshot, false)
            .is_err()
    );
    assert!(Settings::read(&b).unwrap().as_ref() == Some(&offline));
    local
        .stage_policy(online.registration().unwrap(), &policy)
        .unwrap();
    local
        .change_destination(&offline, Some(&online), &snapshot, false)
        .unwrap();
    drop(snapshot);
    let remote = Store::for_home(&b.home).unwrap();
    assert!(remote.pending().unwrap().empty());
    let error = crate::Download::plan(&b, &online, memnive_core::Cancel::new())
        .await
        .err()
        .unwrap()
        .to_string();
    assert!(
        error.contains("1 pending capture")
            && error.contains("memnive remote offline --no-download"),
        "{error}"
    );
    remote
        .change_destination(
            &online,
            Some(&offline),
            &remote.prepare_switch().unwrap(),
            false,
        )
        .unwrap();
    let worker = Worker::start_initialized(&b.home, None).await.unwrap();
    wait(|| !local.has_pending().unwrap()).await;
    worker.shutdown().await.unwrap();
    assert_eq!(saved(&b, &log), ["saved later"]);
}

#[tokio::test]
async fn expired_attempt_is_not_replayed_but_never_sent_capture_is() {
    let (_a, a) = home();
    let (_b, b) = home();
    let (_lease, registry) = registry_for(&a);
    register(&b, &registry);
    let grant = configure(&b);
    let server = embedded(&a, registry.clone());
    let log = create_log(&server).await;
    let store = Store::for_home(&b.home).unwrap();
    store
        .publish(&Store::for_home(&a.home).unwrap().policy().unwrap())
        .unwrap();
    for turn in ["expired", "never sent"] {
        queue(
            &b,
            &grant,
            turn,
            Content::User {
                content: turn.into(),
            },
        );
    }
    let entry = store.next(&mut None).unwrap().unwrap();
    let crate::capture::Destination::Bound(scope) = &entry.scope else {
        panic!("bound")
    };
    let delivery = super::super::capture::delivery_id(scope, &entry.prepared.body.chunks[0]);
    let now = chrono::Utc::now().timestamp_millis();
    store
        .begin_delivery(
            &entry.prepared,
            &delivery,
            now - crate::capture::DELIVERY_RETENTION_MS,
        )
        .unwrap();
    store
        .cleanup_old_turns(now + crate::capture::DELIVERY_RETENTION_MS)
        .unwrap();
    let terminal = Worker::start_initialized(&b.home, None).await.unwrap();
    inject(&terminal, pipe(&server, &registry));
    wait(|| !store.has_pending().unwrap()).await;
    let mut admin = attached(&terminal, &server, &registry).await;
    assert!(
        !admin
            .request(request(
                "system.hello",
                json!({"protocolVersion":1,"client":{"kind":"cli"},"connectionKind":"system-read"})
            ))
            .await
            .unwrap()
            .closed
    );
    let diagnosis = call(&mut admin, "system.diagnose", json!({})).await;
    assert_eq!(
        diagnosis["local"]["ingestion"]["discarded"]["CAPTURE_DELIVERY_EXPIRED"],
        1
    );
    assert_eq!(diagnosis["local"]["ingestion"]["pendingForgetCount"], 0);
    terminal.shutdown().await.unwrap();
    server.shutdown().await.unwrap();
    assert_eq!(saved(&a, &log), ["never sent"]);
}

#[tokio::test]
async fn queued_writes_check_registration_at_dispatch_after_revoke_or_restore() {
    use crate::worker::Command;
    use memnive_protocol::relay::CaptureRequest;

    for restore in [false, true] {
        let (_a, a) = home();
        let (_b, b) = home();
        let (_lease, registry) = registry_for(&a);
        register(&b, &registry);
        let server = embedded(&a, registry.clone());
        let log = create_log(&server).await;
        let scope = Store::for_home(&a.home)
            .unwrap()
            .policy()
            .unwrap()
            .scopes
            .remove(0)
            .scope;
        let upstream = Settings::read(&b).unwrap().unwrap().upstream.unwrap();
        let environment = Environment::from(&LocalEnvironment::detect(&b).unwrap());
        let revoked = registry
            .authenticate(&upstream.registration_id, &upstream.token, &environment)
            .unwrap();
        let peer = WorkerPeer {
            registration: upstream.registration_id.clone(),
            environment: environment.clone(),
            revoked: revoked.clone(),
        };
        let mut entry = server.connect().await.unwrap();
        let hello = entry
            .prepared(
                scoped("cli"),
                memnive_core::Cancel::new(),
                None,
                Context::Peer(environment, revoked),
            )
            .await
            .unwrap();
        assert!(!hello.closed, "{}", hello.value);

        // Hold the commands without polling the TCP disconnect or dropping
        // their reply receivers, then release them in dispatcher order.
        let (tx, rx) = mpsc::channel();
        entry.client.sender = tx.clone();
        let mut write = Box::pin(entry.prepared(
            request("memory.remember", json!({"body":"late"})),
            memnive_core::Cancel::new(),
            None,
            Context::Operation {
                time_zone: Some("UTC".into()),
                persona_enabled: false,
            },
        ));
        tokio::select! {biased; result=&mut write=>panic!("{result:?}"), ()=std::future::ready(())=>{}}
        let mut replies = Vec::new();
        for request in [
            CaptureRequest::Save {
                persona_turn: None,
                delivery: "a".repeat(64),
                scope: scope.id.to_string(),
                epoch: scope.epoch,
                identity: "b".repeat(64),
                event: "event".into(),
                index: 0,
                speaker: "user".into(),
                content: "late".into(),
                source: "codex".into(),
                occurred_at: chrono::Utc::now().timestamp_millis(),
                time_zone: "UTC".into(),
            },
            CaptureRequest::Forget {
                deliveries: vec!["c".repeat(64)],
                inputs: Default::default(),
            },
        ] {
            let (reply, receive) = tokio::sync::oneshot::channel();
            tx.send(Command::Capture {
                received: Instant::now(),
                _permit: server.client.permit().await.unwrap(),
                peer: Box::new(peer.clone()),
                request: Box::new(request),
                answer: None,
                reply,
            })
            .unwrap();
            replies.push(receive);
        }
        let mut admin = open(&server, "global-admin").await;
        if restore {
            restore_local_bundle(&mut admin).await;
        } else {
            call(
                &mut admin,
                "admin.remote.revoke",
                json!({"registrationId":peer.registration}),
            )
            .await;
        }
        for command in rx.try_iter() {
            server.client.send(command).unwrap();
        }
        assert!(write.await.unwrap().value.get("error").is_some());
        for response in replies {
            assert!(response.await.unwrap().is_err());
        }
        assert!(!a.root.join("worker-deliveries.v1.sqlite").exists());
        server.shutdown().await.unwrap();
        assert!(saved(&a, &log).is_empty());
    }
}

#[tokio::test]
async fn missing_zone_preserves_offset_or_keeps_unsent_capture_for_retry() {
    let (_a, a) = home();
    let (_b, b) = home();
    let (_lease, registry) = registry_for(&a);
    register(&b, &registry);
    let grant = configure(&b);
    let server = embedded(&a, registry.clone());
    let log = create_log(&server).await;
    let terminal = Worker::start_initialized(&b.home, None).await.unwrap();
    let client = terminal.client.relay.get().unwrap();
    let offset = |seconds| *client.offset.lock().unwrap() = Some(seconds);
    offset(19800);
    inject(&terminal, pipe(&server, &registry));
    let store = Store::for_home(&b.home).unwrap();
    wait(|| store.allows_capture("archive")).await;
    let mut writer = attached(&terminal, &server, &registry).await;
    assert!(!writer.request(scoped("cli")).await.unwrap().closed);
    let save = request("memory.remember", json!({"body":"explicit","sourceTag":""}));
    let failed = writer.request(save).await.unwrap();
    assert!(
        failed.value["error"]["message"]
            .as_str()
            .unwrap()
            .contains("TZ")
    );
    queue(
        &b,
        &grant,
        "zone",
        Content::User {
            content: "queued".into(),
        },
    );
    wait(|| {
        std::fs::read_to_string(b.root.join("logs/worker.v1.jsonl"))
            .is_ok_and(|s| s.contains("Set TZ"))
    })
    .await;
    let pending = store.next(&mut None).unwrap().unwrap();
    assert!(
        store
            .turn_receipt(&pending.prepared)
            .unwrap()
            .deliveries
            .is_empty()
    );
    for (seconds, zone) in [(32400, "Etc/GMT-9"), (0, "UTC"), (-18000, "Etc/GMT+5")] {
        offset(seconds);
        let saved = call(
            &mut writer,
            "memory.remember",
            json!({"body":format!("explicit {seconds}"),"sourceTag":""}),
        )
        .await;
        let value = call(
            &mut writer,
            "memory.get",
            json!({"target":{"kind":"memory","id":saved["id"]}}),
        )
        .await;
        assert_eq!(value["record"]["attributes"]["savedTimeZone"], zone);
    }
    wait(|| !store.has_pending().unwrap()).await;
    terminal.shutdown().await.unwrap();
    server.shutdown().await.unwrap();
    assert_eq!(saved(&a, &log), ["queued"]);
}

#[tokio::test]
async fn offline_worker_keeps_remote_delivery_and_forget_separate_across_restart() {
    let (_a, a) = home();
    let (_b, b) = home();
    let (_lease, registry) = registry_for(&a);
    register(&b, &registry);
    let grant = configure(&b);
    let server = embedded(&a, registry.clone());
    let upstream_log = create_log(&server).await;
    let online = Settings::read(&b).unwrap().unwrap();
    let remote = Store::for_home(&b.home).unwrap();
    let worker = Worker::start_initialized(&b.home, None).await.unwrap();
    inject(&worker, pipe(&server, &registry));
    wait(|| remote.allows_capture("archive")).await;
    queue(
        &b,
        &grant,
        "forget",
        Content::User {
            content: "remove upstream".into(),
        },
    );
    wait(|| !remote.has_pending().unwrap()).await;
    worker.shutdown().await.unwrap();
    queue(&b, &grant, "forget", Content::ForgetTurn);
    remote
        .enqueue_stop_only("claude-code", "chat", "forget")
        .unwrap();
    queue(
        &b,
        &grant,
        "keep",
        Content::User {
            content: "only upstream".into(),
        },
    );
    let snapshot = remote.prepare_switch().unwrap();
    assert_eq!(
        snapshot.pending,
        crate::capture::Pending {
            captures: 1,
            forgets: 2
        }
    );
    let offline = online.offline();
    remote
        .change_destination(&online, Some(&offline), &snapshot, false)
        .unwrap();
    let worker = Worker::start_initialized(&b.home, None).await.unwrap();
    let local_log = create_log(&worker).await;
    let local = Store::for_home(&b.home).unwrap();
    assert!(local.pending().unwrap().empty());
    // Even a Hook that opened its store before the switch uses the new destination.
    remote
        .enqueue(
            PermissionSource::MemniveDirectories,
            &json!({"client":{"adapterId":"personal:directory"},"memoryAccess":grant}),
            &Record {
                source: "claude-code".into(),
                directory: b.home.canonicalize().unwrap().to_str().unwrap().into(),
                session: "chat".into(),
                turn: "forget".into(),
                body: Content::User {
                    content: "only local".into(),
                },
            },
        )
        .unwrap();
    wait(|| !local.has_pending().unwrap()).await;
    queue(&b, &grant, "keep", Content::ForgetTurn);
    local
        .enqueue_stop_only("claude-code", "chat", "keep")
        .unwrap();
    let mut writer = worker.connect().await.unwrap();
    assert!(!writer.request(scoped("cli")).await.unwrap().closed);
    let id = call(
        &mut writer,
        "memory.remember",
        json!({"body":"offlineplanetoid"}),
    )
    .await["id"]
        .clone();
    worker.shutdown().await.unwrap();
    let worker = Worker::start_initialized(&b.home, None).await.unwrap();
    let mut reader = worker.connect().await.unwrap();
    assert!(!reader.request(scoped("cli")).await.unwrap().closed);
    assert_eq!(
        call(
            &mut reader,
            "memory.search",
            json!({"query":"offlineplanetoid"})
        )
        .await["hits"][0]["ref"]["id"],
        id
    );
    let mut admin = open(&worker, "global-admin").await;
    let updated = call(
        &mut admin,
        "admin.scope.update",
        json!({"scopeId":local_log,"allowGeneration":true,"allowEmbedding":true}),
    )
    .await;
    assert_eq!(updated["allowGeneration"], true);
    assert_eq!(updated["allowEmbedding"], true);
    worker.shutdown().await.unwrap();
    assert_eq!(saved(&b, &local_log), ["only local"]);
    // The offline forget for "keep" adds an upstream persona cancellation.
    // Its work body is still bound to the original remote queue.
    assert_eq!(
        remote.pending().unwrap(),
        crate::capture::Pending {
            captures: 1,
            forgets: 3,
        }
    );
    drop(snapshot);
    local
        .change_destination(
            &offline,
            Some(&online),
            &local.prepare_switch().unwrap(),
            false,
        )
        .unwrap();
    let worker = Worker::start_initialized(&b.home, None).await.unwrap();
    inject(&worker, pipe(&server, &registry));
    wait(|| remote.pending().unwrap().empty()).await;
    worker.shutdown().await.unwrap();
    server.shutdown().await.unwrap();
    assert_eq!(saved(&a, &upstream_log), ["only upstream"]);
    assert_eq!(saved(&b, &local_log), ["only local"]);
}

#[cfg(feature = "cli")]
#[tokio::test]
async fn upload_creates_a_log_pair_and_delivers_a_concurrent_hook_once() {
    upload_with_hook(None).await;
}

#[cfg(feature = "cli")]
#[tokio::test]
async fn upload_stops_for_a_forget_during_transfer_and_before_retry() {
    upload_with_hook(Some(false)).await;
    upload_with_hook(Some(true)).await;
}

#[cfg(feature = "cli")]
async fn upload_with_hook(forget_after_import: Option<bool>) {
    use crate::{
        transfer_ledger::TransferLedger,
        upload::{Report, Upload},
    };
    let (_a, a) = home();
    let (_b, b) = home();
    let (_lease, registry) = registry_for(&a);
    register(&b, &registry);
    let online = Settings::read(&b).unwrap().unwrap();
    let offline = online.offline();
    Settings::replace(&b, Some(&offline)).unwrap();
    let grant = configure(&b);
    let server = embedded(&a, registry.clone());
    let terminal = Worker::start_initialized(&b.home, None).await.unwrap();
    let local_log = create_log(&terminal).await;
    let mut admin = open(&terminal, "global-admin").await;
    call(
        &mut admin,
        "admin.scope.update",
        json!({"scopeId":local_log,"allowGeneration":true,"allowEmbedding":true}),
    )
    .await;
    let local = Store::for_home(&b.home).unwrap();
    let capture = |body: &str| {
        queue(
            &b,
            &grant,
            body,
            Content::User {
                content: body.into(),
            },
        )
    };
    assert_eq!(capture("before")["status"], "queued");
    wait(|| !local.has_pending().unwrap()).await;
    terminal.shutdown().await.unwrap();
    let snapshot = local.prepare_switch().unwrap();
    let lease = platform::WorkerLease::acquire(&b).unwrap();
    let mut client = Client::new(
        offline.clone(),
        Environment::from(&LocalEnvironment::detect(&b).unwrap()),
        b.home.clone(),
    );
    client.transport = Some((server.client.clone(), registry.clone()));
    let mut upload = Upload::start(&lease, Arc::new(client), Some(memnive_core::Cancel::new()))
        .await
        .unwrap();
    let scopes = upload.local(None).unwrap();
    let main = scopes.iter().find(|s| s.log_of.is_none()).unwrap();
    let log = scopes.iter().find(|s| s.log_of.is_some()).unwrap();
    let target = upload.create(main, &main.name, None).await.unwrap();
    let paired = upload.create(log, &log.name, Some(target)).await.unwrap();
    let upstream = upload.upstream().await.unwrap();
    let created = upstream.iter().find(|s| s.scope_id == paired).unwrap();
    assert_eq!(created.log_of, Some(target));
    assert_eq!(created.name, "archive");
    assert!(created.allow_generation && created.allow_embedding && created.allow_capture);
    let mut ledger = TransferLedger::open(&b, upload.database()).unwrap();
    ledger.map_scope(main.scope_id, target).unwrap();
    ledger.map_scope(log.scope_id, paired).unwrap();
    let confirmed = crate::upload::Destinations::from([
        (main.scope_id, main.destination(target)),
        (log.scope_id, log.destination(paired)),
    ]);
    assert_eq!(capture("during")["status"], "queued");
    let mut report = Report::default();
    if let Some(after_import) = forget_after_import {
        let (socket, mut proxy) = tokio::io::duplex(65536);
        let mut upstream = std::mem::replace(&mut upload.stream, Box::new(socket));
        let intercept = async {
            let frame: Value = read(&mut proxy, 65536).await.unwrap();
            assert_eq!(frame["action"]["type"], "register");
            send(&mut upstream, &frame).await.unwrap();
            let reply: Reply = read(&mut upstream, 65536).await.unwrap();
            let reply = if after_import {
                send(&mut proxy, &reply).await.unwrap();
                let frame: Value = read(&mut proxy, 65536).await.unwrap();
                assert_eq!(frame["action"]["type"], "import");
                send(&mut upstream, &frame).await.unwrap();
                read::<Reply>(&mut upstream, 65536).await.unwrap()
            } else {
                reply
            };
            queue(&b, &grant, "before", Content::ForgetTurn);
            assert_eq!(local.pending_forgets().unwrap(), 1);
            send(&mut proxy, &reply).await.unwrap();
            drop(proxy);
        };
        let (result, ()) = tokio::join!(
            upload.send(&mut ledger, &scopes, &confirmed, &mut report),
            intercept
        );
        assert_eq!(report.may_have_sent, after_import);
        if after_import {
            result.unwrap();
            let refused = local
                .change_destination(&offline, Some(&online), &snapshot, false)
                .unwrap_err();
            assert_eq!(refused.kind(), io::ErrorKind::WouldBlock);
            assert!(!Settings::read(&b).unwrap().unwrap().is_client());
            drop(upload);
            server.shutdown().await.unwrap();
            return;
        }
        assert!(result.unwrap_err().to_string().contains("forget"));
        upload.stream = upstream;
        let retry = upload
            .send(&mut ledger, &scopes, &confirmed, &mut report)
            .await;
        assert_eq!(report.saved, 0);
        assert!(retry.unwrap_err().to_string().contains("forget"));
        drop(upload);
        server.shutdown().await.unwrap();
        return;
    }
    upload
        .send(&mut ledger, &scopes, &confirmed, &mut report)
        .await
        .unwrap();
    assert_eq!(report.saved, 1);
    drop(upload);
    let policy = Store::for_home(&a.home).unwrap().policy().unwrap();
    local
        .stage_policy(online.registration().unwrap(), &policy)
        .unwrap();
    local
        .change_destination(&offline, Some(&online), &snapshot, false)
        .unwrap();
    drop(snapshot);
    drop(lease);
    assert!(!local.has_pending().unwrap());
    let remote = Store::for_home(&b.home).unwrap();
    let worker = Worker::start_initialized(&b.home, None).await.unwrap();
    inject(&worker, pipe(&server, &registry));
    wait(|| !remote.has_pending().unwrap()).await;
    worker.shutdown().await.unwrap();
    server.shutdown().await.unwrap();
    assert_eq!(saved(&a, &json!(paired)), ["before", "during"]);
    assert_eq!(saved(&b, &local_log), ["before"]);
}

#[tokio::test]
async fn download_rebinds_late_capture_and_restores_old_permissions() {
    use crate::Download;
    let (_a, a) = home();
    let (_b, b) = home();
    let grant = configure(&b);
    let local = Worker::start_initialized(&b.home, None).await.unwrap();
    let old_log = create_log(&local).await;
    queue(
        &b,
        &grant,
        "local",
        Content::User {
            content: "local".into(),
        },
    );
    let local_store = Store::for_home(&b.home).unwrap();
    wait(|| !local_store.has_pending().unwrap()).await;
    local.shutdown().await.unwrap();
    let config_path = b.root.join("config.json");
    let mut original = platform::config::read_optional(&config_path)
        .unwrap()
        .unwrap();
    original.provider_selection.generation = Some("local-provider".into());
    platform::config::save(&config_path, &original).unwrap();
    let (_lease, registry) = registry_for(&a);
    let server = embedded(&a, registry.clone());
    let log = create_log(&server).await;
    register(&b, &registry);
    let old = Settings::read(&b).unwrap().unwrap();
    let terminal = Worker::start_initialized(&b.home, None).await.unwrap();
    inject(&terminal, pipe(&server, &registry));
    let store = Store::for_home(&b.home).unwrap();
    wait(|| store.allows_capture("archive")).await;
    queue(
        &b,
        &grant,
        "upstream",
        Content::User {
            content: "upstream".into(),
        },
    );
    wait(|| !store.has_pending().unwrap()).await;
    let mut download = Download::attached(&b, &old, pipe(&server, &registry), true)
        .await
        .unwrap();
    assert_eq!(download.unuploaded, 1);
    let pause = store.prepare_switch().unwrap();
    download.receive().await.unwrap();
    let backup = download.backup_id.unwrap();
    assert!(!b.root.join("worker-transfers.v1.sqlite").exists());
    assert_eq!(
        queue(
            &b,
            &grant,
            "late",
            Content::User {
                content: "late".into()
            }
        )["status"],
        "queued"
    );
    sleep(Duration::from_millis(400)).await;
    assert!(store.has_pending().unwrap());
    terminal.shutdown().await.unwrap();
    assert!(download.current().await.unwrap());
    let lease = platform::WorkerLease::acquire(&b).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&b.database, std::fs::Permissions::from_mode(0o640)).unwrap();
    }
    let blocked = b.root.join("personas");
    std::fs::write(&blocked, b"cannot inspect").unwrap();
    let failure = download.install(&lease, &store, &pause).err().unwrap();
    assert!(failure.to_string().contains("--no-download"));
    assert!(Settings::read(&b).unwrap().unwrap().is_client());
    assert!(!b.root.join("worker-transfers.v1.sqlite").exists());
    std::fs::remove_file(blocked).unwrap();
    download.install(&lease, &store, &pause).unwrap();
    download.discard().await;
    drop((lease, pause));
    assert!(!store.has_pending().unwrap());
    assert_eq!(
        local_store.policy().unwrap().scopes[0].scope.id.to_string(),
        log
    );
    let offline = Worker::start_initialized(&b.home, None).await.unwrap();
    wait(|| !local_store.has_pending().unwrap()).await;
    offline.shutdown().await.unwrap();
    assert_eq!(saved(&b, &log), ["upstream", "late"]);
    let downloaded = platform::config::read_optional(&config_path)
        .unwrap()
        .unwrap();
    assert_eq!(downloaded.provider_selection, original.provider_selection);
    assert!(
        downloaded
            .scope_permissions
            .values()
            .all(|p| p.capture_epoch.is_some() == p.is_log())
    );
    let Storage::Available { core, .. } = Storage::open(&b) else {
        panic!("open")
    };
    let scope = log.as_str().unwrap().parse().unwrap();
    let page = core
        .export_memories(scope, 10, None, &memnive_core::Cancel::new())
        .unwrap();
    let ledger = crate::transfer_ledger::TransferLedger::open(
        &b,
        old.upstream_database_id()
            .unwrap_or_else(|| registry.database_id().unwrap()),
    )
    .unwrap();
    let scope = Uuid::from_bytes(*scope.as_bytes());
    assert_eq!(ledger.scope(scope).unwrap(), Some(scope));
    for (i, memory) in page.memories.iter().enumerate() {
        assert_eq!(
            ledger
                .contains(Uuid::from_bytes(*memory.attributes.input_id.as_bytes()))
                .unwrap(),
            i == 0
        );
    }
    drop(core);
    let offline = Worker::start_initialized(&b.home, None).await.unwrap();
    let mut admin = open(&offline, "global-admin").await;
    call(
        &mut admin,
        "admin.backup.restore",
        json!({"backupId":backup,"confirmedBackupId":backup}),
    )
    .await;
    drop(admin);
    offline.shutdown().await.unwrap();
    assert_eq!(saved(&b, &old_log), ["local"]);
    let restored = platform::config::read_optional(&config_path)
        .unwrap()
        .unwrap();
    assert_eq!(restored.scope_permissions, original.scope_permissions);
    assert_eq!(restored.provider_selection, original.provider_selection);
    assert_eq!(
        local_store.policy().unwrap().scopes[0].scope.id.to_string(),
        old_log
    );
    server.shutdown().await.unwrap();
    assert_eq!(saved(&a, &log), ["upstream"]);
}

#[tokio::test]
async fn download_resumes_after_exit_but_discards_a_purged_snapshot() {
    use crate::Download;
    use std::fs;
    let (_a, a) = home();
    let (_b, b) = home();
    let grant = configure(&b);
    let (_lease, registry) = registry_for(&a);
    let server = embedded(&a, registry.clone());
    let log = create_log(&server).await;
    register(&b, &registry);
    let old = Settings::read(&b).unwrap().unwrap();
    let terminal = Worker::start_initialized(&b.home, None).await.unwrap();
    inject(&terminal, pipe(&server, &registry));
    let store = Store::for_home(&b.home).unwrap();
    wait(|| store.allows_capture("archive")).await;
    let enqueue = |name: &str| {
        assert_eq!(
            queue(
                &b,
                &grant,
                name,
                Content::User {
                    content: name.into()
                }
            )["status"],
            "queued"
        );
    };
    enqueue("before");
    wait(|| !store.has_pending().unwrap()).await;
    let pause = store.prepare_switch().unwrap();
    let mut first = Download::attached(&b, &old, pipe(&server, &registry), false)
        .await
        .unwrap();
    let mut writer = attached(&terminal, &server, &registry).await;
    assert!(!writer.request(scoped("cli")).await.unwrap().closed);
    let (received, ()) = tokio::join!(first.receive(), async {
        let saved = call(&mut writer, "memory.remember", json!({"body":"asteroid"})).await;
        let found = call(&mut writer, "memory.find", json!({"words":"asteroid"})).await;
        assert_eq!(found["hits"][0]["ref"]["id"], saved["id"]);
    });
    received.unwrap();
    drop(writer);
    let dir = b
        .root
        .join(format!("download-{}", old.registration().unwrap()));
    let id = || fs::read(dir.join("resume.json")).unwrap();
    let original = id();
    let part = dir.join("snapshot.gz");
    fs::OpenOptions::new()
        .write(true)
        .open(&part)
        .unwrap()
        .set_len(100)
        .unwrap();
    enqueue("interrupted");
    drop((pause, first));
    wait(|| !store.has_pending().unwrap()).await;
    let pause = store.prepare_switch().unwrap();
    let mut resumed = Download::attached(&b, &old, pipe(&server, &registry), false)
        .await
        .unwrap();
    let (events, progress) = std::sync::mpsc::channel();
    resumed.set_progress(move |event| events.send(event).unwrap());
    resumed.receive().await.unwrap();
    use crate::TransferProgress;
    let events: Vec<_> = progress.try_iter().collect();
    assert!(matches!(events.as_slice(), [
        TransferProgress::Preparing,
        TransferProgress::Transferring {done: 100, total},
        ..,
        TransferProgress::Transferring {done, ..},
        TransferProgress::Verifying,
    ] if done == total));
    assert_eq!(original, id());
    assert!(resumed.current().await.unwrap());
    let mut admin = open(&server, "global-admin").await;
    let purged = call(
        &mut admin,
        "admin.data.purge",
        json!({"scopeId":log,"confirmedScopeId":log,"dryRun":false}),
    )
    .await;
    assert_eq!(purged["recordCount"], 2);
    assert!(!resumed.current().await.unwrap());
    drop(resumed);
    let mut resumed = Download::attached(&b, &old, pipe(&server, &registry), false)
        .await
        .unwrap();
    assert!(!part.exists());
    resumed.receive().await.unwrap();
    assert_ne!(original, id());
    assert!(resumed.current().await.unwrap());
    call(
        &mut admin,
        "admin.scope.update",
        json!({"scopeId":log,"allowEmbedding":true}),
    )
    .await;
    assert!(!resumed.current().await.unwrap());
    resumed.receive().await.unwrap();
    assert!(resumed.current().await.unwrap());
    enqueue("cancelled");
    resumed.discard().await;
    assert!(!dir.exists());
    assert_eq!(
        fs::read_dir(a.root.join("worker-snapshots"))
            .unwrap()
            .count(),
        0
    );
    drop(pause);
    wait(|| !store.has_pending().unwrap()).await;
    terminal.shutdown().await.unwrap();
    drop(admin);
    server.shutdown().await.unwrap();
    assert_eq!(saved(&a, &log), ["cancelled"]);
    assert!(!b.database.exists());
}

#[tokio::test]
async fn database_upload_stages_only_filtered_previews_and_cleans_up_on_cancel() {
    use crate::DatabaseUpload;
    for with_persona in [false, true] {
        let (_a, a) = home();
        let (_b, b) = home();
        let grant = configure(&b);
        let local = Worker::start_initialized(&b.home, None).await.unwrap();
        let log = create_log(&local).await;
        queue(
            &b,
            &grant,
            "before",
            Content::User {
                content: "work message".into(),
            },
        );
        let store = Store::for_home(&b.home).unwrap();
        wait(|| !store.has_pending().unwrap()).await;
        local.shutdown().await.unwrap();
        let private = with_persona.then(|| add_private_memory(&b));
        let (_lease, registry) = registry_for(&a);
        let server = embedded(&a, registry.clone());
        register(&b, &registry);
        let old = Settings::read(&b).unwrap().unwrap().offline();
        Settings::replace(&b, Some(&old)).unwrap();
        let lease = platform::WorkerLease::acquire(&b).unwrap();
        let registration = &old.upstream.as_ref().unwrap().registration_id;
        let dir = b.root.join(format!("upload-{registration}"));
        for cancel in [false, true] {
            let mut plan = DatabaseUpload::attached(&b, &old, pipe(&server, &registry))
                .await
                .unwrap();
            let preview = plan.preview(&lease).await.unwrap();
            assert_eq!(preview["memories"], 1);
            assert_eq!(dir.exists(), with_persona);
            if cancel {
                let error = plan
                    .upload(&lease, |_| Err(io::ErrorKind::Interrupted.into()))
                    .await
                    .unwrap_err();
                assert_eq!(error.kind(), io::ErrorKind::Interrupted);
            }
            drop(plan);
            assert!(!dir.exists());
        }
        let mut plan = DatabaseUpload::attached(&b, &old, pipe(&server, &registry))
            .await
            .unwrap();
        plan.preview(&lease).await.unwrap();
        plan.upload(&lease, |_| Ok(())).await.unwrap();
        assert!(!dir.exists());
        server.shutdown().await.unwrap();
        assert_eq!(saved(&a, &log), ["work message"]);
        if let Some(private) = private {
            let Storage::Available { core, .. } = Storage::open(&a) else {
                panic!("server storage")
            };
            let scopes = core.list_scopes(&memnive_core::Cancel::new()).unwrap();
            assert!(scopes.iter().all(|s| s.id.as_bytes() != private.as_bytes()));
            assert_eq!(saved(&b, &json!(private)), ["unpublished conversation"]);
        }
    }
}

#[tokio::test]
async fn handover_restores_the_copy_and_recognizes_a_lost_acknowledgement() {
    use crate::{DatabaseUpload, transfer_ledger::TransferLedger};
    let (_a, a) = home();
    let (_b, b) = home();
    configure(&a);
    let since = a.root.join("capture-since.v1.json");
    let grant = configure(&b);
    let local = Worker::start_initialized(&b.home, None).await.unwrap();
    let log = create_log(&local).await;
    queue(
        &b,
        &grant,
        "before",
        Content::User {
            content: "original".into(),
        },
    );
    let store = Store::for_home(&b.home).unwrap();
    wait(|| !store.has_pending().unwrap()).await;
    local.shutdown().await.unwrap();
    let original = |paths: &PlatformPaths| {
        let Storage::Available { core, .. } = Storage::open(paths) else {
            panic!("storage")
        };
        let row = core
            .export_memories(
                log.as_str().unwrap().parse().unwrap(),
                1,
                None,
                &memnive_core::Cancel::new(),
            )
            .unwrap()
            .memories
            .remove(0);
        (row.attributes.input_id, row.attributes.saved_at, row.body)
    };
    let before = original(&b);
    let private = add_private_memory(&b);
    let config_path = b.root.join("config.json");
    let mut config = platform::config::read_optional(&config_path)
        .unwrap()
        .unwrap();
    config.scope_permissions.insert(
        private.to_string(),
        platform::config::ScopePermission {
            allow_generation: true,
            ..Default::default()
        },
    );
    config.provider_selection.generation = Some("private-provider".into());
    platform::config::save(&config_path, &config).unwrap();
    let (_lease, registry) = registry_for(&a);
    let previous = registry.database_id().unwrap();
    let server = embedded(&a, registry.clone());
    let mut admin = open(&server, "global-admin").await;
    call(&mut admin, "admin.scope.create", json!({"name":"global"})).await;
    register(&b, &registry);
    let old = Settings::read(&b).unwrap().unwrap().offline();
    Settings::replace(&b, Some(&old)).unwrap();
    let lease = platform::WorkerLease::acquire(&b).unwrap();
    let (_other, other) = home();
    register(&other, &registry);
    let peer = Settings::read(&other).unwrap().unwrap();
    let device = peer.upstream.as_ref().unwrap();
    let environment = Environment::from(&LocalEnvironment::detect(&other).unwrap());
    let mut revoked = registry
        .authenticate(&device.registration_id, &device.token, &environment)
        .unwrap();
    let (socket, mut proxy) = tokio::io::duplex(65536);
    let mut upstream = pipe(&server, &registry);
    // Lose the acknowledgement after the upstream has committed. An invalid
    // frame ends the attempt without falling back to a real TCP connection.
    let lose_reply = tokio::spawn(async move {
        for _ in 0..6 {
            let request: Value = read(&mut proxy, frame::MAX_JSON_PAYLOAD_BYTES)
                .await
                .unwrap();
            send(&mut upstream, &request).await.unwrap();
            let response: Value = read(&mut upstream, frame::MAX_JSON_PAYLOAD_BYTES)
                .await
                .unwrap();
            if request["type"] == "restore" {
                assert_eq!(response["type"], "restored");
                send(&mut proxy, &json!({})).await.unwrap();
                return;
            }
            send(&mut proxy, &response).await.unwrap();
        }
        panic!("missing restore");
    });
    let mut plan = DatabaseUpload::attached(&b, &old, socket).await.unwrap();
    plan.check_destination().unwrap();
    let preview = plan.preview(&lease).await.unwrap();
    assert!(!preview.to_string().contains(&private.to_string()));
    assert_eq!(preview["memories"], 1);
    assert_eq!(preview["vectors"], "rebuilt");
    let archive = preview["scopes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["scopeId"] == log)
        .unwrap();
    assert_eq!(archive["allowCapture"], true);
    assert!(archive["logOf"].is_string());
    assert!(!since.exists());
    assert!(!b.root.join("worker-handover.v1.json").exists());
    let (tx, rx) = std::sync::mpsc::channel();
    plan.set_progress(move |stage| tx.send(stage).unwrap());
    plan.upload(&lease, |_| Ok(())).await.unwrap_err();
    assert!(plan.restore_requested());
    use crate::TransferProgress::*;
    let stages = rx.try_iter().collect::<Vec<_>>();
    assert!(
        matches!(stages.as_slice(), [Preparing,Transferring{done:0,total},..,Transferring{done,total:end},Verifying] if *total > 0 && done == total && end == total)
    );
    lose_reply.await.unwrap();
    assert!(
        since.exists(),
        "history import would save new captures twice"
    );
    assert!(revoked.changed().await.is_err());
    let reconnected = DatabaseUpload::attached(&other, &peer.offline(), pipe(&server, &registry))
        .await
        .unwrap();
    assert!(reconnected.check_destination().is_err());
    drop(reconnected);
    let next = registry.database_id().unwrap();
    assert_ne!(previous, next);
    drop(plan);
    let mut retry = DatabaseUpload::attached(&b, &old, pipe(&server, &registry))
        .await
        .unwrap();
    assert!(retry.completed);
    assert_eq!(
        retry.preview(&lease).await.unwrap(),
        json!({"restored":true,"added":0})
    );
    assert_eq!(retry.upload(&lease, |_| Ok(())).await.unwrap(), next);
    let ledger = TransferLedger::open(&b, next).unwrap();
    assert_eq!(ledger.scope(private).unwrap(), None);
    assert!(
        ledger
            .contains(Uuid::from_bytes(*before.0.as_bytes()))
            .unwrap()
    );
    let id = log.as_str().unwrap().parse().unwrap();
    assert_eq!(ledger.scope(id).unwrap(), Some(id));
    let mut fresh = open(&server, "global-admin").await;
    let shown = call(&mut fresh, "admin.scope.show", json!({"scopeId":log})).await;
    assert_eq!(shown["allowCapture"], true);
    assert!(shown["logOf"].is_string());
    let backups = call(&mut fresh, "admin.backup.list", json!({})).await;
    assert_eq!(backups["items"].as_array().unwrap().len(), 1);
    assert_eq!(backups["items"][0]["kind"], "pre-restore");
    let restored = platform::config::read_optional(&a.root.join("config.json"))
        .unwrap()
        .unwrap();
    assert!(restored.provider_selection.generation.is_none());
    assert!(
        !restored
            .scope_permissions
            .contains_key(&private.to_string())
    );
    assert!(
        restored.scope_permissions[log.as_str().unwrap()]
            .capture_epoch
            .is_some()
    );
    assert!(Store::for_home(&a.home).unwrap().allows_capture("archive"));
    #[cfg(feature = "cli")]
    {
        let mut client = Client::new(
            old.clone(),
            Environment::from(&LocalEnvironment::detect(&b).unwrap()),
            b.home.clone(),
        );
        client.transport = Some((server.client.clone(), registry.clone()));
        let upload = crate::upload::Upload::start(&lease, Arc::new(client), None)
            .await
            .unwrap();
        assert_eq!(upload.database(), next);
        assert!(
            upload
                .local(Some(&ledger))
                .unwrap()
                .iter()
                .all(|scope| scope.pending == 0)
        );
    }
    {
        let cancel = memnive_core::Cancel::new();
        let core = memnive_core::Core::open(&b.database).unwrap();
        let env = core.list_environments(&cancel).unwrap()[0].id;
        core.save(
            &memnive_core::SaveInput {
                environment_id: env,
                scope_id: log.as_str().unwrap().parse().unwrap(),
                body: "later".into(),
                speaker: None,
                source_tag: None,
                conversation_id: None,
                time_zone: Some("UTC".into()),
                occurred_at: None,
                dedupe_key: None,
            },
            &cancel,
        )
        .unwrap();
    }
    assert_eq!(
        retry.preview(&lease).await.unwrap(),
        json!({"restored":true,"added":1})
    );
    drop((admin, fresh, retry));
    server.shutdown().await.unwrap();
    assert_eq!(original(&a), before);
    assert_eq!(original(&b), before);
}

#[tokio::test]
async fn handover_discards_cancelled_upload_and_stops_for_a_forget() {
    use crate::DatabaseUpload;
    let (_a, a) = home();
    let (_b, b) = home();
    let grant = configure(&b);
    let local = Worker::start_initialized(&b.home, None).await.unwrap();
    create_log(&local).await;
    let content = "forgotten during the upload".into();
    queue(&b, &grant, "turn", Content::User { content });
    let store = Store::for_home(&b.home).unwrap();
    wait(|| !store.has_pending().unwrap()).await;
    local.shutdown().await.unwrap();
    let (_lease, registry) = registry_for(&a);
    let previous = registry.database_id().unwrap();
    let server = embedded(&a, registry.clone());
    register(&b, &registry);
    let old = Settings::read(&b).unwrap().unwrap().offline();
    Settings::replace(&b, Some(&old)).unwrap();
    let lease = platform::WorkerLease::acquire(&b).unwrap();
    let mut plan = DatabaseUpload::attached(&b, &old, pipe(&server, &registry))
        .await
        .unwrap();
    let flag = plan.cancel_flag();
    plan.set_progress(move |stage| {
        if matches!(stage, crate::TransferProgress::Transferring{done,..} if done>0) {
            flag.cancel();
        }
    });
    plan.upload(&lease, |_| Ok(())).await.unwrap_err();
    assert!(!plan.restore_requested());
    drop(plan);
    assert_eq!(
        std::fs::read_dir(a.root.join("worker-snapshots"))
            .unwrap()
            .count(),
        0
    );
    let mut plan = DatabaseUpload::attached(&b, &old, pipe(&server, &registry))
        .await
        .unwrap();
    let error = plan
        .upload(&lease, |_| {
            queue(&b, &grant, "turn", Content::ForgetTurn);
            Ok(())
        })
        .await
        .unwrap_err();
    assert!(error.to_string().contains("forget"), "{error}");
    assert_eq!(registry.database_id().unwrap(), previous);
    // The receipt is written once every chunk is upstream.
    assert!(!b.root.join("worker-handover.v1.json").exists());
    let retry = DatabaseUpload::attached(&b, &old, pipe(&server, &registry))
        .await
        .unwrap();
    retry.check_destination().unwrap();
    drop((plan, retry));
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn handover_refuses_a_concurrent_scope_change_and_preserves_database_identity() {
    use crate::DatabaseUpload;
    let (_a, a) = home();
    let (_b, b) = home();
    let local = Worker::start_initialized(&b.home, None).await.unwrap();
    create_log(&local).await;
    local.shutdown().await.unwrap();
    let (_lease, registry) = registry_for(&a);
    let previous = registry.database_id().unwrap();
    let server = embedded(&a, registry.clone());
    register(&b, &registry);
    let old = Settings::read(&b).unwrap().unwrap().offline();
    Settings::replace(&b, Some(&old)).unwrap();
    let lease = platform::WorkerLease::acquire(&b).unwrap();
    let mut plan = DatabaseUpload::attached(&b, &old, pipe(&server, &registry))
        .await
        .unwrap();
    plan.check_destination().unwrap();
    let log = create_log(&server).await;
    let err = plan.upload(&lease, |_| Ok(())).await.unwrap_err();
    assert!(err.to_string().contains("not empty"), "{err}");
    assert_eq!(registry.database_id().unwrap(), previous);
    let mut admin = open(&server, "global-admin").await;
    let shown = call(&mut admin, "admin.scope.show", json!({"scopeId":log})).await;
    assert_eq!(shown["allowCapture"], true);
    let retry = DatabaseUpload::attached(&b, &old, pipe(&server, &registry))
        .await
        .unwrap();
    assert!(retry.check_destination().is_err() && !retry.completed);
    drop((admin, plan, retry));
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn handover_reopens_original_storage_after_install_failure() {
    use crate::DatabaseUpload;
    let (_a, a) = home();
    let (_b, b) = home();
    let local = Worker::start_initialized(&b.home, None).await.unwrap();
    create_log(&local).await;
    local.shutdown().await.unwrap();
    let (_lease, registry) = registry_for(&a);
    let server = embedded(&a, registry.clone());
    let mut admin = open(&server, "global-admin").await;
    let global = call(&mut admin, "admin.scope.create", json!({"name":"global"})).await;
    let original = registry.database_id().unwrap();
    register(&b, &registry);
    let old = Settings::read(&b).unwrap().unwrap().offline();
    Settings::replace(&b, Some(&old)).unwrap();
    let lease = platform::WorkerLease::acquire(&b).unwrap();
    let mut plan = DatabaseUpload::attached(&b, &old, pipe(&server, &registry))
        .await
        .unwrap();
    let lock = platform::open_lock_file(&a.root.join("replacement.lock")).unwrap();
    lock.try_lock().unwrap();
    assert!(plan.upload(&lease, |_| Ok(())).await.is_err());
    drop(lock);
    assert_eq!(registry.database_id().unwrap(), original);
    let mut fresh = open(&server, "global-admin").await;
    let shown = call(&mut fresh, "admin.scope.show", global).await;
    assert_eq!(shown["name"], "global");
    assert!(!Store::for_home(&a.home).unwrap().allows_capture("archive"));
    let log = create_log(&server).await;
    assert!(log.is_string());
    drop((admin, fresh, plan));
    server.shutdown().await.unwrap();
}
