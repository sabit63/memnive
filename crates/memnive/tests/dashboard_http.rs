#![cfg(feature = "dashboard-http")]
use memnive::{
    dashboard::{DashboardOptions, DashboardServer},
    ipc::LocalStream,
};
use memnive_protocol::frame::encode_frame;
use serde_json::Value;
use std::{collections::BTreeMap, io, net::SocketAddr, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::timeout,
};

// Tests that rebind a just-released ephemeral port must not race another
// test in this binary assigning that same port to a new listener.
static PORT_TESTS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn receive(peer: &mut dyn LocalStream) -> Value {
    let size = peer.read_u32().await.unwrap() as usize;
    let mut body = vec![0; size];
    peer.read_exact(&mut body).await.unwrap();
    serde_json::from_slice(&body).unwrap()
}
async fn reply_to(peer: &mut dyn LocalStream, request: &Value, result: &Value) {
    let reply = serde_json::json!({"jsonrpc":"2.0","id":request["id"],"result":result});
    peer.write_all(&encode_frame(&reply).unwrap())
        .await
        .unwrap();
}

async fn greet(peer: &mut dyn LocalStream, kind: &str, scope: Option<&str>) {
    use serde_json::json;
    let hello = receive(peer).await;
    let mut expected =
        json!({"protocolVersion":1,"connectionKind":kind,"client":{"kind":"dashboard"}});
    let mut result = json!({
        "protocolVersion":1,"connectionKind":kind,"connectionId":uuid::Uuid::now_v7(),
        "capabilities":{"fts":"ready","vector":"unavailable"}
    });
    if let Some(scope) = scope {
        expected["scopeId"] = json!(scope);
        result["scopeId"] = json!(scope);
    }
    assert_eq!(hello["method"], "system.hello");
    assert_eq!(hello["params"], expected);
    reply_to(peer, &hello, &result).await;
}

struct Reply {
    status: u16,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}
async fn request(address: SocketAddr, message: &str) -> Reply {
    request_bytes(address, message.as_bytes()).await
}
async fn request_bytes(address: SocketAddr, message: &[u8]) -> Reply {
    timeout(Duration::from_secs(5), async {
        let mut stream = TcpStream::connect(address).await.unwrap();
        stream.write_all(message).await.unwrap();
        let mut bytes = vec![];
        if let Err(error) = stream.read_to_end(&mut bytes).await {
            assert_eq!(error.kind(), io::ErrorKind::ConnectionReset);
        }
        let boundary = bytes.windows(4).position(|b| b == b"\r\n\r\n").unwrap();
        let head = std::str::from_utf8(&bytes[..boundary]).unwrap();
        let mut lines = head.split("\r\n");
        let status = lines
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        let headers = lines
            .map(|line| {
                let (name, value) = line.split_once(':').unwrap();
                (name.to_ascii_lowercase(), value.trim().to_owned())
            })
            .collect::<BTreeMap<_, _>>();
        let body = bytes[boundary + 4..].to_vec();
        if !message.starts_with(b"HEAD ")
            && status != 204
            && let Some(length) = headers.get("content-length")
        {
            assert_eq!(body.len(), length.parse::<usize>().unwrap());
        }
        Reply {
            status,
            headers,
            body,
        }
    })
    .await
    .unwrap()
}
async fn get(address: SocketAddr, path: &str) -> Reply {
    request(
        address,
        &format!("GET {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n"),
    )
    .await
}
struct BrowserSession {
    cookie: String,
    csrf: String,
    destination: String,
}
impl BrowserSession {
    fn post(&self, address: SocketAddr, route: &str, body: &str) -> String {
        heartbeat(address, self, "application/json", body)
            .replace("/api/heartbeat", route)
            .replace(
                "Host:",
                &format!("X-Memnive-Destination: {}\r\nHost:", self.destination),
            )
    }

    async fn open(server: &DashboardServer) -> Self {
        Self::from_launch_url(server.address(), &server.launch_url()).await
    }

    async fn from_launch_url(address: SocketAddr, launch_url: &str) -> Self {
        let path = launch_url
            .strip_prefix(&format!("http://{address}"))
            .unwrap();
        let redirect = get(address, path).await;
        assert_eq!(redirect.status, 303);
        let cookie = redirect.headers["set-cookie"]
            .split(';')
            .next()
            .unwrap()
            .to_owned();
        let csrf = redirect.headers["location"]
            .strip_prefix("/#k=")
            .unwrap()
            .to_owned();
        assert_eq!(csrf.len(), 43);
        let mut session = Self {
            cookie,
            csrf,
            destination: String::new(),
        };
        let response = session.read(address).await;
        assert_eq!(response.status, 200);
        let body: Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(body["csrfToken"], session.csrf);
        session.destination = body["destination"].as_str().unwrap().into();
        session
    }

    async fn read(&self, address: SocketAddr) -> Reply {
        request(
            address,
            &format!(
                "GET /api/session HTTP/1.1\r\nHost: {address}\r\nCookie: {}\r\nX-Memnive-CSRF: {}\r\nConnection: close\r\n\r\n",
                self.cookie, self.csrf
            ),
        )
        .await
    }
}
#[cfg(all(feature = "cli", unix))]
pub(super) async fn assert_cli_dashboard_can_read_work(launch_url: &str) {
    let address = launch_url
        .strip_prefix("http://")
        .unwrap()
        .split_once('/')
        .unwrap()
        .0
        .parse()
        .unwrap();
    let session = BrowserSession::from_launch_url(address, launch_url).await;
    let message = session.post(
        address,
        "/api/dashboard/system",
        r#"{"schemaVersion":1,"operation":"system.work","input":{}}"#,
    );
    let response = request(address, &message).await;
    assert_eq!(
        response.status,
        200,
        "{}",
        String::from_utf8_lossy(&response.body)
    );
    let response: Value = serde_json::from_slice(&response.body).unwrap();
    assert_eq!(response["result"]["ok"], true);
}

async fn get_with_cookie(address: SocketAddr, path: &str, cookie: &str) -> Reply {
    request(
        address,
        &format!("GET {path} HTTP/1.1\r\nHost: {address}\r\nCookie: {cookie}\r\nConnection: close\r\n\r\n"),
    )
    .await
}
async fn browser_server(
    options: DashboardOptions,
) -> (DashboardServer, SocketAddr, BrowserSession) {
    let server = DashboardServer::start(options).await.unwrap();
    let address = server.address();
    let session = BrowserSession::open(&server).await;
    (server, address, session)
}

fn heartbeat(
    address: SocketAddr,
    session: &BrowserSession,
    content_type: &str,
    body: &str,
) -> String {
    format!(
        "POST /api/heartbeat HTTP/1.1\r\nHost: {address}\r\nOrigin: http://{address}\r\nCookie: {}\r\nX-Memnive-CSRF: {}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        session.cookie,
        session.csrf,
        body.len()
    )
}

#[tokio::test]
async fn serves_only_embedded_assets_with_security_headers_and_head_lengths() {
    let _ports = PORT_TESTS.lock().await;
    let mut server = DashboardServer::start(DashboardOptions::default())
        .await
        .unwrap();
    let address = server.address();
    assert!(address.ip().is_loopback());
    for asset in memnive::dashboard_assets::ASSETS {
        let response = get(address, asset.path).await;
        assert_eq!(response.status, 200);
        assert_eq!(response.body, asset.bytes);
        assert_eq!(response.headers["content-type"], asset.content_type);
        assert_eq!(response.headers["cache-control"], asset.cache_control());
        assert_eq!(response.headers["x-content-type-options"], "nosniff");
        assert_eq!(response.headers["referrer-policy"], "no-referrer");
        assert!(response.headers["content-security-policy"].contains("frame-ancestors 'none'"));
        let head = request(
            address,
            &format!(
                "HEAD {} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n",
                asset.path
            ),
        )
        .await;
        assert_eq!(head.status, 200);
        assert!(head.body.is_empty());
        assert_eq!(
            head.headers["content-length"],
            asset.bytes.len().to_string()
        );
    }
    assert_eq!(get(address, "/?x=%2f").await.status, 200);
    for path in [
        "/assets/%2e%2e/index.html",
        "/%00",
        "/%ff",
        "/bad%",
        "//index.html",
        "/a%2fb",
        "/a%5cb",
    ] {
        assert_eq!(get(address, path).await.status, 400, "{path}");
    }
    assert_eq!(get(address, "/src/main.tsx").await.status, 404);
    assert_eq!(
        get(address, &format!("/{}", "x".repeat(4096))).await.status,
        414
    );
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn rejects_foreign_or_ambiguous_hosts_origins_and_csrf_tokens() {
    let _ports = PORT_TESTS.lock().await;
    let (mut server, address, session) = browser_server(DashboardOptions::default()).await;
    for headers in [
        String::new(),
        format!("Host: localhost:{}\r\n", address.port()),
        format!("Host: {address}\r\nHost: evil.example\r\n"),
        format!("Host: {address}\r\nOrigin: https://{address}\r\n"),
        format!("Host: {address}\r\nOrigin: http://evil.example\r\n"),
        format!("Host: {address}\r\nOrigin: http://{address}/bad\r\n"),
        format!("Host: {address}\r\nOrigin: http://{address}\r\nOrigin: http://{address}\r\n"),
    ] {
        let reply = request(
            address,
            &format!(
                "GET /api/session HTTP/1.1\r\n{headers}Cookie: {}\r\nX-Memnive-CSRF: {}\r\nConnection: close\r\n\r\n",
                session.cookie, session.csrf
            ),
        )
        .await;
        assert!([400, 403].contains(&reply.status), "{headers}");
        assert!(!String::from_utf8_lossy(&reply.body).contains("csrfToken"));
    }
    // Another port can capture the cookie and send it with this Host and Origin.
    let captured = format!(
        "GET /api/session HTTP/1.1\r\nHost: {address}\r\nOrigin: http://{address}\r\nCookie: {}\r\n",
        session.cookie
    );
    for csrf in ["", "X-Memnive-CSRF: wrong\r\n"] {
        let reply = request(
            address,
            &format!("{captured}{csrf}Connection: close\r\n\r\n"),
        )
        .await;
        assert_eq!(reply.status, 403);
        assert_eq!(reply.body, b"csrf required");
    }
    let body = r#"{"schemaVersion":1}"#;
    let valid = heartbeat(address, &session, "application/json", body);
    let reply = request(address, &valid).await;
    assert_eq!(reply.status, 204);
    assert!(reply.body.is_empty());
    assert_eq!(
        request(
            address,
            &valid.replace(&format!("Origin: http://{address}\r\n"), "")
        )
        .await
        .status,
        403
    );
    assert_eq!(
        request(address, &valid.replace(&session.csrf, "wrong"))
            .await
            .status,
        403
    );
    assert_eq!(
        request(address, &valid.replace("application/json", "text/plain"))
            .await
            .status,
        415
    );
    for body in [
        "{",
        "null",
        "[]",
        "{}",
        r#"{"schemaVersion":2}"#,
        r#"{"schemaVersion":1,"extra":true}"#,
    ] {
        assert_eq!(
            request(
                address,
                &heartbeat(address, &session, "application/json", body)
            )
            .await
            .status,
            400
        );
    }
    let mut message = heartbeat(address, &session, "application/json", r#""x""#).into_bytes();
    let offset = message.len() - 2;
    message[offset] = 0xff;
    let reply = request_bytes(address, &message).await;
    assert_eq!(reply.status, 400);
    assert_eq!(reply.body, b"invalid json");
    assert_eq!(
        request(
            address,
            &heartbeat(
                address,
                &session,
                "application/json; charset=utf-8",
                r#"{"schemaVersion":1.0}"#
            )
        )
        .await
        .status,
        204
    );
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn bounds_known_and_chunked_bodies_and_partial_request_time() {
    let _ports = PORT_TESTS.lock().await;
    let (mut server, address, session) = browser_server(DashboardOptions {
        max_body_bytes: 64,
        request_timeout: Duration::from_millis(200),
        ..DashboardOptions::default()
    })
    .await;
    let body = " ".repeat(65);
    assert_eq!(
        request(
            address,
            &heartbeat(address, &session, "application/json", &body)
        )
        .await
        .status,
        413
    );
    let chunked = format!(
        "POST /api/heartbeat HTTP/1.1\r\nHost: {address}\r\nOrigin: http://{address}\r\nCookie: {}\r\nX-Memnive-CSRF: {}\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n41\r\n{body}\r\n0\r\n\r\n",
        session.cookie, session.csrf
    );
    assert_eq!(request(address, &chunked).await.status, 413);
    let partial = heartbeat(address, &session, "application/json", "{}");
    let response = request(address, &partial[..partial.len() - 1]).await;
    assert_eq!(response.status, 408);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn shutdown_closes_idle_and_partial_connections_and_releases_the_port() {
    let _ports = PORT_TESTS.lock().await;
    let mut server = DashboardServer::start(DashboardOptions::default())
        .await
        .unwrap();
    let address = server.address();
    let mut idle = TcpStream::connect(address).await.unwrap();
    let mut partial = TcpStream::connect(address).await.unwrap();
    partial.write_all(b"GET / HTTP/1.1\r\nHost:").await.unwrap();
    timeout(Duration::from_secs(3), server.shutdown())
        .await
        .unwrap()
        .unwrap();
    for peer in [&mut idle, &mut partial] {
        let mut bytes = vec![];
        let read = timeout(Duration::from_secs(1), peer.read_to_end(&mut bytes))
            .await
            .unwrap();
        assert!(
            read.is_ok() || read.is_err_and(|error| error.kind() == io::ErrorKind::ConnectionReset)
        );
    }
    assert!(TcpStream::connect(address).await.is_err());
    server.shutdown().await.unwrap();
    let mut replacement = DashboardServer::start(DashboardOptions {
        port: address.port(),
        ..DashboardOptions::default()
    })
    .await
    .unwrap();
    replacement.shutdown().await.unwrap();
}

#[tokio::test]
async fn valid_heartbeat_extends_idle_lifetime_and_drop_stops_the_listener() {
    let _ports = PORT_TESTS.lock().await;
    let (mut server, address, session) = browser_server(DashboardOptions {
        idle_timeout: Duration::from_secs(2),
        ..DashboardOptions::default()
    })
    .await;
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert_eq!(
        request(
            address,
            &heartbeat(
                address,
                &session,
                "application/json",
                r#"{"schemaVersion":1}"#
            )
        )
        .await
        .status,
        204
    );
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert_eq!(session.read(address).await.status, 200);
    timeout(Duration::from_secs(3), server.wait_until_closed())
        .await
        .unwrap()
        .unwrap();
    assert!(TcpStream::connect(address).await.is_err());
    let server = DashboardServer::start(DashboardOptions::default())
        .await
        .unwrap();
    let address = server.address();
    drop(server);
    timeout(Duration::from_secs(3), async {
        while TcpStream::connect(address).await.is_ok() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn dashboard_read_validates_only_the_envelope_and_http_guards() {
    use serde_json::json;
    let _ports = PORT_TESTS.lock().await;
    let (mut server, address, session) = browser_server(DashboardOptions {
        max_body_bytes: 512,
        ..DashboardOptions::default()
    })
    .await;
    let valid = json!({"schemaVersion":1,"operation":"memory.search","input":{}});
    let post = |body: &Value| session.post(address, "/api/dashboard/read", &body.to_string());
    for body in [
        Value::Null,
        json!({"schemaVersion":1,"operation":"memory.search"}),
        json!({"schemaVersion":1,"operation":"memory.remember","input":{}}),
    ] {
        assert_eq!(request(address, &post(&body)).await.status, 400, "{body}");
    }
    // A valid envelope reaches the unavailable Worker even with invalid input.
    for input in [json!({}), json!({"unknown":true}), json!(null), json!(42)] {
        let mut body = valid.clone();
        body["input"] = input;
        assert_eq!(request(address, &post(&body)).await.status, 503);
    }
    let message = post(&valid);
    assert_eq!(
        request(address, &message.replace(&session.csrf, "wrong"))
            .await
            .status,
        403
    );
    assert_eq!(
        request(address, &message.replace("application/json", "text/plain"))
            .await
            .status,
        415
    );
    let oversized = session.post(address, "/api/dashboard/read", &" ".repeat(513));
    assert_eq!(request(address, &oversized).await.status, 413);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn dashboard_read_forwards_methods_inputs_results_scopes_and_reconnects() {
    use memnive::{
        ipc::LocalListener,
        platform::{PlatformPaths, WorkerLease},
    };
    use serde_json::json;
    use std::sync::Arc;
    let _ports = PORT_TESTS.lock().await;
    const OPERATIONS: &[&str] = &[
        "memory.search",
        "memory.get",
        "memory.sources",
        "memory.find",
        "memory.related",
        "profile.list",
        "profile.history",
        "topic.list",
    ];
    let home = tempfile::tempdir().unwrap();
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    let lease = Arc::new(WorkerLease::acquire(&paths).unwrap());
    let mut listener = LocalListener::bind(lease).await.unwrap();
    let scope = uuid::Uuid::new_v4().to_string();
    // Deliberately not a valid read input: only the Worker may interpret it.
    let input =
        json!({"nested":{"values":[null, false, 0, "日本語"]},"limit":null,"action":"untouched"});
    let result =
        json!({"ok":true,"value":{"nested":[null,{"preserved":true}]},"extra":"unchanged"});
    let fake_input = input.clone();
    let fake_result = result.clone();
    let fake_scope = scope.clone();
    let fake = tokio::spawn(async move {
        let mut system_peer = None;
        let mut _keep_alive = None;
        for (scope, operations) in [
            (None, OPERATIONS),
            (Some(fake_scope.as_str()), &OPERATIONS[..1]),
        ] {
            let mut peer = listener.accept().await.unwrap();
            greet(
                &mut *peer,
                if scope.is_some() {
                    "scoped"
                } else {
                    "system-read"
                },
                scope,
            )
            .await;
            for operation in operations {
                let call = receive(&mut *peer).await;
                assert_eq!(call["method"], *operation);
                assert_eq!(call["params"], fake_input);
                reply_to(&mut *peer, &call, &fake_result).await;
            }
            if scope.is_none() {
                system_peer = Some(peer);
                _keep_alive = Some(listener.accept().await.unwrap());
            }
        }
        // A lost read is retried once with the same method, input and request ID.
        let mut peer = system_peer.unwrap();
        let lost = receive(&mut *peer).await;
        drop(peer);
        let mut peer = listener.accept().await.unwrap();
        greet(&mut *peer, "system-read", None).await;
        let retried = receive(&mut *peer).await;
        assert_eq!(retried["method"], lost["method"]);
        assert_eq!(retried["params"], lost["params"]);
        assert_eq!(retried["requestId"], lost["requestId"]);
        reply_to(&mut *peer, &retried, &fake_result).await;
        let invalid = receive(&mut *peer).await;
        assert_eq!(invalid["method"], "memory.search");
        assert_eq!(invalid["params"], json!({"unexpected":true}));
        peer.write_all(&encode_frame(&json!({"jsonrpc":"2.0","id":invalid["id"],"error":{
            "code":-32602,"message":"secret-canary-worker-message","data":{"code":"INVALID_ARGUMENT","reason":"secret-canary"}
        }})).unwrap()).await.unwrap();
    });
    let mut server = DashboardServer::connect_worker(DashboardOptions::default(), paths)
        .await
        .unwrap();
    let address = server.address();
    let session = BrowserSession::open(&server).await;
    let post = |body: Value| session.post(address, "/api/dashboard/read", &body.to_string());
    for (scope, operations) in [(None, OPERATIONS), (Some(scope.as_str()), &OPERATIONS[..1])] {
        for operation in operations {
            let mut body = json!({"schemaVersion":1,"operation":operation,"input":input});
            if let Some(scope) = scope {
                body["scopeId"] = json!(scope);
            }
            let reply = request(address, &post(body)).await;
            assert_eq!(reply.status, 200);
            assert_eq!(
                serde_json::from_slice::<Value>(&reply.body).unwrap(),
                json!({"schemaVersion":1,"result":result})
            );
        }
    }
    let reply = request(
        address,
        &post(json!({"schemaVersion":1,"operation":"memory.search","input":input})),
    )
    .await;
    assert_eq!(reply.status, 200);
    assert_eq!(
        serde_json::from_slice::<Value>(&reply.body).unwrap(),
        json!({"schemaVersion":1,"result":result})
    );
    let invalid = request(
        address,
        &post(json!({"schemaVersion":1,"operation":"memory.search","input":{"unexpected":true}})),
    )
    .await;
    assert_eq!(invalid.status, 400);
    assert_eq!(
        serde_json::from_slice::<Value>(&invalid.body).unwrap(),
        json!({"schemaVersion":1,"error":{"code":400,"message":"dashboard request failed","workerCode":"INVALID_ARGUMENT"}})
    );
    timeout(Duration::from_secs(3), fake)
        .await
        .unwrap()
        .unwrap();
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn timed_out_worker_requests_close_the_channel_and_rpc_errors_stay_private() {
    use memnive::{
        ipc::LocalListener,
        platform::{PlatformPaths, WorkerLease},
    };
    use serde_json::json;
    use std::sync::Arc;
    let _ports = PORT_TESTS.lock().await;
    let home = tempfile::tempdir().unwrap();
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    let lease = Arc::new(WorkerLease::acquire(&paths).unwrap());
    let mut listener = LocalListener::bind(lease).await.unwrap();
    let fake =
        tokio::spawn(async move {
            let mut peer = listener.accept().await.unwrap();
            greet(&mut *peer, "system-read", None).await;
            let _keep_alive = listener.accept().await.unwrap();
            assert_eq!(receive(&mut *peer).await["method"], "system.work");
            let mut byte = [0];
            assert_eq!(
                timeout(Duration::from_secs(3), peer.read(&mut byte))
                    .await
                    .unwrap()
                    .unwrap(),
                0
            );
            drop(peer);
            let mut peer = listener.accept().await.unwrap();
            greet(&mut *peer, "system-read", None).await;
            let request = receive(&mut *peer).await;
            peer.write_all(&encode_frame(&json!({"jsonrpc":"2.0","id":request["id"],"error":{
            "code":-32001,"message":"secret-canary-path-and-credential","data":{
                "code":"SCOPE_DENIED","reason":"secret-canary-free-text",
                "payload":{"path":"/private/secret-canary","credential":"secret-canary-token"}
            }
        }})).unwrap()).await.unwrap();
            let request = receive(&mut *peer).await;
            reply_to(
                &mut *peer,
                &request,
                &serde_json::json!({
                    "ok":true,"value":{"marker":"fresh"},"requestId":request["requestId"]
                }),
            )
            .await;
        });
    let mut server = DashboardServer::connect_worker(
        DashboardOptions {
            request_timeout: Duration::from_millis(300),
            ..DashboardOptions::default()
        },
        paths,
    )
    .await
    .unwrap();
    let address = server.address();
    let session = BrowserSession::open(&server).await;
    let query = session.post(
        address,
        "/api/dashboard/system",
        r#"{"schemaVersion":1,"operation":"system.work","input":{}}"#,
    );
    let timed_out = request(address, &query).await;
    assert_eq!(timed_out.status, 504);
    assert_eq!(
        serde_json::from_slice::<Value>(&timed_out.body).unwrap(),
        json!({"schemaVersion":1,"error":{"code":504,"message":"Request timed out. Refresh and verify the result before retrying."}})
    );
    let denied = request(address, &query).await;
    assert_eq!(denied.status, 403);
    assert_eq!(
        serde_json::from_slice::<Value>(&denied.body).unwrap(),
        json!({"schemaVersion":1,"error":{"code":403,"message":"dashboard request failed","workerCode":"SCOPE_DENIED"}})
    );
    assert!(!String::from_utf8_lossy(&denied.body).contains("secret-canary"));
    let fresh = request(address, &query).await;
    assert_eq!(fresh.status, 200);
    assert_eq!(
        serde_json::from_slice::<Value>(&fresh.body).unwrap()["result"]["value"]["marker"],
        "fresh"
    );
    timeout(Duration::from_secs(3), fake)
        .await
        .unwrap()
        .unwrap();
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn system_reads_use_worker_authority_and_reconnect_after_a_restart() {
    let _ports = PORT_TESTS.lock().await;
    use memnive::{Worker, platform::PlatformPaths};
    let home = tempfile::tempdir().unwrap();
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    // Connecting does not initialize a missing installation.
    assert!(
        DashboardServer::connect_worker(DashboardOptions::default(), paths.clone())
            .await
            .is_err()
    );
    assert!(!paths.database.exists());
    crate::worker_fixture::initialize_worker_home(home.path());
    let mut worker = Worker::start_initialized(home.path(), None).await.unwrap();
    worker.listen().await.unwrap();
    let mut admin = worker.connect().await.unwrap();
    for (method, params) in [
        (
            "system.hello",
            serde_json::json!({"protocolVersion":1,"connectionKind":"global-admin","client":{"kind":"cli"}}),
        ),
        ("admin.scope.create", serde_json::json!({"name":"global"})),
    ] {
        let reply = admin
            .request(serde_json::json!({"jsonrpc":"2.0","id":1,"requestId":uuid::Uuid::now_v7(),"method":method,"params":params}))
            .await
            .unwrap();
        assert!(reply.value["error"].is_null(), "{}", reply.value);
    }
    drop(admin);
    let mut server = DashboardServer::connect_worker(DashboardOptions::default(), paths.clone())
        .await
        .unwrap();
    let address = server.address();
    let session = BrowserSession::open(&server).await;
    let system = |body: &str| session.post(address, "/api/dashboard/system", body);
    let summary = system(r#"{"schemaVersion":1,"operation":"system.work","input":{}}"#);
    let response = request(address, &summary).await;
    assert_eq!(response.status, 200);
    let response: Value = serde_json::from_slice(&response.body).unwrap();
    assert_eq!(response["result"]["ok"], true);
    let items = response["result"]["value"]["items"].as_array().unwrap();
    // One Scope with three generation stages and four Vector subjects.
    assert_eq!(items.len(), 7, "{response}");
    assert!(
        items.iter().all(|item| item["pending"]["count"] == 0),
        "{response}"
    );
    for body in [
        r#"{"schemaVersion":1,"operation":"system.integrity","input":{}}"#,
        r#"{"schemaVersion":1,"operation":"admin.scope.create","input":{"name":"forbidden"}}"#,
        r#"{"schemaVersion":1,"operation":"system.work"}"#,
        r#"{"schemaVersion":1,"operation":"system.work","input":{},"scopeId":"unexpected"}"#,
    ] {
        assert_eq!(request(address, &system(body)).await.status, 400);
    }
    let invalid = request(
        address,
        &system(r#"{"schemaVersion":1,"operation":"system.work","input":{"extra":true}}"#),
    )
    .await;
    assert_eq!(invalid.status, 400);
    assert_eq!(
        serde_json::from_slice::<Value>(&invalid.body).unwrap()["error"]["message"],
        "dashboard request failed"
    );
    worker.shutdown().await.unwrap();
    let mut worker = Worker::start_initialized(home.path(), None).await.unwrap();
    worker.listen().await.unwrap();
    assert_eq!(request(address, &summary).await.status, 200);
    server.shutdown().await.unwrap();
    // Dashboard shutdown releases its client, not the independently owned Worker.
    let endpoint = memnive::ipc::WorkerEndpoint::for_home(home.path()).unwrap();
    let mut client = memnive::ipc::WorkerIpcClient::connect(&endpoint)
        .await
        .unwrap();
    assert!(client.request("system.hello", serde_json::json!({"protocolVersion":1,"connectionKind":"system-read","client":{"kind":"cli"}}), &uuid::Uuid::now_v7().to_string()).await.unwrap().get("result").is_some());
    drop(client);
    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn dashboard_write_reconnects_before_the_first_request_after_a_restart() {
    let _ports = PORT_TESTS.lock().await;
    use memnive::{Worker, platform::PlatformPaths};
    let home = tempfile::tempdir().unwrap();
    crate::worker_fixture::initialize_worker_home(home.path());
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    let mut worker = Worker::start_initialized(home.path(), None).await.unwrap();
    worker.listen().await.unwrap();
    let mut server = DashboardServer::connect_worker(DashboardOptions::default(), paths)
        .await
        .unwrap();
    let address = server.address();
    let session = BrowserSession::open(&server).await;
    let create = |name: &str| {
        session.post(address, "/api/dashboard/admin", &format!(
                r#"{{"schemaVersion":1,"operation":"admin.scope.create","expectedConfigRevision":0,"input":{{"name":"{name}"}}}}"#
            ))
    };
    // The same connection kind must be kept across the restart.
    let response = request(address, &create("before-restart")).await;
    assert_eq!(
        response.status,
        200,
        "{}",
        String::from_utf8_lossy(&response.body)
    );

    worker.shutdown().await.unwrap();
    let mut worker = Worker::start_initialized(home.path(), None).await.unwrap();
    worker.listen().await.unwrap();
    let response = request(address, &create("restart-test")).await;
    assert_eq!(
        response.status,
        200,
        "{}",
        String::from_utf8_lossy(&response.body)
    );
    let response: Value = serde_json::from_slice(&response.body).unwrap();
    assert!(
        response["result"]["result"]["value"]["scopeId"].is_string(),
        "{response}"
    );

    server.shutdown().await.unwrap();
    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn dashboard_exports_can_be_downloaded_once_and_abandoned_stages_are_cleaned_up() {
    use memnive::{Worker, platform::PlatformPaths};
    use serde_json::json;

    let _ports = PORT_TESTS.lock().await;
    let home = tempfile::tempdir().unwrap();
    crate::worker_fixture::initialize_worker_home(home.path());
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    let mut worker = Worker::start_initialized(home.path(), None).await.unwrap();
    worker.listen().await.unwrap();
    let mut server = DashboardServer::connect_worker(DashboardOptions::default(), paths.clone())
        .await
        .unwrap();
    let address = server.address();
    let session = BrowserSession::open(&server).await;
    let post = |route: &str, body: Value| session.post(address, route, &body.to_string());
    let decode = |response: &Reply| serde_json::from_slice::<Value>(&response.body).unwrap();
    let stages = paths.root.join("run/dashboard");
    let created = request(
        address,
        &post(
            "/api/dashboard/admin",
            json!({
                "schemaVersion":1,"operation":"admin.scope.create","expectedConfigRevision":0,"input":{"name":"export"}
            }),
        ),
    )
    .await;
    assert_eq!(created.status, 200);
    let created = decode(&created);
    let scope = created["result"]["result"]["value"]["scopeId"]
        .as_str()
        .unwrap();
    let denied = request(
        address,
        &post(
            "/api/dashboard/admin",
            json!({
                "schemaVersion":1,"operation":"admin.config.reset","input":{}
            }),
        ),
    )
    .await;
    assert_eq!(denied.status, 400);
    let export = post(
        "/api/dashboard/admin",
        json!({
            "schemaVersion":1,"operation":"admin.data.export","scopeId":scope,
            "expectedConfigRevision":0,"input":{"scopeId":scope},"transfer":{"kind":"export"}
        }),
    );
    let exported = request(address, &export).await;
    assert_eq!(
        exported.status,
        200,
        "{}",
        String::from_utf8_lossy(&exported.body)
    );
    let exported = decode(&exported);
    let envelope = &exported["result"];
    assert_eq!(envelope["result"]["value"]["status"], "exported");
    assert_eq!(envelope["result"]["value"]["scopeId"], scope);
    let download = &envelope["transfer"];
    assert_eq!(download["kind"], "download");
    let export_id = download["stageId"].as_str().unwrap();
    let export_path = stages.join(format!("{export_id}.stage"));
    assert!(export_path.is_file());
    assert_eq!(
        download["sizeBytes"],
        std::fs::metadata(&export_path).unwrap().len()
    );

    let uri = format!("/api/dashboard/stage/{export_id}");
    let expected = std::fs::read(&export_path).unwrap();
    let fetched = get_with_cookie(address, &uri, &session.cookie).await;
    assert_eq!(fetched.status, 200);
    assert_eq!(fetched.body, expected);
    assert_eq!(
        get_with_cookie(address, &uri, &session.cookie).await.status,
        404
    );
    assert!(!export_path.exists());

    let abandoned = decode(&request(address, &export).await);
    let id = abandoned["result"]["transfer"]["stageId"].as_str().unwrap();
    let abandoned = stages.join(format!("{id}.stage"));
    assert!(abandoned.is_file());
    assert!(paths.database.is_file());
    server.shutdown().await.unwrap();
    assert!(!abandoned.exists());
    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_dashboard_does_not_serve_a_stage_that_another_dashboard_issued() {
    use memnive::{Worker, platform::PlatformPaths};
    use serde_json::json;

    let _ports = PORT_TESTS.lock().await;
    let home = tempfile::tempdir().unwrap();
    crate::worker_fixture::initialize_worker_home(home.path());
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    let mut worker = Worker::start_initialized(home.path(), None).await.unwrap();
    worker.listen().await.unwrap();
    let mut issuer = DashboardServer::connect_worker(DashboardOptions::default(), paths.clone())
        .await
        .unwrap();
    let mut other = DashboardServer::connect_worker(DashboardOptions::default(), paths.clone())
        .await
        .unwrap();
    let (address, other_address) = (issuer.address(), other.address());
    let session = BrowserSession::open(&issuer).await;
    let other_session = BrowserSession::open(&other).await;
    let admin = async |body: Value| {
        let message = session.post(address, "/api/dashboard/admin", &body.to_string());
        let reply = request(address, &message).await;
        assert_eq!(
            reply.status,
            200,
            "{}",
            String::from_utf8_lossy(&reply.body)
        );
        serde_json::from_slice::<Value>(&reply.body).unwrap()
    };
    let created = admin(json!({
        "schemaVersion":1,"operation":"admin.scope.create","expectedConfigRevision":0,"input":{"name":"export"}
    }))
    .await;
    let scope = &created["result"]["result"]["value"]["scopeId"];
    let exported = admin(json!({
        "schemaVersion":1,"operation":"admin.data.export","scopeId":scope,
        "expectedConfigRevision":0,"input":{"scopeId":scope},"transfer":{"kind":"export"}
    }))
    .await;
    let id = exported["result"]["transfer"]["stageId"].as_str().unwrap();
    let path = paths.root.join(format!("run/dashboard/{id}.stage"));
    let expected = std::fs::read(&path).unwrap();
    let uri = format!("/api/dashboard/stage/{id}");

    let head = format!(
        "HEAD {uri} HTTP/1.1\r\nHost: {other_address}\r\nCookie: {}\r\nX-Memnive-CSRF: {}\r\nConnection: close\r\n\r\n",
        other_session.cookie, other_session.csrf
    );
    assert_eq!(request(other_address, &head).await.status, 404);
    let refused = get_with_cookie(other_address, &uri, &other_session.cookie).await;
    assert_eq!(refused.status, 404);
    assert_eq!(refused.body, b"Stage not found");
    let delete = other_session
        .post(other_address, &uri, r#"{"schemaVersion":1}"#)
        .replacen("POST", "DELETE", 1);
    let refused = request(other_address, &delete).await;
    assert_eq!(refused.status, 404);
    assert_eq!(refused.body, b"Stage not found");
    assert!(path.is_file());

    // The refusal did not use the stage up for the Dashboard that issued it.
    let fetched = get_with_cookie(address, &uri, &session.cookie).await;
    assert_eq!(fetched.status, 200);
    assert_eq!(fetched.body, expected);
    assert!(!path.exists());
    other.shutdown().await.unwrap();
    issuer.shutdown().await.unwrap();
    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn pending_history_keeps_http_alive_allows_admin_and_cancels_on_disconnect() {
    use memnive::{
        ipc::LocalListener,
        platform::{PlatformPaths, WorkerLease},
    };
    use serde_json::json;
    use std::sync::Arc;

    let _ports = PORT_TESTS.lock().await;
    let home = tempfile::tempdir().unwrap();
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    let mut listener = LocalListener::bind(Arc::new(WorkerLease::acquire(&paths).unwrap()))
        .await
        .unwrap();
    let idle_timeout = Duration::from_secs(2);
    let options = DashboardOptions {
        request_timeout: Duration::from_secs(1),
        idle_timeout,
        ..DashboardOptions::default()
    };
    let exercise = async {
        let (server, _system_peer) =
            tokio::join!(DashboardServer::connect_worker(options, paths), async {
                let mut peer = listener.accept().await.unwrap();
                greet(&mut *peer, "system-read", None).await;
                peer
            });
        let mut server = server.unwrap();
        let _keep_alive = listener.accept().await.unwrap();
        let address = server.address();
        let session = BrowserSession::open(&server).await;
        let post = |operation: &str, input: Value| {
            let envelope = json!({"schemaVersion":1,"operation":operation,"input":input,"expectedConfigRevision":0});
            session.post(address, "/api/dashboard/admin", &envelope.to_string())
        };

        let mut browser = TcpStream::connect(address).await.unwrap();
        let scan = post("admin.history.scan", json!({})).replace("Connection: close\r\n", "");
        browser.write_all(scan.as_bytes()).await.unwrap();
        let mut history = listener.accept().await.unwrap();
        greet(&mut *history, "global-admin", None).await;
        let scan = receive(&mut *history).await;
        assert_eq!(scan["method"], "dashboard.admin.execute.v1");
        assert_eq!(scan["params"]["operation"], "admin.history.scan");

        // No heartbeat or Worker response during either Dashboard timeout.
        let mut byte = [0];
        assert!(
            timeout(
                idle_timeout + Duration::from_millis(100),
                history.read(&mut byte)
            )
            .await
            .is_err()
        );
        let create = post("admin.scope.create", json!({"name":"while-scanning"}));
        let (response, ()) = tokio::join!(request(address, &create), async {
            let mut other = listener.accept().await.unwrap();
            greet(&mut *other, "global-admin", None).await;
            let call = receive(&mut *other).await;
            assert_eq!(call["params"]["operation"], "admin.scope.create");
            let reply = json!({"jsonrpc":"2.0","id":call["id"],"result":{"created":true}});
            other
                .write_all(&encode_frame(&reply).unwrap())
                .await
                .unwrap();
        });
        assert_eq!(response.status, 200);
        let body: Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(body["result"]["created"], true);

        drop(browser);
        assert_eq!(
            timeout(Duration::from_secs(2), history.read(&mut byte))
                .await
                .expect("closing the HTTP request must close the dedicated Worker socket")
                .unwrap(),
            0
        );
        server.shutdown().await.unwrap();
    };
    timeout(Duration::from_secs(10), exercise)
        .await
        .expect("history blocked another Dashboard request");
}

/// The Worker's side of one Dashboard admin request, up to its call.
async fn admin_call(
    listener: &mut memnive::ipc::LocalListener,
    operation: &str,
) -> (Box<dyn LocalStream>, Value) {
    let mut peer = listener.accept().await.unwrap();
    greet(&mut *peer, "global-admin", None).await;
    let call = receive(&mut *peer).await;
    assert_eq!(call["method"], "dashboard.admin.execute.v1");
    assert_eq!(call["params"]["operation"], operation);
    (peer, call)
}

/// Whether the Dashboard keeps the Worker socket open and silent for a while.
async fn stays_open(peer: &mut dyn LocalStream) -> bool {
    timeout(Duration::from_millis(300), peer.read(&mut [0]))
        .await
        .is_err()
}

#[tokio::test]
async fn a_protected_write_outlives_its_http_request_and_holds_the_shutdown() {
    use memnive::{
        ipc::LocalListener,
        platform::{PlatformPaths, WorkerLease},
    };
    use serde_json::json;
    use std::sync::Arc;

    let _ports = PORT_TESTS.lock().await;
    let home = tempfile::tempdir().unwrap();
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    let mut listener = LocalListener::bind(Arc::new(WorkerLease::acquire(&paths).unwrap()))
        .await
        .unwrap();
    let exercise = async {
        let (server, _system_peer) = tokio::join!(
            DashboardServer::connect_worker(DashboardOptions::default(), paths),
            async {
                let mut peer = listener.accept().await.unwrap();
                greet(&mut *peer, "system-read", None).await;
                peer
            }
        );
        let mut server = server.unwrap();
        let _keep_alive = listener.accept().await.unwrap();
        let address = server.address();
        let session = BrowserSession::open(&server).await;
        let post = |operation: &str, input: &Value| {
            let envelope = json!({"schemaVersion":1,"operation":operation,"input":input,"expectedConfigRevision":0});
            session.post(address, "/api/dashboard/admin", &envelope.to_string())
        };
        let saved = json!({"saved":true});

        // A page that stays gets the answer of the write's task.
        let restore = post("admin.backup.restore", &json!({}));
        let (response, ()) = tokio::join!(request(address, &restore), async {
            let (mut peer, call) = admin_call(&mut listener, "admin.backup.restore").await;
            assert!(server.has_protected_writes());
            reply_to(&mut *peer, &call, &saved).await;
        });
        assert_eq!(response.status, 200);
        let body: Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(body["result"], saved);
        assert!(!server.has_protected_writes());

        // One that goes away does not close the Worker socket, which would ask
        // the Worker to cancel. The write runs to its end.
        for (operation, input) in [
            ("admin.backup.restore", json!({})),
            ("admin.scope.delete", json!({})),
            ("admin.persona.delete", json!({"dryRun":false})),
            ("admin.persona.belief.delete", json!({"dryRun":false})),
        ] {
            let mut browser = TcpStream::connect(address).await.unwrap();
            let message = post(operation, &input);
            browser.write_all(message.as_bytes()).await.unwrap();
            let (mut peer, call) = admin_call(&mut listener, operation).await;
            drop(browser);
            assert!(stays_open(&mut *peer).await, "{operation}");
            assert!(server.has_protected_writes(), "{operation}");
            reply_to(&mut *peer, &call, &saved).await;
            while server.has_protected_writes() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }

        // What loses nothing is still given up with its page.
        for (operation, input) in [
            ("admin.backup.restore", json!({"dryRun":true})),
            ("admin.provider.test", json!({})),
        ] {
            let mut browser = TcpStream::connect(address).await.unwrap();
            let message = post(operation, &input);
            browser.write_all(message.as_bytes()).await.unwrap();
            let (mut peer, _) = admin_call(&mut listener, operation).await;
            assert!(!server.has_protected_writes(), "{operation}");
            drop(browser);
            assert_eq!(peer.read(&mut [0]).await.unwrap(), 0, "{operation}");
        }

        // A stop waits for the write, past the second it gives a connection.
        let mut browser = TcpStream::connect(address).await.unwrap();
        browser.write_all(restore.as_bytes()).await.unwrap();
        let (mut peer, call) = admin_call(&mut listener, "admin.backup.restore").await;
        {
            let stop = server.shutdown();
            tokio::pin!(stop);
            assert!(
                timeout(Duration::from_millis(1500), stop.as_mut())
                    .await
                    .is_err()
            );
            assert!(stays_open(&mut *peer).await);
            reply_to(&mut *peer, &call, &saved).await;
            stop.await.unwrap();
        }
        assert!(!server.has_protected_writes());
        assert!(TcpStream::connect(address).await.is_err());
    };
    timeout(Duration::from_secs(20), exercise)
        .await
        .expect("a protected write did not run to its end");
}

/// `memnive dashboard --http` waits for a protected write after a signal, and
/// a second signal stops it at once.
#[cfg(all(feature = "cli", unix))]
#[tokio::test]
async fn cli_dashboard_waits_for_a_protected_write_until_a_second_signal() {
    use memnive::{
        ipc::LocalListener,
        platform::{PlatformPaths, WorkerLease},
    };
    use serde_json::json;
    use std::{process::Stdio, sync::Arc};
    use tokio::io::AsyncBufReadExt;

    const WAITING: &str = "Waiting for running writes to finish. Press Ctrl-C again to stop now.";
    let signal = |child: &tokio::process::Child| {
        let pid = child.id().unwrap() as libc::pid_t;
        // SAFETY: the PID belongs to the running child this test started.
        assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0);
    };
    for forced in [false, true] {
        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        // Stands in for the Worker, so that the write ends when the test says.
        let mut listener = LocalListener::bind(Arc::new(WorkerLease::acquire(&paths).unwrap()))
            .await
            .unwrap();
        let exercise = async {
            let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_memnive"))
                .args(["dashboard", "--http", "--port", "0", "--home"])
                .arg(home.path())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .unwrap();
            let mut system = listener.accept().await.unwrap();
            greet(&mut *system, "system-read", None).await;
            let _keep_alive = listener.accept().await.unwrap();
            let mut stdout = tokio::io::BufReader::new(child.stdout.take().unwrap()).lines();
            let mut stderr = tokio::io::BufReader::new(child.stderr.take().unwrap()).lines();
            let line = stdout.next_line().await.unwrap().unwrap();
            let launch_url = line.strip_prefix("Dashboard listening at ").unwrap();
            let address: SocketAddr = launch_url
                .strip_prefix("http://")
                .and_then(|url| url.split_once('/'))
                .unwrap()
                .0
                .parse()
                .unwrap();
            let session = BrowserSession::from_launch_url(address, launch_url).await;
            let envelope = json!({"schemaVersion":1,"operation":"admin.backup.restore","input":{},"expectedConfigRevision":0});
            let restore = session.post(address, "/api/dashboard/admin", &envelope.to_string());
            let mut browser = TcpStream::connect(address).await.unwrap();
            browser.write_all(restore.as_bytes()).await.unwrap();
            let (mut peer, call) = admin_call(&mut listener, "admin.backup.restore").await;

            signal(&child);
            assert_eq!(stderr.next_line().await.unwrap().unwrap(), WAITING);
            assert!(stays_open(&mut *peer).await);
            assert!(child.try_wait().unwrap().is_none());
            if forced {
                signal(&child);
                assert!(child.wait().await.unwrap().success());
                assert_eq!(peer.read(&mut [0]).await.unwrap(), 0);
            } else {
                reply_to(&mut *peer, &call, &json!({"saved":true})).await;
                assert!(child.wait().await.unwrap().success());
            }
            assert_eq!(stderr.next_line().await.unwrap(), None);
        };
        timeout(Duration::from_secs(20), exercise)
            .await
            .expect("the Dashboard did not stop as asked");
    }
}

#[tokio::test]
async fn remote_status_is_local_and_old_pages_cannot_write_after_a_round_trip() {
    use memnive::{Worker, WorkerSettings, platform::PlatformPaths};
    use serde_json::json;
    let _ports = PORT_TESTS.lock().await;
    let home = tempfile::tempdir().unwrap();
    crate::worker_fixture::initialize_worker_home(home.path());
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    let registration = uuid::Uuid::now_v7();
    let online:WorkerSettings=serde_json::from_value(json!({
        "schemaVersion":1,
        "upstream":{"host":"127.0.0.1","port":1,"registrationId":registration,"token":"a".repeat(64)}
    })).unwrap();
    WorkerSettings::replace(&paths, Some(&online.offline())).unwrap();
    let mut worker = Worker::start_initialized(home.path(), None).await.unwrap();
    worker.listen().await.unwrap();
    let mut server = DashboardServer::connect_worker(DashboardOptions::default(), paths.clone())
        .await
        .unwrap();
    let address = server.address();
    let session = BrowserSession::open(&server).await;
    let status = session.post(
        address,
        "/api/dashboard/remote",
        r#"{"schemaVersion":1,"action":"status"}"#,
    );
    let missing = status.replace(
        &format!("X-Memnive-Destination: {}\r\n", session.destination),
        "",
    );
    let response = request(address, &missing).await;
    assert_eq!(response.status, 200);
    let body: Value = serde_json::from_slice(&response.body).unwrap();
    assert_eq!(
        body,
        json!({"schemaVersion":1,"mode":"offline","destination":session.destination,"host":"127.0.0.1","port":1,"pending":{"captures":0,"forgets":0}})
    );
    assert_eq!(
        request(address, &missing.replace(&session.csrf, "bad"))
            .await
            .status,
        403
    );
    let create=session.post(address,"/api/dashboard/admin",r#"{"schemaVersion":1,"operation":"admin.scope.create","expectedConfigRevision":0,"input":{"name":"once"}}"#);
    assert_eq!(
        request(
            address,
            &create.replace(
                &format!("X-Memnive-Destination: {}\r\n", session.destination),
                ""
            )
        )
        .await
        .status,
        412
    );
    worker.shutdown().await.unwrap();
    WorkerSettings::replace(&paths, Some(&online)).unwrap();
    assert_eq!(request(address, &create).await.status, 412);
    WorkerSettings::replace(&paths, Some(&online.offline())).unwrap();
    let mut worker = Worker::start_initialized(home.path(), None).await.unwrap();
    worker.listen().await.unwrap();
    assert_eq!(request(address, &create).await.status, 412);
    let new = session.read(address).await;
    let body: Value = serde_json::from_slice(&new.body).unwrap();
    let current = body["destination"].as_str().unwrap();
    assert_ne!(current, session.destination);
    assert_eq!(
        request(address, &create.replace(&session.destination, current))
            .await
            .status,
        200
    );
    server.shutdown().await.unwrap();
    worker.shutdown().await.unwrap();
}
