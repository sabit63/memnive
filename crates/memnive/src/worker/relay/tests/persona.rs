//! Exercise registered Worker sessions over in-memory streams. No TCP or IPC listener.
use super::*;
use crate::{capture::Store, platform::directories::DirectoryStore};
use memnive_protocol::{
    access::MemoryAccess,
    relay::{CaptureReply, CaptureRequest},
};

fn terminal(paths: &PlatformPaths, server: &Worker, registry: &Arc<Registry>) -> Arc<Client> {
    capture::register(paths, registry);
    reconnect(paths, server, registry)
}

fn reconnect(paths: &PlatformPaths, server: &Worker, registry: &Arc<Registry>) -> Arc<Client> {
    let mut client = Client::new(
        Settings::read(paths).unwrap().unwrap(),
        Environment::from(&LocalEnvironment::detect(paths).unwrap()),
        paths.home.clone(),
    );
    client.transport = Some((server.client.clone(), registry.clone()));
    Arc::new(client)
}

async fn select(admin: &mut WorkerConnection, id: Option<&str>) {
    let status = call(admin, "admin.persona.inventory", json!({})).await;
    call(
        admin,
        "admin.persona.select",
        json!({"personaId":id,"dryRun":false,
        "expectedConfigRevision":status["configRevision"]}),
    )
    .await;
}

async fn personas(server: &Worker) -> WorkerConnection {
    let mut admin = open(server, "global-admin").await;
    for id in ["mira", "yuki"] {
        let seed = json!({"name":id,"profile":"Evening star","beliefs":[]});
        call(
            &mut admin,
            "admin.persona.create",
            json!({"personaId":id,"dryRun":false,"seedJson":seed.to_string()}),
        )
        .await;
    }
    select(&mut admin, Some("mira")).await;
    admin
}

async fn operation(link: &mut Link, method: &str, input: Value) -> Value {
    let Context::Reply(reply) = link.prepare(&request(method, input), None).await.unwrap() else {
        panic!("expected relay response to {method}")
    };
    assert!(!reply.closed, "{}", reply.value);
    reply.value
}

#[tokio::test]
async fn registered_mcp_rechecks_the_terminal_directory_and_server_selection() {
    let (_a, a) = home();
    let (_b, b) = home();
    let (_lease, registry) = registry_for(&a);
    let server = capture::embedded(&a, registry.clone());
    let client = terminal(&b, &server, &registry);
    let mut admin = personas(&server).await;
    let mut hello = scoped("mcp");
    hello["params"]["client"]["adapterId"] = json!("codex");
    hello["params"]["memoryAccess"] = json!(MemoryAccess::default());
    hello["params"]["projectPath"] = json!(b.home);
    let mut link = Link::new(client.clone());
    let Context::Terminal { hello: Some(_), .. } = link.prepare(&hello, None).await.unwrap() else {
        panic!("hello")
    };
    let session = operation(&mut link, "session.get", json!({})).await;
    let notes = &session["result"]["value"]["writeScopes"][0]["id"];
    assert!(notes.is_string(), "{session}");
    let work = operation(&mut link, "session.get", json!({"workOnly":true})).await;
    assert_eq!(work["result"]["value"]["writeScopes"], json!([]));
    let note = json!({"scope":notes,"body":"Blue lighthouse"});
    let saved = operation(&mut link, "memory.remember", note.clone()).await;
    let id = &saved["result"]["value"]["id"];
    assert!(id.is_string(), "{saved}");
    let find = json!({"words":"lighthouse","scopes":[notes]});
    let found = operation(&mut link, "memory.find", find.clone()).await;
    assert!(found.to_string().contains("Blue lighthouse"), "{found}");
    let preview = json!({"mode":"preview","targets":[{"kind":"memory","id":id}],"scope":notes});
    let dirs = DirectoryStore::for_home(&b.home).unwrap();
    let revision = dirs
        .upsert(None, &b.home, false, &MemoryAccess::default())
        .unwrap();
    let disabled = operation(&mut link, "session.get", json!({})).await;
    assert_eq!(disabled["result"]["value"]["readScopes"], json!([]));
    for (method, input) in [
        ("memory.find", find),
        ("memory.remember", note),
        ("memory.forget", preview.clone()),
    ] {
        let error = operation(&mut link, method, input).await;
        assert_eq!(error["error"]["data"]["code"], "SCOPE_DENIED", "{error}");
    }
    dirs.upsert(Some(&revision), &b.home, true, &MemoryAccess::default())
        .unwrap();
    let checked = operation(&mut link, "memory.forget", preview).await;
    let execute = json!({"mode":"execute","scope":notes,"ids":[id],"confirmation":checked["result"]["value"]["confirmation"]});
    let done = operation(&mut link, "memory.forget", execute).await;
    assert_eq!(done["result"]["value"]["ids"], json!([id]), "{done}");
    select(&mut admin, Some("yuki")).await;
    let changed = operation(&mut link, "session.get", json!({})).await;
    let other = &changed["result"]["value"]["writeScopes"][0]["id"];
    assert!(other.is_string() && other != notes);
    for (kind, adapter) in [
        ("mcp", "personal:directory"),
        ("cli", "codex"),
        ("dashboard", "codex"),
    ] {
        hello["params"]["client"] = json!({"kind":kind,"adapterId":adapter});
        let mut link = Link::new(client.clone());
        link.prepare(&hello, None).await.unwrap();
        let session = operation(&mut link, "session.get", json!({})).await;
        if kind == "dashboard" {
            assert_eq!(session["error"]["data"]["code"], "SCOPE_DENIED");
        } else {
            assert_eq!(
                session["result"]["value"]["readScopes"],
                json!([]),
                "{session}"
            );
        }
    }
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn relay_mcp_explicit_selection_survives_switches_and_requires_a_live_hello() {
    let (_a, a) = home();
    let (_b, b) = home();
    let (_lease, registry) = registry_for(&a);
    let server = capture::embedded(&a, registry.clone());
    let client = terminal(&b, &server, &registry);
    let device = capture::embedded_terminal(&b, client.clone());
    let mut admin = personas(&server).await;
    let connect = async |mode: Value, adapter: &str| {
        let mut hello = scoped("mcp");
        hello["params"]["client"]["adapterId"] = json!(adapter);
        hello["params"]["projectPath"] = json!(b.home);
        hello["params"]["memoryAccess"] = json!(MemoryAccess::default());
        hello["params"]["personaSelection"] = mode;
        let mut conn = device.connect().await.unwrap();
        let reply = conn.request(hello).await.unwrap();
        (conn, reply)
    };
    let explicit = json!({"mode":"explicit","personaId":"yuki"});
    let (mut selected, reply) = connect(explicit.clone(), "personal:directory").await;
    assert!(!reply.closed, "{}", reply.value);
    let (mut inherited, reply) = connect(json!({"mode":"inherit"}), "codex").await;
    assert!(!reply.closed, "{}", reply.value);
    let (mut disabled, reply) = connect(json!({"mode":"disabled"}), "codex").await;
    assert!(!reply.closed, "{}", reply.value);
    let scopes = async |conn: &mut WorkerConnection| {
        call(conn, "session.get", json!({})).await["writeScopes"].clone()
    };
    let notes = scopes(&mut selected).await;
    assert!(notes[0]["id"].is_string(), "{notes}");
    let default = scopes(&mut inherited).await;
    assert!(default[0]["id"].is_string() && default[0]["id"] != notes[0]["id"]);
    let (mut tools, reply) = connect(json!({"mode":"inherit"}), crate::host::TOOL_ADAPTER).await;
    assert!(!reply.closed, "{}", reply.value);
    let query = json!({"session":"d".repeat(64),"turn":"e".repeat(64),"query":"Evening","contextMode":"incremental"});
    let context = call(&mut tools, "persona.http-context", query.clone()).await;
    assert!(
        context["context"]
            .as_str()
            .unwrap()
            .contains("Respond as mira.")
    );
    let pair = json!({"session":query["session"],"turn":query["turn"],"sourceTag":"my-bot",
        "fingerprint":"f".repeat(64),"prompt":"Evening","reply":"Hi","contextTicket":context["contextTicket"]});
    assert_eq!(
        call(&mut tools, "persona.http-turn", pair.clone()).await["contextSupplied"],
        true
    );
    let (mut off, _) = connect(json!({"mode":"disabled"}), crate::host::TOOL_ADAPTER).await;
    for conn in [&mut off, &mut inherited] {
        for (method, body) in [
            ("persona.http-context", &query),
            ("persona.http-turn", &pair),
        ] {
            let denied = conn.request(request(method, body.clone())).await.unwrap();
            assert_eq!(
                denied.value["error"]["data"]["code"], "SCOPE_DENIED",
                "{}",
                denied.value
            );
        }
    }
    let write = json!({"scope":notes[0]["id"],"body":"Yuki private note"});
    let saved = call(&mut selected, "memory.remember", write.clone()).await;
    assert!(saved["id"].is_string(), "{saved}");
    let denied = inherited
        .request(request("memory.remember", write))
        .await
        .unwrap();
    assert_eq!(denied.value["error"]["data"]["code"], "SCOPE_DENIED");
    assert_eq!(scopes(&mut disabled).await, json!([]));
    let (_, rejected) = connect(json!({"mode":"explicit","personaId":"missing"}), "codex").await;
    assert!(rejected.closed);
    assert_eq!(
        rejected.value["error"]["data"]["code"], "NOT_FOUND",
        "{}",
        rejected.value
    );
    select(&mut admin, None).await;
    assert_eq!(scopes(&mut inherited).await, json!([]));
    assert_eq!(scopes(&mut selected).await, notes);
    let (mut second, reply) = connect(explicit.clone(), "codex").await;
    assert!(!reply.closed, "{}", reply.value);
    assert_eq!(scopes(&mut second).await, notes);
    let mut pair = json!({"session":"a".repeat(64),"turn":"b".repeat(64),"query":"Evening"});
    let context = call(&mut selected, "persona.http-context", pair.clone()).await;
    assert!(
        context["context"]
            .as_str()
            .unwrap()
            .contains("Respond as yuki.")
    );
    pair.as_object_mut().unwrap().remove("query");
    pair["fingerprint"] = json!("c".repeat(64));
    pair["contextTicket"] = context["contextTicket"].clone();
    pair["prompt"] = json!("Evening");
    pair["reply"] = json!("Hello");
    let saved = call(&mut second, "persona.http-turn", pair.clone()).await;
    assert_eq!(saved, json!({"contextSupplied":true,"captured":false}));
    let denied = inherited
        .request(request("persona.http-turn", pair.clone()))
        .await
        .unwrap();
    assert_eq!(denied.value["error"]["data"]["code"], "SCOPE_DENIED");
    DirectoryStore::for_home(&b.home)
        .unwrap()
        .upsert(None, &b.home, false, &MemoryAccess::default())
        .unwrap();
    assert_eq!(scopes(&mut selected).await, json!([]));
    select(&mut admin, Some("mira")).await;
    for (method, body) in [
        ("persona.http-context", &query),
        ("persona.http-turn", &pair),
    ] {
        let denied = tools.request(request(method, body.clone())).await.unwrap();
        assert_eq!(
            denied.value["error"]["data"]["code"], "SCOPE_DENIED",
            "{}",
            denied.value
        );
    }
    let (socket, mut upstream) = tokio::io::duplex(4096);
    selected.link.as_mut().unwrap().attach(socket);
    let query = json!({"session":pair["session"],"turn":pair["turn"],"query":"private"});
    for invalid in [false, true] {
        if invalid {
            std::fs::write(b.root.join("directories.v1.json"), "{").unwrap();
        }
        for (method, body) in [
            ("persona.http-context", &query),
            ("persona.http-turn", &pair),
        ] {
            let denied = timeout(HANDSHAKE, selected.request(request(method, body.clone())))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(denied.value["error"]["data"]["code"], "SCOPE_DENIED");
            assert!(!denied.closed);
        }
    }
    drop(selected);
    assert_eq!(upstream.read_to_end(&mut Vec::new()).await.unwrap(), 0);
    assert!(!b.root.join("personas").exists());
    server.shutdown().await.unwrap();
    let (_, offline) = connect(explicit, "codex").await;
    assert!(offline.closed, "{}", offline.value);
    assert_eq!(
        offline.value["error"]["data"]["code"],
        "STORAGE_UNAVAILABLE"
    );
    device.shutdown().await.unwrap();
}

#[tokio::test]
async fn terminal_directory_inventory_and_selection_use_local_revisions_and_server_ids() {
    let (_a, a) = home();
    let (_b, b) = home();
    let (_lease, registry) = registry_for(&a);
    let server = capture::embedded(&a, registry.clone());
    let mut owner = personas(&server).await;
    let device = capture::embedded_terminal(&b, terminal(&b, &server, &registry));
    let mut admin = open(&device, "global-admin").await;
    let inventory = "admin.persona.inventory";
    let select = "admin.persona.select";
    let update_icon = "admin.persona.icon.update";
    let icon = call(
        &mut owner,
        update_icon,
        json!({"personaId":"mira", "icon":crate::worker::tests::icon(211)}),
    )
    .await;
    assert!(icon["icon"].is_string());
    let initial = call(&mut owner, inventory, json!({})).await;
    call(
        &mut owner,
        select,
        json!({"directory":a.home,"personaId":null,
        "dryRun":false,"expectedConfigRevision":initial["configRevision"]}),
    )
    .await;
    let server_list = call(&mut owner, inventory, json!({})).await;
    // A peer listing must still see the seeds when forgetting cannot resume.
    let forgetting = a.root.join("capture/persona/forgetting");
    if forgetting.is_dir() {
        std::fs::remove_dir(&forgetting).unwrap();
    }
    platform::config::write_secure(&forgetting, b"obstruction").unwrap();
    let local = call(&mut admin, inventory, json!({})).await;
    std::fs::remove_file(&forgetting).unwrap();
    assert_eq!(local["personas"], server_list["personas"]);
    assert_eq!(local["personas"][0]["icon"], icon["icon"]);
    assert_eq!(local["personas"][1]["icon"], Value::Null);
    assert_eq!(local["personaId"], "mira");
    assert_eq!(local["personaDirectories"], json!({}));
    assert_ne!(local["configRevision"], server_list["configRevision"]);
    for (method, input, code) in [
        (
            update_icon,
            json!({"personaId":"mira","icon":null}),
            "SCOPE_DENIED",
        ),
        (
            select,
            json!({"personaId":null,"dryRun":true}),
            "SCOPE_DENIED",
        ),
        (
            "admin.persona.inspect",
            json!({"personaId":"mira"}),
            "SCOPE_DENIED",
        ),
        (
            select,
            json!({"directory":b.home,"personaId":"missing","dryRun":false,
          "expectedConfigRevision":local["configRevision"]}),
            "NOT_FOUND",
        ),
    ] {
        let reply = admin.request(request(method, input)).await.unwrap();
        assert_eq!(
            reply.value["error"]["data"]["code"], code,
            "{}",
            reply.value
        );
    }
    let dashboard = async |kind: &str| {
        let mut connection = device.connect().await.unwrap();
        let hello =
            json!({"protocolVersion":1,"connectionKind":kind,"client":{"kind":"dashboard"}});
        let reply = connection
            .request(request("system.hello", hello))
            .await
            .unwrap();
        assert!(!reply.closed, "{}", reply.value);
        connection
    };
    let envelope = "dashboard.admin.execute.v1";
    let mut writer = dashboard("global-admin").await;
    let revision = &local["configRevision"];
    let denied = writer
        .request(request(
            envelope,
            json!({
                "schemaVersion":1, "operation":update_icon, "expectedConfigRevision":revision,
                "input":{"personaId":"mira","icon":null}
            }),
        ))
        .await
        .unwrap();
    assert_eq!(
        denied.value["error"]["data"]["code"], "SCOPE_DENIED",
        "{}",
        denied.value
    );
    let input = json!({"schemaVersion":1,"operation":select,"expectedConfigRevision":revision,
        "input":{"directory":b.home,"personaId":"yuki","dryRun":false,"expectedConfigRevision":revision}});
    let saved = writer
        .request(request(envelope, input.clone()))
        .await
        .unwrap()
        .value;
    assert_eq!(saved["result"]["result"]["ok"], true, "{saved}");
    let stale = writer.request(request(envelope, input)).await.unwrap();
    assert_eq!(stale.value["error"]["data"]["code"], "CONFLICT");
    let mut reader = dashboard("system-read").await;
    let answer = reader
        .request(request(
            envelope,
            json!({"schemaVersion":1,"operation":inventory,"input":{}}),
        ))
        .await
        .unwrap()
        .value;
    assert_eq!(answer["result"]["result"]["ok"], true, "{answer}");
    let updated = &answer["result"]["result"]["value"];
    let path = platform::directories::match_key(&b.home).unwrap();
    assert_eq!(
        updated["configRevision"],
        saved["result"]["result"]["value"]["configRevision"]
    );
    assert_eq!(updated["personaDirectories"], json!({(path):"yuki"}));
    assert_eq!(*updated, call(&mut admin, inventory, json!({})).await);
    assert_eq!(server_list, call(&mut owner, inventory, json!({})).await);
    assert!(!b.root.join("personas").exists());
    device.shutdown().await.unwrap();
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn terminal_directory_is_resolved_for_each_known_mcp_hello_and_each_hook_prompt() {
    let (_a, a) = home();
    let (_b, b) = home();
    let (_lease, registry) = registry_for(&a);
    let server = capture::embedded(&a, registry.clone());
    let mut owner = personas(&server).await;
    call(&mut owner, "admin.scope.create", json!({"name":"work"})).await;
    let client = terminal(&b, &server, &registry);
    let device = capture::embedded_terminal(&b, client.clone());
    let queue = start_capture(&b, client.clone()).unwrap();
    refresh(&client).await;
    drop(queue);
    let store = Arc::new(Store::for_home(&b.home).unwrap());
    let mut admin = open(&device, "global-admin").await;
    let inventory = call(&mut admin, "admin.persona.inventory", json!({})).await;
    let set = |id: Value, revision: &Value| {
        json!({"directory":b.home,
        "personaId":id,"dryRun":false,"expectedConfigRevision":revision})
    };
    let select = "admin.persona.select";
    let saved = call(
        &mut admin,
        select,
        set(json!("yuki"), &inventory["configRevision"]),
    )
    .await;
    let child = b.home.join("child");
    std::fs::create_dir(&child).unwrap();
    let connect = async |adapter: &str, id: Option<&str>| {
        let mut hello = scoped("mcp");
        hello["params"]["client"]["adapterId"] = json!(adapter);
        hello["params"]["projectPath"] = json!(child);
        hello["params"]["memoryAccess"] = json!(MemoryAccess {
            read_scopes: vec!["work".into()],
            ..Default::default()
        });
        if let Some(id) = id {
            hello["params"]["personaSelection"] = json!({"mode":"explicit","personaId":id});
        }
        let mut connection = device.connect().await.unwrap();
        let reply = connection.request(hello).await.unwrap();
        (connection, reply)
    };
    let notes = async |conn: &mut WorkerConnection| {
        call(conn, "session.get", json!({})).await["writeScopes"].take()
    };
    let dirs = DirectoryStore::for_home(&b.home).unwrap();
    let revision = dirs
        .upsert(None, &child, false, &MemoryAccess::default())
        .unwrap();
    let (mut stopped, _) = connect("codex", None).await;
    dirs.upsert(Some(&revision), &child, true, &MemoryAccess::default())
        .unwrap();
    assert_eq!(notes(&mut stopped).await, json!([]));
    let (mut pinned, _) = connect("codex", None).await;
    let (mut tools, _) = connect(crate::host::TOOL_ADAPTER, None).await;
    let (mut explicit, _) = connect("codex", Some("yuki")).await;
    let (mut generic, _) = connect("personal:directory", None).await;
    let yuki = notes(&mut explicit).await;
    assert!(yuki[0]["id"].is_string());
    assert_eq!(notes(&mut pinned).await, yuki);
    assert_eq!(notes(&mut tools).await, yuki);
    assert_eq!(notes(&mut generic).await, json!([]));
    let ask = async |key: &str| {
        client
            .persona_context(query(
                store.clone(),
                &child,
                &key.repeat(64),
                &"d".repeat(64),
                "private",
                deadline(),
            ))
            .await
    };
    let (context, _) = ask("a").await.unwrap().unwrap();
    assert!(context.contains("Respond as yuki."), "{context}");
    let off = call(
        &mut admin,
        select,
        set(Value::Null, &saved["configRevision"]),
    )
    .await;
    let (mut disabled, _) = connect("codex", None).await;
    assert_eq!(notes(&mut pinned).await, yuki);
    assert_eq!(notes(&mut disabled).await, json!([]));
    let (mut override_off, _) = connect("codex", Some("yuki")).await;
    assert_eq!(notes(&mut override_off).await, yuki);
    assert!(store.policy().unwrap().persona_generation.is_some());
    client.context.lock().await.stream = None;
    assert!(ask("b").await.unwrap().is_none());
    assert!(client.context.lock().await.stream.is_none());
    let saved = call(
        &mut admin,
        select,
        set(json!("yuki"), &off["configRevision"]),
    )
    .await;
    std::fs::remove_dir_all(a.root.join("personas/yuki")).unwrap();
    assert_eq!(ask("c").await.unwrap_err().code, "NOT_FOUND");
    let (mut missing, reply) = connect("codex", None).await;
    assert!(!reply.closed, "{}", reply.value);
    let session = call(&mut missing, "session.get", json!({})).await;
    assert_eq!(session["readScopes"].as_array().unwrap().len(), 1);
    assert_eq!(session["readScopes"][0]["name"], "work");
    assert_eq!(session["writeScopes"], json!([]));
    assert!(session.get("personaConversation").is_none());
    let (_, explicit) = connect("codex", Some("yuki")).await;
    assert!(explicit.closed);
    assert_eq!(explicit.value["error"]["data"]["code"], "NOT_FOUND");
    server.shutdown().await.unwrap();
    let (_, unavailable) = connect("codex", None).await;
    assert!(!unavailable.closed, "{}", unavailable.value);
    assert_eq!(
        unavailable.value["result"]["capabilities"]["fts"],
        "unavailable"
    );
    let mut disconnected = open(&device, "global-admin").await;
    let change = set(json!("mira"), &saved["configRevision"]);
    let reply = disconnected.request(request(select, change)).await.unwrap();
    assert_eq!(reply.value["error"]["data"]["code"], "STORAGE_UNAVAILABLE");
    let off = call(
        &mut disconnected,
        select,
        set(Value::Null, &saved["configRevision"]),
    )
    .await;
    call(
        &mut disconnected,
        select,
        json!({"directory":b.home,"dryRun":false,
        "expectedConfigRevision":off["configRevision"]}),
    )
    .await;
    assert!(
        platform::persona::directory_selections(&b)
            .unwrap()
            .is_empty()
    );
    device.shutdown().await.unwrap();
}

#[test]
fn offline_missing_directory_persona_leaves_no_pending_turn() {
    let (_home, paths) = home();
    cached_selection(&paths);
    let online = Settings::read(&paths).unwrap().unwrap();
    Settings::replace(&paths, Some(&online.offline())).unwrap();
    let store = Store::for_home(&paths.home).unwrap();
    let mut config = platform::config::Config {
        persona_id: Some("mira".into()),
        ..Default::default()
    };
    let key = platform::directories::match_key(&paths.home).unwrap();
    config.persona_directories.insert(key, Some("yuki".into()));
    platform::config::save(&paths.root.join("config.json"), &config).unwrap();
    for kind in ["UserPromptSubmit", "Stop"] {
        let input = event(&paths, "missing", kind);
        let event = crate::hook::capture_event(crate::hook::Host::ClaudeCode, &input)
            .unwrap()
            .unwrap();
        assert!(matches!(
            store.stage_persona(&event).unwrap(),
            crate::capture::persona::Action::None
        ));
    }
    assert!(!store.has_pending_persona_turn("yuki").unwrap());
    assert!(!store.has_pending_persona_turn("mira").unwrap());
}

async fn refresh(client: &Client) {
    let (done, wait) = tokio::sync::oneshot::channel();
    client.refresh.get().unwrap().send(Some(done)).unwrap();
    timeout(HANDSHAKE, wait).await.unwrap().unwrap();
}

fn query(
    store: Arc<Store>,
    directory: &std::path::Path,
    key: &str,
    identity: &str,
    text: &str,
    deadline: Instant,
) -> crate::capture::remote_persona::Query {
    crate::capture::remote_persona::Query {
        store,
        directory: directory.into(),
        key: key.into(),
        identity: identity.into(),
        text: text.into(),
        deadline,
        selection: Default::default(),
    }
}

fn deadline() -> Instant {
    Instant::now() + crate::hook::PERSONA_CONTEXT_TIMEOUT
}

#[tokio::test]
async fn registered_context_tracks_policy_and_binds_tickets_to_one_generation() {
    let (_a, a) = home();
    let (_b, b) = home();
    let (_lease, registry) = registry_for(&a);
    let server = capture::embedded(&a, registry.clone());
    let client = terminal(&b, &server, &registry);
    let store = Arc::new(Store::for_home(&b.home).unwrap());
    let queue = start_capture(&b, client.clone()).unwrap();
    refresh(&client).await;
    let turn = "a".repeat(64);
    let identity = "b".repeat(64);
    let ask = |key| {
        client.persona_context(query(
            store.clone(),
            &b.home,
            key,
            &identity,
            "private query",
            deadline(),
        ))
    };
    assert!(ask(&turn).await.unwrap().is_none());
    assert!(client.context.lock().await.stream.is_none());
    let mut admin = personas(&server).await;
    refresh(&client).await;
    let generation = store.policy().unwrap().persona_generation.unwrap();
    // The real Hook path stays closed while only the Worker protocol is available.
    let input = json!({"cwd":b.home,"session_id":"chat","turn_id":"turn",
        "hook_event_name":"UserPromptSubmit","prompt":"question"});
    let event = crate::hook::capture_event(crate::hook::Host::ClaudeCode, &input)
        .unwrap()
        .unwrap();
    assert!(matches!(
        store.stage_persona(&event).unwrap(),
        crate::capture::persona::Action::None
    ));
    let dirs = DirectoryStore::for_home(&b.home).unwrap();
    let rev = dirs
        .upsert(None, &b.home, false, &MemoryAccess::default())
        .unwrap();
    assert!(ask(&turn).await.unwrap().is_none());
    assert!(client.context.lock().await.stream.is_none());
    dirs.upsert(Some(&rev), &b.home, true, &MemoryAccess::default())
        .unwrap();
    let (text, ticket) = ask(&turn).await.unwrap().unwrap();
    assert!(text.contains("Respond as mira."), "{text}");
    assert_eq!(ask(&turn).await.unwrap().unwrap().1, ticket);
    let db = rusqlite::Connection::open(a.root.join("capture/persona-links.v1.sqlite")).unwrap();
    let count = || {
        db.query_row("SELECT count(*) FROM remote_turns", [], |r| {
            r.get::<_, i64>(0)
        })
        .unwrap()
    };
    assert_eq!(count(), 1);
    let (key, session) = db.query_row(
        "SELECT turn,session FROM remote_turns WHERE persona_id='mira' AND ticket=? AND generation=?",
        (ticket.to_string(),generation.to_string()),
        |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?)),
    ).unwrap();
    assert_ne!(key, turn);
    assert_eq!(session.len(), 40);
    assert!(!a.root.join("capture/persona/pending").exists());
    assert!(!b.root.join("personas").exists());
    assert!(!b.database.exists());
    select(&mut admin, Some("yuki")).await;
    let next = "c".repeat(64);
    assert!(ask(&next).await.unwrap().is_none());
    assert_ne!(store.policy().unwrap().persona_generation, Some(generation));
    assert_eq!(count(), 1);
    // The stale response must wake policy refresh before its 30 s interval.
    capture::wait(|| store.policy().unwrap().persona_generation.is_some()).await;
    assert!(ask(&turn).await.unwrap().is_none());
    assert!(
        ask(&next)
            .await
            .unwrap()
            .unwrap()
            .0
            .contains("Respond as yuki.")
    );
    select(&mut admin, None).await;
    assert!(ask(&"d".repeat(64)).await.unwrap().is_none());
    assert_eq!(count(), 2);
    assert!(store.policy().unwrap().persona_generation.is_none());
    let log = capture::create_log(&server).await;
    platform::config::select_persona(&a, Some("missing"));
    refresh(&client).await;
    let policy = store.policy().unwrap();
    assert_eq!(policy.scopes[0].scope.id.to_string(), log);
    assert!(policy.scopes[0].allow_capture && policy.persona_generation.is_none());
    drop(queue);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn relay_explicit_cache_rejects_replaced_and_missing_personas_without_invalidating_policy() {
    use memnive_protocol::access::PersonaSelection;
    let (_a, a) = home();
    let (_b, b) = home();
    let (_lease, registry) = registry_for(&a);
    let server = capture::embedded(&a, registry.clone());
    let mut admin = personas(&server).await;
    let client = terminal(&b, &server, &registry);
    let store = Arc::new(Store::for_home(&b.home).unwrap());
    let queue = start_capture(&b, client.clone()).unwrap();
    refresh(&client).await;
    drop(queue);
    let default = store.policy().unwrap().persona_generation.unwrap();
    let ask = async |turn: &str| {
        let mut request = query(
            store.clone(),
            &b.home,
            &turn.repeat(64),
            &"f".repeat(64),
            "question",
            deadline(),
        );
        request.selection = PersonaSelection::Explicit("yuki".into());
        client.persona_context(request).await
    };
    let (_, ticket) = ask("a").await.unwrap().unwrap();
    let dir = a.root.join("personas/yuki");
    std::fs::remove_dir_all(&dir).unwrap();
    let seed = json!({"name":"yuki","profile":"Replacement","beliefs":[]});
    call(
        &mut admin,
        "admin.persona.create",
        json!({
            "personaId":"yuki","dryRun":false,"seedJson":seed.to_string()
        }),
    )
    .await;
    // The cached generation is checked before context is disclosed. Only a new
    // attempt may initialize the replacement's notes and obtain its own ticket.
    assert!(ask("b").await.unwrap().is_none());
    let (context, next) = ask("c").await.unwrap().unwrap();
    assert!(context.contains("Replacement"), "{context}");
    assert_ne!(ticket, next);
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(ask("d").await.unwrap_err().code, "NOT_FOUND");
    assert_eq!(store.policy().unwrap().persona_generation, Some(default));
    let mut wire = capture::capture_wire(&server, &registry, &b).await;
    frames(&mut *wire, &"a".repeat(64), &ticket.to_string(), 100).await;
    assert!(matches!(
        read(&mut *wire, 4096).await.unwrap(),
        CaptureReply::TargetGone
    ));
    assert_eq!(traces(&a, "mira"), 0);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn context_uses_one_exchange_and_never_reuses_an_interrupted_stream() {
    let (_a, a) = home();
    let (_b, b) = home();
    let (_lease, registry) = registry_for(&a);
    let server = capture::embedded(&a, registry.clone());
    let _admin = personas(&server).await;
    let client = terminal(&b, &server, &registry);
    let store = Arc::new(Store::for_home(&b.home).unwrap());
    let queue = start_capture(&b, client.clone()).unwrap();
    refresh(&client).await;
    let generation = store.policy().unwrap().persona_generation.unwrap();
    let turn = "a".repeat(64);
    let identity = "b".repeat(64);
    let masked = format!("head{}tail", "🌱".repeat(4096));
    let ask = |until| {
        client.persona_context(query(
            store.clone(),
            &b.home,
            &turn,
            &identity,
            &masked,
            until,
        ))
    };
    // Replace the authenticated socket with a peer that inspects each frame.
    let (wire, mut peer) = tokio::io::duplex(16384);
    client.context.lock().await.stream = Some(Box::new(wire));
    let ticket = Uuid::new_v4();
    let respond = async {
        for _ in 0..2 {
            let CaptureRequest::PersonaContext {
                query,
                budget_ms,
                generation: sent,
                ..
            } = read(&mut peer, 16384).await.unwrap()
            else {
                panic!("extra round trip")
            };
            assert_eq!(sent, generation.to_string());
            assert!((1..=1250).contains(&budget_ms));
            assert!(
                query.starts_with("head")
                    && query.ends_with("tail")
                    && query.encode_utf16().count() <= 2048
            );
            send(
                &mut peer,
                &CaptureReply::PersonaContext {
                    context: "first".into(),
                    ticket: ticket.to_string(),
                },
            )
            .await
            .unwrap();
        }
        let _: CaptureRequest = read(&mut peer, 16384).await.unwrap();
        drop(peer);
    };
    let request = async {
        for _ in 0..2 {
            assert_eq!(
                ask(deadline()).await.unwrap(),
                Some(("first".into(), ticket))
            );
        }
        assert!(ask(deadline()).await.is_err());
    };
    tokio::join!(request, respond);
    assert!(client.context.lock().await.stream.is_none());
    let (wire, mut peer) = tokio::io::duplex(16384);
    client.context.lock().await.stream = Some(Box::new(wire));
    let until = Instant::now() + Duration::from_millis(200);
    assert!(ask(until).await.is_err());
    let _: CaptureRequest = read(&mut peer, 16384).await.unwrap();
    assert!(
        send(
            &mut peer,
            &CaptureReply::PersonaContext {
                context: "late".into(),
                ticket: ticket.to_string()
            }
        )
        .await
        .is_err()
    );
    assert!(client.context.lock().await.stream.is_none());
    // The terminal must leave room for its own nudge, even with an older server.
    let (wire, mut peer) = tokio::io::duplex(16384);
    client.context.lock().await.stream = Some(Box::new(wire));
    let limit = crate::hook::persona_context_limit();
    let full = format!("🌌{}", "x".repeat(limit - 2));
    let respond = async {
        for context in [full.clone(), format!("{full}x")] {
            let _: CaptureRequest = read(&mut peer, 16384).await.unwrap();
            send(
                &mut peer,
                &CaptureReply::PersonaContext {
                    context,
                    ticket: ticket.to_string(),
                },
            )
            .await
            .unwrap();
        }
    };
    let request = async {
        assert_eq!(ask(deadline()).await.unwrap(), Some((full.clone(), ticket)));
        assert!(ask(deadline()).await.is_err());
    };
    tokio::join!(request, respond);
    let locked = client.context.lock().await;
    assert!(
        ask(Instant::now() + Duration::from_millis(10))
            .await
            .is_err()
    );
    drop(locked);
    let (text, new_ticket) = ask(deadline()).await.unwrap().unwrap();
    assert!(text.contains("Respond as mira."));
    assert_ne!(new_ticket, ticket);
    drop(queue);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn expired_or_revoked_context_cannot_issue_a_ticket_and_registrations_are_isolated() {
    use crate::worker::Command;
    let (_a, a) = home();
    let (_b, b) = home();
    let (_c, c) = home();
    let (_lease, registry) = registry_for(&a);
    let server = capture::embedded(&a, registry.clone());
    let mut admin = personas(&server).await;
    let first = terminal(&b, &server, &registry);
    let second = terminal(&c, &server, &registry);
    let store = Arc::new(Store::for_home(&b.home).unwrap());
    let queue = start_capture(&b, first.clone()).unwrap();
    refresh(&first).await;
    let generation = store.policy().unwrap().persona_generation.unwrap();
    let registration = first.upstream.registration_id.clone();
    let peer = WorkerPeer {
        revoked: registry
            .authenticate(&registration, &first.upstream.token, &first.environment)
            .unwrap(),
        registration: registration.clone(),
        environment: first.environment.clone(),
    };
    let turn = "a".repeat(64);
    let identity = "b".repeat(64);
    let frame = CaptureRequest::PersonaContext {
        persona_id: None,
        turn: turn.clone(),
        identity: identity.clone(),
        generation: generation.to_string(),
        query: "question".into(),
        budget_ms: u64::MAX,
    };
    let (reply, wait) = tokio::sync::oneshot::channel();
    server
        .client
        .send(Command::Capture {
            received: Instant::now() - Duration::from_secs(2),
            _permit: server.client.permit().await.unwrap(),
            peer: Box::new(peer),
            request: Box::new(frame),
            answer: None,
            reply,
        })
        .unwrap();
    assert!(matches!(
        wait.await.unwrap().unwrap(),
        CaptureReply::NoContext
    ));
    let path = a.root.join("capture/persona-links.v1.sqlite");
    assert!(!path.exists());
    let (_, ticket) = first
        .persona_context(query(
            store.clone(),
            &b.home,
            &turn,
            &identity,
            "question",
            deadline(),
        ))
        .await
        .unwrap()
        .unwrap();
    let other = Arc::new(Store::for_home(&c.home).unwrap());
    let second_queue = start_capture(&c, second.clone()).unwrap();
    refresh(&second).await;
    let (_, other_ticket) = second
        .persona_context(query(
            other,
            &c.home,
            &turn,
            &identity,
            "question",
            deadline(),
        ))
        .await
        .unwrap()
        .unwrap();
    assert_ne!(ticket, other_ticket);
    call(
        &mut admin,
        "admin.remote.revoke",
        json!({"registrationId":registration}),
    )
    .await;
    let denied = first
        .persona_context(query(
            store,
            &b.home,
            &"c".repeat(64),
            &identity,
            "question",
            deadline(),
        ))
        .await;
    assert!(!matches!(denied, Ok(Some(_))));
    let db = rusqlite::Connection::open(path).unwrap();
    let counts = db
        .query_row(
            "SELECT count(*), count(DISTINCT session) FROM remote_turns",
            [],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
        )
        .unwrap();
    assert_eq!(counts, (2, 2));
    drop((queue, second_queue));
    server.shutdown().await.unwrap();
}

fn traces(paths: &PlatformPaths, id: &str) -> i64 {
    rusqlite::Connection::open(paths.root.join("personas").join(id).join("persona.db"))
        .unwrap()
        .query_row("SELECT count(*) FROM experience_trace", [], |r| r.get(0))
        .unwrap()
}

async fn policy_generation(wire: &mut dyn Stream) -> String {
    send(wire, &CaptureRequest::Policy).await.unwrap();
    let CaptureReply::Policy {
        persona_generation: Some(generation),
        ..
    } = read(wire, 4096).await.unwrap()
    else {
        panic!("policy")
    };
    generation
}

async fn context_request(wire: &mut dyn Stream, turn: &str, generation: String) -> CaptureReply {
    send(
        wire,
        &CaptureRequest::PersonaContext {
            persona_id: None,
            turn: turn.into(),
            identity: "f".repeat(64),
            generation,
            query: "question".into(),
            budget_ms: 1250,
        },
    )
    .await
    .unwrap();
    read(wire, 65536).await.unwrap()
}

async fn issue(wire: &mut dyn Stream, turn: &str) -> String {
    let generation = policy_generation(wire).await;
    let CaptureReply::PersonaContext { ticket, .. } = context_request(wire, turn, generation).await
    else {
        panic!("context")
    };
    ticket
}

async fn frames(wire: &mut dyn Stream, turn: &str, ticket: &str, at: i64) {
    send(
        wire,
        &CaptureRequest::PersonaPrompt {
            turn: turn.into(),
            ticket: ticket.into(),
            text: "question".into(),
            occurred_at: at,
        },
    )
    .await
    .unwrap();
    send(
        wire,
        &CaptureRequest::PersonaReply {
            turn: turn.into(),
            text: "answer".into(),
            occurred_at: at + 1,
        },
    )
    .await
    .unwrap();
}

async fn cancel(wire: &mut dyn Stream, turn: &str) {
    send(wire, &CaptureRequest::PersonaCancel { turn: turn.into() })
        .await
        .unwrap();
    assert!(matches!(
        read(wire, 4096).await.unwrap(),
        CaptureReply::Forgotten
    ));
}

#[tokio::test]
async fn restore_epoch_invalidates_tickets_but_preserves_turns_for_cancel() {
    let (_a, a) = home();
    let (_b, b) = home();
    let (_lease, registry) = registry_for(&a);
    let server = capture::embedded(&a, registry.clone());
    let _admin = personas(&server).await;
    capture::register(&b, &registry);
    let mut wire = capture::capture_wire(&server, &registry, &b).await;
    let wire = &mut *wire;
    let turn = "a".repeat(64);
    let original = policy_generation(wire).await;
    let first = issue(wire, &turn).await;
    frames(wire, &turn, &first, 100).await;
    assert!(matches!(
        read(wire, 4096).await.unwrap(),
        CaptureReply::PersonaStored
    ));
    let links = a.root.join("capture/persona-links.v1.sqlite");
    let snapshot = std::fs::read(&links).unwrap();
    let mut generation = original.clone();
    let mut ticket = first.clone();
    for _ in 0..2 {
        // The same snapshot restores the original ticket and the same Notes Scope.
        std::fs::write(&links, &snapshot).unwrap();
        crate::worker::advance_restore_epoch(&a).unwrap();
        let next = policy_generation(wire).await;
        assert_ne!(next, original);
        assert_ne!(next, generation);
        send(
            wire,
            &CaptureRequest::PersonaGeneration {
                persona_id: "mira".into(),
            },
        )
        .await
        .unwrap();
        assert!(matches!(read(wire, 4096).await.unwrap(),
            CaptureReply::PersonaGeneration { generation } if generation == next));
        assert!(matches!(
            context_request(wire, &turn, generation).await,
            CaptureReply::StaleGeneration
        ));
        frames(wire, &turn, &first, 100).await;
        assert!(matches!(
            read(wire, 4096).await.unwrap(),
            CaptureReply::TargetGone
        ));
        let fresh = issue(wire, &turn).await;
        assert_ne!(fresh, first);
        assert_ne!(fresh, ticket);
        assert_eq!(issue(wire, &turn).await, fresh);
        frames(wire, &turn, &ticket, 100).await;
        assert!(matches!(
            read(wire, 4096).await.unwrap(),
            CaptureReply::TargetGone
        ));
        frames(wire, &turn, &fresh, 100).await;
        assert!(matches!(
            read(wire, 4096).await.unwrap(),
            CaptureReply::PersonaStored
        ));
        assert_eq!(traces(&a, "mira"), 1);
        generation = next;
        ticket = fresh;
    }
    // Cancel carries only the original turn identifier, even after ticket expiry.
    std::fs::write(&links, snapshot).unwrap();
    cancel(wire, &turn).await;
    assert_eq!(traces(&a, "mira"), 0);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn replay_after_restore_keeps_the_receipt_without_relinking_a_missing_input() {
    let (_a, a) = home();
    let (_b, b) = home();
    let (_lease, registry) = registry_for(&a);
    let server = capture::embedded(&a, registry.clone());
    let admin = personas(&server).await;
    capture::create_log(&server).await;
    capture::register(&b, &registry);
    let mut wire = capture::capture_wire(&server, &registry, &b).await;
    let turn = "a".repeat(64);
    let ticket = issue(&mut *wire, &turn).await;
    send(&mut *wire, &CaptureRequest::Policy).await.unwrap();
    let CaptureReply::Policy { mut scopes, .. } = read(&mut *wire, 4096).await.unwrap() else {
        panic!("policy")
    };
    let scope = scopes.remove(0);
    let links = a.root.join("capture/persona-links.v1.sqlite");
    let snapshot = std::fs::read(&links).unwrap();
    let save = CaptureRequest::Save {
        persona_turn: Some(turn.clone()),
        delivery: "b".repeat(64),
        scope: scope.id.clone(),
        epoch: scope.epoch,
        identity: "f".repeat(64),
        event: "event".into(),
        index: 0,
        speaker: "user".into(),
        content: "question".into(),
        source: "codex".into(),
        occurred_at: chrono::Utc::now().timestamp_millis(),
        time_zone: "UTC".into(),
    };
    send(&mut *wire, &save).await.unwrap();
    let CaptureReply::Stored { id } = read(&mut *wire, 4096).await.unwrap() else {
        panic!("save")
    };
    drop((wire, admin));
    server.shutdown().await.unwrap();
    // Simulate the state before Save, retaining the Worker's delivery receipt.
    let core = memnive_core::Core::open(&a.database).unwrap();
    assert_eq!(
        core.clear_scope(scope.id.parse().unwrap(), &memnive_core::Cancel::new())
            .unwrap(),
        1
    );
    drop(core);
    std::fs::write(&links, snapshot).unwrap();
    crate::worker::advance_restore_epoch(&a).unwrap();
    let server = capture::embedded(&a, registry.clone());
    let mut wire = capture::capture_wire(&server, &registry, &b).await;
    frames(&mut *wire, &turn, &ticket, 100).await;
    assert!(matches!(
        read(&mut *wire, 4096).await.unwrap(),
        CaptureReply::TargetGone
    ));
    assert_eq!(traces(&a, "mira"), 0);
    let fresh = issue(&mut *wire, &turn).await;
    send(&mut *wire, &save).await.unwrap();
    assert!(
        matches!(read(&mut *wire, 4096).await.unwrap(), CaptureReply::Stored { id: saved } if saved == id)
    );
    let db = rusqlite::Connection::open(&links).unwrap();
    assert_eq!(
        db.query_row("SELECT count(*) FROM originals", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
    frames(&mut *wire, &turn, &fresh, 100).await;
    assert!(matches!(
        read(&mut *wire, 4096).await.unwrap(),
        CaptureReply::PersonaStored
    ));
    assert_eq!(traces(&a, "mira"), 1);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn remote_pairs_survive_partial_frames_lost_ack_and_restart_in_reverse_order() {
    let (_a, a) = home();
    let (_b, b) = home();
    let (_c, c) = home();
    let (_lease, registry) = registry_for(&a);
    let server = capture::embedded(&a, registry.clone());
    let mut admin = personas(&server).await;
    capture::register(&b, &registry);
    capture::register(&c, &registry);
    let mut wire = capture::capture_wire(&server, &registry, &b).await;
    let first = "a".repeat(64);
    let last = "b".repeat(64);
    let one = issue(&mut *wire, &first).await;
    let two = issue(&mut *wire, &last).await;
    let mut foreign = capture::capture_wire(&server, &registry, &c).await;
    let foreign_ticket = issue(&mut *foreign, &first).await;
    frames(&mut *wire, &first, &foreign_ticket, 100).await;
    assert!(matches!(
        read(&mut *wire, 4096).await.unwrap(),
        CaptureReply::Invalid
    ));
    let partial = CaptureRequest::PersonaPrompt {
        turn: first.clone(),
        ticket: one.clone(),
        text: "partial".into(),
        occurred_at: 1,
    };
    send(&mut *wire, &partial).await.unwrap();
    drop(wire);
    let mut wire = capture::capture_wire(&server, &registry, &b).await;
    send(&mut *wire, &partial).await.unwrap();
    send(
        &mut *wire,
        &CaptureRequest::PersonaReply {
            turn: last.clone(),
            text: "wrong".into(),
            occurred_at: 2,
        },
    )
    .await
    .unwrap();
    assert!(read::<CaptureReply>(&mut *wire, 4096).await.is_err());
    assert_eq!(traces(&a, "mira"), 0);
    assert!(!a.root.join("capture/persona/pending").exists());
    select(&mut admin, Some("yuki")).await;
    let mut wire = capture::capture_wire(&server, &registry, &b).await;
    frames(&mut *wire, &last, &two, 200).await;
    capture::wait(|| traces(&a, "mira") == 1).await;
    // Let the server commit, then abandon its response.
    drop((wire, foreign, admin));
    server.shutdown().await.unwrap();
    let server = capture::embedded(&a, registry.clone());
    let mut wire = capture::capture_wire(&server, &registry, &b).await;
    let mut admin = open(&server, "global-admin").await;
    select(&mut admin, None).await;
    for (key, ticket, at) in [(&last, &two, 200), (&first, &one, 100), (&first, &one, 100)] {
        frames(&mut *wire, key, ticket, at).await;
        assert!(matches!(
            read(&mut *wire, 4096).await.unwrap(),
            CaptureReply::PersonaStored
        ));
    }
    let db = rusqlite::Connection::open(a.root.join("personas/mira/persona.db")).unwrap();
    let turns = db
        .prepare("SELECT completed_at,context_supplied FROM shared_turn ORDER BY turn_id")
        .unwrap()
        .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, bool>(1)?)))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(turns, [(201, true), (101, true)]);
    assert_eq!(traces(&a, "yuki"), 0);
    let mut foreign = capture::capture_wire(&server, &registry, &c).await;
    cancel(&mut *foreign, &first).await;
    assert_eq!(traces(&a, "mira"), 2);
    frames(&mut *foreign, &first, &foreign_ticket, 100).await;
    assert!(matches!(
        read(&mut *foreign, 4096).await.unwrap(),
        CaptureReply::Forgotten
    ));
    cancel(&mut *wire, &first).await;
    cancel(&mut *wire, &first).await;
    frames(&mut *wire, &first, &one, 100).await;
    assert!(matches!(
        read(&mut *wire, 4096).await.unwrap(),
        CaptureReply::Forgotten
    ));
    assert_eq!(traces(&a, "mira"), 1);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn remote_pairs_retry_after_sdk_commit_and_reject_deleted_or_recreated_targets() {
    let (_a, a) = home();
    let (_b, b) = home();
    let (_lease, registry) = registry_for(&a);
    let server = capture::embedded(&a, registry.clone());
    let mut admin = personas(&server).await;
    capture::register(&b, &registry);
    let mut wire = capture::capture_wire(&server, &registry, &b).await;
    let first = "a".repeat(64);
    let second = "b".repeat(64);
    let third = "c".repeat(64);
    let one = issue(&mut *wire, &first).await;
    let two = issue(&mut *wire, &second).await;
    let three = issue(&mut *wire, &third).await;
    select(&mut admin, None).await;
    let db = rusqlite::Connection::open(a.root.join("capture/persona-links.v1.sqlite")).unwrap();
    db.execute_batch("CREATE TRIGGER fail BEFORE INSERT ON committed BEGIN SELECT RAISE(FAIL,'index unavailable'); END;").unwrap();
    frames(&mut *wire, &first, &one, 100).await;
    assert!(read::<CaptureReply>(&mut *wire, 4096).await.is_err());
    assert_eq!(traces(&a, "mira"), 1);
    drop((wire, admin));
    server.shutdown().await.unwrap();
    db.execute_batch("DROP TRIGGER fail").unwrap();
    let server = capture::embedded(&a, registry.clone());
    let mut wire = capture::capture_wire(&server, &registry, &b).await;
    frames(&mut *wire, &first, &one, 100).await;
    assert!(matches!(
        read(&mut *wire, 4096).await.unwrap(),
        CaptureReply::PersonaStored
    ));
    assert_eq!(traces(&a, "mira"), 1);
    std::fs::remove_dir_all(a.root.join("personas/mira")).unwrap();
    frames(&mut *wire, &second, &two, 200).await;
    assert!(matches!(
        read(&mut *wire, 4096).await.unwrap(),
        CaptureReply::TargetGone
    ));
    let mut admin = open(&server, "global-admin").await;
    let seed = json!({"name":"mira","profile":"Replacement","beliefs":[]});
    call(
        &mut admin,
        "admin.persona.create",
        json!({"personaId":"mira","dryRun":false,"seedJson":seed.to_string()}),
    )
    .await;
    select(&mut admin, Some("mira")).await;
    frames(&mut *wire, &third, &three, 300).await;
    assert!(matches!(
        read(&mut *wire, 4096).await.unwrap(),
        CaptureReply::TargetGone
    ));
    assert_eq!(traces(&a, "mira"), 0);
    server.shutdown().await.unwrap();
}

fn event(paths: &PlatformPaths, turn: &str, kind: &str) -> Value {
    json!({"cwd":paths.home,"session_id":"chat","turn_id":turn,"hook_event_name":kind,
        "prompt":"private question","last_assistant_message":"private answer"})
}

fn stage_prompt(
    paths: &PlatformPaths,
    store: &Store,
    turn: &str,
) -> crate::capture::remote_persona::RemotePrompt {
    let input = event(paths, turn, "UserPromptSubmit");
    let event = crate::hook::capture_event(crate::hook::Host::ClaudeCode, &input)
        .unwrap()
        .unwrap();
    store.begin_remote_prompt(&event).unwrap().unwrap()
}

fn stop(paths: &PlatformPaths, store: &Store, turn: &str) -> bool {
    let input = event(paths, turn, "Stop");
    let event = crate::hook::capture_event(crate::hook::Host::ClaudeCode, &input)
        .unwrap()
        .unwrap();
    store.stage_remote_stop(&event).unwrap()
}

#[tokio::test]
async fn terminal_holds_and_drains_staged_agy_reply_at_deadline() {
    use crate::hook::{Host, capture_event};
    let (_a, a) = home();
    let (_b, b) = home();
    let (_lease, registry) = registry_for(&a);
    let server = capture::embedded(&a, registry.clone());
    let _admin = personas(&server).await;
    let client = terminal(&b, &server, &registry);
    let store = Arc::new(Store::for_home(&b.home).unwrap());
    let queue = start_capture(&b, client.clone()).unwrap();
    refresh(&client).await;
    let input = event(&b, "resumed", "UserPromptSubmit");
    let mut prompt = capture_event(Host::ClaudeCode, &input).unwrap().unwrap();
    prompt.direct_host = Some(Host::Agy);
    let request = store.begin_remote_prompt(&prompt).unwrap().unwrap();
    let key = request.key.clone();
    let (_, ticket) = client
        .persona_context(query(
            store.clone(),
            &b.home,
            &key,
            &request.identity,
            request.masked(),
            deadline(),
        ))
        .await
        .unwrap()
        .unwrap();
    assert!(store.finish_remote_context(request, Some(ticket)).unwrap());
    let input = event(&b, "resumed", "Stop");
    let mut stop = capture_event(Host::ClaudeCode, &input).unwrap().unwrap();
    stop.direct_host = Some(Host::Agy);
    assert!(store.stage_remote_stop(&stop).unwrap());
    // Two refreshes fence a full pass through the outbox.
    refresh(&client).await;
    refresh(&client).await;
    assert!(queue.waiting());
    assert_eq!(traces(&a, "mira"), 0);
    let at = chrono::Utc::now().timestamp_millis() + 350;
    store.set_test_delivery_time(&key, at);
    capture::wait(|| traces(&a, "mira") == 1).await;
    assert!(chrono::Utc::now().timestamp_millis() >= at);
    drop(queue);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn terminal_drains_confirmed_pairs_after_restart_and_cancels_without_work() {
    use crate::capture::Content;
    let (_a, a) = home();
    let (_b, b) = home();
    let (_lease, registry) = registry_for(&a);
    let server = capture::embedded(&a, registry.clone());
    let _admin = personas(&server).await;
    capture::create_log(&server).await;
    let access = capture::configure(&b);
    let client = terminal(&b, &server, &registry);
    let store = Arc::new(Store::for_home(&b.home).unwrap());
    let queue = start_capture(&b, client.clone()).unwrap();
    refresh(&client).await;
    let failed = stage_prompt(&b, &store, "failed");
    assert!(!store.finish_remote_context(failed, None).unwrap());
    assert!(!stop(&b, &store, "failed"));
    let pending = stage_prompt(&b, &store, "with-work");
    let key = pending.key.clone();
    let path = b.root.join(format!(
        "capture-{}/persona/pending/{key}.json",
        client.upstream.registration_id
    ));
    assert!(
        !std::fs::read_to_string(&path)
            .unwrap()
            .contains("private question")
    );
    assert_eq!(
        capture::queue(
            &b,
            &access,
            "with-work",
            Content::User {
                content: "private question".into()
            }
        )["status"],
        "queued"
    );
    let entry = store
        .next_with_pending(None, |_| {})
        .unwrap()
        .unwrap()
        .entry
        .unwrap()
        .unwrap();
    assert_eq!(entry.prepared.turn, key);
    assert_eq!(
        store
            .begin_delivery(
                &entry.prepared,
                "test",
                chrono::Utc::now().timestamp_millis()
            )
            .err()
            .unwrap()
            .kind(),
        std::io::ErrorKind::WouldBlock
    );
    let ask = |request: &crate::capture::remote_persona::RemotePrompt| {
        let key = request.key.clone();
        let identity = request.identity.clone();
        let text = request.masked().to_owned();
        let client = client.clone();
        let store = store.clone();
        let home = b.home.clone();
        async move {
            client
                .persona_context(query(store, &home, &key, &identity, &text, deadline()))
                .await
                .unwrap()
                .unwrap()
                .1
        }
    };
    let ticket = ask(&pending).await;
    assert!(store.finish_remote_context(pending, Some(ticket)).unwrap());
    capture::wait(|| !store.has_pending().unwrap()).await;
    let db = rusqlite::Connection::open(a.root.join("capture/persona-links.v1.sqlite")).unwrap();
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM originals JOIN remote_turns USING(turn) WHERE ticket=?",
            [ticket.to_string()],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
    let no_work = stage_prompt(&b, &store, "no-work");
    let ticket = ask(&no_work).await;
    assert!(store.finish_remote_context(no_work, Some(ticket)).unwrap());
    drop(queue);
    assert!(stop(&b, &store, "no-work"));
    assert!(stop(&b, &store, "no-work"));
    assert!(stop(&b, &store, "with-work"));
    assert!(!path.exists());
    assert_eq!(traces(&a, "mira"), 0);
    store.cleanup_old_turns(i64::MAX).unwrap();
    let queue = start_capture(&b, reconnect(&b, &server, &registry)).unwrap();
    capture::wait(|| store.next_remote_key(None).unwrap().is_none()).await;
    assert_eq!(traces(&a, "mira"), 2);
    assert!(!stop(&b, &store, "with-work"));
    drop(queue);
    // Both pairs have been acknowledged. The terminal no longer knows
    // whether either turn made it to the server after receipt retention.
    let receipts = path.parent().unwrap().with_file_name("receipts");
    assert!(receipts.join(format!("{key}.json")).exists());
    store.cleanup_old_turns(i64::MAX).unwrap();
    assert_eq!(std::fs::read_dir(receipts).unwrap().count(), 0);
    let online = Settings::read(&b).unwrap().unwrap();
    for (turn, offline, remaining) in [("no-work", false, 1), ("with-work", true, 0)] {
        if offline {
            Settings::replace(&b, Some(&online.offline())).unwrap();
        }
        capture::queue(&b, &MemoryAccess::default(), turn, Content::ForgetTurn);
        assert_eq!(store.pending_persona_forgets().unwrap(), 1);
        if offline {
            Settings::replace(&b, Some(&online)).unwrap();
        }
        let queue = start_capture(&b, reconnect(&b, &server, &registry)).unwrap();
        capture::wait(|| store.next_remote_key(None).unwrap().is_none()).await;
        assert_eq!(traces(&a, "mira"), remaining);
        drop(queue);
    }
    assert!(!b.root.join("personas").exists() && !b.database.exists());
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn terminal_honors_deadlines_retention_and_directory_stop_until_first_send() {
    use crate::capture::{Content, remote_persona::Delivery};
    let (_a, a) = home();
    let (_b, b) = home();
    let (_lease, registry) = registry_for(&a);
    let server = capture::embedded(&a, registry.clone());
    let _admin = personas(&server).await;
    let client = terminal(&b, &server, &registry);
    let store = Store::for_home(&b.home).unwrap();
    let queue = start_capture(&b, client.clone()).unwrap();
    refresh(&client).await;
    drop(queue);
    let registration = &client.upstream.registration_id;
    // A crashed Hook must release work at the deadline, and a late
    // confirmation cannot attach a persona after that first Save.
    let late = stage_prompt(&b, &store, "late");
    let input = event(&b, "late", "UserPromptSubmit");
    let record = crate::hook::capture_event(crate::hook::Host::ClaudeCode, &input)
        .unwrap()
        .unwrap()
        .into_record()
        .unwrap();
    let prepared = crate::capture::prepare(
        &MemoryKeyStore::for_home(&b.home).unwrap(),
        "directory",
        record.directory.as_str(),
        &record,
    )
    .unwrap();
    assert!(
        !store
            .begin_delivery(&prepared, "late", i64::MAX)
            .unwrap()
            .unwrap()
            .persona_bound
    );
    assert!(
        !store
            .finish_remote_context(late, Some(Uuid::new_v4()))
            .unwrap()
    );
    assert!(!stop(&b, &store, "late"));
    let first = stage_prompt(&b, &store, "one");
    let key = first.key.clone();
    let second = stage_prompt(&b, &store, "two");
    let other = second.key.clone();
    let prompt = stage_prompt(&b, &store, "expired");
    for request in [first, second, prompt] {
        assert!(
            store
                .finish_remote_context(request, Some(Uuid::new_v4()))
                .unwrap()
        );
    }
    assert!(stop(&b, &store, "one"));
    assert!(stop(&b, &store, "two"));
    store.cleanup_old_turns(i64::MAX).unwrap();
    assert!(!stop(&b, &store, "expired"));
    assert!(matches!(
        store.start_remote_delivery(&key, registration).unwrap(),
        Some(Delivery::Pair { started: true, .. })
    ));
    let dirs = DirectoryStore::for_home(&b.home).unwrap();
    dirs.upsert(None, &b.home, false, &MemoryAccess::default())
        .unwrap();
    assert!(
        store
            .start_remote_delivery(&other, registration)
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        store.start_remote_delivery(&key, registration).unwrap(),
        Some(Delivery::Pair { started: true, .. })
    ));
    capture::queue(&b, &MemoryAccess::default(), "one", Content::ForgetTurn);
    store.acknowledge_remote(&key, false).unwrap();
    store.cleanup_old_turns(i64::MAX).unwrap();
    assert!(matches!(
        store.start_remote_delivery(&key, registration).unwrap(),
        Some(Delivery::Cancel)
    ));
    store.acknowledge_remote(&key, true).unwrap();
    store.cleanup_old_turns(i64::MAX).unwrap();
    assert!(store.next_remote_key(None).unwrap().is_none());
    assert!(
        b.root
            .join(format!(
                "capture-{registration}/persona/forgotten/{key}.json"
            ))
            .exists()
    );
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn remote_cancellation_never_repairs_a_started_pair_into_another_generation() {
    let (_a, a) = home();
    let (_b, b) = home();
    let (_lease, registry) = registry_for(&a);
    let server = capture::embedded(&a, registry.clone());
    let _admin = personas(&server).await;
    capture::register(&b, &registry);
    let mut wire = capture::capture_wire(&server, &registry, &b).await;
    let key = "a".repeat(64);
    let ticket = issue(&mut *wire, &key).await;
    let db = rusqlite::Connection::open(a.root.join("personas/mira/persona.db")).unwrap();
    db.execute_batch("CREATE TRIGGER fail BEFORE INSERT ON shared_turn BEGIN SELECT RAISE(FAIL,'interrupted'); END;").unwrap();
    frames(&mut *wire, &key, &ticket, 100).await;
    assert!(read::<CaptureReply>(&mut *wire, 4096).await.is_err());
    assert_eq!(traces(&a, "mira"), 0);
    // Change the generation while recovery still has both signed messages.
    db.execute_batch(
        "DROP TRIGGER fail; DELETE FROM shared_material WHERE name='notes-memnive-user';",
    )
    .unwrap();
    let mut wire = capture::capture_wire(&server, &registry, &b).await;
    cancel(&mut *wire, &key).await;
    frames(&mut *wire, &key, &ticket, 100).await;
    assert!(matches!(
        read(&mut *wire, 4096).await.unwrap(),
        CaptureReply::Forgotten
    ));
    assert_eq!(
        db.query_row("SELECT count(*) FROM shared_turn", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert_eq!(
        std::fs::read_dir(a.root.join("capture/persona/pending"))
            .unwrap()
            .count(),
        0
    );
    assert_eq!(
        Store::for_home(&a.home)
            .unwrap()
            .pending_persona_forgets()
            .unwrap(),
        0
    );
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn relay_hook_resolves_signed_selections_and_forgets_only_the_ticketed_persona() {
    use crate::capture::Content;
    use memnive_protocol::access::PersonaSelection::{Disabled, Explicit, Inherit};
    let (_a, a) = home();
    let (_b, b) = home();
    let (_lease, registry) = registry_for(&a);
    let server = capture::embedded(&a, registry.clone());
    let mut admin = personas(&server).await;
    select(&mut admin, None).await;
    let client = terminal(&b, &server, &registry);
    let queue = start_capture(&b, client.clone()).unwrap();
    let device = capture::embedded_terminal(&b, client.clone());
    let store = Store::for_home(&b.home).unwrap();
    refresh(&client).await;
    let begin = |turn: &str, selection| {
        let input = event(&b, turn, "UserPromptSubmit");
        let event = crate::hook::capture_event(crate::hook::Host::ClaudeCode, &input)
            .unwrap()
            .unwrap();
        store
            .begin_remote_prompt_with_selection(&event, &selection)
            .unwrap()
    };
    let ask = async |turn: &str, selection| {
        let prompt = begin(turn, selection).unwrap();
        let mut hook = device.connect().await.unwrap();
        let mut hello = scoped("hook");
        hello["params"]["externalSessionId"] = json!("chat");
        hello["params"]["projectPath"] = json!(b.home);
        assert!(!hook.request(hello).await.unwrap().closed);
        let reply = hook
            .request(request("persona.context", prompt.input()))
            .await
            .unwrap()
            .value;
        let ticket = reply["result"]["value"]["ticket"]
            .as_str()
            .map(|s| s.parse().unwrap());
        assert_eq!(
            store.finish_remote_context(prompt, ticket).unwrap(),
            ticket.is_some()
        );
        reply
    };
    let explicit = || Explicit("yuki".into());
    assert!(begin("unselected", Inherit).is_none());
    let initial = ask("initial", explicit()).await;
    assert!(
        initial["result"]["value"]["context"]
            .as_str()
            .unwrap()
            .contains("Respond as yuki.")
    );
    assert!(store.policy().unwrap().persona_generation.is_none());
    select(&mut admin, Some("mira")).await;
    refresh(&client).await;
    let default = store.policy().unwrap().persona_generation.unwrap();
    assert!(begin("off", Disabled).is_none());
    let missing = ask("missing", Explicit("missing".into())).await;
    assert_eq!(missing["error"]["data"]["code"], "NOT_FOUND", "{missing}");
    assert!(!stop(&b, &store, "missing"));
    let (first, second) = tokio::join!(ask("first", Inherit), ask("second", explicit()));
    for (reply, id) in [(&first, "mira"), (&second, "yuki")] {
        assert!(
            reply["result"]["value"]["context"]
                .as_str()
                .unwrap()
                .contains(&format!("Respond as {id}.")),
            "{reply}"
        );
    }
    assert_eq!(store.policy().unwrap().persona_generation, Some(default));
    let db = rusqlite::Connection::open(a.root.join("capture/persona-links.v1.sqlite")).unwrap();
    let generation = |reply: &Value| {
        db.query_row(
            "SELECT generation FROM remote_turns WHERE ticket=?",
            [reply["result"]["value"]["ticket"].as_str().unwrap()],
            |row| row.get::<_, String>(0),
        )
        .unwrap()
    };
    assert_eq!(generation(&first), default.to_string());
    assert_eq!(generation(&initial), generation(&second));
    assert_ne!(generation(&first), generation(&second));
    select(&mut admin, None).await;
    for turn in ["second", "first"] {
        assert!(stop(&b, &store, turn));
    }
    capture::wait(|| traces(&a, "mira") == 1 && traces(&a, "yuki") == 1).await;
    capture::queue(&b, &MemoryAccess::default(), "second", Content::ForgetTurn);
    capture::wait(|| traces(&a, "yuki") == 0).await;
    assert_eq!(traces(&a, "mira"), 1);
    DirectoryStore::for_home(&b.home)
        .unwrap()
        .upsert(None, &b.home, false, &MemoryAccess::default())
        .unwrap();
    assert!(begin("stopped", explicit()).is_none());
    assert!(!b.root.join("personas").exists());
    drop(queue);
    device.shutdown().await.unwrap();
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn terminal_hook_ipc_binds_the_attempt_session_folder_and_ticket() {
    use crate::platform::persona::Reason;
    let (_a, a) = home();
    let (_b, b) = home();
    let (_lease, registry) = registry_for(&a);
    let server = capture::embedded(&a, registry.clone());
    let client = terminal(&b, &server, &registry);
    let queue = start_capture(&b, client.clone()).unwrap();
    let device = capture::embedded_terminal(&b, client.clone());
    let store = Store::for_home(&b.home).unwrap();
    refresh(&client).await;
    let begin = |name| {
        let input = event(&b, name, "UserPromptSubmit");
        store
            .begin_remote_prompt(
                &crate::hook::capture_event(crate::hook::Host::ClaudeCode, &input)
                    .unwrap()
                    .unwrap(),
            )
            .unwrap()
    };
    assert_eq!(
        store.server_conversation(&b.home).unwrap(),
        Some(Reason::Unselected)
    );
    assert!(begin("off").is_none());
    assert!(client.context.lock().await.stream.is_none());
    let _admin = personas(&server).await;
    refresh(&client).await;
    assert_eq!(
        store.server_conversation(&b.home).unwrap(),
        Some(Reason::Active)
    );
    let connect = async |session: &str, path: &std::path::Path| {
        let mut hook = device.connect().await.unwrap();
        let hello = request(
            "system.hello",
            json!({"protocolVersion":1,"connectionKind":"scoped","client":{"kind":"hook","adapterId":"personal:directory"},"externalSessionId":session,"projectPath":path,"memoryAccess":MemoryAccess::default()}),
        );
        let reply = hook.request(hello).await.unwrap();
        assert!(!reply.closed, "{}", reply.value);
        hook
    };
    let mut hook = connect("chat", &b.home).await;
    let mut wrong_session = connect("other", &b.home).await;
    let mut wrong_folder = connect("chat", &a.home).await;
    let prompt = begin("turn").unwrap();
    let mut wrong = prompt.input();
    wrong["remote"]["attempt"] = json!(Uuid::new_v4());
    for (conn, input) in [
        (&mut wrong_session, prompt.input()),
        (&mut wrong_folder, prompt.input()),
        (&mut hook, wrong),
    ] {
        assert_eq!(
            call(conn, "persona.context", input).await,
            json!({"context":null})
        );
    }
    assert!(client.context.lock().await.stream.is_none());
    let result = call(&mut hook, "persona.context", prompt.input()).await;
    assert!(
        result["context"]
            .as_str()
            .unwrap()
            .contains("Respond as mira."),
        "{result}"
    );
    assert!(
        store
            .finish_remote_context(
                prompt,
                Some(result["ticket"].as_str().unwrap().parse().unwrap())
            )
            .unwrap()
    );
    assert!(stop(&b, &store, "turn"));
    capture::wait(|| traces(&a, "mira") == 1).await;
    let dirs = DirectoryStore::for_home(&b.home).unwrap();
    dirs.upsert(None, &b.home, false, &MemoryAccess::default())
        .unwrap();
    assert!(begin("disabled").is_none());
    assert_eq!(
        store.server_conversation(&b.home).unwrap(),
        Some(Reason::Disabled)
    );
    assert!(!b.database.exists());
    drop(queue);
    device.shutdown().await.unwrap();
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn offline_preserves_remote_pairs_and_cancels_but_ends_incomplete_prompts() {
    use crate::capture::{Content, Pending};
    let (_a, a) = home();
    let (_b, b) = home();
    let (_lease, registry) = registry_for(&a);
    let server = capture::embedded(&a, registry.clone());
    let _admin = personas(&server).await;
    let client = terminal(&b, &server, &registry);
    let queue = start_capture(&b, client.clone()).unwrap();
    refresh(&client).await;
    drop(queue);
    let store = Arc::new(Store::for_home(&b.home).unwrap());
    for name in ["pair", "cancel", "offline-cancel", "unfinished"] {
        let prompt = stage_prompt(&b, &store, name);
        let (_, ticket) = client
            .persona_context(query(
                store.clone(),
                &b.home,
                &prompt.key,
                &prompt.identity,
                prompt.masked(),
                deadline(),
            ))
            .await
            .unwrap()
            .unwrap();
        assert!(store.finish_remote_context(prompt, Some(ticket)).unwrap());
        if name != "unfinished" {
            assert!(stop(&b, &store, name));
        }
    }
    let online = Settings::read(&b).unwrap().unwrap();
    let offline = online.offline();
    let snapshot = store.prepare_leave().unwrap();
    assert_eq!(
        snapshot.pending,
        Pending {
            captures: 3,
            forgets: 0
        }
    );
    assert!(store.next_remote_key(None).unwrap().is_none());
    capture::queue(&b, &MemoryAccess::default(), "cancel", Content::ForgetTurn);
    assert!(
        store
            .change_destination(&online, None, &snapshot, true)
            .is_err()
    );
    drop(snapshot);
    let snapshot = store.prepare_switch().unwrap();
    assert_eq!(
        snapshot.pending,
        Pending {
            captures: 2,
            forgets: 1
        }
    );
    assert_eq!(
        store
            .change_destination(&online, Some(&offline), &snapshot, false)
            .unwrap(),
        snapshot.pending
    );
    drop(snapshot);
    let local = Store::for_home(&b.home).unwrap();
    assert!(local.pending().unwrap().empty());
    capture::queue(
        &b,
        &MemoryAccess::default(),
        "offline-cancel",
        Content::ForgetTurn,
    );
    assert_eq!(
        store.pending().unwrap(),
        Pending {
            captures: 1,
            forgets: 2
        }
    );
    assert!(
        store
            .change_destination(&offline, None, &store.prepare_leave().unwrap(), false)
            .is_err()
    );
    local
        .change_destination(
            &offline,
            Some(&online),
            &local.prepare_switch().unwrap(),
            false,
        )
        .unwrap();
    assert!(!stop(&b, &store, "unfinished"));
    let queue = start_capture(&b, reconnect(&b, &server, &registry)).unwrap();
    capture::wait(|| store.pending().unwrap().empty()).await;
    assert_eq!(traces(&a, "mira"), 1);
    drop(queue);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn remote_cancels_do_not_retry_failed_intents_during_cooldown() {
    let (_a, a) = home();
    let (_b, b) = home();
    let (_lease, registry) = registry_for(&a);
    let server = capture::embedded(&a, registry.clone());
    let _admin = personas(&server).await;
    capture::register(&b, &registry);
    let mut wire = capture::capture_wire(&server, &registry, &b).await;
    let first = "a".repeat(64);
    let second = "b".repeat(64);
    for turn in [&first, &second] {
        let ticket = issue(&mut *wire, turn).await;
        frames(&mut *wire, turn, &ticket, 100).await;
        assert!(matches!(
            read(&mut *wire, 4096).await.unwrap(),
            CaptureReply::PersonaStored
        ));
    }
    let db = rusqlite::Connection::open(a.root.join("personas/mira/persona.db")).unwrap();
    db.execute_batch("CREATE TRIGGER interrupt BEFORE INSERT ON forgotten_input BEGIN SELECT RAISE(ABORT,'blocked'); END;").unwrap();
    cancel(&mut *wire, &first).await;
    let store = Store::for_home(&a.home).unwrap();
    let pending = store.unfinished_forgetting().unwrap();
    assert_eq!(pending.len(), 1);
    db.execute_batch("DROP TRIGGER interrupt").unwrap();
    // A duplicate cannot drive recovery. A different ticket must run immediately.
    cancel(&mut *wire, &first).await;
    assert_eq!(traces(&a, "mira"), 2);
    cancel(&mut *wire, &second).await;
    assert_eq!(traces(&a, "mira"), 1);
    let left = store.unfinished_forgetting().unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].0, pending[0].0);
    drop(wire);
    server.shutdown().await.unwrap();
}

fn cached_selection(paths: &PlatformPaths) -> (Store, String) {
    let registration = Uuid::now_v7().to_string();
    let settings = serde_json::from_value(json!({"schemaVersion":1,
        "upstream":{"registrationId":registration,"token":"a".repeat(64),"host":HOST,"port":1}}))
    .unwrap();
    Settings::replace(paths, Some(&settings)).unwrap();
    let store = Store::for_home(&paths.home).unwrap();
    store
        .stage_policy(
            &registration,
            &crate::capture::Policy {
                persona_generation: Some(Uuid::new_v4()),
                scopes: vec![],
            },
        )
        .unwrap();
    (store, registration)
}

#[tokio::test]
async fn terminal_capture_cleans_up_unanswered_local_prompts() {
    use crate::{
        capture::persona::Action,
        hook::{Host, capture_event},
    };
    let (_a, a) = home();
    let (_b, b) = home();
    platform::config::select_persona(&b, Some("mira"));
    let local = Store::local(&b).unwrap();
    let input = event(&b, "old", "UserPromptSubmit");
    let prompt = capture_event(Host::ClaudeCode, &input).unwrap().unwrap();
    let Action::Context(request) = local.stage_persona(&prompt).unwrap() else {
        panic!("prompt")
    };
    let path = b
        .root
        .join(format!("capture/persona/pending/{}.json", request.key));
    let old = std::time::SystemTime::now() - Duration::from_secs(25 * 3600);
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(old))
        .unwrap();
    let (_lease, registry) = registry_for(&a);
    let server = capture::embedded(&a, registry.clone());
    let client = terminal(&b, &server, &registry);
    assert!(path.exists());
    let queue = start_capture(&b, client.clone()).unwrap();
    refresh(&client).await;
    assert!(!path.exists());
    drop(queue);
    server.shutdown().await.unwrap();
}

#[test]
fn stop_cannot_pair_across_directories() {
    use crate::{
        capture::persona::Action,
        hook::{Host, capture_event},
    };
    for remote in [false, true] {
        let (_temp, paths) = home();
        let store = if remote {
            let (store, _) = cached_selection(&paths);
            let prompt = stage_prompt(&paths, &store, "pair");
            assert!(
                store
                    .finish_remote_context(prompt, Some(Uuid::new_v4()))
                    .unwrap()
            );
            store
        } else {
            platform::config::select_persona(&paths, Some("mira"));
            let store = Store::local(&paths).unwrap();
            let input = event(&paths, "pair", "UserPromptSubmit");
            let prompt = capture_event(Host::ClaudeCode, &input).unwrap().unwrap();
            assert!(matches!(
                store.stage_persona(&prompt).unwrap(),
                Action::Context(_)
            ));
            store
        };
        let other = paths.home.join("other");
        std::fs::create_dir(&other).unwrap();
        let mut input = event(&paths, "pair", "Stop");
        input["cwd"] = json!(other);
        let reply = capture_event(Host::ClaudeCode, &input).unwrap().unwrap();
        if remote {
            assert!(!store.stage_remote_stop(&reply).unwrap());
            assert!(store.next_remote_key(None).unwrap().is_none());
        } else {
            assert!(matches!(store.stage_persona(&reply).unwrap(), Action::None));
            let key = store.persona_keys().unwrap().next().unwrap().unwrap();
            assert!(store.persona_pair(&key, None).unwrap().is_none());
        }
    }
}

#[test]
fn corrupt_outbox_is_quarantined_unless_a_forget_requires_cancellation() {
    use crate::capture::remote_persona::Delivery;
    let (_b, b) = home();
    let (store, registration) = cached_selection(&b);
    for turn in ["corrupt", "forgotten"] {
        let request = stage_prompt(&b, &store, turn);
        let key = request.key.clone();
        assert!(
            store
                .finish_remote_context(request, Some(Uuid::new_v4()))
                .unwrap()
        );
        assert!(stop(&b, &store, turn));
        if turn == "forgotten" {
            capture::queue(
                &b,
                &MemoryAccess::default(),
                turn,
                crate::capture::Content::ForgetTurn,
            );
        }
        let path = b
            .root
            .join(format!("capture-{registration}/persona/outbox/{key}.json"));
        std::fs::write(&path, b"{").unwrap();
        let delivery = store.start_remote_delivery(&key, &registration).unwrap();
        if turn == "forgotten" {
            assert!(matches!(delivery, Some(Delivery::Cancel)));
            store.acknowledge_remote(&key, true).unwrap();
        } else {
            assert!(delivery.is_none());
            assert!(path.with_extension("invalid").is_file());
        }
        assert!(!path.exists());
    }
}

#[test]
fn urgent_persona_forget_replaces_a_started_outbox_pair_before_retry() {
    use crate::capture::{Content, remote_persona::Delivery};
    let (_home, paths) = home();
    let (store, registration) = cached_selection(&paths);
    let request = stage_prompt(&paths, &store, "retry");
    let key = request.key.clone();
    assert!(
        store
            .finish_remote_context(request, Some(Uuid::new_v4()))
            .unwrap()
    );
    assert!(stop(&paths, &store, "retry"));
    assert!(matches!(
        store.start_remote_delivery(&key, &registration).unwrap(),
        Some(Delivery::Pair { .. })
    ));
    platform::ensure_private_directory(&paths.bundle_replacement()).unwrap();
    capture::queue(
        &paths,
        &MemoryAccess::default(),
        "retry",
        Content::ForgetTurn,
    );
    std::fs::remove_dir(paths.bundle_replacement()).unwrap();
    assert!(matches!(
        store.start_remote_delivery(&key, &registration).unwrap(),
        Some(Delivery::Cancel)
    ));
    store.acknowledge_remote(&key, true).unwrap();
    assert!(store.next_remote_key(None).unwrap().is_none());
}

#[test]
fn marked_pair_is_cancelled_even_when_outbox_replacement_failed() {
    use crate::capture::{Content, Record, remote_persona::Delivery};
    use std::fs;
    let (_b, b) = home();
    let (store, registration) = cached_selection(&b);
    for started in [false, true] {
        let turn = if started { "started" } else { "waiting" };
        let request = stage_prompt(&b, &store, turn);
        let key = request.key.clone();
        assert!(
            store
                .finish_remote_context(request, Some(Uuid::new_v4()))
                .unwrap()
        );
        assert!(stop(&b, &store, turn));
        if started {
            assert!(matches!(
                store.start_remote_delivery(&key, &registration).unwrap(),
                Some(Delivery::Pair { .. })
            ));
        }
        let dir = b.root.join(format!("capture-{registration}/persona"));
        let path = dir.join(format!("outbox/{key}.json"));
        let reviewed = store
            .prepare_leave()
            .unwrap()
            .discard_digest()
            .unwrap()
            .to_owned();
        let original = path.with_extension("saved");
        fs::rename(&path, &original).unwrap();
        fs::create_dir(&path).unwrap();
        let record = Record {
            source: "claude-code".into(),
            directory: b.home.to_str().unwrap().into(),
            session: "chat".into(),
            turn: turn.into(),
            body: Content::ForgetTurn,
        };
        assert!(
            store
                .enqueue(
                    crate::hook::Host::ClaudeCode.permission_source(),
                    &json!({"memoryAccess":MemoryAccess::default()}),
                    &record
                )
                .is_err()
        );
        assert!(dir.join(format!("forgotten/{key}.json")).exists());
        fs::remove_dir(&path).unwrap();
        fs::rename(original, &path).unwrap();
        assert_ne!(
            store.prepare_leave().unwrap().discard_digest(),
            Some(reviewed.as_str())
        );
        if started {
            store.acknowledge_remote(&key, false).unwrap();
        }
        assert!(matches!(
            store.start_remote_delivery(&key, &registration).unwrap(),
            Some(Delivery::Cancel)
        ));
        store.acknowledge_remote(&key, true).unwrap();
        assert!(!path.exists());
    }
}

#[test]
fn missing_capture_directory_uses_saved_path_for_local_and_remote_pairs() {
    use crate::hook::{Host, capture_event};
    use std::fs;
    for remote in [false, true] {
        for disabled in [false, true] {
            let (_b, b) = home();
            let (store, registration) = if remote {
                cached_selection(&b)
            } else {
                platform::config::select_persona(&b, Some("mira"));
                (Store::for_home(&b.home).unwrap(), String::new())
            };
            let project = b.home.join("worktree");
            fs::create_dir(&project).unwrap();
            let mut input = event(&b, "turn", "UserPromptSubmit");
            input["cwd"] = json!(project);
            let prompt = capture_event(Host::ClaudeCode, &input).unwrap().unwrap();
            let mut reply = event(&b, "turn", "Stop");
            reply["cwd"] = json!(project);
            let stop = capture_event(Host::ClaudeCode, &reply).unwrap().unwrap();
            let key = if remote {
                let request = store.begin_remote_prompt(&prompt).unwrap().unwrap();
                let key = request.key.clone();
                assert!(
                    store
                        .finish_remote_context(request, Some(Uuid::new_v4()))
                        .unwrap()
                );
                assert!(store.stage_remote_stop(&stop).unwrap());
                key
            } else {
                let crate::capture::persona::Action::Context(request) =
                    store.stage_persona(&prompt).unwrap()
                else {
                    panic!("prompt")
                };
                store.stage_persona(&stop).unwrap();
                request.key
            };
            if disabled {
                DirectoryStore::for_home(&b.home)
                    .unwrap()
                    .upsert(None, &b.home, false, &MemoryAccess::default())
                    .unwrap();
            }
            fs::remove_dir(&project).unwrap();
            let ready = || {
                if remote {
                    store
                        .start_remote_delivery(&key, &registration)
                        .map(|v| v.is_some())
                } else {
                    store.persona_pair(&key, None).map(|v| v.is_some())
                }
            };
            // A disabled key takes precedence over the current filesystem.
            fs::write(&project, b"file").unwrap();
            if disabled {
                assert!(!ready().unwrap());
            } else {
                assert!(ready().is_err());
            }
            fs::remove_file(project).unwrap();
            assert_eq!(ready().unwrap(), !disabled);
            if disabled && remote {
                assert!(store.pending().unwrap().empty());
            }
        }
    }
}

#[test]
fn stop_after_directory_removal_still_pairs_local_and_remote_turns() {
    use crate::hook::{Host, capture_event};
    use std::fs;
    for remote in [false, true] {
        let (_b, b) = home();
        let (store, registration) = if remote {
            cached_selection(&b)
        } else {
            platform::config::select_persona(&b, Some("mira"));
            (Store::for_home(&b.home).unwrap(), String::new())
        };
        let project = b.home.join("worktree");
        fs::create_dir(&project).unwrap();
        let mut input = event(&b, "turn", "UserPromptSubmit");
        input["cwd"] = json!(project);
        let prompt = capture_event(Host::ClaudeCode, &input).unwrap().unwrap();
        let mut reply = event(&b, "turn", "Stop");
        reply["cwd"] = json!(project);
        let stop = capture_event(Host::ClaudeCode, &reply).unwrap().unwrap();
        if remote {
            let request = store.begin_remote_prompt(&prompt).unwrap().unwrap();
            let key = request.key.clone();
            assert!(
                store
                    .finish_remote_context(request, Some(Uuid::new_v4()))
                    .unwrap()
            );
            fs::remove_dir(&project).unwrap();
            assert!(store.stage_remote_stop(&stop).unwrap());
            assert!(
                store
                    .start_remote_delivery(&key, &registration)
                    .unwrap()
                    .is_some()
            );
        } else {
            let crate::capture::persona::Action::Context(request) =
                store.stage_persona(&prompt).unwrap()
            else {
                panic!("prompt")
            };
            fs::remove_dir(&project).unwrap();
            assert!(matches!(
                store.stage_persona(&stop).unwrap(),
                crate::capture::persona::Action::Wake
            ));
            assert!(store.persona_pair(&request.key, None).unwrap().is_some());
        }
    }
}
