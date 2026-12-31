use super::*;
use crate::{
    Worker, WorkerConnection,
    keys::MemoryKeyStore,
    platform::{self, PlatformPaths},
};
use memnive_protocol::relay::{Admission, Handshake, Hello, Reply};
use serde_json::{Value, json};
use std::{sync::Arc, time::Instant};
use tokio::time::{sleep, timeout};
use uuid::Uuid;

const HOST: &str = "127.0.0.1";

fn registry_for(paths: &PlatformPaths) -> (Arc<platform::WorkerLease>, Arc<Registry>) {
    let lease = Arc::new(platform::WorkerLease::acquire(paths).unwrap());
    let registry = Arc::new(Registry::open(&lease).unwrap());
    (lease, registry)
}

#[test]
fn registration_holds_ownership_until_the_last_writer_exits() {
    let (_home, paths) = home();
    let (lease, registry) = registry_for(&paths);
    let env = Environment::from(&LocalEnvironment::detect(&paths).unwrap());
    let code = registry.admin("admin.remote.code", &json!({})).unwrap();
    let writer = registry.writer().unwrap();
    drop(lease);
    assert!(platform::WorkerLease::acquire(&paths).is_err());
    drop(writer);
    let _new_owner = platform::WorkerLease::acquire(&paths).unwrap();
    assert!(matches!(
        registry
            .register(code["code"].as_str().unwrap(), &env, Instant::now())
            .unwrap(),
        Admission::Rejected
    ));
}

fn add_private_memory(paths: &PlatformPaths) -> Uuid {
    let core = memnive_core::Core::open(&paths.database).unwrap();
    let cancel = memnive_core::Cancel::new();
    let scope_id = core
        .create_scope(
            "psynive-0123456789abcdef0123456789abcdef",
            &[],
            &[],
            &cancel,
        )
        .unwrap();
    core.save(
        &memnive_core::SaveInput {
            environment_id: core.list_environments(&cancel).unwrap()[0].id,
            scope_id,
            body: "unpublished conversation".into(),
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
    Uuid::from_bytes(*scope_id.as_bytes())
}

fn home() -> (tempfile::TempDir, PlatformPaths) {
    let home = tempfile::tempdir().unwrap();
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    MemoryKeyStore::for_home(home.path())
        .unwrap()
        .ensure_base_keys()
        .unwrap();
    (home, paths)
}

// On systems without a machine ID these two homes have independent seeds.
fn project(server: &PlatformPaths, terminal: &PlatformPaths) -> Value {
    let crate::worker::storage::Storage::Available { core, .. } =
        crate::worker::storage::Storage::open(server)
    else {
        panic!("server storage")
    };
    let environment = LocalEnvironment::detect(terminal).unwrap();
    let cancel = memnive_core::Cancel::new();
    core.register_environment(environment.id, &environment.info, &cancel)
        .unwrap();
    let path = memnive_core::ScopePath {
        environment_id: environment.id,
        path: terminal
            .home
            .canonicalize()
            .unwrap()
            .to_str()
            .unwrap()
            .into(),
    };
    let id = core.create_scope("work", &[], &[path], &cancel).unwrap();
    json!({"scopeId":id.to_string()})
}

fn request(method: &str, params: Value) -> Value {
    let mut value = json!({"jsonrpc":"2.0","id":1,"requestId":Uuid::now_v7(),"method":method});
    value["params"] = params;
    value
}

async fn open(worker: &Worker, kind: &str) -> WorkerConnection {
    let mut connection = worker.connect().await.unwrap();
    let reply = connection
        .request(request(
            "system.hello",
            json!({"protocolVersion":1,"client":{"kind":"cli"},"connectionKind":kind}),
        ))
        .await
        .unwrap();
    assert!(!reply.closed, "{}", reply.value);
    connection
}

async fn call(connection: &mut WorkerConnection, method: &str, params: Value) -> Value {
    let reply = connection.request(request(method, params)).await.unwrap();
    assert_eq!(
        reply.value["result"]["ok"], true,
        "{method}: {}",
        reply.value
    );
    reply.value["result"]["value"].clone()
}

#[tokio::test]
async fn invalid_settings_never_fall_back_to_local_storage() {
    let (_home, paths) = home();
    let both = json!({"schemaVersion":1,"listenPort":1234,"upstream":{"host":HOST,"port":1234,"registrationId":Uuid::now_v7(),"token":"a".repeat(64)}});
    for (value, reason) in [
        ("{".to_owned(), "Invalid worker.v1.json"),
        (
            json!({"schemaVersion":1,"upstream":null}).to_string(),
            "Invalid worker.v1.json",
        ),
        (both.to_string(), "both listenPort and upstream"),
    ] {
        platform::config::write_secure(&paths.root.join("worker.v1.json"), value.as_bytes())
            .unwrap();
        let error = Worker::start_initialized(&paths.home, None)
            .await
            .err()
            .unwrap()
            .to_string();
        assert!(error.contains(reason), "{error}");
        assert!(!paths.database.exists());
    }
}

#[test]
fn single_use_codes_expire_and_revocation_survives_reopen() {
    let (_home, paths) = home();
    let (lease, registry) = registry_for(&paths);
    let env = Environment::from(&LocalEnvironment::detect(&paths).unwrap());
    let code = || {
        registry.admin("admin.remote.code", &json!({})).unwrap()["code"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let expired = code();
    assert!(matches!(
        registry
            .register(&expired, &env, Instant::now() + Duration::from_secs(600))
            .unwrap(),
        Admission::Rejected
    ));
    let once = code();
    let Admission::Registered {
        registration_id,
        token,
        ..
    } = registry.register(&once, &env, Instant::now()).unwrap()
    else {
        panic!("registration failed")
    };
    assert!(matches!(
        registry.register(&once, &env, Instant::now()).unwrap(),
        Admission::Rejected
    ));
    assert!(
        !std::fs::read_to_string(paths.root.join("worker-devices.v1.json"))
            .unwrap()
            .contains(&token)
    );
    let devices = registry.admin("admin.remote.devices", &json!({})).unwrap();
    assert!(memnive_protocol::contract::operation_output(
        "admin.remote.devices",
        &devices
    ));
    let revoked = registry
        .authenticate(&registration_id, &token, &env)
        .unwrap();
    assert!(
        registry
            .authenticate(&registration_id, "unknown", &env)
            .is_none()
    );
    let mut other = env.clone();
    other.id = Uuid::new_v4().to_string();
    assert!(
        registry
            .authenticate(&registration_id, &token, &other)
            .is_none()
    );
    registry
        .admin(
            "admin.remote.revoke",
            &json!({"registrationId":registration_id}),
        )
        .unwrap();
    assert!(revoked.is_closed());
    drop(lease);
    let (_lease, reopened) = registry_for(&paths);
    assert!(
        reopened
            .authenticate(&registration_id, &token, &env)
            .is_none()
    );
}

async fn authenticate(
    port: u16,
    upstream: &config::Upstream,
    env: &Environment,
    accepted: bool,
) -> TcpStream {
    let mut stream = TcpStream::connect((HOST, port)).await.unwrap();
    assert!(compatible(&negotiate(&mut stream).await.unwrap()));
    send(
        &mut stream,
        &Handshake::Authenticate {
            registration_id: upstream.registration_id.clone(),
            token: upstream.token.clone(),
            environment: env.clone(),
        },
    )
    .await
    .unwrap();
    let admission: Admission = read(&mut stream, 4096).await.unwrap();
    assert_eq!(matches!(admission, Admission::Accepted { .. }), accepted);
    stream
}

async fn issue(admin: &mut WorkerConnection) -> String {
    call(admin, "admin.remote.code", json!({})).await["code"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[tokio::test]
async fn two_workers_register_scope_reconnect_and_revoke() {
    let (_a, a) = home();
    let (_b, b) = home();
    let scope = project(&a, &b);
    let port = std::net::TcpListener::bind((HOST, 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    Settings::replace(&a, Some(&Settings::serve(port).unwrap())).unwrap();
    let server = Worker::start_initialized(&a.home, Some(Duration::from_millis(10)))
        .await
        .unwrap();
    sleep(Duration::from_millis(40)).await;
    let mut admin = open(&server, "global-admin").await;
    let path = b.home.canonicalize().unwrap();

    let _silent = TcpStream::connect((HOST, port)).await.unwrap();
    let mut partial = TcpStream::connect((HOST, port)).await.unwrap();
    partial.write_all(&[0, 0]).await.unwrap();
    let code = issue(&mut admin).await;
    assert!(
        Settings::join(&b, HOST.into(), port, "bad".into())
            .await
            .is_err()
    );
    let settings = Settings::join(&b, HOST.into(), port, code.clone())
        .await
        .unwrap();
    assert!(Settings::join(&b, HOST.into(), port, code).await.is_err());
    let id = settings.upstream_database_id().unwrap();
    let settings = settings.online(&b).await.unwrap();
    assert_eq!(settings.upstream_database_id(), Some(id));
    Settings::replace(&b, Some(&settings)).unwrap();
    let upstream = settings.upstream.as_ref().unwrap();
    let devices = call(&mut admin, "admin.remote.devices", json!({})).await;
    assert_eq!(
        devices["items"][0]["registrationId"],
        upstream.registration_id
    );
    let env = Environment::from(&LocalEnvironment::detect(&b).unwrap());
    let mut other = env.clone();
    other.id = memnive_core::EnvironmentId::from_bytes([5; 16]).to_string();
    authenticate(port, upstream, &other, false).await;
    let mut wrong = Settings::read(&b).unwrap().unwrap().upstream.unwrap();
    wrong.token = "0".repeat(64);
    authenticate(port, &wrong, &env, false).await;
    let terminal = Worker::start_initialized(&b.home, None).await.unwrap();
    let hello = request(
        "system.hello",
        json!({"connectionKind":"scoped","protocolVersion":1,"client":{"kind":"cli"},"projectPath":path,"memoryAccess":{"readScopes":["work"],"writeScopes":[]}}),
    );
    let mut connection = terminal.connect().await.unwrap();
    let reply = connection.request(hello.clone()).await.unwrap();
    assert_eq!(
        reply.value["result"]["scopeId"], scope["scopeId"],
        "{}",
        reply.value
    );
    assert!(!b.database.exists());
    assert_eq!(
        call(&mut connection, "session.get", json!({})).await["readScopes"][0]["name"],
        "work"
    );
    let mut writer = terminal.connect().await.unwrap();
    let mut reader = terminal.connect().await.unwrap();
    exercise(&mut writer, &mut reader, &server, &b).await;
    let denied = connection
        .request(request("memory.remember", json!({"body":"read only"})))
        .await
        .unwrap();
    assert_eq!(denied.value["error"]["data"]["code"], "SCOPE_DENIED");
    lost_reply(
        &terminal,
        TcpStream::connect((HOST, port)).await.unwrap(),
        &mut reader,
    )
    .await;
    assert_eq!(server.client.connections.available_permits(), 63);
    let second = client::register(
        HOST.into(),
        port,
        issue(&mut admin).await,
        other.clone(),
        || Ok(()),
    )
    .await
    .unwrap();
    let mut stream = authenticate(port, &second, &other, true).await;
    send(
        &mut stream,
        &Hello {
            request: scoped("cli"),
            path: Some(path.to_str().unwrap().into()),
            remote: None,
        },
    )
    .await
    .unwrap();
    let Reply::Response {
        value,
        closed: false,
    } = read(&mut stream, 4096).await.unwrap()
    else {
        panic!("second hello failed")
    };
    assert!(value["result"]["scopeId"].is_null());
    check_other(&mut stream, &mut writer).await;
    drop(stream);
    drop(admin);
    server.shutdown().await.unwrap();
    let mut offline = open(&terminal, "system-read").await;
    assert_eq!(
        call(&mut offline, "system.status", json!({})).await["upstream"]["state"],
        "unreachable"
    );
    let mut local = open(&terminal, "global-admin").await;
    assert_eq!(
        call(&mut local, "admin.worker.status", json!({})).await["state"],
        "ready"
    );
    assert_eq!(
        call(&mut local, "admin.integration.list", json!({})).await["items"],
        json!([])
    );
    let refused = local
        .request(request("admin.config.list", json!({})))
        .await
        .unwrap();
    assert_eq!(
        refused.value["error"]["data"]["code"],
        "STORAGE_UNAVAILABLE"
    );
    let server = Worker::start_initialized(&a.home, None).await.unwrap();
    sleep(Duration::from_millis(550)).await;
    assert!(
        writer
            .request(request("memory.remember", json!({"body":"stale"})))
            .await
            .unwrap()
            .closed
    );
    let mut fresh = terminal.connect().await.unwrap();
    assert_eq!(
        fresh.request(hello).await.unwrap().value["result"]["scopeId"],
        scope["scopeId"]
    );
    assert!(
        offline
            .request(request("system.status", json!({})))
            .await
            .unwrap()
            .closed
    );
    restore_and_invalidate(&server, &mut fresh).await;
    let refreshed = settings.online(&b).await.unwrap();
    assert_ne!(refreshed.upstream_database_id(), Some(id));
    let mut recovered = terminal.connect().await.unwrap();
    assert!(!recovered.request(scoped("mcp")).await.unwrap().closed);
    call(&mut recovered, "session.get", json!({})).await;
    let mut admin = open(&server, "global-admin").await;
    let mut active = authenticate(port, upstream, &env, true).await;
    call(
        &mut admin,
        "admin.remote.revoke",
        json!({"registrationId":upstream.registration_id}),
    )
    .await;
    let mut byte = [0];
    assert_eq!(
        timeout(HANDSHAKE, active.read(&mut byte))
            .await
            .unwrap()
            .unwrap(),
        0
    );
    authenticate(port, upstream, &env, false).await;
    terminal.shutdown().await.unwrap();
    server.shutdown().await.unwrap();
    let restarted = Worker::start_initialized(&a.home, None).await.unwrap();
    restarted.shutdown().await.unwrap();
}

#[tokio::test]
async fn incompatible_version_or_hash_preserves_local_administration() {
    check_versions(true).await;
}

#[tokio::test]
async fn incompatible_frames_show_both_versions() {
    check_versions(false).await;
}

async fn check_versions(tcp: bool) {
    for hash in [false, true] {
        let (_home, paths) = home();
        let listener = if tcp {
            Some(tokio::net::TcpListener::bind((HOST, 0)).await.unwrap())
        } else {
            None
        };
        let port = listener
            .as_ref()
            .map_or(1, |l| l.local_addr().unwrap().port());
        config::save(&paths.root,"worker.v1.json",&json!({"schemaVersion":1,"upstream":{"host":HOST,"port":port,"registrationId":Uuid::now_v7(),"token":"a".repeat(64)}})).unwrap();
        let worker = Worker::start_initialized(&paths.home, None).await.unwrap();
        let mut conn = worker.connect().await.unwrap();
        let (client, peer) = tokio::io::duplex(4096);
        if !tcp {
            conn.link.as_mut().unwrap().attach(client);
        }
        let peer = tokio::spawn(async move {
            // Startup also opens a private capture connection.
            let mut peer = Some(peer);
            for _ in 0..if listener.is_some() { 2 } else { 1 } {
                let mut stream: Box<dyn Stream> = match &listener {
                    Some(listener) => Box::new(listener.accept().await.unwrap().0),
                    None => Box::new(peer.take().unwrap()),
                };
                let mut v: Version = read(&mut stream, 1024).await.unwrap();
                v.application = "0.0.1".into();
                if hash {
                    v.contract = "different".into();
                } else {
                    v.relay += 1;
                }
                send(&mut stream, &v).await.unwrap();
            }
        });
        let hello = request(
            "system.hello",
            json!({"protocolVersion":1,"client":{"kind":"cli"},"connectionKind":"system-read"}),
        );
        assert!(!conn.request(hello).await.unwrap().closed);
        let info = call(&mut conn, "system.diagnose", json!({})).await;
        assert_eq!(
            info["upstream"],
            json!({"state":"incompatible","serverVersion":"0.0.1","clientVersion":APP})
        );
        let result = conn
            .request(request("memory.find", json!({})))
            .await
            .unwrap();
        assert_eq!(
            result.value["error"]["data"]["values"]["kind"],
            "RelayIncompatible"
        );
        let mut admin = open(&worker, "global-admin").await;
        call(&mut admin, "admin.worker.status", json!({})).await;
        peer.await.unwrap();
        worker.shutdown().await.unwrap();
    }
}

impl Stream for tokio::io::DuplexStream {
    fn disconnected(&mut self) -> bool {
        let mut bytes = [0];
        let mut buffer = tokio::io::ReadBuf::new(&mut bytes);
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        std::pin::Pin::new(self)
            .poll_read(&mut context, &mut buffer)
            .is_ready()
    }
}

#[tokio::test]
async fn stop_reports_an_unacknowledged_write() {
    let (_a, a) = home();
    let (_b, b) = home();
    let server = Worker::start_initialized(&a.home, None).await.unwrap();
    let registry = Arc::new(Registry::open(server.lease.as_ref().unwrap()).unwrap());
    capture::register(&b, &registry);
    let terminal = Worker::start_initialized(&b.home, None).await.unwrap();
    let mut admin = attached(&terminal, &server, &registry).await;
    let hello =
        json!({"protocolVersion":1,"client":{"kind":"cli"},"connectionKind":"global-admin"});
    admin.request(request("system.hello", hello)).await.unwrap();
    let (socket, mut peer) = tokio::io::duplex(4096);
    admin.link.as_mut().unwrap().attach(socket);
    let stop = async {
        let _: Value = read(&mut peer, 4096).await.unwrap();
        terminal.client.stop();
    };
    let (reply, ()) = tokio::join!(
        admin.request(request("admin.scope.create", json!({"name":"test"}))),
        stop
    );
    let reply = reply.unwrap();
    assert!(reply.closed);
    assert_eq!(
        reply.value["error"]["data"]["values"]["kind"],
        "RelayWriteUnknown"
    );
    terminal.shutdown().await.unwrap();
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn offline_dashboard_closes_after_its_first_request() {
    let (home, _, _) = test_link();
    let worker = Worker::start_initialized(home.path(), None).await.unwrap();
    for kind in ["system-read", "global-admin"] {
        let mut conn = worker.connect().await.unwrap();
        let (socket, _) = tokio::io::duplex(4096);
        conn.link.as_mut().unwrap().attach(socket);
        let hello =
            json!({"protocolVersion":1,"client":{"kind":"dashboard"},"connectionKind":kind});
        let reply = conn.request(request("system.hello", hello)).await.unwrap();
        assert!(!reply.closed, "{}", reply.value);
        let query = if kind == "system-read" {
            request("system.status", json!({}))
        } else {
            request(
                "dashboard.admin.execute.v1",
                json!({"schemaVersion":1,"operation":"admin.scope.list","input":{}}),
            )
        };
        let reply = conn.request(query).await.unwrap();
        assert!(reply.closed, "{}", reply.value);
    }
    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn management_survives_disconnect_after_hello() {
    let (_a, a) = home();
    let (_b, b) = home();
    let server = Worker::start_initialized(&a.home, None).await.unwrap();
    let registry = Arc::new(Registry::open(server.lease.as_ref().unwrap()).unwrap());
    capture::register(&b, &registry);
    let terminal = Worker::start_initialized(&b.home, None).await.unwrap();
    let mut admin = terminal.connect().await.unwrap();
    let (stream, peer) = tokio::io::duplex(4096);
    let task = tokio::spawn(server::serve(peer, server.client.clone(), registry.clone()));
    admin.link.as_mut().unwrap().attach(stream);
    let hello = request(
        "system.hello",
        json!({"protocolVersion":1,"client":{"kind":"cli"},"connectionKind":"global-admin"}),
    );
    let reply = admin.request(hello).await.unwrap();
    assert!(!reply.closed);
    assert_eq!(reply.value["result"]["capabilities"]["fts"], "ready");
    registry.disconnect_all();
    timeout(HANDSHAKE, task).await.unwrap().unwrap().unwrap();
    call(&mut admin, "admin.worker.status", json!({})).await;
    assert!(
        timeout(
            Duration::from_millis(20),
            admin.link.as_mut().unwrap().disconnected()
        )
        .await
        .is_err()
    );
    call(&mut admin, "admin.worker.stop", json!({})).await;
    terminal.shutdown().await.unwrap();
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn embedded_workers_use_the_same_authenticated_frames() {
    let (_a, a) = home();
    let (_b, b) = home();
    let scope = project(&a, &b);
    let server = Worker::start_initialized(&a.home, None).await.unwrap();
    let path = b.home.canonicalize().unwrap();

    let registry = Arc::new(Registry::open(server.lease.as_ref().unwrap()).unwrap());
    let code = registry.admin("admin.remote.code", &json!({})).unwrap();
    let (mut stream, peer) = tokio::io::duplex(4096);
    let task = tokio::spawn(server::serve(peer, server.client.clone(), registry.clone()));
    assert!(compatible(&negotiate(&mut stream).await.unwrap()));
    let environment = Environment::from(&LocalEnvironment::detect(&b).unwrap());
    send(
        &mut stream,
        &Handshake::Register {
            code: code["code"].as_str().unwrap().into(),
            environment,
        },
    )
    .await
    .unwrap();
    let Admission::Registered {
        registration_id,
        token,
        ..
    } = read(&mut stream, 4096).await.unwrap()
    else {
        panic!("registration failed")
    };
    task.await.unwrap().unwrap();
    config::save(&b.root,"worker.v1.json",&json!({"schemaVersion":1,"upstream":{"host":HOST,"port":1,"registrationId":registration_id,"token":token}})).unwrap();
    let terminal = Worker::start_initialized(&b.home, None).await.unwrap();
    let mut offline = open(&terminal, "system-read").await;
    let mut dashboard = terminal.connect().await.unwrap();
    let refused=dashboard.request(request("system.hello",json!({"protocolVersion":1,"client":{"kind":"dashboard"},"connectionKind":"scoped","scopeId":scope["scopeId"]}))).await.unwrap();
    assert!(refused.closed);
    assert_eq!(
        refused.value["error"]["data"]["code"],
        "STORAGE_UNAVAILABLE"
    );
    assert_eq!(
        call(&mut offline, "system.diagnose", json!({})).await["upstream"]["state"],
        "unreachable"
    );
    let mut admin = open(&terminal, "global-admin").await;
    call(&mut admin, "admin.worker.status", json!({})).await;
    call(&mut admin, "admin.integration.list", json!({})).await;
    let refused = admin
        .request(request("admin.config.list", json!({})))
        .await
        .unwrap();
    assert_eq!(
        refused.value["error"]["data"]["code"],
        "STORAGE_UNAVAILABLE"
    );
    assert!(memnive_protocol::contract::error_response().is_valid(&refused.value));
    sleep(Duration::from_millis(550)).await;
    let mut local = terminal.connect().await.unwrap();
    let (stream, peer) = tokio::io::duplex(4096);
    let task = tokio::spawn(server::serve(peer, server.client.clone(), registry.clone()));
    local.link.as_mut().unwrap().attach(stream);
    let hello = request(
        "system.hello",
        json!({"connectionKind":"scoped","protocolVersion":1,"client":{"kind":"cli"},"projectPath":path,"memoryAccess":{"readScopes":["work"],"writeScopes":[]}}),
    );
    let reply = local.request(hello.clone()).await.unwrap();
    assert_eq!(
        reply.value["result"]["scopeId"], scope["scopeId"],
        "{}",
        reply.value
    );
    assert!(
        offline
            .request(request("system.status", json!({})))
            .await
            .unwrap()
            .closed
    );
    assert_eq!(
        call(&mut local, "session.get", json!({})).await["readScopes"][0]["name"],
        "work"
    );
    let mut writer = attached(&terminal, &server, &registry).await;
    let mut reader = attached(&terminal, &server, &registry).await;
    exercise(&mut writer, &mut reader, &server, &b).await;
    let (upstream, remote) = tokio::io::duplex(65536);
    tokio::spawn(server::serve(
        remote,
        server.client.clone(),
        registry.clone(),
    ));
    lost_reply(&terminal, upstream, &mut reader).await;
    let other = Environment {
        id: memnive_core::EnvironmentId::from_bytes([7; 16]).to_string(),
        name: "another device".into(),
        os: "Linux".into(),
        os_version: "6".into(),
    };
    let code = registry.admin("admin.remote.code", &json!({})).unwrap();
    let Admission::Registered {
        registration_id: other_id,
        token: other_token,
        ..
    } = registry
        .register(code["code"].as_str().unwrap(), &other, Instant::now())
        .unwrap()
    else {
        panic!("register another device")
    };
    let (mut stream, peer) = tokio::io::duplex(4096);
    let other_task = tokio::spawn(server::serve(peer, server.client.clone(), registry.clone()));
    negotiate(&mut stream).await.unwrap();
    send(
        &mut stream,
        &Handshake::Authenticate {
            registration_id: other_id,
            token: other_token,
            environment: other.clone(),
        },
    )
    .await
    .unwrap();
    assert!(matches!(
        read(&mut stream, 4096).await.unwrap(),
        Admission::Accepted { .. }
    ));
    send(
        &mut stream,
        &Hello {
            request: scoped("cli"),
            path: Some(path.to_str().unwrap().into()),
            remote: None,
        },
    )
    .await
    .unwrap();
    let Reply::Response {
        value,
        closed: false,
    } = read(&mut stream, 4096).await.unwrap()
    else {
        panic!("second hello")
    };
    assert!(value["result"]["scopeId"].is_null());
    check_other(&mut stream, &mut writer).await;
    let id = registry.database_id().unwrap();
    restore_and_invalidate(&server, &mut writer).await;
    assert_ne!(registry.database_id().unwrap(), id);
    let mut recovered = attached(&terminal, &server, &registry).await;
    assert!(!recovered.request(scoped("mcp")).await.unwrap().closed);
    call(&mut recovered, "session.get", json!({})).await;
    registry
        .admin(
            "admin.remote.revoke",
            &json!({"registrationId":registration_id}),
        )
        .unwrap();
    timeout(HANDSHAKE, task).await.unwrap().unwrap().unwrap();
    assert!(!other_task.is_finished());
    let lost = recovered
        .request(request("system.diagnose", json!({})))
        .await
        .unwrap();
    assert!(lost.closed);
    assert_eq!(
        lost.value["result"]["value"]["upstream"]["state"],
        "unreachable"
    );
    drop(stream);
    other_task.await.unwrap().unwrap();
    call(&mut admin, "admin.worker.status", json!({})).await;
    call(&mut admin, "admin.worker.stop", json!({})).await;
    terminal.shutdown().await.unwrap();
    assert!(!b.database.exists());
    server.shutdown().await.unwrap();
    // A cancelled listener can still hold a reference to the old registry.
    let restarted = Worker::start_initialized(&a.home, None).await.unwrap();
    drop(registry);
    restarted.shutdown().await.unwrap();
    let crate::worker::storage::Storage::Available { core, .. } =
        crate::worker::storage::Storage::open(&a)
    else {
        panic!("server storage")
    };
    let environments = core
        .list_environments(&memnive_core::Cancel::new())
        .unwrap();
    let saved = environments
        .iter()
        .find(|env| env.id.to_string() == other.id)
        .unwrap()
        .history
        .last()
        .unwrap();
    assert_eq!(saved.info.name, other.name);
    assert_eq!(saved.info.os, other.os);
    assert_eq!(saved.info.os_version, other.os_version);
}

async fn restore_local_bundle(admin: &mut WorkerConnection) {
    let backup = call(admin, "admin.backup.create", json!({"kind":"manual"})).await;
    assert_eq!(backup["format"], "local-bundle");
    let id = &backup["backupId"];
    let plan = call(
        admin,
        "admin.backup.restore",
        json!({"backupId":id,"dryRun":true}),
    )
    .await;
    call(admin, "admin.backup.restore", json!({
        "backupId":id,"confirmedBackupId":id,
        "expectedConfigRevision":plan["configRevision"],"confirmedManifestDigest":plan["manifestDigest"]
    })).await;
}

async fn restore_and_invalidate(server: &Worker, stale: &mut WorkerConnection) {
    let mut admin = open(server, "global-admin").await;
    restore_local_bundle(&mut admin).await;
    assert!(
        stale
            .request(request("memory.find", json!({"words":"asteroid"})))
            .await
            .unwrap()
            .closed
    );
}

fn scoped(kind: &str) -> Value {
    request(
        "system.hello",
        json!({"protocolVersion":1,"client":{"kind":kind},"connectionKind":"scoped","externalSessionId":"relay-test","memoryAccess":{"readScopes":["work"],"writeScopes":["work"],"writeScope":"work"}}),
    )
}

async fn attached(
    terminal: &Worker,
    server: &Worker,
    registry: &Arc<Registry>,
) -> WorkerConnection {
    let mut conn = terminal.connect().await.unwrap();
    let (local, remote) = tokio::io::duplex(65536);
    tokio::spawn(server::serve(
        remote,
        server.client.clone(),
        registry.clone(),
    ));
    conn.link.as_mut().unwrap().attach(local);
    conn
}

async fn exercise(
    writer: &mut WorkerConnection,
    reader: &mut WorkerConnection,
    server: &Worker,
    paths: &PlatformPaths,
) {
    for (kind, conn) in [("mcp", &mut *writer), ("cli", &mut *reader)] {
        let hello = conn.request(scoped(kind)).await.unwrap();
        assert!(!hello.closed, "{}", hello.value);
        assert_eq!(
            call(conn, "session.get", json!({})).await["writeScope"]["name"],
            "work"
        );
    }
    let secret = "Authorization: Bearer abcdefghijklmnop";
    let input = json!({"body":format!("asteroid {secret}"),"sourceTag":secret});
    let mut expected = input.clone();
    crate::worker::dispatcher::protect(&paths.home, &mut expected, Some("relay-test")).unwrap();
    assert!(!expected.to_string().contains("abcdefghijklmnop"));
    let saved = call(writer, "memory.remember", input.clone()).await;
    assert_eq!(saved, call(reader, "memory.remember", input).await);
    let id = &saved["id"];
    let target = json!({"kind":"memory","id":id});
    let get = json!({"target":target});
    let value = call(reader, "memory.get", get.clone()).await;
    assert_eq!(value["record"]["body"], expected["body"]);
    let attrs = &value["record"]["attributes"];
    assert_eq!(attrs["sourceTag"], expected["sourceTag"]);
    assert!(attrs.get("environment").is_none());
    assert_eq!(attrs["savedTimeZone"], client::time_zone().unwrap());
    assert_eq!(
        call(writer, "memory.context", get.clone()).await["context"]["conversationId"],
        expected["conversationId"]
    );
    for (method, params) in [
        ("memory.find", json!({"sourceTag":secret})),
        (
            "memory.search",
            json!({"query":"asteroid","sourceTag":secret}),
        ),
    ] {
        assert_eq!(
            call(reader, method, params).await["hits"][0]["ref"]["id"],
            *id
        );
    }
    assert!(call(reader, "admin.config.list", json!({})).await["values"].is_array());
    let mut direct = open(server, "system-read").await;
    assert_eq!(
        call(&mut direct, "memory.get", get.clone()).await["record"]["body"],
        expected["body"]
    );
    assert!(!paths.database.exists());
    for method in [
        "system.status",
        "system.diagnose",
        "system.work",
        "profile.list",
        "topic.list",
    ] {
        let data = call(reader, method, json!({})).await;
        if matches!(method, "system.status" | "system.diagnose") {
            assert!(memnive_protocol::contract::operation_output(method, &data));
            assert_eq!(data["upstream"]["state"], "connected");
            assert_eq!(data["local"]["ingestion"]["pendingCount"], 0);
        }
    }
    for (method, input) in [
        (
            "memory.find",
            json!({"words":"asteroid","scopes":[Uuid::new_v4()]}),
        ),
        (
            "memory.remember",
            json!({"scope":Uuid::new_v4(),"body":"denied"}),
        ),
    ] {
        let result = writer.request(request(method, input)).await.unwrap();
        assert_eq!(
            result.value["error"]["data"]["code"], "SCOPE_DENIED",
            "{}",
            result.value
        );
    }
    let preview = call(
        reader,
        "memory.forget",
        json!({"mode":"preview","targets":[target]}),
    )
    .await;
    let execute = json!({"mode":"execute","scope":preview["scope"],"ids":[id],"confirmation":preview["confirmation"]});
    assert_eq!(
        call(writer, "memory.forget", execute).await["ids"],
        json!([id])
    );
    assert!(call(reader, "memory.get", get).await["record"].is_null());
}

async fn check_other(stream: &mut impl Stream, writer: &mut WorkerConnection) {
    use memnive_protocol::relay::Operation;
    let save = Operation {
        persona_enabled: false,
        request: request("memory.remember", json!({"body":"from another device"})),
        time_zone: Some("Pacific/Honolulu".into()),
    };
    send(stream, &save).await.unwrap();
    let Reply::Response { value, .. } = read(stream, 65536).await.unwrap() else {
        panic!("save")
    };
    let id = &value["result"]["value"]["id"];
    assert!(id.is_string(), "{value}");
    let get = json!({"target":{"kind":"memory","id":id}});
    let value = call(writer, "memory.get", get.clone()).await;
    let attrs = &value["record"]["attributes"];
    assert_eq!(attrs["savedTimeZone"], "Pacific/Honolulu");
    assert!(attrs["environment"]["name"].is_string());
    send(
        stream,
        &Operation {
            persona_enabled: false,
            request: request("memory.get", get),
            time_zone: None,
        },
    )
    .await
    .unwrap();
    let Reply::Response { value, .. } = read(stream, 65536).await.unwrap() else {
        panic!("get")
    };
    let attrs = &value["result"]["value"]["record"]["attributes"];
    assert_eq!(attrs["savedTimeZone"], "Pacific/Honolulu");
    assert!(attrs.get("environment").is_none());
}

// Forward the write, hold the committed reply, then lose the connection.
async fn lost_reply(
    terminal: &Worker,
    mut upstream: impl Stream + 'static,
    reader: &mut WorkerConnection,
) {
    let mut writer = terminal.connect().await.unwrap();
    let (local, mut downstream) = tokio::io::duplex(65536);
    writer.link.as_mut().unwrap().attach(local);
    let (saved, receipt) = tokio::sync::oneshot::channel();
    let (disconnect, wait) = tokio::sync::oneshot::channel();
    let proxy = tokio::spawn(async move {
        for _ in 0..3 {
            let frame: Value = read(&mut downstream, 65536).await.unwrap();
            send(&mut upstream, &frame).await.unwrap();
            let reply: Value = read(&mut upstream, 65536).await.unwrap();
            send(&mut downstream, &reply).await.unwrap();
        }
        let frame: Value = read(&mut downstream, 65536).await.unwrap();
        assert!(!frame.to_string().contains("abcdefghijklmnop"));
        assert!(frame["request"]["params"]["conversationId"].is_string());
        assert!(frame["timeZone"].is_string());
        send(&mut upstream, &frame).await.unwrap();
        let reply: Value = read(&mut upstream, 65536).await.unwrap();
        saved
            .send(reply["value"]["result"]["value"].clone())
            .unwrap();
        wait.await.unwrap();
    });
    let hello = writer.request(scoped("mcp")).await.unwrap();
    assert!(!hello.closed);
    let input = json!({"body":"lostreceipt Authorization: Bearer abcdefghijklmnop","sourceTag":"Authorization: Bearer abcdefghijklmnop"});
    let write = request("memory.remember", input.clone());
    let writing = tokio::spawn(async move { writer.request(write).await.unwrap() });
    let stored = timeout(HANDSHAKE, receipt).await.unwrap().unwrap();
    assert!(stored["id"].is_string());
    let page = timeout(
        HANDSHAKE,
        call(reader, "memory.find", json!({"words":"lostreceipt"})),
    )
    .await
    .unwrap();
    assert_eq!(page["hits"].as_array().unwrap().len(), 1);
    assert!(!writing.is_finished());
    disconnect.send(()).unwrap();
    proxy.await.unwrap();
    let response = writing.await.unwrap();
    assert!(response.closed);
    let data = &response.value["error"]["data"];
    assert_eq!(data["values"]["kind"], "RelayWriteUnknown");
    assert_eq!(data["retryable"], false);
    assert_eq!(call(reader, "memory.remember", input).await, stored);
}

mod admin;
mod capture;
mod persona;
#[path = "../../../tests/relay_contract.rs"]
mod relay_contract;
#[cfg(feature = "cli")]
mod upload;

#[test]
fn registry_rejects_noncanonical_environments() {
    let (_home, paths) = home();
    let (_lease, registry) = registry_for(&paths);
    let mut env = Environment::from(&LocalEnvironment::detect(&paths).unwrap());
    let code = registry.admin("admin.remote.code", &json!({})).unwrap();
    let code = code["code"].as_str().unwrap();
    let canonical = memnive_core::EnvironmentId::from_bytes([0xab; 16]).to_string();
    for id in [canonical.replace('-', ""), canonical.to_uppercase()] {
        env.id = id;
        assert!(matches!(
            registry.register(code, &env, Instant::now()).unwrap(),
            Admission::Rejected
        ));
    }
    env.id = canonical;
    let Admission::Registered {
        registration_id,
        token,
        ..
    } = registry.register(code, &env, Instant::now()).unwrap()
    else {
        panic!("code consumed")
    };
    env.id = env.id.replace('-', "");
    assert!(
        registry
            .authenticate(&registration_id, &token, &env)
            .is_none()
    );
}

fn test_link() -> (tempfile::TempDir, Link, tokio::io::DuplexStream) {
    let (home, paths) = home();
    config::save(&paths.root,"worker.v1.json",&json!({"schemaVersion":1,"upstream":{"host":HOST,"port":1,"registrationId":Uuid::now_v7(),"token":"a".repeat(64)}})).unwrap();
    let client = Client::new(
        Settings::read(&paths).unwrap().unwrap(),
        Environment::from(&LocalEnvironment::detect(&paths).unwrap()),
        paths.home,
    );
    let mut link = Link::new(Arc::new(client));
    let (stream, peer) = tokio::io::duplex(4096);
    link.attach(stream);
    (home, link, peer)
}

#[tokio::test]
async fn invalid_inputs_never_cross_the_relay() {
    let (_home, mut link, mut peer) = test_link();
    for &(method, ..) in memnive_protocol::methods::PERMISSIONS {
        if !memnive_protocol::methods::relay_enabled(method) {
            continue;
        }
        let input = request(method, json!({"invalidField":"secret"}));
        let reply = timeout(Duration::from_secs(1), link.forward(&input, method))
            .await
            .expect(method)
            .unwrap();
        assert_eq!(
            reply.value["error"]["data"]["code"], "INVALID_ARGUMENT",
            "{method}"
        );
        assert!(!reply.closed);
    }
    let method = "memory.remember";
    let input = request(method, json!({"body":"hello","speaker":"sk-aaaaaaaaaaaaa"}));
    let reply = timeout(HANDSHAKE, link.forward(&input, method))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reply.value["error"]["data"]["code"], "INVALID_ARGUMENT");
    let method = "persona.http-context";
    let input = request(
        method,
        json!({"session":"a".repeat(64),"turn":"b".repeat(64),"query":"Evening"}),
    );
    let reply = timeout(HANDSHAKE, link.forward(&input, method))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reply.value["error"]["data"]["code"], "SCOPE_DENIED");
    assert!(!reply.closed);
    let method = "admin.scope.create";
    let input = request(
        method,
        json!({"name":"work","aliases":[{"kind":"gitRemote","value":"https://user:secret@example.com"}]}),
    );
    let reply = timeout(HANDSHAKE, link.forward(&input, method))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reply.value["error"]["data"]["code"], "INVALID_ARGUMENT");
    assert!(!reply.closed);
    assert!(
        timeout(Duration::from_millis(20), peer.read_u8())
            .await
            .is_err()
    );
}

async fn forwarded(
    link: &mut Link,
    peer: &mut tokio::io::DuplexStream,
    input: &Value,
    output: Value,
) -> Value {
    let method = input["method"].as_str().unwrap();
    let receive = async {
        let frame: relay::Operation = read(peer, 4096).await.unwrap();
        let value = json!({"jsonrpc":"2.0","id":frame.request["id"],
            "result":{"ok":true,"requestId":frame.request["requestId"],"value":output}});
        send(
            peer,
            &Reply::Response {
                value,
                closed: false,
            },
        )
        .await
        .unwrap();
        frame.request
    };
    let (reply, wire) = timeout(HANDSHAKE, async {
        tokio::join!(link.forward(input, method), receive)
    })
    .await
    .unwrap();
    let reply = reply.unwrap();
    assert!(!reply.closed, "{}", reply.value);
    assert_eq!(reply.value["result"]["ok"], true);
    wire
}

#[tokio::test]
async fn scope_aliases_cross_the_relay_without_credentials() {
    let (_home, mut link, mut peer) = test_link();
    let aliases = json!([
        {"kind":"gitRemote","value":"https://user:secret@example.com/team/work.git?token=secret"},
        {"kind":"displayName","value":"work"}
    ]);
    let clean = json!([
        {"kind":"gitRemote","value":"example.com/team/work"},
        {"kind":"displayName","value":"work"}
    ]);
    let create = request(
        "admin.scope.create",
        json!({"name":"work","aliases":aliases}),
    );
    let scope = Uuid::new_v4();
    let created = json!({"scopeId":scope});
    let wire = forwarded(&mut link, &mut peer, &create, created).await;
    assert_eq!(wire["params"]["aliases"], clean);
    assert!(!wire.to_string().contains("secret"));
    let update = request(
        "admin.scope.update",
        json!({"scopeId":scope,"aliases":aliases,"expectedAliases":aliases}),
    );
    let updated = json!({"scopeId":scope,"aliases":clean,"paths":[],"name":"work","allowEmbedding":false,"allowGeneration":false});
    let wire = forwarded(&mut link, &mut peer, &update, updated).await;
    assert_eq!(wire["params"]["aliases"], clean);
    assert_eq!(wire["params"]["expectedAliases"], clean);
    assert!(!wire.to_string().contains("secret"));
}

#[tokio::test]
async fn oversized_relay_writes_send_nothing_and_keep_the_connection() {
    let (_home, mut link, mut peer) = test_link();
    let remember = request("memory.remember", json!({"body":"a://:x@".repeat(140000)}));
    let mut create = request(
        "admin.scope.create",
        json!({"name":"work","paths":vec![".";1024]}),
    );
    // Leave room for the relay envelope but not for 1024 absolute paths.
    create["id"] = json!("a".repeat(frame::MAX_JSON_PAYLOAD_BYTES - 8192));
    for input in [remember, create] {
        let original = relay::Operation {
            persona_enabled: false,
            request: input.clone(),
            time_zone: None,
        };
        encode(&original).unwrap();
        let reply = link
            .forward(&input, input["method"].as_str().unwrap())
            .await
            .unwrap();
        assert_eq!(reply.value["error"]["data"]["code"], "PAYLOAD_TOO_LARGE");
        assert_eq!(
            reply.value["error"]["data"]["requestId"],
            input["requestId"]
        );
        assert!(!reply.closed);
        let next = request("admin.scope.list", json!({}));
        assert_eq!(
            forwarded(&mut link, &mut peer, &next, json!({"items":[]})).await,
            next
        );
    }
}

#[test]
fn failed_diagnosis_warns_only_after_an_attempt() {
    for state in ["unchecked", "unreachable", "rejected", "incompatible"] {
        let info = diagnosis(&status(state));
        assert!(memnive_protocol::contract::operation_output(
            "system.diagnose",
            &info
        ));
        assert_eq!(
            info["checks"][0]["state"],
            if state == "unchecked" {
                "skipped"
            } else {
                "warning"
            },
            "{state}"
        );
    }
}

#[test]
fn relay_hash_covers_shared_responses_and_dashboard_envelopes() {
    let contracts = relay::contracts();
    for source in [
        include_str!("../../../../../contracts/generated/dashboard/admin-request.schema.v1.json"),
        include_str!("../../../../../contracts/generated/dashboard/admin-response.schema.v1.json"),
        include_str!("../../../../../contracts/generated/common/core-result.schema.v1.json"),
        include_str!("../../../../../contracts/generated/ipc/error-response.schema.v1.json"),
    ] {
        let schema: Value = serde_json::from_str(source).unwrap();
        let mut changed = contracts.clone();
        let part = changed
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|item| **item == schema)
            .expect("shared response contract");
        part["additionalProperties"] = json!("changed");
        assert_ne!(
            crate::encoding::sha256_hex(changed.to_string()),
            version().contract
        );
    }
}

#[tokio::test]
async fn relay_sockets_enable_keepalive() {
    let socket = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None).unwrap();
    socket.set_nonblocking(true).unwrap();
    let stream = TcpStream::from_std(socket.into()).unwrap();
    configure(&stream).unwrap();
    assert!(socket2::SockRef::from(&stream).keepalive().unwrap());
}

#[tokio::test]
async fn upstream_hello_error_leaves_local_management_available() {
    for kind in ["scoped", "system-read", "global-admin"] {
        let (_home, paths) = home();
        config::save(&paths.root,"worker.v1.json",&json!({"schemaVersion":1,"upstream":{"host":HOST,"port":1,"registrationId":Uuid::now_v7(),"token":"a".repeat(64)}})).unwrap();
        let worker = Worker::start_initialized(&paths.home, None).await.unwrap();
        let mut conn = worker.connect().await.unwrap();
        let (local, mut peer) = tokio::io::duplex(65536);
        conn.link.as_mut().unwrap().attach(local);
        let upstream = tokio::spawn(async move {
            negotiate(&mut peer).await.unwrap();
            let _: Handshake = read(&mut peer, 4096).await.unwrap();
            send(
                &mut peer,
                &Admission::Accepted {
                    database_id: Uuid::new_v4().to_string(),
                },
            )
            .await
            .unwrap();
            let hello: Hello = read(&mut peer, 65536).await.unwrap();
            let value = memnive_protocol::error::RpcError::internal()
                .response(&hello.request["id"], Some(&hello.request["requestId"]));
            send(
                &mut peer,
                &Reply::Response {
                    value,
                    closed: true,
                },
            )
            .await
            .unwrap();
        });
        let hello = if kind == "scoped" {
            scoped("cli")
        } else {
            request(
                "system.hello",
                json!({"protocolVersion":1,"client":{"kind":"cli"},"connectionKind":kind}),
            )
        };
        let reply = conn.request(hello).await.unwrap();
        upstream.await.unwrap();
        assert_eq!(reply.closed, kind == "scoped", "{}", reply.value);
        match kind {
            "scoped" => assert_eq!(reply.value["error"]["data"]["code"], "INTERNAL"),
            "system-read" => assert_eq!(
                call(&mut conn, "system.diagnose", json!({})).await["upstream"]["state"],
                "unreachable"
            ),
            _ => {
                call(&mut conn, "admin.worker.status", json!({})).await;
                let probe = conn
                    .request(request("admin.scope.list", json!({"limit":1})))
                    .await
                    .unwrap();
                assert_eq!(probe.value["error"]["data"]["code"], "STORAGE_UNAVAILABLE");
                call(&mut conn, "admin.worker.stop", json!({})).await;
            }
        }
        worker.shutdown().await.unwrap();
    }
}
