use super::*;
use std::{fs, io::Write};

#[tokio::test]
async fn administration_over_tcp() {
    exercise_admin(true).await;
}

#[tokio::test]
async fn administration_over_duplex() {
    exercise_admin(false).await;
}

async fn connect(terminal: &Worker, client: &Arc<Client>, hello: Value) -> WorkerConnection {
    let mut conn = terminal.connect().await.unwrap();
    conn.link = Some(Link::new(client.clone()));
    let reply = conn.request(request("system.hello", hello)).await.unwrap();
    assert_eq!(
        reply.value["result"]["capabilities"]["fts"], "ready",
        "{}",
        reply.value
    );
    conn
}

#[tokio::test]
async fn stop_preserves_scope_success_while_refresh_is_pending() {
    let (_a, a) = home();
    let (_b, b) = home();
    let server = Worker::start_initialized(&a.home, None).await.unwrap();
    let registry = Arc::new(Registry::open(server.lease.as_ref().unwrap()).unwrap());
    capture::register(&b, &registry);
    let terminal = Worker::start_initialized(&b.home, None).await.unwrap();
    let mut client = Client::new(
        Settings::read(&b).unwrap().unwrap(),
        Environment::from(&LocalEnvironment::detect(&b).unwrap()),
        b.home,
    );
    client.transport = Some((server.client.clone(), registry));
    let client = Arc::new(client);
    let hello =
        json!({"protocolVersion":1,"client":{"kind":"cli"},"connectionKind":"global-admin"});
    let mut admin = connect(&terminal, &client, hello).await;
    let (tx, rx) = std::sync::mpsc::channel();
    client.refresh.set(tx).unwrap();
    let mut create =
        std::pin::pin!(admin.request(request("admin.scope.create", json!({"name":"test"}))));
    let refresh = tokio::task::spawn_blocking(move || rx.recv_timeout(HANDSHAKE).unwrap().unwrap());
    let _pending = tokio::select! {
        biased;
        reply = &mut create => panic!("returned before refresh: {}", reply.unwrap().value),
        done = refresh => done.unwrap(),
    };
    terminal.client.stop();
    let reply = timeout(Duration::from_secs(1), create)
        .await
        .unwrap()
        .unwrap();
    assert!(
        reply.value["result"]["value"]["scopeId"].is_string(),
        "{}",
        reply.value
    );
    terminal.shutdown().await.unwrap();
    server.shutdown().await.unwrap();
}

async fn dashboard(conn: &mut WorkerConnection, envelope: Value) -> Value {
    let response = conn
        .request(request("dashboard.admin.execute.v1", envelope))
        .await
        .unwrap()
        .value;
    assert_eq!(response["result"]["result"]["ok"], true, "{response}");
    response["result"].clone()
}

#[tokio::test]
async fn dashboard_manages_only_the_local_registry() {
    let (_home, paths) = home();
    let (_lease, registry) = registry_for(&paths);
    let server = capture::embedded(&paths, registry.clone());
    let mut browser = server.connect().await.unwrap();
    let hello =
        json!({"protocolVersion":1,"client":{"kind":"dashboard"},"connectionKind":"global-admin"});
    let reply = browser
        .request(request("system.hello", hello))
        .await
        .unwrap();
    assert_eq!(reply.value["result"]["connectionKind"], "global-admin");
    let code = dashboard(
        &mut browser,
        json!({
            "schemaVersion":1,"operation":"admin.remote.code","expectedConfigRevision":0,"input":{}
        }),
    )
    .await;
    let code = code["result"]["value"]["code"].as_str().unwrap();
    let env = Environment::from(&LocalEnvironment::detect(&paths).unwrap());
    let Admission::Registered {
        registration_id,
        token,
        ..
    } = registry.register(code, &env, Instant::now()).unwrap()
    else {
        panic!("registration failed")
    };
    assert_eq!(Settings::device_count(&paths).unwrap(), 1);
    let list = json!({"schemaVersion":1,"operation":"admin.remote.devices","input":{}});
    let devices = dashboard(&mut browser, list.clone()).await;
    assert_eq!(
        devices["result"]["value"]["items"][0]["registrationId"],
        registration_id
    );
    assert!(!devices.to_string().contains(&token));
    dashboard(
        &mut browser,
        json!({
            "schemaVersion":1,"operation":"admin.remote.revoke","expectedConfigRevision":0,
            "input":{"registrationId":registration_id}
        }),
    )
    .await;
    assert_eq!(Settings::device_count(&paths).unwrap(), 0);
    assert_eq!(
        dashboard(&mut browser, list).await["result"]["value"]["items"],
        json!([])
    );
    assert!(
        registry
            .authenticate(&registration_id, &token, &env)
            .is_none()
    );
    server.shutdown().await.unwrap();
}

async fn exercise_admin(tcp: bool) {
    let (_a, a) = home();
    let (_b, b) = home();
    let port = if tcp {
        let port = std::net::TcpListener::bind((HOST, 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        Settings::replace(&a, Some(&Settings::serve(port).unwrap())).unwrap();
        port
    } else {
        1
    };
    let server = Worker::start_initialized(&a.home, None).await.unwrap();
    let mut local = open(&server, "global-admin").await;
    let mut env = Environment::from(&LocalEnvironment::detect(&b).unwrap());
    env.id = memnive_core::EnvironmentId::from_bytes([7; 16]).to_string();
    env.name = "terminal".into();
    let transport = if tcp {
        let upstream = client::register(
            HOST.into(),
            port,
            issue(&mut local).await,
            env.clone(),
            || Ok(()),
        )
        .await
        .unwrap();
        config::save(
            &b.root,
            "worker.v1.json",
            &json!({"schemaVersion":1,"upstream":upstream}),
        )
        .unwrap();
        None
    } else {
        let registry = Arc::new(Registry::open(server.lease.as_ref().unwrap()).unwrap());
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
        config::save(&b.root,"worker.v1.json",&json!({"schemaVersion":1,"upstream":{"host":HOST,"port":port,"registrationId":registration_id,"token":token}})).unwrap();
        Some((server.client.clone(), registry))
    };
    let mut client = Client::new(Settings::read(&b).unwrap().unwrap(), env, b.home.clone());
    client.transport = transport;
    let client = Arc::new(client);
    let terminal = Worker::start_initialized(&b.home, None).await.unwrap();
    let hello =
        json!({"protocolVersion":1,"client":{"kind":"cli"},"connectionKind":"global-admin"});
    let mut admin = connect(&terminal, &client, hello.clone()).await;
    let main = call(
        &mut admin,
        "admin.scope.create",
        json!({"name":"test","paths":[b.home]}),
    )
    .await;
    let id = &main["scopeId"];
    call(
        &mut local,
        "admin.scope.update",
        json!({"scopeId":id,"paths":[a.home]}),
    )
    .await;
    let updated = call(
        &mut admin,
        "admin.scope.update",
        json!({"scopeId":id,"expectedPaths":[b.home],"paths":[b.root]}),
    )
    .await;
    let paths = updated["paths"].as_array().unwrap();
    assert_eq!(paths.len(), 2);
    assert!(
        paths
            .iter()
            .any(|p| p["path"] == json!(b.root.canonicalize().unwrap())
                && p.get("environment").is_none())
    );
    assert!(
        paths
            .iter()
            .any(|p| p["path"] == json!(a.home.canonicalize().unwrap())
                && p.get("environment").is_some())
    );
    let log = call(&mut admin, "admin.scope.create", json!({"logOf":id})).await;
    for paths in [&a, &b] {
        let grant = memnive_protocol::access::MemoryAccess {
            read_scopes: vec!["test".into()],
            ..Default::default()
        };
        platform::directories::DirectoryStore::for_home(&paths.home)
            .unwrap()
            .upsert(None, &paths.home, true, &grant)
            .unwrap();
    }
    let preview = call(&mut admin, "admin.scope.delete.preview", main.clone()).await;
    assert_eq!(
        preview["references"]["directoryPaths"],
        json!([platform::directories::match_key(&b.home).unwrap()])
    );
    assert_eq!(preview["logScope"]["scopeId"], log["scopeId"]);
    assert_eq!(
        preview["configRevision"],
        call(&mut admin, "admin.config.get", json!({"key":"revision"})).await["value"]
    );
    let mut provider = request(
        "admin.provider.add",
        json!({"kind":"generation","model":"gpt-6-luna","providerId":"test","apiKey":"manual-input"}),
    );
    provider["credential"] = json!({"variableName":"OPENAI_API_KEY","value":"terminal-secret"});
    let reply = admin.request(provider).await.unwrap();
    assert_eq!(reply.value["result"]["ok"], true, "{}", reply.value);
    let file = fs::read_to_string(a.root.join("providers.v1.json")).unwrap();
    assert!(file.contains("manual-input") && !file.contains("terminal-secret"));
    assert!(!b.root.join("providers.v1.json").exists());
    let revision =
        call(&mut admin, "admin.config.get", json!({"key":"revision"})).await["value"].clone();
    let mut browser = connect(
        &terminal,
        &client,
        json!({"protocolVersion":1,"client":{"kind":"dashboard"},"connectionKind":"global-admin"}),
    )
    .await;
    let registration = Settings::read(&b).unwrap().unwrap();
    for (operation, input) in [
        ("admin.remote.code", json!({})),
        ("admin.remote.devices", json!({})),
        (
            "admin.remote.revoke",
            json!({"registrationId":registration.registration().unwrap()}),
        ),
    ] {
        let envelope = json!({"schemaVersion":1,"operation":operation,"input":input,"expectedConfigRevision":revision});
        let denied = browser
            .request(request("dashboard.admin.execute.v1", envelope))
            .await
            .unwrap();
        assert!(
            matches!(
                denied.value["error"]["data"]["code"].as_str(),
                Some("SCOPE_DENIED" | "FAILED_PRECONDITION")
            ),
            "{operation}"
        );
    }
    dashboard(
        &mut browser,
        json!({"schemaVersion":1,"operation":"admin.scope.list","input":{}}),
    )
    .await;
    let update = json!({"schemaVersion":1,"operation":"admin.scope.update","expectedConfigRevision":revision,"input":{"scopeId":id,"allowEmbedding":true}});
    dashboard(&mut browser, update.clone()).await;
    let rejected = browser
        .request(request("dashboard.admin.execute.v1", update))
        .await
        .unwrap();
    assert_eq!(rejected.value["error"]["data"]["code"], "CONFLICT");
    let mut view = connect(
        &terminal,
        &client,
        json!({
            "protocolVersion":1,"connectionKind":"scoped","client":{"kind":"dashboard"},
            "scopeId":id,"memoryAccess":{"readScopes":[],"writeScopes":[]}
        }),
    )
    .await;
    dashboard(
        &mut view,
        json!({"schemaVersion":1,"operation":"admin.worker.logs","input":{"work":"llm"}}),
    )
    .await;
    let revision =
        call(&mut admin, "admin.config.get", json!({"key":"revision"})).await["value"].clone();
    let mut export = json!({
        "schemaVersion":1,"operation":"admin.data.export","expectedConfigRevision":revision,
        "input":log,"transfer":{"kind":"export"}
    });
    let denied = view
        .request(request("dashboard.admin.execute.v1", export.clone()))
        .await
        .unwrap();
    assert_eq!(denied.value["error"]["data"]["code"], "SCOPE_DENIED");
    export["input"] = main.clone();
    let download = dashboard(&mut view, export).await;
    let name = format!(
        "run/dashboard/{}.stage",
        download["transfer"]["stageId"].as_str().unwrap()
    );
    assert!(b.root.join(&name).is_file());
    assert!(!a.root.join(&name).exists());
    let mut status = connect(
        &terminal,
        &client,
        json!({"protocolVersion":1,"connectionKind":"system-read","client":{"kind":"cli"}}),
    )
    .await;
    assert_eq!(
        call(&mut status, "system.status", main.clone()).await["upstream"]["state"],
        "connected"
    );
    let stale = history(&b, &mut admin, &mut local, &log).await;
    let (import, first_batch_rows) = transfer_jsonl(&b, &mut admin, id, tcp).await;
    purge_during_export(&b, &mut admin, &mut local, id, &log["scopeId"]).await;
    assert!(!b.database.exists());
    assert!(!b.root.join("config.json").exists());
    let backup = call(&mut admin, "admin.backup.create", json!({"kind":"manual"})).await;
    let backup = &backup["backupId"];
    // A persona can appear on disk after server startup. Both remote CLI
    // and Dashboard restores still go through the server's home check.
    let personas = a.root.join("personas");
    fs::write(&personas, b"not a directory").unwrap();
    let preview = json!({"backupId":backup,"dryRun":true});
    let refusal = admin
        .request(request("admin.backup.restore", preview.clone()))
        .await
        .unwrap();
    assert_eq!(
        refusal.value["error"]["data"]["values"]["kind"],
        "PersonasPresent"
    );
    let revision =
        call(&mut admin, "admin.config.get", json!({"key":"revision"})).await["value"].clone();
    let envelope = json!({"schemaVersion":1,"operation":"admin.backup.restore","input":preview,"expectedConfigRevision":revision});
    let refusal = browser
        .request(request("dashboard.admin.execute.v1", envelope))
        .await
        .unwrap();
    assert_eq!(
        refusal.value["error"]["data"]["values"]["kind"], "PersonasPresent",
        "{}",
        refusal.value
    );
    fs::remove_file(personas).unwrap();
    let mut pending = connect(&terminal, &client, hello.clone()).await;
    let (mut proxy, mut upstream) = intercept(&mut pending).await;
    let restore = async {
        pass(&mut proxy, &mut upstream).await;
        let frame: Value = read(&mut proxy, 65536).await.unwrap();
        assert_eq!(frame["action"]["type"], "history");
        call(
            &mut admin,
            "admin.backup.restore",
            json!({"backupId":backup,"confirmedBackupId":backup}),
        )
        .await;
        let _ = send(&mut upstream, &frame).await;
        let _ = tokio::io::copy_bidirectional(&mut proxy, &mut upstream).await;
    };
    let (result, ()) = tokio::join!(
        pending.request(request("admin.history.import", stale)),
        restore
    );
    let failed = result.unwrap();
    assert!(failed.value.get("error").is_some(), "{}", failed.value);
    assert!(
        status
            .request(request("system.status", json!({})))
            .await
            .unwrap()
            .closed
            || status.link.as_ref().unwrap().broken()
    );

    let mut importer = connect(&terminal, &client, hello).await;
    let (mut proxy, mut upstream) = intercept(&mut importer).await;
    let stop = async {
        for _ in 0..3 {
            pass(&mut proxy, &mut upstream).await;
        }
        let frame: Value = read(&mut proxy, frame::MAX_JSON_PAYLOAD_BYTES)
            .await
            .unwrap();
        assert_eq!(frame["action"]["type"], "import");
        terminal.client.stop();
    };
    let (reply, ()) = tokio::join!(importer.request(request("admin.data.import", import)), stop);
    let reply = reply.unwrap();
    let values = &reply.value["error"]["data"]["values"];
    assert_eq!(values["kind"], "RelayWriteUnknown");
    assert_eq!(values["confirmedBatches"], 1);
    assert_eq!(values["confirmedRows"], first_batch_rows);
    assert_eq!(values["confirmedSaved"], first_batch_rows);
    terminal.shutdown().await.unwrap();
    server.shutdown().await.unwrap();
}

async fn intercept(admin: &mut WorkerConnection) -> (tokio::io::DuplexStream, Box<dyn Stream>) {
    let link = admin.link.as_mut().unwrap();
    let upstream = link.transfer_stream().await.unwrap();
    let (local, proxy) = tokio::io::duplex(65536);
    link.transfer_socket = Some(Box::new(local));
    (proxy, upstream)
}

async fn pass(proxy: &mut tokio::io::DuplexStream, upstream: &mut Box<dyn Stream>) -> Reply {
    let frame: Value = read(proxy, frame::MAX_JSON_PAYLOAD_BYTES).await.unwrap();
    send(upstream, &frame).await.unwrap();
    let result: Reply = read(upstream, frame::MAX_JSON_PAYLOAD_BYTES).await.unwrap();
    send(proxy, &result).await.unwrap();
    result
}

async fn history(
    paths: &PlatformPaths,
    admin: &mut WorkerConnection,
    local: &mut WorkerConnection,
    log: &Value,
) -> Value {
    let root = paths.home.join("history");
    fs::create_dir(&root).unwrap();
    let mut file = fs::File::create(root.join("fixture.jsonl")).unwrap();
    let observed = "2000-01-01T01:00:00Z";
    for row in [
        json!({"type":"session_meta","payload":{"id":"fixture","cwd":paths.home,"timestamp":observed,"source":"cli","originator":"codex-tui"}}),
        json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"turn"}}),
        json!({"type":"event_msg","timestamp":observed,"payload":{"type":"user_message","message":"hello"}}),
        json!({"type":"event_msg","timestamp":observed,"payload":{"type":"task_complete","turn_id":"turn"}}),
    ] {
        writeln!(file, "{row}").unwrap();
    }
    let mut input = json!({"version":3,"sources":["codex"],"roots":{"codex":"history"}});
    let scan = call(admin, "admin.history.scan", input.clone()).await;
    let key = scan["rows"][0]["groups"][0]["key"]
        .as_str()
        .expect("terminal group");
    input["mappings"] = json!({(key):log["scopeId"]});
    input["expectedConfigRevision"] = scan["configRevision"].clone();
    assert_eq!(
        call(admin, "admin.history.import", input.clone()).await["scopes"][0]["saved"],
        1
    );
    assert_eq!(
        call(admin, "admin.history.import", input.clone()).await["scopes"][0]["duplicates"],
        1
    );
    let (mut proxy, mut upstream) = intercept(admin).await;
    let purge = async {
        pass(&mut proxy, &mut upstream).await;
        call(
            local,
            "admin.data.purge",
            json!({"scopeId":log["scopeId"],"confirmedScopeId":log["scopeId"]}),
        )
        .await;
        pass(&mut proxy, &mut upstream).await;
    };
    let (failed, ()) = tokio::join!(
        admin.request(request("admin.history.import", input.clone())),
        purge
    );
    assert_eq!(failed.unwrap().value["error"]["data"]["code"], "CONFLICT");
    // Only a fresh import may restore the deleted history.
    assert_eq!(
        call(admin, "admin.history.import", input.clone()).await["scopes"][0]["saved"],
        1
    );
    let (mut proxy, mut upstream) = intercept(admin).await;
    let change = async {
        pass(&mut proxy, &mut upstream).await;
        call(
            local,
            "admin.scope.update",
            json!({"scopeId":log["scopeId"],"allowEmbedding":true}),
        )
        .await;
        pass(&mut proxy, &mut upstream).await;
    };
    let (failed, ()) = tokio::join!(
        admin.request(request("admin.history.import", input.clone())),
        change
    );
    assert_eq!(failed.unwrap().value["error"]["data"]["code"], "CONFLICT");
    input["expectedConfigRevision"] =
        call(admin, "admin.config.get", json!({"key":"revision"})).await["value"].clone();
    input
}

async fn transfer_jsonl(
    paths: &PlatformPaths,
    admin: &mut WorkerConnection,
    id: &Value,
    tcp: bool,
) -> (Value, usize) {
    // Both disconnects need a second page or batch. TCP crosses the byte limit,
    // while duplex crosses the 128-row limit with small records.
    let first_batch_rows = if tcp { 1 } else { 128 };
    let count = first_batch_rows + 1;
    let suffix = if tcp {
        "\u{1}".repeat(1_000_000)
    } else {
        String::new()
    };
    let source = paths.home.join("source.jsonl");
    let destination = paths.home.join("destination.jsonl");
    let env = Uuid::new_v4();
    let mut file = fs::File::create(&source).unwrap();
    let mut hash = Sha256::new();
    let mut write = |row: Value, pad: bool| {
        let mut bytes = serde_json::to_vec(&row).unwrap();
        if pad {
            bytes.resize(8 * 1024 * 1024 - 1, b' ');
        }
        bytes.push(b'\n');
        hash.update(&bytes);
        file.write_all(&bytes).unwrap();
    };
    write(
        json!({"kind":"header","format":"memnive-memory-jsonl","version":2}),
        false,
    );
    write(
        json!({"kind":"environment","environmentId":env,"name":"remote","os":"linux","osVersion":"1"}),
        false,
    );
    for i in 0..count {
        write(
            json!({"scopeId":id,"body":format!("{i}{suffix}"),"attributes":{"inputId":Uuid::new_v4(),"environmentId":env,"savedAt":"2020-01-01T00:00:00Z","savedTimeZone":"UTC"}}),
            tcp && i == 0,
        );
    }
    writeln!(
        file,
        "{}",
        json!({"kind":"footer","recordCount":count,"sha256":crate::encoding::hex(&hash.finalize())})
    )
    .unwrap();
    drop(file);
    let mut input = json!({"source":source,"scopeMappings":{(id.as_str().unwrap()):id}});
    let result = call(admin, "admin.data.import", input.clone()).await;
    assert_eq!(result["saved"], count, "{result}");
    let result = call(
        admin,
        "admin.data.export",
        json!({"scopeId":id,"destination":destination}),
    )
    .await;
    assert_eq!(result["recordCount"], count);
    if tcp {
        assert!(destination.metadata().unwrap().len() > 8 * 1024 * 1024);
    }
    input["source"] = json!(destination);
    assert_eq!(
        call(admin, "admin.data.import", input.clone()).await["duplicates"],
        count
    );
    let partial = paths.home.join("partial.jsonl");
    let (mut proxy, mut upstream) = intercept(admin).await;
    let disconnect = async move {
        pass(&mut proxy, &mut upstream).await;
        pass(&mut proxy, &mut upstream).await;
        let frame: Value = read(&mut proxy, 65536).await.unwrap();
        assert_eq!(frame["action"]["type"], "export");
        assert_eq!(frame["request"]["params"]["destination"], "terminal");
    };
    let (response, ()) = tokio::join!(
        admin.request(request(
            "admin.data.export",
            json!({"scopeId":id,"destination":partial})
        )),
        disconnect
    );
    assert_eq!(
        response.unwrap().value["error"]["data"]["code"],
        "STORAGE_UNAVAILABLE"
    );
    assert!(!partial.exists());
    let (mut proxy, mut upstream) = intercept(admin).await;
    let disconnect = async move {
        for _ in 0..3 {
            pass(&mut proxy, &mut upstream).await;
        }
        let frame: Value = read(&mut proxy, frame::MAX_JSON_PAYLOAD_BYTES)
            .await
            .unwrap();
        assert_eq!(frame["action"]["type"], "import");
        assert_eq!(frame["request"]["params"]["source"], "terminal");
        send(&mut upstream, &frame).await.unwrap();
        let _: Reply = read(&mut upstream, 65536).await.unwrap();
    };
    let (result, ()) = tokio::join!(
        admin.request(request("admin.data.import", input.clone())),
        disconnect
    );
    let failed = result.unwrap();
    let values = &failed.value["error"]["data"]["values"];
    assert_eq!(values["kind"], "RelayWriteUnknown");
    assert_eq!(values["confirmedRows"], first_batch_rows);
    assert!(memnive_protocol::contract::error_response().is_valid(&failed.value));

    (input, first_batch_rows)
}

async fn purge_during_export(
    paths: &PlatformPaths,
    admin: &mut WorkerConnection,
    local: &mut WorkerConnection,
    main: &Value,
    log: &Value,
) {
    let partial = paths.home.join("partial.jsonl");
    for id in [main, log] {
        let mut input = json!({"scopeId":id,"confirmedScopeId":id,"dryRun":true});
        if id == log {
            input["period"] = json!({"from":"1999-01-01T00:00:00Z","to":"2001-01-01T00:00:00Z"});
        }
        let (mut proxy, mut upstream) = intercept(admin).await;
        let purge = async {
            pass(&mut proxy, &mut upstream).await;
            call(local, "admin.data.purge", input.clone()).await;
            let page = pass(&mut proxy, &mut upstream).await;
            assert!(matches!(page, Reply::Response { value, .. } if value.get("result").is_some()));
            input["dryRun"] = json!(false);
            call(local, "admin.data.purge", input).await;
            let _ = tokio::io::copy_bidirectional(&mut proxy, &mut upstream).await;
        };
        let (response, ()) = tokio::join!(
            admin.request(request(
                "admin.data.export",
                json!({"scopeId":id,"destination":partial})
            )),
            purge
        );
        assert_eq!(response.unwrap().value["error"]["data"]["code"], "CONFLICT");
        assert!(!partial.exists());
    }
}

#[tokio::test]
async fn provider_test_sends_only_the_explicit_key() {
    let (_home, mut link, mut peer) = test_link();
    let mut probe = request(
        "admin.provider.test",
        json!({
            "providerId":"test",
            "configuration":{"kind":"generation","model":"gpt-6-luna","apiKey":"entered-key"}
        }),
    );
    probe["credential"] = json!({"variableName":"OPENAI_API_KEY","value":"private-env-value"});
    let wire = forwarded(
        &mut link,
        &mut peer,
        &probe,
        json!({"providerId":"test","status":"passed"}),
    )
    .await;
    assert_eq!(wire["params"]["configuration"]["apiKey"], "entered-key");
    assert!(!wire.to_string().contains("private-env-value"));
}
