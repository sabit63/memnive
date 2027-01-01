use super::*;
use crate::mcp::tests::reconnect::{connected, receive, reply, session};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};

const AUTH: &str = "Authorization: Bearer custom+/==\r\n";
const INIT: &str = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}"#;
const PING: &str = r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#;

type TestState = State<Box<dyn Fn() -> std::future::Ready<io::Result<McpServer>> + Send + Sync>>;

fn state(workers: Arc<Mutex<Vec<DuplexStream>>>) -> Arc<TestState> {
    state_with_token(workers, digest("custom+/=="))
}

fn state_with_token(workers: Arc<Mutex<Vec<DuplexStream>>>, token: Token) -> Arc<TestState> {
    let home = tempfile::tempdir().unwrap();
    Arc::new(State {
        policy: HttpPolicy::Standard,
        token,
        connect: Box::new(move || {
            let (mut server, peer) = connected(home.path());
            server.initialized = false;
            workers.lock().unwrap().push(peer);
            std::future::ready(Ok(server))
        }),
        sessions: Mutex::default(),
    })
}

async fn send(socket: &mut DuplexStream, method: &str, headers: &str, body: &str) {
    let length = if headers.contains("Content-Length:") {
        String::new()
    } else {
        format!("Content-Length: {}\r\n", body.len())
    };
    let request = format!(
        "{method} /mcp HTTP/1.1\r\nHost: tail.example\r\nConnection: close\r\n{headers}Content-Type: application/json\r\n{length}\r\n{body}"
    );
    socket.write_all(request.as_bytes()).await.unwrap();
}

async fn exchange(state: &Arc<TestState>, headers: &str, body: &str, status: u16) -> String {
    request(state, "POST", headers, body, status).await
}

async fn request(
    state: &Arc<TestState>,
    method: &str,
    headers: &str,
    body: &str,
    status: u16,
) -> String {
    let (mut client, socket) = tokio::io::duplex(16384);
    let driver = async {
        send(&mut client, method, headers, body).await;
        let mut reply = String::new();
        client.read_to_string(&mut reply).await.unwrap();
        assert!(reply.starts_with(&format!("HTTP/1.1 {status} ")), "{reply}");
        reply
    };
    tokio::join!(state.clone().serve_connection(socket), driver).1
}

fn session_headers(response: &str) -> String {
    let id = response
        .lines()
        .find_map(|line| line.strip_prefix("mcp-session-id: "))
        .unwrap();
    format!("{AUTH}Mcp-Session-Id: {id}\r\n")
}

#[tokio::test]
async fn http_boundary_and_idle_session_eviction() {
    let state = state(Arc::default());
    for headers in ["", "Authorization: Bearer wrong\r\n"] {
        assert!(
            exchange(&state, headers, INIT, 401)
                .await
                .contains("www-authenticate: Bearer")
        );
    }
    exchange(&state, &format!("{AUTH}Origin: null\r\n"), INIT, 403).await;
    request(&state, "GET", AUTH, "", 405).await;
    exchange(
        &state,
        &format!("{AUTH}Content-Length: 8388609\r\n"),
        "",
        413,
    )
    .await;
    exchange(&state, AUTH, "{", 400).await;
    exchange(&state, AUTH, PING, 400).await;
    exchange(
        &state,
        &format!("{AUTH}Mcp-Session-Id: missing\r\n"),
        PING,
        404,
    )
    .await;
    let first = exchange(&state, AUTH, INIT, 200).await;
    assert!(first.contains(r#""protocolVersion":"2025-06-18""#));
    let headers = session_headers(&first);
    exchange(
        &state,
        &format!("{headers}MCP-Protocol-Version: bad\r\n"),
        PING,
        400,
    )
    .await;
    exchange(
        &state,
        &headers,
        r#"{"jsonrpc":"2.0","id":3,"result":{}}"#,
        202,
    )
    .await;
    let another = session_headers(&exchange(&state, AUTH, INIT, 200).await);
    request(&state, "DELETE", &another, "", 200).await;
    exchange(&state, &another, PING, 404).await;
    for _ in 0..SESSION_LIMIT {
        exchange(&state, AUTH, INIT, 200).await;
    }
    exchange(&state, &headers, PING, 404).await;
}

#[tokio::test]
async fn a_running_request_survives_disconnect_and_session_eviction() {
    let worker = Arc::default();
    let state = state(Arc::clone(&worker));
    let headers = session_headers(&exchange(&state, AUTH, INIT, 200).await);
    let mut worker = worker.lock().unwrap().pop().unwrap();
    exchange(
        &state,
        &headers,
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        202,
    )
    .await;
    let call = r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"memory_read","arguments":{"action":"session"}}}"#;
    let (mut client, socket) = tokio::io::duplex(4096);
    let connection = tokio::spawn(state.clone().serve_connection(socket));
    send(&mut client, "POST", &headers, call).await;
    tokio::time::timeout(Duration::from_secs(5), async {
        let request = receive(&mut worker).await;
        assert_eq!(request["method"], "session.get");
        drop(client);
        connection.await.unwrap();
        for _ in 0..SESSION_LIMIT {
            exchange(&state, AUTH, INIT, 200).await;
        }
        reply(
            &mut worker,
            &request,
            &serde_json::json!({"ok":true,"requestId":request["requestId"],"value":session()}),
        )
        .await;
        assert!(
            exchange(&state, &headers, PING, 200)
                .await
                .contains(r#""id":2"#)
        );
        drop(worker);
        exchange(&state, &headers, PING, 404).await;
    })
    .await
    .unwrap();
}

#[test]
fn token_file_is_private_stable_and_never_replaces_invalid_input() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join(".memnive");
    platform::ensure_private_directory(&root).unwrap();
    let path = root.join("mcp.token");
    let load = || load_token(&root, &path);
    std::thread::scope(|scope| {
        let one = scope.spawn(load);
        let two = load().unwrap();
        assert!(one.join().unwrap().unwrap() == two);
    });
    platform::read_private_file(&path).unwrap();
    for value in ["custom+/==", "custom+/==\n", "custom+/==\r\n"] {
        std::fs::write(&path, value).unwrap();
        assert!(load().unwrap() == (digest("custom+/=="), true));
    }
    for value in ["", "\n", "two lines\nsecret", "not valid", "日本語"] {
        std::fs::write(&path, value).unwrap();
        assert!(load().is_err());
        assert!(std::fs::read_to_string(&path).unwrap() == value);
    }
}

#[test]
fn resolved_default_and_short_tokens_warn_independently() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join(".memnive");
    platform::ensure_private_directory(&root).unwrap();
    let default = root.join("mcp.token");
    for path in [None, Some(default.as_path())] {
        let loaded = listener_token(home.path(), path).unwrap();
        for policy in [HttpPolicy::ReadOnly, HttpPolicy::NoForget] {
            let notices = loaded.notices(policy).collect::<Vec<_>>();
            assert_eq!(notices.len(), 1);
            assert!(notices[0].starts_with("Warning: The default mcp.token is shared"));
        }
    }
    let custom = root.join("custom.token");
    let loaded = listener_token(home.path(), Some(&custom)).unwrap();
    assert!(loaded.notices(HttpPolicy::ReadOnly).next().is_none());
    for path in [&default, &custom] {
        std::fs::write(path, "short-token==========\n").unwrap();
        let loaded = listener_token(home.path(), Some(path)).unwrap();
        assert!(loaded.digest == digest("short-token=========="));
        let notices = loaded.notices(HttpPolicy::NoForget).collect::<Vec<_>>();
        assert_eq!(notices.len(), if path == &default { 2 } else { 1 });
        assert!(notices.last().unwrap().contains("fewer than 16"));
        assert!(!notices.join(" ").contains("short-token"));
    }
}

#[tokio::test]
async fn custom_listener_tokens_are_private_stable_and_isolated() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join(".memnive");
    let private = home.path().join("tokens");
    for dir in [&root, &private] {
        platform::ensure_private_directory(dir).unwrap();
    }
    let default = listener_token(home.path(), None).unwrap().path;
    assert_eq!(default, root.join("mcp.token"));
    let original = std::fs::read(&default).unwrap();
    let listener = |name: &str| {
        let path = private.join(name);
        let ListenerToken {
            path: resolved,
            digest: token,
            ..
        } = listener_token(home.path(), Some(&path)).unwrap();
        assert_eq!(resolved, path);
        platform::read_private_file(&path).unwrap();
        assert!(listener_token(home.path(), Some(&path)).unwrap().digest == token);
        let secret = std::fs::read_to_string(path).unwrap();
        (
            state_with_token(Arc::default(), token),
            format!("Authorization: Bearer {}\r\n", secret.trim_end()),
        )
    };
    let (first, a) = listener("first.token");
    let (second, b) = listener("second.token");
    exchange(&first, &a, INIT, 200).await;
    exchange(&second, &b, INIT, 200).await;
    exchange(&first, &b, INIT, 401).await;
    exchange(&second, &a, INIT, 401).await;
    assert_eq!(std::fs::read(default).unwrap(), original);
}

#[test]
fn custom_token_rejects_missing_parents_and_unsafe_paths_without_repair() {
    let home = tempfile::tempdir().unwrap();
    let private = home.path().join("tokens");
    let path = private.join("listener");
    platform::ensure_private_directory(&home.path().join(".memnive")).unwrap();
    let load = || listener_token(home.path(), Some(&path));
    assert!(load().is_err());
    assert!(!private.exists());
    platform::ensure_private_directory(&private).unwrap();
    load().unwrap();
    std::fs::write(&path, "not valid").unwrap();
    assert!(load().is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "not valid");
    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt, symlink};
        std::fs::write(&path, "valid").unwrap();
        for (target, loose, strict) in [(&path, 0o644, 0o600), (&private, 0o755, 0o700)] {
            let set = |mode| {
                std::fs::set_permissions(target, std::fs::Permissions::from_mode(mode)).unwrap();
            };
            set(loose);
            assert!(load().is_err());
            assert_eq!(
                std::fs::metadata(target).unwrap().permissions().mode() & 0o777,
                loose
            );
            set(strict);
        }
        let target = private.join("real");
        std::fs::rename(&path, &target).unwrap();
        symlink(&target, &path).unwrap();
        assert!(load().is_err());
        assert!(path.is_symlink());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "valid");
        let alias = home.path().join("alias");
        symlink(&private, &alias).unwrap();
        assert!(listener_token(home.path(), Some(&alias.join("real"))).is_err());
    }
}

async fn listed(client: &(Arc<TestState>, String)) -> Value {
    let response = exchange(
        &client.0,
        &client.1,
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/list"}"#,
        200,
    )
    .await;
    let response: Value = serde_json::from_str(response.split_once("\r\n\r\n").unwrap().1).unwrap();
    response["result"]["tools"].clone()
}

async fn capture_session(home: &Path, log: Option<&str>) -> (Arc<TestState>, String) {
    http_session(McpServer::connect(home, options(home, log)).await.unwrap()).await
}

fn options(home: &Path, log: Option<&str>) -> crate::mcp::ConnectionOptions {
    use crate::mcp::ConnectionOptions;
    use memnive_protocol::access::MemoryAccess;
    let mut read_scopes = vec!["work".to_owned(), "log".to_owned()];
    if let Some(scope) = log
        && !read_scopes.iter().any(|read_scope| read_scope == scope)
    {
        read_scopes.push(scope.to_owned());
    }
    ConnectionOptions {
        conversations: None,
        persona: Default::default(),
        has_hooks: false,
        project_path: home.into(),
        connection: "http-test".into(),
        session: None,
        access: MemoryAccess {
            read_scopes,
            capture_scope: log.map(str::to_owned),
            ..Default::default()
        },
        admin: false,
    }
}

async fn http_session(server: McpServer) -> (Arc<TestState>, String) {
    session_with_policy(server, HttpPolicy::Standard).await
}

fn state_for_server(server: McpServer, policy: HttpPolicy) -> Arc<TestState> {
    let server = Mutex::new(Some(server));
    Arc::new(State {
        policy,
        token: digest("custom+/=="),
        connect: Box::new(move || std::future::ready(Ok(server.lock().unwrap().take().unwrap()))),
        sessions: Mutex::default(),
    })
}

async fn session_with_policy(server: McpServer, policy: HttpPolicy) -> (Arc<TestState>, String) {
    let state = state_for_server(server, policy);
    let init = exchange(&state, AUTH, INIT, 200).await;
    if policy == HttpPolicy::ReadOnly {
        assert!(init.contains("read-only"));
        assert!(!init.contains("memory_write") && !init.contains("memory_forget"));
    }
    let headers = session_headers(&init);
    exchange(
        &state,
        &headers,
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        202,
    )
    .await;
    (state, headers)
}

async fn call(client: &(Arc<TestState>, String), name: &str, args: Value) -> Value {
    let body = serde_json::json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":name,"arguments":args}});
    let reply = exchange(&client.0, &client.1, &body.to_string(), 200).await;
    let response: Value = serde_json::from_str(reply.split_once("\r\n\r\n").unwrap().1).unwrap();
    response["result"].clone()
}

#[tokio::test]
async fn http_rejects_admin_connectors_for_every_policy() {
    let home = tempfile::tempdir().unwrap();
    for policy in [
        HttpPolicy::Standard,
        HttpPolicy::NoForget,
        HttpPolicy::ReadOnly,
    ] {
        let (mut server, _peer) = connected(home.path());
        server.admin = true;
        let state = state_for_server(server, policy);
        exchange(&state, AUTH, INIT, 503).await;
    }
}

#[tokio::test]
async fn listener_policy_controls_advertising_direct_calls_and_live_session_permissions() {
    use crate::mcp::tests::reconnect::with_worker;
    use memnive_protocol::access::PersonaSelection;
    let (home, worker, _) = persona::setup().await;
    let connect = async |policy| {
        let mut options = options(home.path(), None);
        options.access.read_scopes = vec!["work".into(), "missing".into()];
        if policy == HttpPolicy::ReadOnly {
            options.persona = PersonaSelection::Disabled;
        } else {
            options.access.write_scopes = vec!["work".into()];
            options.access.write_scope = Some("work".into());
        }
        let server = with_worker(&worker, McpServer::connect(home.path(), options))
            .await
            .unwrap();
        session_with_policy(server, policy).await
    };
    let standard = connect(HttpPolicy::Standard).await;
    let limited = connect(HttpPolicy::NoForget).await;
    let read = connect(HttpPolicy::ReadOnly).await;
    for (client, names, write, forget) in [
        (
            &standard,
            json!(["memory_read", "memory_write", "memory_forget"]),
            true,
            true,
        ),
        (
            &limited,
            json!(["memory_read", "memory_write"]),
            true,
            false,
        ),
        (&read, json!(["memory_read"]), false, false),
    ] {
        let admin = call(client, "memory_admin", json!({"action":"memory.forget"})).await;
        assert_eq!(admin["isError"], true, "{admin}");
        assert!(admin.to_string().contains("SCOPE_DENIED"), "{admin}");
        let tools = listed(client).await;
        let listed_names: Vec<_> = tools
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| &tool["name"])
            .collect();
        assert_eq!(json!(listed_names), names);
        assert_eq!(tools[0]["annotations"]["readOnlyHint"], true);
        assert_eq!(tools[0]["annotations"]["idempotentHint"], true);
        assert!(!tools[0].to_string().contains("persona_context"));
        let status = call(client, "memory_read", json!({"action":"status"})).await;
        assert_eq!(status["isError"], false, "{status}");
        assert!(status.get("structuredContent").is_none());
        assert!(crate::mcp::tests::text(&status).contains("`work` llm"));
        let result = call(client, "memory_read", json!({"action":"session"})).await;
        assert_eq!(result["isError"], false, "{result}");
        assert_eq!(
            result["structuredContent"],
            json!({
                "text":result["content"][0]["text"], "readOnly": !write, "allowedTools":names,
                "allowedActions":{"read":true,"write":write,"forget":forget,"capture":false,"persona":false},
                "readScopes":["work"], "writeScopes":if write { vec!["work"] } else { vec![] },
                "defaultScope":write.then_some("work"), "captureScope":null,
                "captureEnabled":false, "personaEnabled":false
            })
        );
    }
    let remember = json!({"action":"remember","content":"Orion"});
    let saved = call(&limited, "memory_write", remember.clone()).await;
    assert_eq!(saved["isError"], false, "{saved}");
    let reference = &saved["structuredContent"]["ref"];
    let preview = json!({"action":"preview","scope":"work","refs":[reference]});
    let selected = call(&standard, "memory_forget", preview.clone()).await;
    assert_eq!(selected["isError"], false, "{selected}");
    let execute = &selected["structuredContent"]["nextCalls"][0]["arguments"];
    assert_eq!(execute["action"], "execute");
    for client in [&limited, &read] {
        for args in [&preview, execute] {
            let result = call(client, "memory_forget", args.clone()).await;
            assert_eq!(result["isError"], true, "{result}");
            assert!(
                result["content"][0]["text"]
                    .as_str()
                    .unwrap()
                    .contains("SCOPE_DENIED")
            );
        }
    }
    for (tool, args) in [
        ("memory_write", remember),
        ("memory_write", json!({"action":"capture"})),
        ("memory_write", json!({"action":"capture_turn"})),
        ("memory_persona_context", json!({})),
        ("memory_write", json!({"action":"persona_turn"})),
        ("memory_read", json!({"action":"persona_context"})),
        ("memory_read", json!({"action":"persona_direction"})),
    ] {
        let result = call(&read, tool, args).await;
        assert_eq!(result["isError"], true, "{result}");
        assert!(
            result["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("SCOPE_DENIED")
        );
    }
    let get = call(
        &read,
        "memory_read",
        json!({"action":"get","ref":reference}),
    )
    .await;
    assert!(
        get["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Orion"),
        "{get}"
    );
    let forgotten = call(&standard, "memory_forget", execute.clone()).await;
    assert_eq!(forgotten["isError"], false, "{forgotten}");
    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn http_session_preserves_stdio_markdown_and_reports_capture_only_grants() {
    use crate::mcp::tests::reconnect::with_worker;
    let (home, worker, _) = persona::setup().await;
    let options = options(home.path(), Some("log"));
    let mut server = with_worker(&worker, McpServer::connect(home.path(), options))
        .await
        .unwrap();
    let args = json!({"action":"session"});
    let stdio = server.call_tool("memory_read", args.clone()).await;
    assert_eq!(stdio["isError"], false, "{stdio}");
    assert!(stdio.get("structuredContent").is_none());
    let client = http_session(server).await;
    let http = call(&client, "memory_read", args).await;
    assert_eq!(http["content"], stdio["content"]);
    let permissions = &http["structuredContent"];
    assert_eq!(permissions["text"], stdio["content"][0]["text"]);
    assert_eq!(permissions["captureScope"], "log");
    assert_eq!(permissions["captureEnabled"], false);
    assert_eq!(permissions["readOnly"], false);
    assert_eq!(permissions["allowedActions"]["write"], false);
    assert_eq!(permissions["allowedActions"]["forget"], true);
    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn http_capture_uses_only_the_log_and_checks_the_live_switch() {
    use crate::platform::config::{self, Config, ScopePermission};
    use serde_json::json;
    let db = memnive_core::testing::TestDb::new();
    let main = db.scope("work");
    let log = db.scope("log");
    let home = crate::mcp::tests::home(&db);
    let set_capture = |allow_capture| {
        let mut config = Config::default();
        config.scope_permissions.insert(
            log.to_string(),
            ScopePermission {
                log_of: Some(main),
                allow_capture,
                ..Default::default()
            },
        );
        config::save(&home.path().join(".memnive/config.json"), &config).unwrap();
    };
    set_capture(true);
    let worker = crate::mcp::tests::start(home.path()).await;
    let client = capture_session(home.path(), Some("log")).await;
    let read = |args| call(&client, "memory_read", args);
    let capture = |args| call(&client, "memory_write", args);
    let session = read(json!({"action":"session"})).await;
    let text = session["content"][0]["text"].as_str().unwrap();
    assert!(
        text.contains("Capture scope: `log`") && text.contains("Capture: true"),
        "{text}"
    );

    let message = json!({"action":"capture","speaker":"user","conversationId":"muse/会話#1",
        "content":"pulsar ghp_synthetic12345678901234567890", "observedAt":"2026-01-02T03:04:05Z"});
    for (key, value) in [
        ("scope", "work"),
        ("speaker", "system"),
        ("observedAt", "yesterday"),
    ] {
        let mut invalid = message.clone();
        invalid[key] = json!(value);
        assert_eq!(capture(invalid).await["isError"], true);
    }
    let saved = capture(message.clone()).await;
    assert_eq!(saved["isError"], false, "{saved}");
    let reference = &saved["structuredContent"]["ref"];
    assert!(reference.is_string());
    let retry = capture_session(home.path(), Some("log")).await;
    assert_eq!(
        call(&retry, "memory_write", message.clone()).await["structuredContent"]["ref"],
        *reference
    );
    let mut retimed = message.clone();
    retimed["observedAt"] = json!("2026-01-02T03:04:07Z");
    let retried = capture(retimed).await;
    assert_eq!(retried["isError"], false, "{retried}");
    assert_eq!(
        retried["structuredContent"],
        json!({"status":"skipped","stored":false,"reason":"alreadyCaptured"})
    );
    let record = read(json!({"action":"get","ref":reference})).await;
    let text = record["content"][0]["text"].as_str().unwrap();
    assert!(
        text.contains("pulsar") && !text.contains("ghp_synthetic"),
        "{text}"
    );
    assert!(text.contains("Observed: 2026-01-02T03:04:05"), "{text}");
    let found = read(json!({"action":"find","scopes":["log"],"words":"pulsar"})).await;
    assert!(
        found["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains(reference.as_str().unwrap()),
        "{found}"
    );
    for (key, value) in [("conversationId", "another"), ("speaker", "assistant")] {
        let mut distinct = message.clone();
        distinct[key] = json!(value);
        let other = capture(distinct).await;
        assert_eq!(other["isError"], false, "{other}");
        assert_ne!(other["structuredContent"]["ref"], *reference);
    }

    let mut repeated = json!({"action":"capture","speaker":"assistant","content":"OK",
        "conversationId":"muse/会話#1","messageId":"reply-1"});
    let first = capture(repeated.clone()).await;
    let first_ref = &first["structuredContent"]["ref"];
    assert!(first_ref.is_string(), "{first}");
    assert_eq!(
        call(&retry, "memory_write", repeated.clone()).await["structuredContent"]["ref"],
        *first_ref
    );
    repeated["messageId"] = json!("reply-2");
    let second = capture(repeated).await;
    assert!(second["structuredContent"]["ref"].is_string(), "{second}");
    assert_ne!(second["structuredContent"]["ref"], *first_ref);

    let skipped = json!({"action":"capture","speaker":"assistant","conversationId":"muse/会話#1","content":"unrecorded"});
    let unset = capture_session(home.path(), None).await;
    let result = call(&unset, "memory_write", skipped.clone()).await;
    assert_eq!(result["isError"], false, "{result}");
    assert_eq!(
        result["structuredContent"],
        json!({"status":"skipped","stored":false,"reason":"captureScopeUnset"})
    );

    for (scope, content) in [
        ("missing", "missingcapturesentinel"),
        ("work", "workcapturesentinel"),
    ] {
        let unavailable = capture_session(home.path(), Some(scope)).await;
        let result = call(
            &unavailable,
            "memory_write",
            json!({"action":"capture","speaker":"assistant","conversationId":"muse/会話#1","content":content}),
        )
        .await;
        assert_eq!(result["isError"], true, "{result}");
        assert!(
            result["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("FAILED_PRECONDITION"),
            "{result}"
        );
        let found = read(json!({"action":"find","scopes":["work","log"],"words":content})).await;
        assert_eq!(found["isError"], false, "{found}");
        assert!(
            !found["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("Ref: "),
            "{found}"
        );
    }

    set_capture(false);
    let result = capture(skipped).await;
    assert_eq!(result["isError"], false, "{result}");
    assert_eq!(
        result["structuredContent"],
        json!({"status":"skipped","stored":false,"reason":"captureOff"})
    );
    let session = read(json!({"action":"session"})).await;
    let text = session["content"][0]["text"].as_str().unwrap();
    assert!(
        text.contains("Capture scope: `log`") && text.contains("Capture: false"),
        "{text}"
    );
    let found = read(json!({"action":"find","words":"unrecorded"})).await;
    assert_eq!(found["isError"], false, "{found}");
    assert!(
        !found["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Ref: "),
        "{found}"
    );
    worker.shutdown().await.unwrap();
}

mod persona {
    use super::*;
    use crate::{
        Worker,
        mcp::tests::reconnect::with_worker,
        platform::config::{self, Config, ScopePermission},
    };
    use memnive_protocol::access::PersonaSelection;
    use serde_json::json;
    use uuid::Uuid;

    type Client = (Arc<TestState>, String);

    pub(super) async fn setup() -> (tempfile::TempDir, Worker, Config) {
        let home = tempfile::tempdir().unwrap();
        crate::keys::MemoryKeyStore::for_home(home.path())
            .unwrap()
            .ensure_base_keys()
            .unwrap();
        let paths = platform::PlatformPaths::for_home(home.path()).unwrap();
        platform::ensure_private_directory(&paths.root.join("data")).unwrap();
        let core = memnive_core::Core::open(paths.database).unwrap();
        let create = |name| {
            core.create_scope(name, &[], &[], &memnive_core::Cancel::new())
                .unwrap()
        };
        let main = create("work");
        let log = create("log");
        drop(core);
        let worker = Worker::start_initialized(home.path(), None).await.unwrap();
        admin_call(
            &worker,
            "admin.persona.create",
            json!({"personaId":"mira","dryRun":false,
                "seedJson":json!({"name":"Mira","profile":"Evening","beliefs":[]}).to_string(),
                "backgroundsJson":json!([{"text":"Orion background"}]).to_string()}),
        )
        .await;
        let mut config = Config {
            persona_id: Some("mira".into()),
            ..Default::default()
        };
        config.scope_permissions.insert(
            log.to_string(),
            ScopePermission {
                log_of: Some(main),
                ..Default::default()
            },
        );
        config::save(&home.path().join(".memnive/config.json"), &config).unwrap();
        (home, worker, config)
    }

    async fn connect(
        home: &Path,
        worker: &Worker,
        log: Option<&str>,
        id: Option<&str>,
    ) -> io::Result<Client> {
        let mut options = options(home, log);
        if log.is_none() {
            options.access.read_scopes.clear();
        }
        if let Some(id) = id {
            options.persona = PersonaSelection::Explicit(id.into());
        }
        let server = with_worker(worker, McpServer::connect(home, options)).await?;
        Ok(http_session(server).await)
    }

    async fn success(client: &Client, tool: &str, args: Value) -> Value {
        let ordinary_read = tool == "memory_read" && args["action"] != "session";
        let context = tool == "memory_persona_context";
        let result = call(client, tool, args).await;
        assert_eq!(result["isError"], false, "{result}");
        if ordinary_read {
            assert!(result.get("structuredContent").is_none(), "{result}");
            return result["content"][0].clone();
        }
        if context {
            assert_eq!(
                serde_json::from_str::<Value>(result["content"][0]["text"].as_str().unwrap())
                    .unwrap(),
                result["structuredContent"]
            );
        }
        result["structuredContent"].clone()
    }

    fn turn(id: &str) -> Value {
        json!({"action":"persona_turn","conversationId":"Muse/会話","turnId":id,
            "prompt":format!("question{id}"),"reply":format!("answer{id}")})
    }

    async fn session(client: &Client) -> String {
        let result = call(client, "memory_read", json!({"action":"session"})).await;
        assert_eq!(result["isError"], false, "{result}");
        result["content"][0]["text"].as_str().unwrap().to_owned()
    }

    #[tokio::test]
    async fn hookless_remember_retries_across_http_sessions_only_with_explicit_id() {
        let (home, worker, _) = setup().await;
        let connect = async || {
            let mut options = options(home.path(), None);
            options.access.write_scopes = vec!["work".into()];
            options.access.write_scope = Some("work".into());
            let server = with_worker(&worker, McpServer::connect(home.path(), options))
                .await
                .unwrap();
            http_session(server).await
        };
        let first = connect().await;
        let next = connect().await;
        let mut input =
            json!({"action":"remember","content":"Orion","idempotencyKey":"thread/会話"});
        let saved = success(&first, "memory_write", input.clone()).await;
        assert!(saved["ref"].is_string());
        assert_eq!(success(&next, "memory_write", input.clone()).await, saved);
        input["content"] = json!("changed");
        let conflict = call(&next, "memory_write", input.clone()).await;
        assert_eq!(conflict["isError"], true, "{conflict}");
        assert!(conflict.to_string().contains("CONFLICT"), "{conflict}");
        input["idempotencyKey"] = json!("another");
        assert_ne!(success(&next, "memory_write", input).await, saved);
        let grouped = success(
            &first,
            "memory_write",
            json!({"action":"remember","content":"Vega","idempotencyKey":"different"}),
        )
        .await;
        let found = call(
            &first,
            "memory_read",
            json!({"action":"search","query":"Vega","conversationOf":saved["ref"]}),
        )
        .await;
        assert_eq!(found["isError"], false, "{found}");
        assert!(
            found["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains(grouped["ref"].as_str().unwrap()),
            "{found}"
        );
        let ordinary = json!({"action":"remember","content":"Orion"});
        let original = success(&first, "memory_write", ordinary.clone()).await;
        assert_ne!(original, saved);
        assert_eq!(
            success(&first, "memory_write", ordinary.clone()).await,
            original
        );
        assert_ne!(success(&next, "memory_write", ordinary).await, original);
        worker.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn capture_turn_retries_match_individual_messages_across_sessions() {
        let (home, worker, config) = setup().await;
        let first = connect(home.path(), &worker, Some("log"), None)
            .await
            .unwrap();
        assert!(
            listed(&first).await[1]["inputSchema"]
                .to_string()
                .contains("capture_turn")
        );
        let pair = json!({"action":"capture_turn","conversationId":"chat","turnId":"one","prompt":"question","reply":"answer"});
        let off = success(&first, "memory_write", pair.clone()).await;
        assert_eq!(off["user"]["reason"], "captureOff");
        assert_eq!(off["assistant"], off["user"]);
        enable_capture(&worker, &config).await;
        let saved = success(&first, "memory_write", pair.clone()).await;
        let next = connect(home.path(), &worker, Some("log"), None)
            .await
            .unwrap();
        assert_eq!(success(&next, "memory_write", pair.clone()).await, saved);
        assert_ne!(saved["user"]["ref"], saved["assistant"]["ref"]);
        for (speaker, field) in [("user", "prompt"), ("assistant", "reply")] {
            let message = json!({"action":"capture","speaker":speaker,"content":pair[field],"conversationId":"chat","messageId":"one"});
            assert!(saved[speaker]["ref"].is_string(), "{saved}");
            assert_eq!(
                success(&next, "memory_write", message).await,
                saved[speaker]
            );
        }
        worker.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn incremental_context_survives_reconnect_but_resets_on_worker_restart() {
        let (home, worker, _) = setup().await;
        let home = home.path();
        let query = |id: &str| {
            json!({"conversationId":"Muse/会話",
            "turnId":id,"query":"Orion","contextMode":"incremental"})
        };
        let first = connect(home, &worker, None, Some("mira")).await.unwrap();
        let result = success(&first, "memory_persona_context", query("one")).await;
        assert_eq!(result["contextKind"], "full");
        let full = result["context"].as_str().unwrap();
        assert!(
            full.contains("Evening") && full.contains("Orion background"),
            "{full}"
        );
        assert_eq!(
            success(&first, "memory_persona_context", query("one")).await,
            result
        );
        let mut pair = turn("one");
        pair["contextTicket"] = result["contextTicket"].clone();
        assert_eq!(
            success(&first, "memory_write", pair).await["contextSupplied"],
            true
        );
        let next = connect(home, &worker, None, Some("mira")).await.unwrap();
        let slim = success(&next, "memory_persona_context", query("two")).await;
        assert_eq!(slim["contextKind"], "incremental");
        let text = slim["context"].as_str().unwrap();
        assert!(
            text.contains("Respond as Mira.")
                && !text.contains("Evening")
                && !text.contains("Orion background"),
            "{slim}"
        );
        let mut explicit = query("three");
        explicit["contextMode"] = json!("full");
        let mut default = query("four");
        default.as_object_mut().unwrap().remove("contextMode");
        for input in [explicit, default] {
            let value = success(&next, "memory_persona_context", input).await;
            assert!(
                value["context"].as_str().unwrap().contains("Evening"),
                "{value}"
            );
        }
        worker.shutdown().await.unwrap();
        let worker = Worker::start_initialized(home, None).await.unwrap();
        let after = connect(home, &worker, None, Some("mira")).await.unwrap();
        let reset = success(&after, "memory_persona_context", query("five")).await;
        assert_eq!(reset["contextKind"], "full");
        assert!(
            reset["context"].as_str().unwrap().contains("Evening"),
            "{reset}"
        );
        worker.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn http_and_cui_report_the_same_live_permissions_and_text_only_search() {
        let (home, worker, _) = setup().await;
        for persona in [
            PersonaSelection::Disabled,
            PersonaSelection::Explicit("mira".into()),
        ] {
            let mut options = options(home.path(), None);
            let enabled = matches!(persona, PersonaSelection::Explicit(_));
            options.persona = persona;
            let server = with_worker(&worker, McpServer::connect(home.path(), options.clone()))
                .await
                .unwrap();
            let http = http_session(server).await;
            let mut cui = with_worker(
                &worker,
                McpServer::connect_for_tools(home.path(), options, None),
            )
            .await
            .unwrap();
            let args = json!({"action":"session"});
            let session = cui.cui_call("memory_read", args.clone()).await;
            assert!(
                memnive_protocol::contract::cui_tool_call().is_valid(&session),
                "{session}"
            );
            let grants = &session["structuredContent"];
            assert_eq!(*grants, success(&http, "memory_read", args).await);
            assert_eq!(grants["personaEnabled"], enabled);
            assert_eq!(grants["readOnly"], !enabled);
            assert_eq!(
                grants["allowedTools"],
                if enabled {
                    json!(crate::mcp::HOOKLESS_TOOLS)
                } else {
                    json!(["memory_read"])
                }
            );
            assert_eq!(
                grants["allowedActions"],
                json!({
                    "read":true,"write":enabled,"forget":enabled,"persona":enabled,"capture":false
                })
            );
            let args = json!({"action":"search","query":"Orion"});
            let found = cui.cui_call("memory_read", args.clone()).await;
            assert!(
                found["text"].is_string() && found.get("structuredContent").is_none(),
                "{found}"
            );
            assert!(success(&http, "memory_read", args).await["text"].is_string());
        }
        worker.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn hookless_tools_inherit_persona_and_tag_both_kinds_of_work_capture() {
        let (home, worker, config) = setup().await;
        let home = home.path();
        enable_capture(&worker, &config).await;
        let options = options(home, Some("log"));
        let capture = json!({"action":"capture","speaker":"user","conversationId":"shared","content":"standalone"});
        let http = connect(home, &worker, Some("log"), Some("mira"))
            .await
            .unwrap();
        success(&http, "memory_write", capture.clone()).await;
        success(&http, "memory_write", turn("http")).await;
        for source in [None, Some("writer.foo-2_1")] {
            let mut tools = with_worker(
                &worker,
                McpServer::connect_for_tools(home, options.clone(), source),
            )
            .await
            .unwrap();
            let list = tools.cui_list().await;
            assert!(memnive_protocol::contract::cui_tools_list().is_valid(&list));
            assert!(
                list.to_string().contains("persona_context")
                    && list.to_string().contains("persona_turn")
            );
            let tag = source.unwrap_or("cli");
            let message = tools.cui_call("memory_write", capture.clone()).await;
            let schema = memnive_protocol::contract::cui_tool_call();
            assert!(schema.is_valid(&message));
            assert!(message["structuredContent"]["ref"].is_string(), "{message}");
            let mut pair = turn(tag);
            let query = json!({"conversationId":pair["conversationId"],
                "turnId":tag,"query":"Orion","contextMode":if source.is_none() {"full"} else {"incremental"}});
            let result = tools.cui_call("memory_persona_context", query).await;
            assert!(schema.is_valid(&result));
            // Explicit full did not register the conversation for incremental delivery.
            assert_eq!(
                result["structuredContent"]["contextKind"], "full",
                "{result}"
            );
            assert_eq!(
                serde_json::from_str::<Value>(result["text"].as_str().unwrap()).unwrap(),
                result["structuredContent"]
            );
            pair["contextTicket"] = result["structuredContent"]["contextTicket"].clone();
            let saved = tools.cui_call("memory_write", pair).await;
            assert!(schema.is_valid(&saved));
            assert_eq!(saved["structuredContent"]["captured"], true, "{saved}");
            assert_eq!(
                saved["structuredContent"]["contextSupplied"], true,
                "{saved}"
            );
            for source in [tag, "mcp-http"] {
                let hits = tools
                    .worker(
                        "memory.find",
                        json!({"sourceTag":source}),
                        &Uuid::now_v7().to_string(),
                    )
                    .await
                    .unwrap();
                let rows = hits["hits"].as_array().unwrap();
                assert_eq!(rows.len(), 3, "{source}: {hits}");
                assert!(
                    rows.iter()
                        .all(|row| row["record"]["attributes"]["sourceTag"] == source)
                );
            }
        }

        worker.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn direction_tools_stay_listed_across_post_startup_selection() {
        let (home, worker, mut config) = setup().await;
        let home = home.path();
        let file = home.join(".memnive/config.json");
        config.persona_id = None;
        config::save(&file, &config).unwrap();
        let mut hooked = options(home, None);
        hooked.has_hooks = true;
        let mut stdio = with_worker(
            &worker,
            McpServer::connect_for_host(home, hooked, Some(crate::hook::Host::Codex)),
        )
        .await
        .unwrap();
        let list = stdio.list_tools();
        assert!(list.to_string().contains("persona_direction_set"));
        let read = json!({"action":"persona_direction"});
        assert_eq!(
            stdio.call_tool("memory_read", read.clone()).await["isError"],
            true
        );
        config.persona_id = Some("mira".into());
        config::save(&file, &config).unwrap();
        // A connection initializes the newly configured selection.
        let _selected = connect(home, &worker, None, Some("mira")).await.unwrap();
        assert_eq!(stdio.list_tools(), list);
        let reply = stdio.call_tool("memory_read", read).await;
        assert_eq!(reply["isError"], false, "{reply}");
        worker.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn direction_is_shared_by_http_tools_and_hooked_stdio() {
        let (home, worker, _) = setup().await;
        let home = home.path();
        let http = connect(home, &worker, None, Some("mira")).await.unwrap();
        let mut tools = with_worker(
            &worker,
            McpServer::connect_for_tools(home, options(home, None), None),
        )
        .await
        .unwrap();
        let mut hooked = options(home, None);
        hooked.has_hooks = true;
        let mut stdio = with_worker(
            &worker,
            McpServer::connect_for_host(home, hooked, Some(crate::hook::Host::Codex)),
        )
        .await
        .unwrap();
        for list in [
            listed(&http).await,
            tools.cui_list().await["tools"].take(),
            stdio.list_tools()["tools"].take(),
        ] {
            assert_eq!(list[0]["name"], "memory_read");
            assert_eq!(list[0]["annotations"]["readOnlyHint"], true);
            assert_eq!(list[0]["annotations"]["idempotentHint"], true);
            let list = list.to_string();
            assert!(list.contains("persona_direction_set") && list.contains("current turn"));
        }
        let status = json!({"action":"status"});
        let result = success(&http, "memory_read", status.clone()).await;
        assert!(
            result["text"]
                .as_str()
                .unwrap()
                .contains("Storage: available")
        );
        let current = tools.cui_call("memory_read", status.clone()).await;
        assert!(current.get("structuredContent").is_none(), "{current}");
        let reply = stdio.call_tool("memory_read", status).await;
        assert_eq!(reply["isError"], false, "{reply}");
        assert!(reply.get("structuredContent").is_none());
        assert_eq!(current["text"], reply["content"][0]["text"]);
        let read = json!({"action":"persona_direction"});
        let current = tools.cui_call("memory_read", read.clone()).await;
        assert!(current.get("structuredContent").is_none(), "{current}");
        let field = |label: &str| {
            current["text"]
                .as_str()
                .unwrap()
                .lines()
                .find_map(|line| line.strip_prefix(label))
                .unwrap()
        };
        let set = json!({"action":"persona_direction_set","statement":"Practice listening.",
            "expectedStateVersion":field("stateVersion = ").parse::<u64>().unwrap(),
            "expectedPersonaGeneration":field("personaGeneration = ")});
        let value = success(&http, "memory_write", set).await;
        assert_eq!(value["changed"], true);
        let shown = stdio.call_tool("memory_read", read.clone()).await;
        assert!(
            shown["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("Practice listening.")
        );
        let clear = tools.cui_call("memory_write",json!({"action":"persona_direction_clear",
            "expectedStateVersion":value["stateVersion"],"expectedPersonaGeneration":value["personaGeneration"]})).await;
        assert!(memnive_protocol::contract::cui_tool_call().is_valid(&clear));
        let value = &clear["structuredContent"];
        assert_eq!(value["source"], "cleared", "{clear}");
        let reset = stdio.call_tool("memory_write",json!({"action":"persona_direction_reset",
            "expectedStateVersion":value["stateVersion"],"expectedPersonaGeneration":value["personaGeneration"]})).await;
        assert_eq!(reset["structuredContent"]["source"], "seed", "{reset}");
        let shown = call(&http, "memory_read", read).await;
        assert!(shown.get("structuredContent").is_none(), "{shown}");
        assert!(
            shown["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("No learning direction")
        );
        worker.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn stdio_and_disabled_tool_clients_do_not_expose_turn_actions() {
        let (home, worker, _) = setup().await;
        let home = home.path();
        let options = options(home, None);
        let mut disabled = options.clone();
        disabled.persona = PersonaSelection::Disabled;
        let mut off = with_worker(&worker, McpServer::connect_for_tools(home, disabled, None))
            .await
            .unwrap();
        let disabled_list = off.cui_list().await;
        assert!(memnive_protocol::contract::cui_tools_list().is_valid(&disabled_list));
        assert_eq!(disabled_list["ok"], true);
        for action in ["persona_context", "persona_turn", "persona_direction"] {
            assert!(!disabled_list.to_string().contains(action));
        }
        let mut hooked = options;
        hooked.has_hooks = true;
        let mut stdio = with_worker(
            &worker,
            McpServer::connect_for_host(home, hooked, Some(crate::hook::Host::Codex)),
        )
        .await
        .unwrap();
        for server in [&mut off, &mut stdio] {
            let list = server.list_tools().to_string();
            assert!(!list.contains("persona_context") && !list.contains("persona_turn"));
            assert_eq!(
                server.call_tool("memory_write", turn("blocked")).await["isError"],
                true
            );
            let query = json!({"conversationId":"chat","turnId":"blocked","query":"Orion"});
            assert_eq!(
                server.call_tool("memory_persona_context", query).await["isError"],
                true
            );
        }
        worker.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn restore_epoch_requires_fresh_http_context_without_splitting_turns() {
        let (home, worker, _) = setup().await;
        let paths = platform::PlatformPaths::for_home(home.path()).unwrap();
        let client = connect(home.path(), &worker, None, Some("mira"))
            .await
            .unwrap();
        let mut pair = turn("restore");
        let query = json!({"conversationId":pair["conversationId"],
            "turnId":pair["turnId"],"query":"Orion"});
        pair["contextTicket"] =
            success(&client, "memory_persona_context", query.clone()).await["contextTicket"]
                .clone();
        let assert_expired = async |pair: &Value| {
            let rejected = call(&client, "memory_write", pair.clone()).await;
            assert_eq!(rejected["isError"], true, "{rejected}");
            let error = rejected.to_string();
            assert!(
                error.contains("CONFLICT") && error.contains("expired after restore"),
                "{error}"
            );
        };
        for _ in 0..2 {
            crate::worker::advance_restore_epoch(&paths).unwrap();
            assert_expired(&pair).await;
            let fresh = success(&client, "memory_persona_context", query.clone()).await;
            assert_ne!(fresh["contextTicket"], pair["contextTicket"]);
            assert_expired(&pair).await;
            pair["contextTicket"] = fresh["contextTicket"].clone();
            assert_eq!(
                success(&client, "memory_write", pair.clone()).await["contextSupplied"],
                true
            );
        }
        let db = rusqlite::Connection::open(paths.root.join("personas/mira/persona.db")).unwrap();
        assert_eq!(
            db.query_row("SELECT count(*) FROM shared_turn", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            1
        );
        let mut mismatch = turn("unissued");
        mismatch["contextTicket"] = json!("never-issued");
        assert_eq!(
            success(&client, "memory_write", mismatch).await["contextSupplied"],
            false
        );
        let mut other = turn("other");
        other["contextTicket"] = pair["contextTicket"].clone();
        assert_eq!(
            success(&client, "memory_write", other).await["contextSupplied"],
            false
        );
        worker.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn persona_http_requires_opt_in_and_binds_ticket_across_sessions() {
        let (home, worker, _) = setup().await;
        let home = home.path();
        let missing = connect(home, &worker, None, Some("missing")).await;
        assert!(missing.err().unwrap().to_string().contains("NOT_FOUND"));
        let file = home.join(".memnive/personas/mira/creation.v1.json");
        let complete = std::fs::read(&file).unwrap();
        let mut state: Value = serde_json::from_slice(&complete).unwrap();
        state["complete"] = json!(false);
        std::fs::write(&file, state.to_string()).unwrap();
        let unfinished = connect(home, &worker, None, Some("mira")).await;
        assert!(unfinished.err().unwrap().to_string().contains("NOT_FOUND"));
        std::fs::write(file, complete).unwrap();
        let plain = connect(home, &worker, None, None).await.unwrap();
        assert!(!session(&plain).await.contains("persona"));
        let tools = listed(&plain).await;
        // Shared Scope descriptions mention personaConversation even without opt-in.
        for action in ["persona_context", "persona_turn"] {
            assert!(!tools.to_string().contains(action), "{action}");
        }
        assert_eq!(tools[0]["annotations"]["readOnlyHint"], true);
        let capture = json!({"action":"capture","conversationId":"ordinary",
            "speaker":"user","content":"separate work message"});
        assert_eq!(
            success(&plain, "memory_write", capture).await["reason"],
            "captureScopeUnset"
        );
        let query = json!({"conversationId":"Muse/会話","turnId":"one","query":"Orion"});
        assert_eq!(
            call(&plain, "memory_persona_context", query.clone()).await["isError"],
            true
        );
        assert_eq!(
            call(&plain, "memory_write", turn("one")).await["isError"],
            true
        );
        let first = connect(home, &worker, None, Some("mira")).await.unwrap();
        let tools = listed(&first).await;
        assert_eq!(tools[0]["annotations"]["readOnlyHint"], true);
        assert_eq!(tools[0]["annotations"]["idempotentHint"], true);
        assert!(
            !tools[0]["inputSchema"]
                .to_string()
                .contains("persona_context")
        );
        assert!(tools[0].get("outputSchema").is_none());
        assert_eq!(tools[3]["name"], "memory_persona_context");
        assert_eq!(
            tools[3]["annotations"],
            json!({"readOnlyHint":false,"idempotentHint":false,"destructiveHint":false,"openWorldHint":false})
        );
        let mut legacy = query.clone();
        legacy["action"] = json!("persona_context");
        let error = call(&first, "memory_read", legacy).await;
        assert_eq!(error["isError"], true);
        assert!(error.to_string().contains("memory_persona_context"));
        assert!(!tools[1].to_string().contains("capture_turn"));
        let mut capture = turn("no");
        capture["action"] = json!("capture_turn");
        let denied = call(&first, "memory_write", capture).await;
        assert_eq!(denied["isError"], true);
        assert!(denied.to_string().contains("persona_turn"));
        assert!(tools[1]["inputSchema"].to_string().contains("persona_turn"));
        let status = session(&first).await;
        for label in [
            "Persona enabled: true",
            "Persona turn saving: true",
            "persona notes",
            "persona background",
            "Capture: false",
        ] {
            assert!(status.contains(label), "{status}");
        }
        let notes = scope_before(&status, "` (persona notes)");
        let background = scope_before(&status, "` (persona background");
        assert_eq!(refs(&first, background, "Orion").await.len(), 1);
        let rejected = call(&first, "memory_write", json!({"action":"remember","scope":notes,"idempotencyKey":"key","content":"Vega preference"})).await;
        assert_eq!(rejected["isError"], true);
        assert!(
            rejected.to_string().contains("idempotencyKey"),
            "{rejected}"
        );
        success(
            &first,
            "memory_write",
            json!({
                "action":"remember","scope":notes,"content":"Vega preference"
            }),
        )
        .await;
        assert_eq!(refs(&first, notes, "Vega").await.len(), 1);
        let context = call(&first, "memory_persona_context", query.clone()).await;
        let ticket = &context["structuredContent"]["contextTicket"];
        assert!(ticket.is_string(), "{context}");
        assert_eq!(
            serde_json::from_str::<Value>(context["content"][0]["text"].as_str().unwrap()).unwrap(),
            context["structuredContent"]
        );
        assert!(
            context["structuredContent"]["context"]
                .as_str()
                .unwrap()
                .contains("Mira")
        );
        let next = connect(home, &worker, None, Some("mira")).await.unwrap();
        assert_eq!(
            success(&next, "memory_persona_context", query).await["contextTicket"],
            *ticket
        );
        let mut pair = turn("one");
        pair["contextTicket"] = ticket.clone();
        let saved = success(&next, "memory_write", pair.clone()).await;
        assert_eq!(
            saved,
            json!({"stored":true,"status":"stored","contextSupplied":true,"captured":false})
        );
        assert_eq!(success(&first, "memory_write", turn("one")).await, saved);
        pair["prompt"] = json!("changed");
        let rejected = call(&first, "memory_write", pair.clone()).await;
        assert!(
            rejected["isError"] == true && rejected.to_string().contains("CONFLICT"),
            "{rejected}"
        );
        pair["turnId"] = json!("two");
        assert_eq!(
            success(&first, "memory_write", pair.clone()).await["contextSupplied"],
            false
        );
        pair["turnId"] = json!("one");
        pair["conversationId"] = json!("another");
        assert_eq!(
            success(&first, "memory_write", pair).await["contextSupplied"],
            false
        );
        let db =
            rusqlite::Connection::open(home.join(".memnive/personas/mira/persona.db")).unwrap();
        let counts: (i64, i64) = db
            .query_row(
                "SELECT count(*),sum(context_supplied) FROM shared_turn",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(counts, (3, 1));
        worker.shutdown().await.unwrap();
    }

    async fn refs(client: &Client, scope: &str, word: &str) -> Vec<String> {
        let found = success(
            client,
            "memory_read",
            json!({"action":"find","scopes":[scope],"words":word,"kinds":["memory"]}),
        )
        .await;
        found["text"]
            .as_str()
            .unwrap()
            .lines()
            .filter_map(|line| Some(line.strip_prefix("Ref: `")?.strip_suffix('`')?.to_owned()))
            .collect()
    }

    async fn enable_capture(worker: &Worker, config: &Config) {
        let scope = config.scope_permissions.keys().next().unwrap();
        admin_call(
            worker,
            "admin.scope.update",
            json!({"scopeId":scope,"allowCapture":true}),
        )
        .await;
    }

    async fn admin_call(worker: &Worker, method: &str, params: Value) {
        let mut admin = worker.connect().await.unwrap();
        for (method, params) in [
            (
                "system.hello",
                json!({"protocolVersion":1,"connectionKind":"global-admin","client":{"kind":"cli"}}),
            ),
            (method, params),
        ] {
            let reply = admin.request(json!({"jsonrpc":"2.0","id":1,"requestId":Uuid::now_v7(),"method":method,"params":params})).await.unwrap().value;
            assert!(
                reply.get("result").is_some() && reply["result"]["ok"] != false,
                "{reply}"
            );
        }
    }

    async fn interrupt_link(home: &Path, worker: &Worker, config: Config) -> Client {
        enable_capture(worker, &config).await;
        let client = connect(home, worker, Some("log"), Some("mira"))
            .await
            .unwrap();
        let capture = home.join(".memnive/capture");
        platform::ensure_private_directory(&capture).unwrap();
        let blocked = capture.join("persona-linking");
        std::fs::write(&blocked, b"").unwrap();
        let mut pair = turn("interrupted");
        let context = success(
            &client,
            "memory_persona_context",
            json!({
                "conversationId":pair["conversationId"],
                "turnId":pair["turnId"],"query":"Orion"
            }),
        )
        .await;
        pair["contextTicket"] = context["contextTicket"].clone();
        let failed = call(&client, "memory_write", pair).await;
        assert_eq!(failed["isError"], true, "{failed}");
        let pending = capture.join("persona/pending");
        assert_eq!(std::fs::read_dir(&pending).unwrap().count(), 1);
        std::fs::remove_file(blocked).unwrap();
        client
    }

    #[tokio::test]
    async fn persona_http_committed_retry_does_not_write_another_trace() {
        let (home, worker, _) = setup().await;
        let client = connect(home.path(), &worker, None, Some("mira"))
            .await
            .unwrap();
        let saved = success(&client, "memory_write", turn("once")).await;
        let db = rusqlite::Connection::open(home.path().join(".memnive/personas/mira/persona.db"))
            .unwrap();
        // Even an idempotent SDK commit attempts to insert the utterance trace.
        db.execute_batch(
            "CREATE TRIGGER reject_retry BEFORE INSERT ON experience_trace
             BEGIN SELECT RAISE(ABORT, 'unexpected commit'); END;",
        )
        .unwrap();
        assert_eq!(success(&client, "memory_write", turn("once")).await, saved);
        db.execute_batch("DROP TRIGGER reject_retry").unwrap();
        // Retention drops text after 20 newer pairs, but this is not a forget.
        for i in 0..20 {
            success(&client, "memory_write", turn(&i.to_string())).await;
        }
        let status = session(&client).await;
        let scope = scope_before(&status, "` (persona conversation");
        assert!(refs(&client, scope, "questiononce").await.is_empty());
        assert_eq!(success(&client, "memory_write", turn("once")).await, saved);
        assert!(refs(&client, scope, "questiononce").await.is_empty());
        worker.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn persona_http_restart_recovers_the_original_pair_and_ticket() {
        let (home, worker, config) = setup().await;
        let home = home.path();
        drop(interrupt_link(home, &worker, config).await);
        worker.shutdown().await.unwrap();
        let worker = Worker::start_initialized(home, None).await.unwrap();
        let client = connect(home, &worker, Some("log"), Some("mira"))
            .await
            .unwrap();
        let saved = success(&client, "memory_write", turn("interrupted")).await;
        assert_eq!(saved["captured"], true);
        assert_eq!(saved["contextSupplied"], true);
        let anchor = success(
            &client,
            "memory_write",
            json!({
                "action":"capture","conversationId":turn("interrupted")["conversationId"],
                "speaker":"user","content":"standalone"
            }),
        )
        .await;
        let conversation = success(
            &client,
            "memory_read",
            json!({
                "action":"search","conversationOf":anchor["ref"],"query":"questioninterrupted"
            }),
        )
        .await;
        assert!(
            conversation["text"]
                .as_str()
                .unwrap()
                .contains("questioninterrupted"),
            "{conversation}"
        );
        let status = session(&client).await;
        let scope = scope_before(&status, "` (persona conversation");
        for name in [scope, "log"] {
            for word in ["questioninterrupted", "answerinterrupted"] {
                assert_eq!(refs(&client, name, word).await.len(), 1);
            }
        }
        worker.shutdown().await.unwrap();
    }

    enum PurgeCase {
        Full,
        Period,
        Retired,
    }

    async fn purge_interrupted_pair(case: PurgeCase) {
        let by_period = matches!(case, PurgeCase::Period);
        let (home, worker, config) = setup().await;
        let home = home.path();
        let scope = config.scope_permissions.keys().next().unwrap().clone();
        drop(interrupt_link(home, &worker, config).await);
        let mut admin = worker.connect().await.unwrap();
        let hello =
            json!({"protocolVersion":1,"connectionKind":"global-admin","client":{"kind":"cli"}});
        admin
            .request(json!({"jsonrpc":"2.0","id":1,"requestId":Uuid::now_v7(),
            "method":"system.hello","params":hello}))
            .await
            .unwrap();
        let mut params = json!({"scopeId":scope,"confirmedScopeId":scope});
        if by_period {
            params["period"] = json!({"from":"1970-01-01T00:00:00.000Z"});
        }
        let purge = || {
            json!({"jsonrpc":"2.0","id":2,"requestId":Uuid::now_v7(),
            "method":"admin.data.purge","params":params})
        };
        // Failure to publish the links must leave both originals in place.
        let blocked = home.join(".memnive/capture/persona-linking");
        std::fs::write(&blocked, b"").unwrap();
        let paths = platform::PlatformPaths::for_home(home).unwrap();
        if matches!(case, PurgeCase::Retired) {
            // Simulate a crash after writing a target_gone receipt but before unlink.
            let store = crate::capture::Store::local(&paths).unwrap();
            let key = store.persona_keys().unwrap().next().unwrap().unwrap();
            let pending = paths
                .root
                .join(format!("capture/persona/pending/{key}.json"));
            let backup = pending.with_extension("tmp");
            // Keep the original file's protected DACL on Windows across retirement.
            std::fs::rename(&pending, &backup).unwrap();
            store.retire_remote_pair(&key).unwrap();
            std::fs::rename(backup, &pending).unwrap();
            let result = admin.request(purge()).await.unwrap().value;
            assert_eq!(result["result"]["value"]["recordCount"], 2, "{result}");
            assert!(!pending.exists());
            drop(admin);
            worker.shutdown().await.unwrap();
            return;
        }
        if by_period {
            let mut unrelated = purge();
            unrelated["params"]["period"] = json!({"to":"1970-01-01T00:00:00.000Z"});
            let result = admin.request(unrelated).await.unwrap().value;
            assert_eq!(result["result"]["value"]["recordCount"], 0, "{result}");
        } else {
            let stage = paths.discard_stage();
            platform::ensure_private_directory(stage.parent().unwrap()).unwrap();
            platform::ensure_private_directory(&stage).unwrap();
            let failed = admin.request(purge()).await.unwrap().value;
            assert!(failed.to_string().contains("CONFLICT"), "{failed}");
            std::fs::remove_dir(stage).unwrap();
        }
        let failed = admin.request(purge()).await.unwrap().value;
        assert!(failed.to_string().contains("Purge aborted"), "{failed}");
        std::fs::remove_file(blocked).unwrap();
        let result = admin.request(purge()).await.unwrap().value;
        assert_eq!(result["result"]["value"]["recordCount"], 2, "{result}");
        drop(admin);
        worker.shutdown().await.unwrap();

        let worker = Worker::start_initialized(home, None).await.unwrap();
        let client = connect(home, &worker, Some("log"), Some("mira"))
            .await
            .unwrap();
        let saved = success(&client, "memory_write", turn("interrupted")).await;
        assert_eq!(saved["captured"], true);
        let status = session(&client).await;
        let persona = scope_before(&status, "` (persona conversation");
        for word in ["questioninterrupted", "answerinterrupted"] {
            assert_eq!(refs(&client, persona, word).await.len(), 1);
            assert!(refs(&client, "log", word).await.is_empty());
        }
        worker.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn persona_http_full_purge_survives_restart() {
        purge_interrupted_pair(PurgeCase::Full).await;
    }

    #[tokio::test]
    async fn persona_http_period_purge_survives_restart() {
        purge_interrupted_pair(PurgeCase::Period).await;
    }

    #[tokio::test]
    async fn persona_http_purge_accepts_pair_retired_during_delivery() {
        purge_interrupted_pair(PurgeCase::Retired).await;
    }

    #[tokio::test]
    async fn persona_http_interrupted_link_is_repaired_before_work_only_forget() {
        let (home, worker, config) = setup().await;
        let home = home.path();
        let client = interrupt_link(home, &worker, config).await;
        let pending = home.join(".memnive/capture/persona/pending");
        let selected = refs(&client, "log", "questioninterrupted").await;
        assert_eq!(selected.len(), 1);
        let preview = success(
            &client,
            "memory_forget",
            json!({"action":"preview","scope":"log","refs":selected}),
        )
        .await;
        assert!(
            preview["notices"].to_string().contains("persona"),
            "{preview}"
        );
        success(
            &client,
            "memory_forget",
            preview["nextCalls"][0]["arguments"].clone(),
        )
        .await;
        assert_eq!(std::fs::read_dir(pending).unwrap().count(), 0);
        let rejected = call(&client, "memory_write", turn("interrupted")).await;
        assert!(
            rejected["isError"] == true && rejected.to_string().contains("forgotten"),
            "{rejected}"
        );
        assert!(refs(&client, "log", "questioninterrupted").await.is_empty());
        worker.shutdown().await.unwrap();
    }

    fn scope_before<'a>(status: &'a str, marker: &str) -> &'a str {
        status
            .split_once(marker)
            .unwrap()
            .0
            .rsplit_once('`')
            .unwrap()
            .1
    }

    #[tokio::test]
    async fn no_forget_keeps_persona_and_live_capture_permissions() {
        let (home, worker, config) = setup().await;
        let mut options = options(home.path(), Some("log"));
        options.persona = PersonaSelection::Explicit("mira".into());
        let server = with_worker(&worker, McpServer::connect(home.path(), options))
            .await
            .unwrap();
        let client = session_with_policy(server, HttpPolicy::NoForget).await;
        let tools = listed(&client).await;
        assert_eq!(tools[0]["annotations"]["readOnlyHint"], true);
        assert_eq!(tools[0]["annotations"]["idempotentHint"], true);
        assert_eq!(tools.as_array().unwrap().len(), 3);
        assert_eq!(tools[2]["name"], "memory_persona_context");
        let status = || success(&client, "memory_read", json!({"action":"session"}));
        let off = status().await;
        assert_eq!(
            off["allowedTools"],
            json!(["memory_read", "memory_write", "memory_persona_context"])
        );
        assert_eq!(off["captureScope"], "log");
        assert_eq!(off["captureEnabled"], false);
        assert_eq!(off["personaEnabled"], true);
        enable_capture(&worker, &config).await;
        let on = status().await;
        assert_eq!(
            on["allowedActions"],
            json!({
                "read":true, "write":true, "forget":false, "capture":true, "persona":true
            })
        );
        assert_eq!(on["captureEnabled"], true);
        assert_eq!(
            success(&client, "memory_write", turn("limited")).await["captured"],
            true
        );
        worker.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn persona_http_capture_switch_and_forget_from_either_scope() {
        let (home, worker, config) = setup().await;
        let home = home.path();
        let client = connect(home, &worker, Some("log"), Some("mira"))
            .await
            .unwrap();
        let off = success(&client, "memory_write", turn("off")).await;
        assert_eq!(off["captured"], false);
        assert_eq!(off["contextSupplied"], false);
        let status = session(&client).await;
        assert!(status.contains("Capture: false") && status.contains("Persona turn saving: true"));
        let scope = scope_before(&status, "` (persona conversation");
        assert_eq!(refs(&client, scope, "questionoff").await.len(), 1);
        assert!(refs(&client, "log", "questionoff").await.is_empty());
        enable_capture(&worker, &config).await;
        assert!(session(&client).await.contains("Capture: true"));
        let capture = json!({"action":"capture","conversationId":"ordinary",
            "speaker":"user","content":"standalonecapture"});
        assert_eq!(
            success(&client, "memory_write", capture).await["stored"],
            true
        );
        assert_eq!(refs(&client, "log", "standalonecapture").await.len(), 1);
        assert!(refs(&client, scope, "standalonecapture").await.is_empty());
        assert_eq!(success(&client, "memory_write", turn("off")).await, off);
        assert!(refs(&client, "log", "questionoff").await.is_empty());
        for (id, source) in [("linked", "log"), ("direct", scope)] {
            let mut pair = turn(id);
            pair["observedAt"] = json!("2026-01-02T03:04:05Z");
            for _ in 0..2 {
                assert_eq!(
                    success(&client, "memory_write", pair.clone()).await["captured"],
                    true
                );
            }
            let question = format!("question{id}");
            let answer = format!("answer{id}");
            for name in [scope, "log"] {
                for word in [&question, &answer] {
                    assert_eq!(refs(&client, name, word).await.len(), 1, "{name} {word}");
                }
            }
            let selected = refs(&client, source, &answer).await;
            let preview = success(
                &client,
                "memory_forget",
                json!({"action":"preview","scope":source,"refs":selected}),
            )
            .await;
            assert!(
                preview["notices"].to_string().contains("persona"),
                "{preview}"
            );
            success(
                &client,
                "memory_forget",
                preview["nextCalls"][0]["arguments"].clone(),
            )
            .await;
            let rejected = call(&client, "memory_write", pair).await;
            assert!(
                rejected["isError"] == true && rejected.to_string().contains("forgotten"),
                "{rejected}"
            );
            assert!(refs(&client, scope, &question).await.is_empty());
            assert!(refs(&client, scope, &answer).await.is_empty());
            assert_eq!(
                refs(&client, "log", &answer).await.is_empty(),
                source == "log"
            );
            assert_eq!(refs(&client, "log", &question).await.len(), 1);
        }
        worker.shutdown().await.unwrap();
    }
}
