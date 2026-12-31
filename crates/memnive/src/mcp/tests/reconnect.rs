use super::{McpServer, call, error, next, ok, server};
use crate::ipc::WorkerIpcClient;
use memnive_protocol::frame::encode_frame;
use serde_json::{Value, json};
use std::{cell::RefCell, collections::VecDeque, io};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};

tokio::task_local! {
    static TRANSPORTS: RefCell<VecDeque<WorkerIpcClient>>;
}

// Replace the socket only. Hello, permissions, generations and Worker RPCs
// use the same handlers as a real reconnect.
pub(in crate::mcp) async fn transport(
    socket: impl Future<Output = io::Result<WorkerIpcClient>>,
) -> io::Result<WorkerIpcClient> {
    if let Ok(client) = TRANSPORTS.try_with(|queue| queue.borrow_mut().pop_front()) {
        Ok(client.expect("unexpected extra connection attempt"))
    } else {
        socket.await
    }
}

const FIRST: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SECOND: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const ID: &str = "01900000-0000-4000-8000-000000000001";
const AT: &str = "2020-06-01T00:00:00.000Z";

type Exchange = (&'static str, Value, Option<Value>);

pub(in crate::mcp) async fn receive(peer: &mut DuplexStream) -> Value {
    let size = peer.read_u32().await.unwrap();
    let mut bytes = vec![0; size as usize];
    peer.read_exact(&mut bytes).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

pub(in crate::mcp) async fn reply(peer: &mut DuplexStream, request: &Value, result: &Value) {
    let rpc = json!({"jsonrpc":"2.0","id":request["id"],"result":result});
    peer.write_all(&encode_frame(&rpc).unwrap()).await.unwrap();
}

pub(in crate::mcp) fn connected(home: &std::path::Path) -> (McpServer, DuplexStream) {
    let mut mcp = super::server_without_worker(home);
    let (client, peer) = WorkerIpcClient::test_pair();
    mcp.client = Some(crate::mcp::Connection {
        client,
        generation: FIRST.into(),
        session: None,
    });
    mcp.initialized = true;
    (mcp, peer)
}

#[tokio::test]
async fn pending_tool_call_disconnects_the_worker_on_eof_or_shutdown() {
    for eof in [false, true] {
        let home = tempfile::tempdir().unwrap();
        let (mcp, mut worker) = connected(home.path());
        let (input, mut host) = tokio::io::duplex(512);
        let (signal, shutdown) = tokio::sync::oneshot::channel::<()>();
        let mut output = Vec::new();
        let serve = crate::mcp::serve(mcp, input, &mut output, async {
            shutdown.await.unwrap();
        });
        let driver = async {
            host.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"memory_read\",\"arguments\":{\"action\":\"session\"}}}\n").await.unwrap();
            assert_eq!(receive(&mut worker).await["method"], "session.get");
            host.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}\n")
                .await
                .unwrap();
            if eof {
                host.shutdown().await.unwrap();
            } else {
                signal.send(()).unwrap();
            }
            assert_eq!(
                worker.read(&mut [0]).await.unwrap(),
                0,
                "Worker must see EOF"
            );
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let (served, ()) = tokio::join!(serve, driver);
            served.unwrap();
        })
        .await
        .expect("pending tool call must be interruptible");
        assert!(output.is_empty());
    }
}

#[tokio::test]
async fn frames_queued_while_waiting_are_bounded() {
    let home = tempfile::tempdir().unwrap();
    let (mcp, mut worker) = connected(home.path());
    let (input, mut host) = tokio::io::duplex(1 << 16);
    let serve = crate::mcp::serve(mcp, input, tokio::io::sink(), std::future::pending());
    let driver = async {
        host.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"memory_read\",\"arguments\":{\"action\":\"session\"}}}\n").await.unwrap();
        receive(&mut worker).await;
        let mut line = vec![b' '; 5 << 20];
        line.push(b'\n');
        // The second frame overflows the queue, so serve stops reading.
        let _ = host.write_all(&line).await;
        let _ = host.write_all(&line).await;
    };
    let (served, ()) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::join!(serve, driver)
    })
    .await
    .expect("an overflowing queue must end the transport");
    assert!(served.unwrap_err().to_string().contains("queued messages"));
}

#[tokio::test]
async fn frames_read_while_waiting_are_processed_in_order_including_partial_lines() {
    let home = tempfile::tempdir().unwrap();
    let (mcp, mut worker) = connected(home.path());
    let (input, mut host) = tokio::io::duplex(8);
    let (output, replies) = tokio::io::duplex(1024);
    let serve = crate::mcp::serve(mcp, input, output, std::future::pending());
    let driver = async {
        let mut replies = tokio::io::AsyncBufReadExt::lines(tokio::io::BufReader::new(replies));
        host.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"memory_read\",\"arguments\":{\"action\":\"session\"}}}\n").await.unwrap();
        let request = receive(&mut worker).await;
        host.write_all(
            b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}\n{\"jsonrpc\":\"2.0\",\"id\":3,",
        )
        .await
        .unwrap();
        reply(
            &mut worker,
            &request,
            &json!({"ok":true,"requestId":request["requestId"],"value":session()}),
        )
        .await;
        for id in [1, 2, 3] {
            if id == 3 {
                host.write_all(b"\"method\":\"ping\"}\n").await.unwrap();
            }
            let line = replies.next_line().await.unwrap().unwrap();
            let response: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(response["id"], id);
            assert!(response.get("result").is_some(), "{line}");
        }
        host.shutdown().await.unwrap();
    };
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let (served, ()) = tokio::join!(serve, driver);
        served.unwrap();
    })
    .await
    .expect("all queued frames must receive replies");
}

#[tokio::test]
async fn malformed_worker_error_after_send_only_allows_replayable_reads() {
    let home = tempfile::tempdir().unwrap();
    for (method, retryable) in [
        ("memory.remember", false),
        ("memory.forget", false),
        ("memory.search", true),
    ] {
        for error in [
            json!({"code":-32000,"message":"missing data"}),
            json!({"code":-32000,"message":"bad data","data":{"retryable":true}}),
        ] {
            let (mut mcp, mut peer) = connected(home.path());
            let respond = async {
                let request = receive(&mut peer).await;
                assert_eq!(request["method"], method);
                let reply = json!({"jsonrpc":"2.0","id":request["id"],"error":error});
                peer.write_all(&encode_frame(&reply).unwrap())
                    .await
                    .unwrap();
            };
            let (result, ()) = tokio::join!(mcp.worker(method, json!({}), ID), respond);
            let failure = result.unwrap_err();
            assert_eq!(failure["error"]["code"], "WORKER_UNAVAILABLE");
            assert_eq!(failure["error"]["retryable"], retryable, "{method}");
            assert!(mcp.client.is_none());
        }
    }
}

#[tokio::test]
async fn reconnect_hello_rejection_retains_the_worker_failure_in_tool_output() {
    let home = tempfile::tempdir().unwrap();
    for (code, reason, retryable) in [
        ("SCOPE_DENIED", "WORKING_DIRECTORY_UNVERIFIED", false),
        ("WORKER_UNAVAILABLE", "WORKER_STOPPING", true),
    ] {
        let (mut mcp, mut first) = connected(home.path());
        let (client, mut replacement) = WorkerIpcClient::test_pair();
        let request = TRANSPORTS.scope(
            RefCell::new(VecDeque::from([client])),
            call(&mut mcp, "memory_read", json!({"action":"session"})),
        );
        let reject = async {
            assert_eq!(receive(&mut first).await["method"], "session.get");
            drop(first);
            let hello = receive(&mut replacement).await;
            assert_eq!(hello["method"], "system.hello");
            let rejection = json!({"jsonrpc":"2.0","id":hello["id"],"error":{
                "code":-32001,"message":"Cannot open session",
                "data":{"code":code,"reason":reason,"retryable":retryable}
            }});
            replacement
                .write_all(&encode_frame(&rejection).unwrap())
                .await
                .unwrap();
        };
        let (result, ()) = tokio::join!(request, reject);
        error(&result, code);
        error(&result, reason);
        error(&result, "Cannot open session");
        error(&result, &format!("Retryable: {retryable}"));
    }
}

#[tokio::test]
async fn connection_deadline_includes_the_worker_hello() {
    let home = tempfile::tempdir().unwrap();
    let mut mcp = super::server_without_worker(home.path());
    let (client, mut worker) = WorkerIpcClient::test_pair();
    let connect = TRANSPORTS.scope(
        RefCell::new(VecDeque::from([client])),
        mcp.reconnect(ID, std::time::Duration::from_millis(20)),
    );
    let wait_for_disconnect = async {
        assert_eq!(receive(&mut worker).await["method"], "system.hello");
        assert_eq!(worker.read(&mut [0]).await.unwrap(), 0);
    };
    let (result, ()) = tokio::join!(connect, wait_for_disconnect);
    assert_eq!(result.err().unwrap(), crate::mcp::unavailable_result(ID));
}

async fn exercise(
    admin: bool,
    connections: Vec<(&str, Vec<Exchange>)>,
    calls: impl AsyncFnOnce(&mut McpServer),
) {
    let (clients, peers): (VecDeque<_>, Vec<_>) = (0..connections.len())
        .map(|_| WorkerIpcClient::test_pair())
        .unzip();
    let home = tempfile::tempdir().unwrap();
    let client = TRANSPORTS.scope(RefCell::new(clients), async {
        calls(&mut server(home.path(), admin).await).await;
        TRANSPORTS.with(|queue| assert!(queue.borrow().is_empty(), "expected reconnect"));
    });
    let workers = async {
        let mut original_hello = None;
        for (mut peer, (generation, exchanges)) in peers.into_iter().zip(connections) {
            let hello = receive(&mut peer).await;
            assert_eq!(hello["method"], "system.hello");
            let original = original_hello.get_or_insert_with(|| hello["params"].clone());
            assert_eq!(&hello["params"], original, "reconnect with launch grants");
            reply(
                &mut peer,
                &hello,
                &json!({
                    "protocolVersion":1,"connectionKind":"scoped","scopeId":ID,
                    "connectionId":uuid::Uuid::now_v7(),"generation":generation,
                    "capabilities":{"fts":"ready","vector":"disabled"}
                }),
            )
            .await;
            for (method, params, response) in exchanges {
                let request = receive(&mut peer).await;
                assert_eq!(request["method"], method);
                assert_eq!(request["params"], params, "{method}");
                let Some(value) = response else { break };
                reply(
                    &mut peer,
                    &request,
                    &json!({
                        "ok":true,"requestId":request["requestId"],"value":value
                    }),
                )
                .await;
            }
        }
    };
    tokio::join!(client, workers);
}

#[tokio::test]
async fn worker_page_lookahead_requires_the_current_pages_generation() {
    let page = json!({"hits":[{
        "ref":{"kind":"memory","id":ID},"scopeId":ID,"at":AT,
        "record":{"kind":"memory","attributes":{"inputId":ID,"savedAt":AT,"savedTimeZone":"UTC"}},
        "excerpt":{"text":"A","start":0,"end":1,"total":1,"omittedAfter":false,"omittedBefore":false}
    }],"knownAt":AT,"diagnostics":[],"nextCursor":"next-page"});
    let method = "memory.remembered";
    let first = json!({"limit":1});
    let follow = json!({"limit":1,"cursor":"next-page"});
    for generation in [FIRST, SECOND] {
        let replay = if generation == FIRST {
            vec![(
                method,
                follow.clone(),
                Some(json!({"hits":[],"knownAt":AT,"diagnostics":[]})),
            )]
        } else {
            Vec::new()
        };
        exercise(
            false,
            vec![
                (
                    FIRST,
                    vec![
                        (method, first.clone(), Some(page.clone())),
                        (method, follow.clone(), None),
                    ],
                ),
                (generation, replay),
            ],
            async |mcp| {
                let result =
                    call(mcp, "memory_read", json!({"action":"remembered","limit":1})).await;
                if generation == FIRST {
                    let follow =
                        next(ok(&result)).expect("continuation after same-generation retry");
                    let cursor =
                        super::Cursor::decode(follow["cursor"].as_str().unwrap(), "remembered")
                            .unwrap();
                    assert!(cursor.generation.is_none());
                } else {
                    error(&result, "SEARCH_CHANGED");
                    error(
                        &result,
                        "Start again with the original arguments and omit cursor.",
                    );
                    assert!(!super::text(&result).contains("Ref:"));
                }
            },
        )
        .await;
    }
}

pub(in crate::mcp) fn session() -> Value {
    let scope = json!({"id":ID,"name":"work"});
    json!({"readScopes":[scope],"writeScopes":[scope],"capture":false,"readOnly":false,"diagnostics":[]})
}

#[tokio::test]
async fn session_retries_once_and_caches_permissions_on_the_new_connection() {
    for response in [None, Some(session())] {
        let available = response.is_some();
        let mut reconnected = vec![("session.get", json!({}), response)];
        if available {
            reconnected.push(("memory.remember", json!({"body":"saved","scope":ID}), None));
        }
        exercise(
            false,
            vec![
                (FIRST, vec![("session.get", json!({}), None)]),
                (SECOND, reconnected),
            ],
            async |mcp| {
                let result = call(mcp, "memory_read", json!({"action":"session"})).await;
                if available {
                    assert!(ok(&result).contains("work"));
                    // The cached response resolves the name without another permission lookup.
                    let write = call(
                        mcp,
                        "memory_write",
                        json!({"action":"remember","scope":"work","content":"saved"}),
                    )
                    .await;
                    error(&write, "WORKER_UNAVAILABLE");
                } else {
                    error(&result, "WORKER_UNAVAILABLE");
                }
            },
        )
        .await;
    }
}

#[tokio::test]
async fn write_disconnect_before_send_is_retryable() {
    let home = tempfile::tempdir().unwrap();
    let (mut mcp, peer) = connected(home.path());
    drop(peer);
    let error = mcp
        .worker("memory.remember", json!({"body":"saved"}), FIRST)
        .await
        .unwrap_err();
    assert_eq!(error["error"]["retryable"], true);
}

#[tokio::test]
async fn scoped_write_retries_only_the_permission_lookup() {
    exercise(
        false,
        vec![
            (FIRST, vec![("session.get", json!({}), None)]),
            (
                SECOND,
                vec![
                    ("session.get", json!({}), Some(session())),
                    ("memory.remember", json!({"body":"saved","scope":ID}), None),
                ],
            ),
        ],
        async |mcp| {
            let result = mcp
                .cui_call(
                    "memory_write",
                    json!({"action":"remember","scope":"work","content":"saved"}),
                )
                .await;
            assert_eq!(result["error"]["code"], "WORKER_UNAVAILABLE");
            assert_eq!(result["error"]["retryable"], false);
            assert!(
                result["error"]["message"]
                    .as_str()
                    .unwrap()
                    .contains("outcome is unknown")
            );
        },
    )
    .await;
}

fn batch(ids: &[String], body: Option<&str>) -> Exchange {
    let output = body.map(|body| {
        json!({
            "items": ids.iter().map(|id| json!({"scopeId":ID,"attributes":{
                "inputId":id,"savedAt":AT,"savedTimeZone":"UTC"
            },"body":format!("{body}-{id}")})).collect::<Vec<_>>()
        })
    });
    ("memory.export", json!({"ids":ids}), output)
}

#[tokio::test]
async fn export_restarts_every_batch_once_and_discards_partial_results() {
    let ids: Vec<_> = (1..=9)
        .map(|i| format!("01900000-0000-4000-8000-{i:012x}"))
        .collect();
    let (first, last) = ids.split_at(8);
    for last_body in [None, Some("new")] {
        exercise(
            true,
            vec![
                (FIRST, vec![batch(first, Some("old")), batch(last, None)]),
                (
                    SECOND,
                    vec![batch(first, Some("new")), batch(last, last_body)],
                ),
            ],
            async |mcp| {
                let result = call(
                    mcp,
                    "memory_admin",
                    json!({"action":"export","ids":ids,"charBudget":3200,"knownAt":AT}),
                )
                .await;
                if last_body.is_some() {
                    let markdown = ok(&result);
                    assert!(markdown.contains(&format!("Known at: {AT}")));
                    assert!(!markdown.contains("old-"));
                    for id in &ids {
                        assert!(markdown.contains(&format!("new-{id}")));
                    }
                } else {
                    error(&result, "WORKER_UNAVAILABLE");
                    assert!(result.get("structuredContent").is_none());
                }
            },
        )
        .await;
    }
}

#[tokio::test]
async fn session_refreshes_capture_without_reconnecting() {
    let exchanges = [false, true, false]
        .into_iter()
        .map(|on| {
            let mut value = session();
            value["capture"] = json!(on);
            value["captureScope"] =
                json!({"id":"01900000-0000-4000-8000-000000000002","name":"journal"});
            ("session.get", json!({}), Some(value))
        })
        .collect();
    exercise(false, vec![(FIRST, exchanges)], async |mcp| {
        for expected in [false, true, false] {
            let result = call(mcp, "memory_read", json!({"action":"session"})).await;
            assert!(ok(&result).contains(&format!("Capture: {expected}")));
            assert!(ok(&result).contains("journal"));
        }
    })
    .await;
}

#[test]
fn agy_launch_grants_require_both_hook_and_session_history_to_be_absent() {
    use crate::{
        mcp::ConversationSource,
        platform::{PlatformPaths, config, ensure_private_directory},
    };
    use memnive_protocol::access::MemoryAccess;

    let home = tempfile::tempdir().unwrap();
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    ensure_private_directory(&paths.root).unwrap();
    let mut mcp = super::server_without_worker(home.path());
    mcp.conversations = Some(ConversationSource {
        capture_source: "agy",
        meta_key: "antigravity.google/conversation_id",
    });
    let launch = MemoryAccess {
        read_scopes: vec!["work".into()],
        ..Default::default()
    };
    mcp.launch_hello = json!({"client":{"kind":"mcp","adapterId":"agy"},"memoryAccess":launch});
    let managed = |name: &str| {
        json!({
            "locator":format!("user:.gemini/config/{name}"),"path":home.path().join(name),
            "fileExisted":false,"managedContentSha256":"0".repeat(64)
        })
    };
    let mut catalog = json!({"schemaVersion":1,"records":[{
        "integrationId":uuid::Uuid::now_v7(),"adapterId":"agy","adapterApiVersion":1,
        "adapterVersion":"1.1.0","host":"agy","hostVersion":"1","target":"user",
        "components":["mcp"],"createdAt":"2026-11-12T00:00:00Z",
        "managed":{"mcp":managed("mcp_config.json")}
    }]});
    let file = paths.root.join("integrations.v1.json");
    for hook in [false, true] {
        if hook {
            catalog["records"][0]["components"] = json!(["mcp", "hook"]);
            catalog["records"][0]["managed"]["hook"] = managed("hooks.json");
        }
        config::write_secure(&file, catalog.to_string().as_bytes()).unwrap();
        crate::integration::catalog::read(&file).unwrap();
        for meta in [
            json!({}),
            json!({"antigravity.google/conversation_id":"unknown"}),
        ] {
            mcp.select_conversation(&meta);
            // Even an unresolved conversation cannot remove tools from
            // the shared launch schema for subsequent conversations.
            assert!(
                mcp.list_tools()
                    .to_string()
                    .contains("persona_direction_set")
            );
            assert_eq!(mcp.persona_mcp(), !hook);
            assert_eq!(
                mcp.hello["memoryAccess"],
                if hook {
                    json!(MemoryAccess::default())
                } else {
                    json!(launch)
                }
            );
        }
    }
}

#[tokio::test]
async fn persona_session_never_inherits_launch_grants_for_unresolved_conversations() {
    use crate::{
        capture::Store,
        keys::MemoryKeyStore,
        mcp::{ConnectionOptions, ConversationSource},
        platform::directories::DirectoryStore,
    };
    use memnive_protocol::access::MemoryAccess;

    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    MemoryKeyStore::for_home(home)
        .unwrap()
        .ensure_base_keys()
        .unwrap();
    let store = Store::for_home(home).unwrap();
    let a = home.join("a");
    let b = home.join("b");
    // Adding A and B below evicts the oldest of these 255 mappings.
    for id in 0..255 {
        store
            .record_session_directory("agy", &id.to_string(), home.to_str().unwrap(), 1)
            .unwrap();
    }
    for (id, path) in [("A", &a), ("B", &b)] {
        std::fs::create_dir(path).unwrap();
        store
            .record_session_directory("agy", id, path.to_str().unwrap(), 1)
            .unwrap();
    }
    assert_eq!(store.session_directory("agy", "0").unwrap(), None);
    let grant = |name: &str| MemoryAccess {
        read_scopes: vec![name.into()],
        ..MemoryAccess::default()
    };
    DirectoryStore::for_home(home)
        .unwrap()
        .upsert(None, &a, true, &grant("work"))
        .unwrap();
    for launch in [None, Some("launch")] {
        let calls = [
            (None, home, None),
            (Some(json!("A")), a.as_path(), Some("work")),
            (Some(json!("B")), b.as_path(), None),
            (Some(json!("A")), a.as_path(), Some("work")),
            (None, home, None),
            (Some(json!("A")), a.as_path(), Some("work")),
            (Some(json!("0")), home, None),
            (Some(json!("unknown")), home, None),
            (None, home, None),
            (Some(json!("A")), a.as_path(), Some("work")),
            (Some(json!("")), home, None),
            (Some(json!("A")), a.as_path(), Some("work")),
            (Some(json!(42)), home, None),
        ];
        let (clients, peers): (VecDeque<_>, Vec<_>) = (0..=calls.len())
            .map(|_| WorkerIpcClient::test_pair())
            .unzip();
        let client = TRANSPORTS.scope(RefCell::new(clients), async {
            let mut mcp = McpServer::connect_for_host(
                home,
                ConnectionOptions {
                    conversations: Some(ConversationSource {
                        capture_source: "agy",
                        meta_key: "antigravity.google/conversation_id",
                    }),
                    persona: memnive_protocol::access::PersonaSelection::Explicit("mira".into()),
                    has_hooks: true,
                    project_path: home.into(),
                    connection: "directory".into(),
                    session: Some("shared".into()),
                    access: launch.map_or_default(grant),
                    admin: false,
                },
                Some(crate::hook::Host::Agy),
            )
            .await
            .unwrap();
            super::initialize(&mut mcp).await;
            for (id, _, scope) in &calls {
                let mut params = json!({"name":"memory_read","arguments":{"action":"session"}});
                if let Some(id) = id {
                    params["_meta"] = json!({"antigravity.google/conversation_id":id});
                }
                let response = mcp
                    .receive(json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":params}))
                    .await
                    .unwrap();
                let expected = scope.map_or_else(|| "none".into(), |s| format!("`{s}`"));
                assert!(
                    ok(&response["result"]).contains(&format!("Read scopes: {expected}")),
                    "{response}"
                );
            }
        });
        let workers = async {
            for (index, mut peer) in peers.into_iter().enumerate() {
                let hello = receive(&mut peer).await;
                let params = &hello["params"];
                let (id, path, scope) = if index == 0 {
                    (None, home, launch)
                } else {
                    let (id, path, scope) = &calls[index - 1];
                    (id.as_ref().and_then(Value::as_str), *path, *scope)
                };
                let session = id.filter(|id| !id.is_empty()).unwrap_or("shared");
                assert_eq!(params["externalSessionId"], session);
                assert_eq!(
                    params["client"]["adapterId"],
                    if index == 0 || matches!(id, Some("A" | "B")) {
                        "agy"
                    } else {
                        "personal:directory"
                    }
                );
                if index == 0 || matches!(id, Some("A" | "B")) {
                    assert_eq!(
                        params["personaSelection"],
                        json!({"mode":"explicit","personaId":"mira"})
                    );
                } else {
                    assert!(params.get("personaSelection").is_none());
                    assert!(!crate::hook::Host::persona_mcp(params));
                }
                assert_eq!(params["projectPath"], json!(path));
                assert_eq!(params["memoryAccess"], json!(scope.map_or_default(grant)));
                reply(
                    &mut peer,
                    &hello,
                    &json!({
                        "protocolVersion":1,"connectionKind":"scoped","scopeId":ID,
                        "connectionId":uuid::Uuid::now_v7(),"generation":FIRST,
                        "capabilities":{"fts":"ready","vector":"disabled"}
                    }),
                )
                .await;
                if index > 0 {
                    let request = receive(&mut peer).await;
                    assert_eq!(request["method"], "session.get");
                    let scopes: Vec<_> = scope
                        .into_iter()
                        .map(|name| json!({"id":ID,"name":name}))
                        .collect();
                    let value = json!({"readScopes":scopes,"writeScopes":[],"capture":false,"readOnly":true,"diagnostics":[]});
                    reply(
                        &mut peer,
                        &request,
                        &json!({"ok":true,"requestId":request["requestId"],"value":value}),
                    )
                    .await;
                }
            }
        };
        tokio::join!(client, workers);
    }
}

#[tokio::test]
async fn session_switches_reject_invalid_record_and_drop_launch_access() {
    use crate::{
        capture::Store,
        keys::MemoryKeyStore,
        mcp::{ConnectionOptions, ConversationSource},
        platform::directories::DirectoryStore,
    };
    use memnive_protocol::access::MemoryAccess;

    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    MemoryKeyStore::for_home(home)
        .unwrap()
        .ensure_base_keys()
        .unwrap();
    let store = Store::for_home(home).unwrap();
    let project = home.join("project");
    std::fs::create_dir(&project).unwrap();
    store
        .record_session_directory("agy", "conversation", project.to_str().unwrap(), 1)
        .unwrap();
    let launch_access = MemoryAccess {
        read_scopes: vec!["launch".into()],
        ..MemoryAccess::default()
    };
    DirectoryStore::for_home(home)
        .unwrap()
        .upsert(
            None,
            &project,
            true,
            &MemoryAccess {
                read_scopes: vec!["project".into()],
                ..MemoryAccess::default()
            },
        )
        .unwrap();

    let (initial_client, mut initial_worker) = WorkerIpcClient::test_pair();
    let (replacement_client, mut replacement_worker) = WorkerIpcClient::test_pair();
    let client = TRANSPORTS.scope(
        RefCell::new(VecDeque::from([initial_client, replacement_client])),
        async {
            let mut mcp = McpServer::connect_for_host(
                home,
                ConnectionOptions {
                    conversations: Some(ConversationSource {
                        capture_source: "agy",
                        meta_key: "antigravity.google/conversation_id",
                    }),
                    persona: Default::default(),
                    has_hooks: true,
                    project_path: home.into(),
                    connection: "directory".into(),
                    session: Some("shared".into()),
                    access: launch_access.clone(),
                    admin: false,
                },
                Some(crate::hook::Host::Agy),
            )
            .await
            .unwrap();
            super::initialize(&mut mcp).await;

            let path = crate::platform::PlatformPaths::for_home(home)
                .unwrap()
                .root
                .join("capture/session-directories.json");
            let mut record: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            record["mac"] = "invalid".into();
            std::fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();

            let response = mcp
                .receive(json!({
                    "jsonrpc":"2.0","id":2,"method":"tools/call",
                    "params":{"name":"memory_read","arguments":{"action":"session"},
                        "_meta":{"antigravity.google/conversation_id":"conversation"}}
                }))
                .await
                .unwrap();
            assert!(
                ok(&response["result"]).contains("Read scopes: none"),
                "{response}"
            );
        },
    );
    let workers = async {
        let hello = receive(&mut initial_worker).await;
        assert_eq!(hello["params"]["memoryAccess"], json!(launch_access));
        reply(
            &mut initial_worker,
            &hello,
            &json!({
                "protocolVersion":1,"connectionKind":"scoped","scopeId":ID,
                "connectionId":uuid::Uuid::now_v7(),"generation":FIRST,
                "capabilities":{"fts":"ready","vector":"disabled"}
            }),
        )
        .await;

        let hello = receive(&mut replacement_worker).await;
        assert_eq!(hello["method"], "system.hello");
        assert_eq!(hello["params"]["externalSessionId"], "conversation");
        assert_eq!(hello["params"]["client"]["adapterId"], "personal:directory");
        assert_eq!(hello["params"]["projectPath"], json!(home));
        assert_eq!(
            hello["params"]["memoryAccess"],
            json!(MemoryAccess::default())
        );
        reply(
            &mut replacement_worker,
            &hello,
            &json!({
                "protocolVersion":1,"connectionKind":"scoped","scopeId":ID,
                "connectionId":uuid::Uuid::now_v7(),"generation":SECOND,
                "capabilities":{"fts":"ready","vector":"disabled"}
            }),
        )
        .await;
        let request = receive(&mut replacement_worker).await;
        assert_eq!(request["method"], "session.get");
        let value = json!({"readScopes":[],"writeScopes":[],"capture":false,"readOnly":true,"diagnostics":[]});
        reply(
            &mut replacement_worker,
            &request,
            &json!({"ok":true,"requestId":request["requestId"],"value":value}),
        )
        .await;
    };
    tokio::join!(client, workers);
}

#[tokio::test]
async fn recent_uses_the_later_of_launch_and_conversation_start() {
    use crate::{capture::Store, keys::MemoryKeyStore, mcp::ConversationSource};

    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    MemoryKeyStore::for_home(home)
        .unwrap()
        .ensure_base_keys()
        .unwrap();
    let store = Store::for_home(home).unwrap();
    let calls = [
        Some("new"),
        Some("old"),
        Some("new"),
        None,
        Some("new"),
        Some("unknown"),
    ];
    let (clients, peers): (VecDeque<_>, Vec<_>) = (0..=calls.len())
        .map(|_| WorkerIpcClient::test_pair())
        .unzip();
    let client = TRANSPORTS.scope(RefCell::new(clients), async {
        let mut mcp = server(home, false).await;
        mcp.conversations = Some(ConversationSource {
            capture_source: "agy",
            meta_key: "antigravity.google/conversation_id",
        });
        let launch = mcp.connected_at;
        let later = launch + chrono::Duration::seconds(1);
        for (id, start) in [
            ("new", later),
            ("old", launch - chrono::Duration::seconds(1)),
        ] {
            let path = home.join(id);
            std::fs::create_dir(&path).unwrap();
            store
                .record_session_directory(
                    "agy",
                    id,
                    path.to_str().unwrap(),
                    start.timestamp_millis(),
                )
                .unwrap();
        }
        for id in calls {
            let mut params = json!({"name":"memory_read","arguments":{"action":"recent"}});
            if let Some(id) = id {
                params["_meta"] = json!({"antigravity.google/conversation_id":id});
            }
            let response = mcp
                .receive(json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":params}))
                .await
                .unwrap();
            ok(&response["result"]);
        }
        calls.map(|id| {
            let expected = if id == Some("new") { later } else { launch };
            expected.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
        })
    });
    let workers = async {
        let mut times = Vec::new();
        for (index, mut peer) in peers.into_iter().enumerate() {
            let hello = receive(&mut peer).await;
            assert_eq!(hello["method"], "system.hello");
            reply(
                &mut peer,
                &hello,
                &json!({
                    "protocolVersion":1,"connectionKind":"scoped","scopeId":ID,
                    "connectionId":uuid::Uuid::now_v7(),"generation":FIRST,
                    "capabilities":{"fts":"ready","vector":"disabled"}
                }),
            )
            .await;
            if index == 0 {
                continue;
            }
            let request = receive(&mut peer).await;
            assert_eq!(request["method"], "memory.recent");
            let known_at = &request["params"]["knownAt"];
            times.push(known_at.as_str().unwrap().to_owned());
            let value = json!({"conversations":[],"knownAt":known_at});
            reply(
                &mut peer,
                &request,
                &json!({"ok":true,"requestId":request["requestId"],"value":value}),
            )
            .await;
        }
        times
    };
    let (expected, actual) = tokio::join!(client, workers);
    assert_eq!(actual, expected);
}

pub(in crate::mcp) async fn with_worker<T>(
    worker: &crate::Worker,
    connect: impl Future<Output = T>,
) -> T {
    let mut connection = worker.connect().await.unwrap();
    let (client, mut peer) = WorkerIpcClient::test_pair();
    tokio::spawn(async move {
        while let Ok(size) = peer.read_u32().await {
            let mut bytes = vec![0; size as usize];
            peer.read_exact(&mut bytes).await.unwrap();
            let result = connection
                .request(serde_json::from_slice(&bytes).unwrap())
                .await
                .unwrap();
            peer.write_all(&encode_frame(&result.value).unwrap())
                .await
                .unwrap();
        }
    });
    TRANSPORTS
        .scope(RefCell::new([client].into()), connect)
        .await
}
