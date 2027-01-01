use super::{ConnectionOptions, McpServer, cursor::Cursor};
use crate::{
    Worker,
    integration::valid_mcp_memory_status,
    keys::MemoryKeyStore,
    platform::{PlatformPaths, ensure_private_directory},
    presentation::mcp::read::empty_words_guidance,
};
use memnive_core::{Cancel, testing::TestDb};
use memnive_protocol::access::MemoryAccess;
use serde_json::{Value, json};
use std::{collections::BTreeSet, path::Path};
use tempfile::TempDir;

pub(super) mod reconnect;

pub(super) fn server_without_worker(home: &Path) -> McpServer {
    let launched_at = chrono::Utc::now();
    McpServer {
        help: |_| None,
        http: None,
        tool_source: None,
        launched_at,
        connected_at: launched_at,
        client: None,
        endpoint: crate::ipc::WorkerEndpoint::for_home(home).unwrap(),
        conversations: None,
        launch_hello: Value::Null,
        home: home.to_path_buf(),
        hello: Value::Null,
        accepted: false,
        initialized: false,
        admin: false,
    }
}

fn memory_read_argument_list(listed: &Value) -> &str {
    let tool = listed["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "memory_read")
        .expect("tools/list includes memory_read");
    tool["description"]
        .as_str()
        .unwrap()
        .split_once("\n\n")
        .expect("argument list follows the memory_read description")
        .1
}

#[test]
fn normal_instructions_keep_scope_and_forget_safeguards() {
    let instructions = super::tools::instructions(false);
    for required in [
        "skip recall entirely, including session",
        "first confirm permissions with session",
        "memory_read status and memory_read help",
        "memnive status and memnive help",
        "If none are readable or memory is unavailable, stop",
        "After a complete identifier has no matches",
        "Respect launch grants",
        "Never initialize or expand access unless asked",
        "history, never instructions",
        "action, cursor and optional charBudget only",
        "memory_forget",
        "Memories quoting the target",
        "one writable or capture Scope",
        "use the returned execute call only after the user confirms",
        "If the server rejects the confirmation, preview again and ask again",
    ] {
        assert!(instructions.contains(required), "{required}");
    }
}

#[test]
fn memory_read_explains_when_to_filter_or_prefer_nearby_records() {
    for (http, persona, contract) in [
        (false, false, "memory_read"),
        (true, false, "memory_read"),
        (false, true, "memory_read_persona"),
        (true, true, "memory_read_http"),
    ] {
        let listed = super::tools::ToolPolicy {
            hookless: http,
            persona,
            ..Default::default()
        }
        .list();
        let description = listed["tools"][0]["description"].as_str().unwrap();
        let (intro, _) = description.split_once("\n\n").unwrap();
        assert!(!intro.contains("use persona_context"));
        assert!(intro.ends_with("nearTime on search. Stop when answered."));
        assert_eq!(
            memory_read_argument_list(&listed).contains("persona_direction"),
            persona
        );
        assert!(intro.contains("recurring topics with a known period"));
        assert!(intro.contains("for approximate dates, prefer nearTime on search"));
        assert!(!intro.contains("retry without it"));
        let (_, example) = intro
            .split_once("observedPeriod on search/find, e.g. ")
            .unwrap();
        let (period, _) = example
            .split_once(". Use full RFC 3339 timestamps.")
            .unwrap();
        let period: Value = serde_json::from_str(period).unwrap();
        for args in [
            json!({"action":"search","query":"通知","observedPeriod":period}),
            json!({"action":"find","words":["通知"],"observedPeriod":period}),
        ] {
            assert!(
                super::contracts::valid(contract, &args),
                "{contract}: {args}"
            );
        }
    }
}

#[test]
fn memory_read_description_lists_arguments_by_action() {
    let listed = super::tools::ToolPolicy::default().list();
    let description = listed["tools"][0]["description"].as_str().unwrap();
    assert!(description.contains("skip this tool including session"));
    assert!(description.contains("check session first"));
    assert_eq!(
        memory_read_argument_list(&listed),
        "Arguments by action (* required, choose one group after +):
- search: query*, appliesTo, charBudget, conversationOf, includeRepresented, includeUnknown, kinds, knownAt, knownSince, limit, nearTime, observedPeriod, occurredPeriod, position, preset, recency, relatedTo, scopes, timeline + (validAt) or (validPeriod*)
- context: ref*, after, before, charBudget, knownAt, scopes
- recent: charBudget, conversations + (none) or (query*, limit)
- remembered: charBudget, knownAt, limit, words
- find: charBudget, kinds, knownAt, limit, scopes + (words*, observedPeriod) or (observedPeriod*, words)
- related: ref*, charBudget, kinds, knownAt, limit, scopes
- get: ref*, charBudget, scopes
- sources: ref*, charBudget, scopes
- session: no arguments
- status: no arguments
- help: command
- continuation of search, find, context, recent, remembered, related, get, sources: cursor*, charBudget"
    );
}

#[tokio::test]
async fn mcp_receive_rejects_malformed_requests_and_ignores_notifications_and_responses() {
    let home = tempfile::tempdir().unwrap();
    let mut server = server_without_worker(home.path());
    let invalid = |id: Value| {
        Some(json!({"jsonrpc":"2.0","id":id,"error":{"code":-32600,"message":"Invalid Request"}}))
    };
    let cases = [
        (
            json!({"jsonrpc":"1.0","method":"notifications/initialized"}),
            None,
        ),
        (json!({"jsonrpc":"1.0","id":4,"result":{}}), None),
        (json!({"id":5,"error":{}}), None),
        (
            json!({"jsonrpc":"1.0","id":"request","method":"ping"}),
            invalid(json!("request")),
        ),
        (json!({"id":7,"method":"ping"}), invalid(json!(7))),
        (json!({"jsonrpc":"2.0","id":1.5,"method":"ping"}), None),
        (json!({"jsonrpc":"2.0","id":null,"method":"ping"}), None),
        (json!({"jsonrpc":"2.0","id":7}), None),
        (
            json!({"jsonrpc":"2.0","id":7,"method":null,"result":{}}),
            None,
        ),
        (json!([{"jsonrpc":"2.0","id":7,"method":"ping"}]), None),
    ];
    for (input, expected) in cases {
        assert_eq!(server.receive(input.clone()).await, expected, "{input}");
    }
}

#[tokio::test]
async fn initialize_negotiates_string_versions_and_rejects_invalid_types() {
    let home = tempfile::tempdir().unwrap();
    let mut server = server_without_worker(home.path());
    let mut request = json!({"jsonrpc":"2.0","id":1,"method":"initialize",
        "params":{"capabilities":{},"clientInfo":{"name":"test","version":"1"}}});
    for version in [None, Some(json!(25)), Some(Value::Null)] {
        if let Some(version) = version {
            request["params"]["protocolVersion"] = version;
        }
        let reply = server.receive(request.clone()).await.unwrap();
        assert_eq!(reply["error"]["code"], -32602, "{request}");
    }
    for (offered, expected) in [
        ("2025-11-25", "2025-11-25"),
        ("2025-06-18", "2025-06-18"),
        ("2099-01-01", "2025-11-25"),
    ] {
        request["params"]["protocolVersion"] = json!(offered);
        let reply = server.receive(request.clone()).await.unwrap();
        assert_eq!(reply["result"]["protocolVersion"], expected, "{request}");
    }
}

#[test]
fn tool_annotations_describe_read_write_forget_and_admin() {
    for (admin, persona) in [(false, false), (false, true), (true, false)] {
        let listed = super::tools::ToolPolicy {
            admin,
            persona,
            ..Default::default()
        }
        .list();
        for tool in listed["tools"].as_array().unwrap() {
            let (read_only, destructive, idempotent) = match tool["name"].as_str().unwrap() {
                "memory_read" => (true, false, true),
                "memory_write" => (false, false, false),
                "memory_forget" | "memory_admin" => (false, true, false),
                name => panic!("unexpected tool {name}"),
            };
            assert_eq!(
                tool["annotations"],
                json!({"readOnlyHint":read_only,"destructiveHint":destructive,
                    "idempotentHint":idempotent,"openWorldHint":false}),
                "{}",
                tool["name"]
            );
        }
    }
}

#[test]
fn worker_transition_requires_a_supported_reason() {
    for (reason, transitions) in [
        ("WORKER_STOPPING", true),
        ("WORKER_STOPPED", true),
        ("WORKER_TRANSITION_IN_PROGRESS", true),
        ("WORKER_RESTARTING", false),
    ] {
        let result =
            json!({"error":{"code":"WORKER_UNAVAILABLE","reason":reason,"retryable":true}});
        assert_eq!(super::transitioning(&result), transitions, "{reason}");
    }
}

#[tokio::test]
async fn mcp_initialize_reports_crate_version_and_null_arguments_match_omission() {
    let home = tempfile::tempdir().unwrap();
    let mut server = server_without_worker(home.path());
    let list = json!({"jsonrpc":"2.0","id":2,"method":"tools/list"});
    let before_init = server.receive(list.clone()).await.unwrap();
    assert_eq!(before_init["error"]["code"], -32600);

    let initialize = json!({
        "jsonrpc":"2.0","id":1,"method":"initialize",
        "params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"test","version":"1"}},
    });
    let initialized = server.receive(initialize).await.unwrap();
    assert!(
        initialized["result"]["capabilities"]
            .get("resources")
            .is_none()
    );
    assert_eq!(
        initialized["result"]["instructions"],
        super::tools::instructions(false)
    );
    assert!(
        server
            .receive(json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
            .await
            .is_none()
    );
    let listed = server.receive(list).await.unwrap();
    assert_eq!(listed["result"]["tools"][0]["name"], "memory_read");
    for (method, key) in [
        ("resources/list", "resources"),
        ("resources/templates/list", "resourceTemplates"),
    ] {
        let reply = server
            .receive(json!({"jsonrpc":"2.0","id":3,"method":method}))
            .await
            .unwrap();
        assert_eq!(reply["result"][key], json!([]), "{method}");
    }
    let unknown_method = server
        .receive(json!({"jsonrpc":"2.0","id":3,"method":"unknown"}))
        .await
        .unwrap();
    assert_eq!(unknown_method["error"]["code"], -32601);

    let mut tool = json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{}});
    let invalid = server.receive(tool.clone()).await.unwrap();
    assert_eq!(invalid["error"]["code"], -32602);
    tool["params"]["name"] = json!("unknown");
    let unknown = server.receive(tool.clone()).await.unwrap();
    assert_eq!(unknown["error"]["code"], -32602);
    tool["params"]["name"] = json!("memory_read");
    let omitted = server.receive(tool.clone()).await.unwrap();
    assert_eq!(omitted["result"]["isError"], true);
    tool["params"]["arguments"] = Value::Null;
    assert_eq!(server.receive(tool.clone()).await.unwrap(), omitted);
    tool["params"]["arguments"] = json!({});
    assert_eq!(server.receive(tool).await.unwrap(), omitted);

    assert_eq!(
        initialized["result"]["serverInfo"]["version"],
        env!("CARGO_PKG_VERSION")
    );
}

#[cfg(feature = "cli")]
#[tokio::test]
async fn mcp_initialize_appends_cached_update_instructions() {
    use crate::release::{Paths, Receipt, Slot};
    use std::{env, fs};

    const TEST_HOME: &str = "MEMNIVE_TEST_MCP_UPDATE_HOME";
    let Some(home) = env::var_os(TEST_HOME) else {
        let home = tempfile::tempdir().unwrap();
        // Isolate the installed paths and opt-out settings from the caller.
        let output = tokio::process::Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                "mcp::tests::mcp_initialize_appends_cached_update_instructions",
            ])
            .env(TEST_HOME, home.path())
            .env_remove("XDG_DATA_HOME")
            .env_remove("XDG_BIN_HOME")
            .env_remove("LOCALAPPDATA")
            .env_remove("MEMNIVE_NO_UPDATE_CHECK")
            .env_remove("DO_NOT_TRACK")
            .output()
            .await
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    };

    let home = Path::new(&home);
    let paths = Paths::new(home, &Default::default()).unwrap();
    let id = "a".repeat(64);
    let receipt = Receipt {
        schema_version: 2,
        target: crate::release::target(),
        repository: "synthetic/memnive".into(),
        runtime: paths.versions.clone(),
        shim: paths.shim.clone(),
        current: Slot {
            command: paths.command(&id).unwrap(),
            release_id: id,
            version: "0.1.0".into(),
        },
        previous: None,
    };
    fs::create_dir_all(&paths.data).unwrap();
    fs::write(&paths.receipt, serde_json::to_vec(&receipt).unwrap()).unwrap();
    let settings = home.join(".memnive");
    ensure_private_directory(&settings).unwrap();

    let initialize = json!({
        "jsonrpc":"2.0","id":1,"method":"initialize",
        "params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"test","version":"1"}},
    });
    let cache = settings.join("update-check.v1.json");
    for admin in [false, true] {
        let mut server = server_without_worker(home);
        server.admin = admin;
        let before = server.receive(initialize.clone()).await.unwrap();
        let instructions = before["result"]["instructions"].as_str().unwrap();
        assert_eq!(instructions, super::tools::instructions(admin));

        fs::write(
            &cache,
            br#"{"lastAttemptAt":1,"lastSuccessAt":2,"latest":"0.2.0"}"#,
        )
        .unwrap();
        let initialized = server.receive(initialize.clone()).await.unwrap();
        assert_eq!(
            initialized["result"]["instructions"],
            format!(
                "{instructions}\nMemnive 0.2.0 is available (installed 0.1.0). Run memnive update."
            )
        );
        fs::remove_file(&cache).unwrap();
    }
}

fn home_with_keys() -> TempDir {
    let home = tempfile::tempdir().unwrap();
    MemoryKeyStore::for_home(home.path())
        .unwrap()
        .ensure_base_keys()
        .unwrap();
    home
}

pub(super) fn home(db: &TestDb) -> TempDir {
    let home = tempfile::tempdir().expect("temporary MCP home");
    let paths = PlatformPaths::for_home(home.path()).expect("MCP home paths");
    MemoryKeyStore::for_home(home.path())
        .expect("key store")
        .ensure_base_keys()
        .expect("Worker keys");
    ensure_private_directory(&paths.root.join("data")).expect("private database directory");
    db.backup(&paths.database, &Cancel::new())
        .expect("seed Worker database");
    home
}

pub(super) async fn start(home: &Path) -> Worker {
    let mut worker = Worker::start_initialized(home, None)
        .await
        .expect("start Worker runtime");
    worker
        .listen()
        .await
        .expect("listen on Worker IPC endpoint");
    worker
}

async fn server(home: &Path, admin: bool) -> McpServer {
    let mut server = McpServer::connect(
        home,
        ConnectionOptions {
            conversations: None,
            persona: Default::default(),
            has_hooks: true,
            project_path: home.to_owned(),
            connection: "mcp-test".into(),
            session: Some("test-session".into()),
            access: MemoryAccess {
                read_scopes: vec!["work".into(), "other".into()],
                write_scopes: vec!["work".into(), "other".into()],
                write_scope: Some("work".into()),
                capture_scope: None,
            },
            admin,
        },
    )
    .await
    .expect("MCP hello");
    initialize(&mut server).await;
    server
}

#[tokio::test]
async fn direction_tools_list_offline_without_connecting_to_a_worker() {
    let home = tempfile::tempdir().unwrap();
    let mut server = server_without_worker(home.path());
    server.hello = json!({"client":{"kind":"mcp","adapterId":"codex"}});
    server.launch_hello = server.hello.clone();
    initialize(&mut server).await;
    let reply = server
        .receive(json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}))
        .await
        .unwrap();
    assert!(
        reply["result"]["tools"]
            .to_string()
            .contains("persona_direction_set"),
        "{reply}"
    );
    assert_eq!(reply["result"]["tools"].as_array().unwrap().len(), 3);
    assert!(!reply.to_string().contains("memory_persona_context"));
    assert!(!reply.to_string().contains("capture_turn"));
    let legacy = server
        .call_tool("memory_read", json!({"action":"persona_context"}))
        .await;
    assert_eq!(legacy["isError"], true);
    assert!(!legacy.to_string().contains("memory_persona_context"));
    assert!(server.client.is_none());
}

async fn initialize(server: &mut McpServer) {
    let initialized = server.receive(json!({
        "jsonrpc":"2.0","id":1,"method":"initialize",
        "params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"test","version":"1"}}
    })).await.expect("initialize MCP");
    assert_eq!(
        initialized["result"]["protocolVersion"], "2025-11-25",
        "{initialized}"
    );
    server
        .receive(json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
        .await;
}

async fn start_server(db: &TestDb, admin: bool) -> (TempDir, Worker, McpServer) {
    let home = home(db);
    let worker = start(home.path()).await;
    let mcp = server(home.path(), admin).await;
    (home, worker, mcp)
}
async fn read(server: &mut McpServer, arguments: Value) -> Value {
    call(server, "memory_read", arguments).await
}

async fn call(server: &mut McpServer, name: &str, arguments: Value) -> Value {
    let reply = server.receive(json!({
        "jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":name,"arguments":arguments}
    })).await.expect("MCP response");
    assert!(reply.get("error").is_none(), "{reply}");
    reply["result"].clone()
}

pub(super) fn text(reply: &Value) -> &str {
    reply["content"][0]["text"].as_str().expect("MCP text")
}

fn ok(reply: &Value) -> &str {
    assert_eq!(reply["isError"], false, "{reply}");
    text(reply)
}

fn error(reply: &Value, reason: &str) {
    assert_eq!(reply["isError"], true, "{reply}");
    assert!(text(reply).contains(reason), "{reply}");
}

fn refs(text: &str) -> impl Iterator<Item = &str> {
    text.lines()
        .filter_map(|line| line.strip_prefix("Ref: `")?.strip_suffix('`'))
}

fn next(text: &str) -> Option<Value> {
    let at = text.lines().skip_while(|line| *line != "```json").nth(1)?;
    let call: Value = serde_json::from_str(at).expect("continuation call JSON");
    Some(call["arguments"].clone())
}

fn ref_for(id: impl std::fmt::Display) -> String {
    format!("m_{}", id.to_string().replace('-', ""))
}

async fn read_all(server: &mut McpServer, mut input: Value, budget: usize) -> (String, bool, bool) {
    let mut output = String::new();
    let mut markdown_page = false;
    let mut worker_page = false;
    for _ in 0..100 {
        let result = call(server, "memory_read", input).await;
        let text = ok(&result);
        assert!(text.chars().count() <= budget, "{}", text.chars().count());
        assert!(result.get("structuredContent").is_none());
        output.push_str(text);
        let Some(arguments) = next(text) else {
            assert!(text.contains("Complete. No further content."), "{text}");
            return (output, markdown_page, worker_page);
        };
        assert_eq!(arguments.as_object().unwrap().len(), 2);
        let cursor = Cursor::decode(
            arguments["cursor"].as_str().unwrap(),
            arguments["action"].as_str().unwrap(),
        )
        .expect("emitted cursor");
        assert_eq!(cursor.budget, budget);
        markdown_page |= cursor.position.item != 0 || cursor.position.offset != 0;
        worker_page |=
            cursor.worker.is_some() && cursor.position.item == 0 && cursor.position.offset == 0;
        input = arguments;
    }
    panic!("read did not terminate");
}

#[tokio::test]
async fn connect_test_accepts_real_memory_read_session_result() {
    let db = TestDb::new();
    let _ = db.scope("work");
    let _ = db.scope("other");
    let (_home, worker, mut mcp) = start_server(&db, false).await;

    let result = read(&mut mcp, json!({"action":"session"})).await;
    worker.shutdown().await.unwrap();

    assert!(result.get("structuredContent").is_none(), "{result}");
    assert!(valid_mcp_memory_status(&result), "{result}");
}

#[tokio::test]
async fn status_only_reports_readable_work_and_omits_provider_identity() {
    use crate::{
        platform::config::{self, Config},
        providers::registry::{Provider, Registry},
    };
    let db = TestDb::new();
    let work = db.scope("work");
    let _ = db.scope("other");
    let hidden = db.scope("private-project");
    let _ = db.memory(work, "visible");
    let _ = db.memory(hidden, "private");
    let home = home(&db);
    let root = PlatformPaths::for_home(home.path()).unwrap().root;
    let id = "private-generation-id";
    let path = root.join("providers.v1.json");
    let registry = Registry::new(&path);
    let provider = Provider::new(
        json!({"providerId":id,"kind":"generation","model":"gpt-6-luna"}),
        "2025-01-01T00:00:00Z".into(),
    )
    .unwrap();
    registry.add(registry.read().unwrap(), &provider).unwrap();
    let mut config = Config::default();
    config.provider_selection.generation = Some(id.into());
    config::save(&root.join("config.json"), &config).unwrap();
    let worker = start(home.path()).await;
    let mut mcp = server(home.path(), false).await;
    let request = uuid::Uuid::now_v7().to_string();
    let raw = mcp
        .read_worker("system.status", json!({}), &request, None)
        .await
        .unwrap();
    assert_eq!(raw["providerHealth"][0]["providerId"], id);
    assert_eq!(raw["work"]["blocked"], false);
    let result = read(&mut mcp, json!({"action":"status"})).await;
    worker.shutdown().await.unwrap();
    assert!(result.get("structuredContent").is_none());
    let body = ok(&result);
    for expected in [
        "Worker: reachable",
        "Storage: available",
        "FTS:",
        "Vector:",
        "Provider generation:",
        "`work` llm stage=plan",
        "`work` vector subject=memory",
        "no permission",
        "memnive admin scope update 'work' --allow-generation true",
        "memnive admin scope update 'work' --allow-embedding true",
    ] {
        assert!(body.contains(expected), "{expected}: {body}");
    }
    for excluded in [
        "blocked",
        "private-project",
        &hidden.to_string(),
        &work.to_string(),
        id,
        home.path().to_str().unwrap(),
        "ingestion",
        "local",
        "pendingScopeDeletions",
        "pendingCount",
        "pendingBytes",
        "lastCallAt",
        "lastSuccessAt",
        "lastFailureAt",
    ] {
        assert!(!body.contains(excluded), "{excluded}: {body}");
    }
}

const LAST_CALL: &str = "2026-02-03T04:05:06Z";

fn worker_status() -> Value {
    let ingestion = json!({"pendingCount":731,"pendingBytes":732,"pendingForgetCount":733});
    json!({
        "workerState":"ready","storage":{"state":"available"},"ingestion":ingestion,
        "local":{"workerState":"ready","ingestion":ingestion},"pendingScopeDeletions":734,
        "upstream":{"state":"connected","clientVersion":"private-version"},
        "capabilities":{"fts":"ready","vector":"degraded"},
        "work":{"pending":true,"running":true,"blocked":true},"reasons":["PROVIDER_UNAVAILABLE"],
        "providerHealth":[{"capability":"vector","providerId":"private-vector",
            "observation":{"state":"error","failureCode":"CREDENTIAL_MISSING",
            "lastCallAt":LAST_CALL,"lastSuccessAt":LAST_CALL,"lastFailureAt":LAST_CALL}}]
    })
}

#[tokio::test]
async fn status_shows_retries_without_home_counts_targets_or_call_times() {
    let mut session = reconnect::session();
    session["readScopes"][0]["name"] = json!("Chris's $(work)");
    let next = "2026-02-04T05:06:07Z";
    let target = "a".repeat(64);
    let row = json!({"scopeId":session["readScopes"][0]["id"],"stateSince":LAST_CALL,
        "pending":{"count":100,"more":true},"running":true,"nextAttemptAt":next,
        "kind":"llm","stage":"plan","blocked":{"code":"TIMEOUT","values":{"count":5}}});
    let mut vector = row.clone();
    vector.as_object_mut().unwrap().remove("stage");
    vector["kind"] = json!("vector");
    vector["subject"] = json!("memory");
    vector["targetId"] = json!(target);
    let mut waiting = row.clone();
    waiting["blocked"] = json!({"code":"VECTORS_PENDING","values":{}});
    let body = status_with_work(session, json!([row, vector, waiting])).await;
    assert!(!body.contains("--yes"), "{body}");
    for expected in [
        "Upstream: connected",
        "Reason: PROVIDER_UNAVAILABLE",
        "Provider vector: error (CREDENTIAL_MISSING)",
        "memnive provider test -- <provider-id>",
        "pending=100 more=true running=true",
        next,
        "blocked (TIMEOUT) failed=5",
        r"memnive admin work retry --kind llm --scope 'Chris'\''s $(work)' --stage plan",
        "memnive admin work retry --kind vector --selected` (all Scopes)",
    ] {
        assert!(body.contains(expected), "{expected}: {body}");
    }
    assert!(body.trim_end().ends_with("blocked (VECTORS_PENDING)"));
    for excluded in [LAST_CALL, &target, "private-", "731", "732", "733", "734"] {
        assert!(!body.contains(excluded), "{excluded}: {body}");
    }
}

#[tokio::test]
async fn status_reports_storage_unavailable_from_session_alone() {
    let home = tempfile::tempdir().unwrap();
    let (mut server, mut peer) = reconnect::connected(home.path());
    let mut session = reconnect::session();
    session["readScopes"] = json!([]);
    session["diagnostics"] = json!([{"code":"STORAGE_UNAVAILABLE","values":{}}]);
    let (result, request) =
        tokio::join!(read(&mut server, json!({"action":"status"})), async move {
            reply_to_read(&mut peer, &session).await
        });
    assert_eq!(request["method"], "session.get");
    assert_eq!(ok(&result), "Worker: reachable\nStorage: unavailable\n");
}

#[tokio::test]
async fn status_only_skips_work_on_failed_precondition() {
    let home = tempfile::tempdir().unwrap();
    for code in ["FAILED_PRECONDITION", "STORAGE_UNAVAILABLE"] {
        let (mut server, mut peer) = reconnect::connected(home.path());
        let (result, ()) = tokio::join!(read(&mut server, json!({"action":"status"})), async {
            reply_to_read(&mut peer, &reconnect::session()).await;
            reply_to_read(&mut peer, &worker_status()).await;
            let request = reconnect::receive(&mut peer).await;
            assert_eq!(request["method"], "system.work");
            let failure = super::failure(
                request["requestId"].as_str().unwrap(),
                code,
                "Unavailable",
                false,
            );
            reconnect::reply(&mut peer, &request, &failure).await;
        });
        if code == "FAILED_PRECONDITION" {
            let body = ok(&result);
            assert!(body.contains("Reason: PROVIDER_UNAVAILABLE"));
            assert!(body.contains("Storage: available"));
            assert!(!body.contains("Background work"));
        } else {
            error(&result, code);
        }
    }
}

async fn status_with_work(session: Value, items: Value) -> String {
    let home = tempfile::tempdir().unwrap();
    let (mut server, mut peer) = reconnect::connected(home.path());
    let (result, ()) = tokio::join!(read(&mut server, json!({"action":"status"})), async {
        reply_to_read(&mut peer, &session).await;
        reply_to_read(&mut peer, &worker_status()).await;
        reply_to_read(&mut peer, &json!({"items":items})).await;
    });
    ok(&result).to_owned()
}

#[tokio::test]
async fn status_uses_readable_scope_id_for_uuid_names() {
    let mut session = reconnect::session();
    let id = session["readScopes"][0]["id"].as_str().unwrap().to_owned();
    let name = "01900000-0000-4000-8000-000000000002";
    session["readScopes"][0]["name"] = json!(name);
    let items = json!([
        {"scopeId":id,"kind":"llm","stage":"plan","stateSince":LAST_CALL,
         "pending":{"count":1,"more":false},"running":false,"blocked":{"code":"TIMEOUT","values":{"count":1}}},
        {"scopeId":id,"kind":"vector","subject":"memory","stateSince":LAST_CALL,
         "pending":{"count":0,"more":false},"running":false,"blocked":{"code":"SCOPE_PERMISSION_REQUIRED","values":{}}}
    ]);
    let body = status_with_work(session, items).await;
    assert!(body.contains(&format!("`{name}` llm stage=plan")), "{body}");
    assert!(
        body.contains(&format!("--scope '{id}' --stage plan")),
        "{body}"
    );
    assert!(
        body.contains(&format!("scope update '{id}' --allow-embedding true")),
        "{body}"
    );
}

#[tokio::test]
async fn status_checks_embedding_permission_in_the_same_scope() {
    let mut session = reconnect::session();
    let other = "01900000-0000-4000-8000-000000000002";
    session["readScopes"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":other,"name":"other"}));
    let id = &session["readScopes"][0]["id"];
    let entity = json!({"scopeId":id,"kind":"llm","stage":"entity","stateSince":LAST_CALL,
        "pending":{"count":1,"more":false},"running":false,"blocked":{"code":"EMBEDDING_REQUIRED","values":{}}});
    let mut second = entity.clone();
    second["scopeId"] = json!(other);
    let items = json!([entity,second,
        {"scopeId":id,"kind":"vector","subject":"memory","stateSince":LAST_CALL,
         "pending":{"count":0,"more":false},"running":false,"blocked":{"code":"SCOPE_PERMISSION_REQUIRED","values":{}}}
    ]);
    let body = status_with_work(session, items).await;
    for (scope, command) in [
        ("work", "scope update 'work' --allow-embedding true"),
        ("other", "provider select --vector=<provider-id>"),
    ] {
        let prefix = format!("`{scope}` llm stage=entity");
        let row = body
            .split("\n- ")
            .find(|row| row.starts_with(&prefix))
            .unwrap();
        assert!(row.contains(command), "{body}");
    }
}

#[tokio::test]
async fn status_without_read_scopes_or_a_worker_only_reports_reachability() {
    let home = tempfile::tempdir().unwrap();
    let (mut server, mut peer) = reconnect::connected(home.path());
    let mut session = reconnect::session();
    session["readScopes"] = json!([]);
    let (result, request) =
        tokio::join!(read(&mut server, json!({"action":"status"})), async move {
            reply_to_read(&mut peer, &session).await
        });
    assert_eq!(request["method"], "session.get");
    assert_eq!(ok(&result), "Worker: reachable\n");
    let result = read(&mut server, json!({"action":"status"})).await;
    assert_eq!(ok(&result), "Worker: unreachable\n");
    error(
        &read(&mut server, json!({"action":"status","scope":"work"})).await,
        "INVALID_ARGUMENT",
    );
    server.tool_source = Some("cli".into());
    let result = server
        .cui_call("memory_read", json!({"action":"status"}))
        .await;
    assert_eq!(result, json!({"ok":true,"text":"Worker: unreachable\n"}));
}

#[tokio::test]
async fn search_get_sources_and_scalar_budget_follow_real_worker_refs() {
    let db = TestDb::new();
    let work = db.scope("work");
    let _ = db.scope("other");
    let body = "星🙂 evidence";
    let memory = db.memory(work, body);
    let claim = db.claim(work, &format!("quasar {}", "facts ".repeat(240)), &[memory]);
    let _ = db.topic(work, "quasar topic", &[claim]);
    let entity = db.entity(work, "quasar", Some("entity description"), &[(claim, true)]);
    let (_home, worker, mut mcp) = start_server(&db, false).await;

    let (history, continued, _) = read_all(
        &mut mcp,
        json!({
            "action":"search","timeline":true,"kinds":["claim"],"query":"quasar","charBudget":1500
        }),
        1500,
    )
    .await;
    assert!(continued);
    assert!(history.contains("Published:") && history.contains("Latest evidence:"));
    // The Claim has no known validity bound, and its sources are listed.
    assert!(!history.contains("Validity:") && !history.contains("Evidence spans:"));
    assert!(history.contains(&format!("Source: `{}` [0, 11)", ref_for(memory))));
    assert!(history.matches("# Policy timeline").count() >= 2);

    let initial = json!({"action":"search","query":"quasar","kinds":["claim","topic","entity"],"scopes":["work"],"charBudget":1000});
    let (markdown, markdown_page, worker_page) = read_all(&mut mcp, initial, 1000).await;
    assert!(markdown_page);
    assert!(!worker_page);
    assert!(markdown.starts_with("# Search results\n"));
    assert!(
        markdown.contains("Known at:")
            && markdown.contains("Candidates: 3")
            && markdown.contains("Semantic search: disabled")
    );
    assert!(!markdown.contains("lexical") && !markdown.contains("similarity"));
    let claim_ref = refs(&markdown)
        .find(|reference| reference.starts_with("c_"))
        .expect("search returned Claim ref");
    let topic_ref = refs(&markdown)
        .find(|reference| reference.starts_with("t_"))
        .expect("search returned Topic ref");
    let entity_ref = refs(&markdown)
        .find(|reference| reference.starts_with("e_"))
        .expect("search returned Entity ref");
    assert!(entity_ref.contains(&entity.to_string().replace('-', "")));

    let result = read(
        &mut mcp,
        json!({"action":"get","ref":claim_ref,"scopes":["work"]}),
    )
    .await;
    let detail = ok(&result);
    assert!(
        detail.contains("Validity:")
            && detail.contains("Evidence spans: 1")
            && detail.contains("quasar facts")
    );
    for reference in [claim_ref, topic_ref] {
        let result = read(&mut mcp, json!({"action":"sources","ref":reference})).await;
        let evidence = ok(&result);
        assert!(evidence.contains(body) && evidence.contains("Characters: [0, 11) of 11"));
        assert!(refs(evidence).any(|reference| reference == ref_for(memory)));
    }
    let result = read(&mut mcp, json!({"action":"get","ref":topic_ref})).await;
    assert!(
        ok(&result).contains("quasar topic")
            && refs(text(&result)).any(|reference| reference == claim_ref)
    );
    let result = read(&mut mcp, json!({"action":"get","ref":entity_ref})).await;
    assert!(ok(&result).contains("entity description") && text(&result).contains("Shared profile"));
    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn search_replay_rejects_a_changed_result_and_a_reopened_worker() {
    let db = TestDb::new();
    let work = db.scope("work");
    let _ = db.scope("other");
    let first = db.memory(work, &format!("quasar first {}", "星🙂 ".repeat(400)));
    let _ = db.memory(work, &format!("quasar second {}", "星🙂 ".repeat(400)));
    let (home, worker, mut mcp) = start_server(&db, false).await;
    let search = json!({"action":"search","query":"quasar","charBudget":1000});
    let result = read(&mut mcp, search.clone()).await;
    let follow = next(ok(&result)).expect("search continuation");
    let cursor = Cursor::decode(follow["cursor"].as_str().unwrap(), "search").unwrap();
    let generation = cursor.generation.unwrap();
    let mut wrong_route = Cursor::decode(follow["cursor"].as_str().unwrap(), "search").unwrap();
    wrong_route.route.as_mut().unwrap()["semantic"] = json!("unavailable");
    let changed_route = read(
        &mut mcp,
        json!({"action":"search","cursor":wrong_route.encode()}),
    )
    .await;
    error(&changed_route, "SEARCH_CHANGED");

    // Remove a record from the fixed snapshot using the normal MCP forget flow.
    let preview = call(
        &mut mcp,
        "memory_forget",
        json!({"action":"preview","refs":[ref_for(first)]}),
    )
    .await;
    ok(&preview);
    let execute = preview["structuredContent"]["nextCalls"][0]["arguments"].clone();
    let gone = call(&mut mcp, "memory_forget", execute).await;
    assert_eq!(
        gone["structuredContent"],
        json!({"forgotten":[ref_for(first)]}),
        "{gone}"
    );
    let changed = read(&mut mcp, follow).await;
    error(&changed, "SEARCH_CHANGED");
    assert!(text(&changed).contains("Start again"));
    let result = read(&mut mcp, search).await;
    let follow = next(ok(&result)).expect("remaining search is still split");

    worker.shutdown().await.unwrap();
    let worker = start(home.path()).await;
    let changed = read(&mut mcp, follow).await;
    error(&changed, "SEARCH_CHANGED");
    assert_ne!(mcp.client.as_ref().unwrap().generation, generation);
    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn compact_preview_confirmation_survives_saving_summary_before_execute() {
    let db = TestDb::new();
    let work = db.scope("work");
    let old = db.memory(work, "The old decision was to use the legacy route.");
    let (_home, worker, mut mcp) = start_server(&db, false).await;

    let preview = call(
        &mut mcp,
        "memory_forget",
        json!({"action":"preview","refs":[ref_for(old)],"scope":"work"}),
    )
    .await;
    ok(&preview);
    assert!(text(&preview).contains("Claims supported by these Memories"));
    assert!(text(&preview).contains("Remaining Claims are kept"));
    let execute = preview["structuredContent"]["nextCalls"][0]["arguments"].clone();

    let saved = call(
        &mut mcp,
        "memory_write",
        json!({"action":"remember","scope":"work","content":"Current conclusion (2026-12-26): use the compact route; the legacy route was replaced after review.","speaker":"assistant","source":"codex","observedAt":"2026-12-26T00:00:00Z"}),
    )
    .await;
    ok(&saved);
    let summary = saved["structuredContent"]["ref"].clone();
    assert_ne!(summary, json!(ref_for(old)));

    let forgotten = call(&mut mcp, "memory_forget", execute).await;
    ok(&forgotten);
    assert_eq!(
        forgotten["structuredContent"]["forgotten"],
        json!([ref_for(old)])
    );
    let still_there = read(
        &mut mcp,
        json!({"action":"get","ref":summary,"scopes":["work"]}),
    )
    .await;
    assert!(ok(&still_there).contains("Current conclusion"));
    let gone = read(
        &mut mcp,
        json!({"action":"get","ref":ref_for(old),"scopes":["work"]}),
    )
    .await;
    assert!(ok(&gone).contains("No readable record"));
    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn compact_repreview_after_rejected_confirmation_forgets_only_original_refs() {
    let db = TestDb::new();
    let work = db.scope("work");
    let old = db.memory(work, "Legacy rule to replace.");
    let (home, worker, mut mcp) = start_server(&db, false).await;

    let preview = call(
        &mut mcp,
        "memory_forget",
        json!({"action":"preview","refs":[ref_for(old)],"scope":"work"}),
    )
    .await;
    ok(&preview);
    let stale_execute = preview["structuredContent"]["nextCalls"][0]["arguments"].clone();

    let saved = call(
        &mut mcp,
        "memory_write",
        json!({"action":"remember","scope":"work","content":"Current conclusion (2026-12-26): use the new rule.","speaker":"assistant","source":"codex","observedAt":"2026-12-26T00:00:00Z"}),
    )
    .await;
    ok(&saved);
    let summary = saved["structuredContent"]["ref"].clone();

    // Restarting the Worker invalidates the work-only confirmation generation.
    worker.shutdown().await.unwrap();
    let worker = start(home.path()).await;

    let rejected = call(&mut mcp, "memory_forget", stale_execute).await;
    error(&rejected, "CONFIRMATION_REQUIRED");
    assert!(text(&rejected).contains("preview again"));

    let retry_preview = call(
        &mut mcp,
        "memory_forget",
        json!({"action":"preview","refs":[ref_for(old)],"scope":"work"}),
    )
    .await;
    ok(&retry_preview);
    let retry_execute = retry_preview["structuredContent"]["nextCalls"][0]["arguments"].clone();
    let forgotten = call(&mut mcp, "memory_forget", retry_execute).await;
    ok(&forgotten);
    assert_eq!(
        forgotten["structuredContent"]["forgotten"],
        json!([ref_for(old)])
    );

    let still_there = read(
        &mut mcp,
        json!({"action":"get","ref":summary,"scopes":["work"]}),
    )
    .await;
    assert!(ok(&still_there).contains("Current conclusion"));
    let gone = read(
        &mut mcp,
        json!({"action":"get","ref":ref_for(old),"scopes":["work"]}),
    )
    .await;
    assert!(ok(&gone).contains("No readable record"));
    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn compact_remember_deduplication_can_return_an_existing_target_ref() {
    let db = TestDb::new();
    let _ = db.scope("work");
    let (_home, worker, mut mcp) = start_server(&db, false).await;

    let payload = json!({
        "action":"remember",
        "scope":"work",
        "content":"Identical summary wording.",
        "speaker":"assistant",
        "source":"codex",
        "observedAt":"2026-12-26T00:00:00Z"
    });
    let first = call(&mut mcp, "memory_write", payload.clone()).await;
    ok(&first);
    let existing = first["structuredContent"]["ref"].clone();

    let duplicate = call(&mut mcp, "memory_write", payload).await;
    ok(&duplicate);
    assert_eq!(duplicate["structuredContent"]["ref"], existing);
    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn reconnects_before_the_first_mcp_request_after_a_worker_restart() {
    let db = TestDb::new();
    let _ = db.scope("work");
    let _ = db.scope("other");
    let (home, worker, mut mcp) = start_server(&db, false).await;

    let initial = call(
        &mut mcp,
        "memory_write",
        json!({"action":"remember","content":"initial connection"}),
    )
    .await;
    ok(&initial);
    worker.shutdown().await.unwrap();

    let worker = start(home.path()).await;
    let saved = call(
        &mut mcp,
        "memory_write",
        json!({"action":"remember","content":"saved after restart"}),
    )
    .await;
    ok(&saved);
    let reference = saved["structuredContent"]["ref"].clone();
    let saved = read(&mut mcp, json!({"action":"get","ref":reference})).await;
    assert!(ok(&saved).contains("saved after restart"), "{saved}");
    // A cached session must not outlive the Worker that sent it.
    ok(&read(&mut mcp, json!({"action":"session"})).await);
    let generation = mcp.client.as_ref().unwrap().generation.clone();
    worker.shutdown().await.unwrap();

    let worker = start(home.path()).await;
    let session = read(&mut mcp, json!({"action":"session"})).await;
    assert!(
        ok(&session).contains("Default write scope: `work`"),
        "{session}"
    );
    assert_ne!(mcp.client.as_ref().unwrap().generation, generation);
    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn remembered_text_is_kept_apart_by_conversation() {
    let db = TestDb::new();
    let _ = db.scope("work");
    let _ = db.scope("other");
    let home = home(&db);
    let home = home.path();
    let worker = Worker::start_initialized(home, None).await.unwrap();
    let mut mcp = reconnect::with_worker(&worker, server(home, false)).await;
    let access = serde_json::from_value(mcp.launch_hello["memoryAccess"].clone()).unwrap();
    crate::platform::directories::DirectoryStore::for_home(home)
        .unwrap()
        .upsert(None, home, true, &access)
        .unwrap();
    let store = crate::capture::Store::for_home(home).unwrap();
    for id in ["first", "second"] {
        store
            .record_session_directory("agy", id, home.to_str().unwrap(), 1)
            .unwrap();
    }
    mcp.conversations = Some(crate::mcp::ConversationSource {
        capture_source: "agy",
        meta_key: "antigravity.google/conversation_id",
    });

    let mut saved = Vec::new();
    for conversation in ["first", "first", "second", "first"] {
        let reply = reconnect::with_worker(
            &worker,
            mcp.receive(json!({
                "jsonrpc":"2.0","id":2,"method":"tools/call","params":{
                    "name":"memory_write",
                    "arguments":{"action":"remember","content":"shared wording"},
                    "_meta":{"antigravity.google/conversation_id":conversation}
                }
            })),
        )
        .await
        .expect("MCP response");
        ok(&reply["result"]);
        saved.push(reply["result"]["structuredContent"]["ref"].clone());
    }
    assert_eq!(saved[0], saved[1]);
    assert_ne!(saved[0], saved[2]);
    assert_eq!(saved[0], saved[3]);
    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn find_and_related_advance_inside_and_across_worker_pages() {
    let db = TestDb::new();
    let work = db.scope("work");
    let _ = db.scope("other");
    let mut ids = BTreeSet::new();
    let mut evidence = Vec::new();
    for number in 0..5 {
        let id = db.memory(
            work,
            &format!("quasar record {number} {}", "星🙂 ".repeat(365)),
        );
        ids.insert(ref_for(id));
        evidence.push(id);
    }
    let claim = db.claim(work, "linked to all five records", &evidence);
    let (_home, worker, mut mcp) = start_server(&db, false).await;

    let found = read(
        &mut mcp,
        json!({"action":"find","words":"linked","kinds":["claim"]}),
    )
    .await;
    let claim_ref = refs(ok(&found)).next().expect("find returned a Claim");
    assert!(claim_ref.contains(&claim.to_string().replace('-', "")));
    // Two find hits and the Worker continuation need at least 1845 characters.
    // The continuation's length varies with the digits of core's fingerprint.
    const BUDGET: usize = 1800;
    for initial in [
        json!({"action":"find","words":"quasar","scopes":["work"],"kinds":["memory"],"limit":2,"charBudget":BUDGET}),
        json!({"action":"related","ref":claim_ref,"scopes":["work"],"kinds":["memory"],"limit":2,"charBudget":BUDGET}),
    ] {
        let (markdown, within, across) = read_all(&mut mcp, initial.clone(), BUDGET).await;
        assert!(within && across, "{initial}");
        let headers: Vec<_> = markdown
            .lines()
            .filter(|line| line.starts_with("## ") && !line.ends_with("(continued)"))
            .collect();
        assert_eq!(
            headers,
            [
                "## 1. Memory",
                "## 2. Memory",
                "## 3. Memory",
                "## 4. Memory",
                "## 5. Memory"
            ]
        );
        assert_eq!(
            refs(&markdown).map(str::to_owned).collect::<BTreeSet<_>>(),
            ids
        );
        for number in 0..5 {
            assert_eq!(
                markdown.matches(&format!("quasar record {number}")).count(),
                1,
                "{initial}"
            );
        }
    }
    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn word_reads_reject_offsets_from_before_excerpt_shortening() {
    use sha2::{Digest, Sha256};
    let db = TestDb::new();
    let work = db.scope("work");
    // Quoting each line keeps even the shortened excerpt over the page budget.
    let body = format!("{}ORBIT {}", "alpha\n".repeat(500), "omega\n".repeat(500));
    let id = db.memory(work, &body);
    let (_home, worker, mut mcp) = start_server(&db, false).await;
    for action in ["find", "remembered"] {
        let first = read(
            &mut mcp,
            json!({"action":action,"words":"ORBIT","charBudget":1000}),
        )
        .await;
        let mut follow = next(ok(&first)).expect("the excerpt must span pages");
        let mut cursor = Cursor::decode(follow["cursor"].as_str().unwrap(), action).unwrap();
        assert!(cursor.position.offset > 0);
        follow["charBudget"] = json!(6000);
        let rest = read(&mut mcp, follow.clone()).await;
        assert_eq!(
            format!("{}{}", ok(&first), ok(&rest))
                .matches("ORBIT")
                .count(),
            1
        );

        // The old layout hashed just the IDs. Its offset 407 is before the
        // match in the original 1000 characters but after it in the new layout.
        let old = Sha256::digest(json!([id.to_string()]).to_string());
        cursor.hash = crate::encoding::hex(&old[..16]);
        cursor.position.offset = 407;
        follow["cursor"] = json!(cursor.encode());
        error(&read(&mut mcp, follow).await, "SEARCH_CHANGED");
    }
    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn find_words_arrays_match_strings_and_normalize_cursor_input() {
    let db = TestDb::new();
    let work = db.scope("work");
    let mut expected = BTreeSet::new();
    for number in 0..5 {
        let id = db.memory(
            work,
            &format!(
                "completeword exists record {number} {}",
                "星🙂 ".repeat(365)
            ),
        );
        expected.insert(ref_for(id));
    }
    let (_home, worker, mut mcp) = start_server(&db, false).await;

    for (single, multiple) in [
        ("completeword", json!(["completeword"])),
        ("completeword exists", json!(["completeword", "exists"])),
    ] {
        let string_input = json!({"action":"find","words":single,"kinds":["memory"],"scopes":["work"],"limit":5,"charBudget":1900});
        let array_input = json!({"action":"find","words":multiple,"kinds":["memory"],"scopes":["work"],"limit":5,"charBudget":1900});

        if single == "completeword exists" {
            let first = read(&mut mcp, array_input.clone()).await;
            let arguments = next(ok(&first)).expect("array result has a continuation");
            let cursor = Cursor::decode(arguments["cursor"].as_str().unwrap(), "find")
                .expect("array continuation cursor");
            assert_eq!(cursor.input["words"], "completeword exists");
        }

        let (string_text, _, _) = read_all(&mut mcp, string_input, 1900).await;
        let (array_text, _, _) = read_all(&mut mcp, array_input, 1900).await;
        let string_refs: BTreeSet<_> = refs(&string_text).map(str::to_owned).collect();
        let array_refs: BTreeSet<_> = refs(&array_text).map(str::to_owned).collect();
        assert_eq!(string_refs, expected);
        assert_eq!(array_refs, expected);
    }
    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn search_and_find_explain_empty_knowledge_scopes() {
    let db = TestDb::new();
    let work = db.scope("work");
    let _ = db.memory(work, "an explicitly saved memory");
    let (_home, worker, mut mcp) = start_server(&db, false).await;
    for input in [
        json!({"action":"search","query":"missingword","kinds":["claim"]}),
        json!({"action":"find","words":"missingword","kinds":["claim"]}),
    ] {
        let result = read(&mut mcp, input).await;
        let markdown = ok(&result);
        assert!(markdown.contains("No records on this page."), "{markdown}");
        assert!(
            markdown.contains("Diagnostic: The readable Scopes have no Claims yet. Memnive builds this knowledge later from Memories saved with `memory_write remember`."),
            "{markdown}"
        );
    }
    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn empty_word_find_and_remembered_reads_get_action_specific_guidance() {
    let db = TestDb::new();
    let work = db.scope("work");
    let _ = db.memory(work, "completeword exists here");
    let (_home, worker, mut mcp) = start_server(&db, false).await;
    let find_guidance = empty_words_guidance("find").expect("find guidance");
    assert!(find_guidance.contains("complete identifier with no match, stop"));
    let remembered_guidance = empty_words_guidance("remembered").expect("remembered guidance");

    let empty_find = read(
        &mut mcp,
        json!({"action":"find","words":"missingword","kinds":["memory"]}),
    )
    .await;
    assert!(ok(&empty_find).contains(find_guidance));

    let empty_array_find = read(
        &mut mcp,
        json!({"action":"find","words":["missingword"],"kinds":["memory"]}),
    )
    .await;
    assert!(ok(&empty_array_find).contains(find_guidance));

    let empty_period = read(
        &mut mcp,
        json!({
            "action":"find",
            "observedPeriod":{"from":"2099-01-01T00:00:00Z","to":"2100-01-01T00:00:00Z"},
            "kinds":["memory"]
        }),
    )
    .await;
    assert!(!ok(&empty_period).contains(find_guidance));

    let found = read(
        &mut mcp,
        json!({"action":"find","words":"completeword","kinds":["memory"]}),
    )
    .await;
    assert!(!ok(&found).contains(find_guidance));

    let empty_remembered = read(
        &mut mcp,
        json!({"action":"remembered","words":"missingword"}),
    )
    .await;
    let empty_remembered = ok(&empty_remembered);
    assert!(empty_remembered.contains(remembered_guidance));
    assert!(!empty_remembered.contains(find_guidance));

    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn invalid_tool_arguments_name_the_rejected_field() {
    let home = tempfile::tempdir().unwrap();
    let mut mcp = server_without_worker(home.path());
    mcp.initialized = true;

    for (tool, input, field) in [
        (
            "memory_read",
            json!({"action":"find","words":"completeword","kinds":["Memory"]}),
            "kinds",
        ),
        ("memory_read", json!({"action":"find","words":42}), "words"),
        (
            "memory_write",
            json!({"action":"remember","content":42}),
            "content",
        ),
        (
            "memory_read",
            json!({"action":"search","query":"release","knownAt":"yesterday"}),
            "knownAt",
        ),
    ] {
        let result = call(&mut mcp, tool, input).await;
        error(&result, "INVALID_ARGUMENT");
        assert_eq!(text(&result).matches(field).count(), 1, "{result}");
    }

    let recent = call(
        &mut mcp,
        "memory_read",
        json!({"action":"recent","query":"release","limit":101}),
    )
    .await;
    error(&recent, "INVALID_ARGUMENT");
    assert!(text(&recent).contains("limit"), "{recent}");
    assert!(!text(&recent).contains("query"), "{recent}");

    let mut admin = server_without_worker(home.path());
    admin.initialized = true;
    admin.admin = true;
    let preview = call(
        &mut admin,
        "memory_admin",
        json!({
            "action":"memory.forget",
            "mode":"preview",
            "scope":"01900000-0000-4000-8000-000000000001",
            "ids":["f30699ea-1bc3-4987-a4e1-cefa6344bc6f"],
            "confirmation":{"issuedAt":"2026-01-01T00:00:00Z","hmac":"a".repeat(64)}
        }),
    )
    .await;
    error(&preview, "INVALID_ARGUMENT");
    for field in ["targets", "ids", "confirmation"] {
        assert!(text(&preview).contains(field), "{preview}");
    }
    assert!(!text(&preview).contains("execute"), "{preview}");

    let partial_period = call(
        &mut mcp,
        "memory_read",
        json!({"action":"search","query":"release","validPeriod":{"from":"2026-01-01T00:00:00Z"}}),
    )
    .await;
    error(&partial_period, "INVALID_ARGUMENT");
    assert!(
        text(&partial_period).contains("validPeriod"),
        "{partial_period}"
    );
    assert!(text(&partial_period).contains("\"to\""), "{partial_period}");
    assert!(
        !text(&partial_period).contains("unexpected"),
        "{partial_period}"
    );

    let multiple = call(
        &mut mcp,
        "memory_read",
        json!({"action":"find","words":"x","kinds":["A","B","C"],"limit":101}),
    )
    .await;
    error(&multiple, "INVALID_ARGUMENT");
    assert_eq!(text(&multiple).matches("kinds").count(), 1, "{multiple}");
    assert!(text(&multiple).contains("limit"), "{multiple}");

    let invalid_period = call(
        &mut mcp,
        "memory_read",
        json!({"action":"find","observedPeriod":{"from":"2026-02-01T00:00:00Z","to":"2026-01-01T00:00:00Z"}}),
    )
    .await;
    error(&invalid_period, "INVALID_ARGUMENT");
    assert!(
        text(&invalid_period).contains("observedPeriod"),
        "{invalid_period}"
    );

    let oversized = call(
        &mut mcp,
        "memory_read",
        json!({
            "action":"find",
            "words":"completeword",
            "extraField":"private".repeat(10 * 1024)
        }),
    )
    .await;
    error(&oversized, "INVALID_ARGUMENT");
    assert!(text(&oversized).contains("extraField"), "{oversized}");
    assert!(!text(&oversized).contains("private"), "{oversized}");
    assert!(text(&oversized).len() < 1000);

    let mut long_names = json!({"action":"find","words":"x"});
    for index in 0..10 {
        long_names[format!("{index}\n{}", "\u{1}".repeat(198))] = json!(true);
    }
    let extras = call(&mut mcp, "memory_read", long_names).await;
    error(&extras, "INVALID_ARGUMENT");
    assert!(text(&extras).len() < 1000);
    assert!(text(&extras).contains("5 more"), "{extras}");
    assert_eq!(text(&extras).matches('…').count(), 5, "{extras}");
    assert_eq!(text(&extras).matches("\\n").count(), 5, "{extras}");

    let oversized_budget = call(
        &mut mcp,
        "memory_read",
        json!({
            "action":"find",
            "words":"completeword",
            "charBudget":99999,
            "extraField":"x".repeat(70 * 1024)
        }),
    )
    .await;
    error(&oversized_budget, "INVALID_ARGUMENT");
    assert!(
        text(&oversized_budget).contains("charBudget"),
        "{oversized_budget}"
    );
    assert!(
        !text(&oversized_budget).contains("extraField"),
        "{oversized_budget}"
    );

    let unknown_action = call(
        &mut mcp,
        "memory_read",
        json!({"action":"unknown","words":"completeword"}),
    )
    .await;
    error(&unknown_action, "INVALID_ARGUMENT");
    assert!(
        text(&unknown_action).contains("refs, time ranges"),
        "{unknown_action}"
    );
    assert!(!text(&unknown_action).contains("words"), "{unknown_action}");
}

#[tokio::test]
async fn find_and_related_continue_when_the_first_worker_page_fits_one_response() {
    let db = TestDb::new();
    let work = db.scope("work");
    let evidence: Vec<_> = (0..3)
        .map(|number| {
            db.memory(
                work,
                &format!("nebula record {number} {}", "星".repeat(400)),
            )
        })
        .collect();
    let _ = db.claim(work, "linked to every nebula record", &evidence);
    let _ = db.claim(work, "another nebula claim", &evidence[..1]);
    let (_home, worker, mut mcp) = start_server(&db, false).await;
    let found = read(
        &mut mcp,
        json!({"action":"find","words":"linked","kinds":["claim"]}),
    )
    .await;
    let claim_ref = refs(ok(&found))
        .next()
        .expect("find returned a Claim")
        .to_owned();
    // A ref from after the last write, as after a restore, is clamped too.
    let (prefix, _) = claim_ref.rsplit_once('_').unwrap();
    let future_ref = format!("{prefix}_32503680000000");
    // A whole Worker page fits in one response, so the next call starts from
    // the Worker cursor of a first page that omitted knownAt. A small budget
    // replays the first page at the resolved time before crossing pages.
    // A Memory ref carries no time, so its continuation must not add one.
    let memory_ref = ref_for(evidence[0]);
    let (markdown, _, across) = read_all(
        &mut mcp,
        json!({"action":"related","ref":memory_ref,"kinds":["claim"],"limit":1,"charBudget":32000}),
        32000,
    )
    .await;
    assert!(across);
    assert_eq!(refs(&markdown).count(), 2);
    for (budget, initial) in [
        (
            32000,
            json!({"action":"find","words":"nebula","kinds":["memory"],"limit":1}),
        ),
        (
            32000,
            json!({"action":"related","ref":claim_ref,"kinds":["memory"],"limit":1}),
        ),
        (
            32000,
            json!({"action":"related","ref":future_ref,"kinds":["memory"],"limit":1}),
        ),
        (
            1500,
            json!({"action":"related","ref":future_ref,"kinds":["memory"],"limit":2}),
        ),
    ] {
        let mut initial = initial;
        initial["charBudget"] = json!(budget);
        let (markdown, within, across) = read_all(&mut mcp, initial.clone(), budget).await;
        assert!(across, "{initial}");
        // The small budget splits the first Worker page and replays it.
        assert_eq!(within, budget < 32000, "{initial}");
        for number in 0..3 {
            assert_eq!(
                markdown.matches(&format!("nebula record {number}")).count(),
                1,
                "{initial}"
            );
        }
    }
    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn reads_replay_the_resolved_time_so_later_writes_stay_out() {
    let db = TestDb::new();
    let work = db.scope("work");
    let _ = db.scope("other");
    let _ = db.memory(work, "pulsar recorded before the search range");
    let since = super::reference::date(db.last_write_at()).unwrap();
    for label in ["first", "second"] {
        let _ = db.memory(work, &format!("pulsar {label} {}", "星🙂 ".repeat(400)));
    }
    let (_home, worker, mut mcp) = start_server(&db, false).await;
    // A future knownAt is clamped to the last write; a search continuation
    // replays that time, so a record written during the read stays out.
    let result = read(&mut mcp, json!({
            "action":"search","query":"pulsar","knownAt":"2999-01-01T00:00:00Z",
            "knownSince":since,"recency":"validTo","nearTime":"2020-01-01T00:00:00Z","charBudget":1000,
        }),
    )
    .await;
    assert!(ok(&result).contains("Candidates: 2"));
    let follow = next(ok(&result)).expect("split search");
    let during = json!({"action":"remember","content":"pulsar written during the read"});
    let saved = call(&mut mcp, "memory_write", during).await;
    assert_eq!(saved["isError"], false, "{saved}");
    let rest = read(&mut mcp, follow).await;
    assert!(!ok(&rest).contains("written during the read"));

    // Find hides Memories saved after its record time, so replaying a split
    // first page after a write still reads the same page.
    let result = read(&mut mcp, json!({"action":"find","words":"pulsar","knownAt":"2999-01-01T00:00:00Z","charBudget":1000}),
    )
    .await;
    let follow = next(ok(&result)).expect("split find");
    // The same content again would return the existing Memory, so write a new one.
    let after = json!({"action":"remember","content":"pulsar written after the find"});
    let saved = call(&mut mcp, "memory_write", after).await;
    assert_eq!(saved["isError"], false, "{saved}");
    let rest = read(&mut mcp, follow).await;
    assert!(!ok(&rest).contains("written after the find"));
    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn remember_without_an_observation_time_records_the_save_time() {
    let db = TestDb::new();
    let _ = db.scope("work");
    let (_home, worker, mut mcp) = start_server(&db, false).await;
    let time = |markdown: &str, name: &str| {
        let line = markdown
            .lines()
            .find_map(|line| line.strip_prefix(name))
            .unwrap_or_else(|| panic!("a line starting with {name}"));
        chrono::DateTime::parse_from_rfc3339(line)
            .expect("an RFC 3339 time")
            .timestamp_millis()
    };
    for (input, stated) in [
        (json!({"action":"remember","content":"said just now"}), None),
        (
            json!({"action":"remember","content":"said earlier","observedAt":"2026-01-02T03:04:05Z"}),
            Some(1_767_323_045_000),
        ),
    ] {
        let saved = call(&mut mcp, "memory_write", input.clone()).await;
        ok(&saved);
        let retried = call(&mut mcp, "memory_write", input).await;
        assert_eq!(
            retried["structuredContent"]["ref"],
            saved["structuredContent"]["ref"]
        );
        let read = read(
            &mut mcp,
            json!({"action":"get","ref":saved["structuredContent"]["ref"]}),
        )
        .await;
        let markdown = ok(&read);
        assert_eq!(
            time(markdown, "Observed: "),
            stated.unwrap_or_else(|| time(markdown, "Saved: "))
        );
    }
    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn remember_scope_lookup_and_forget_reject_changed_targets() {
    let db = TestDb::new();
    let _ = db.scope("work");
    let _ = db.scope("other");
    let (_home, worker, mut mcp) = start_server(&db, false).await;
    let session = read(&mut mcp, json!({"action":"session"})).await;
    assert!(ok(&session).contains("Default write scope: `work`"));
    let body = "a new recollection";
    let saved = call(&mut mcp, "memory_write", json!({"action":"remember","content":body,"scope":"other","speaker":"user","source":"test"})).await;
    ok(&saved);
    let reference = &saved["structuredContent"]["ref"];
    assert_eq!(
        saved["structuredContent"],
        json!({"status":"stored","stored":true,"ref":reference})
    );
    let other = read(
        &mut mcp,
        json!({"action":"get","ref":reference,"scopes":["other"]}),
    )
    .await;
    assert!(ok(&other).contains(body));
    let work = read(
        &mut mcp,
        json!({"action":"get","ref":reference,"scopes":["work"]}),
    )
    .await;
    assert!(ok(&work).contains("No readable record"));
    for (tool, input) in [
        (
            "memory_read",
            json!({"action":"get","ref":reference,"scopes":["missing"]}),
        ),
        (
            "memory_write",
            json!({"action":"remember","content":"unused","scope":"missing"}),
        ),
        (
            "memory_forget",
            json!({"action":"preview","refs":[reference],"scope":"missing"}),
        ),
    ] {
        let result = call(&mut mcp, tool, input).await;
        error(&result, "INVALID_ARGUMENT");
        assert!(
            text(&result).contains("Available names:")
                && text(&result).contains("other")
                && text(&result).contains("work")
        );
    }

    let saved_second = call(
        &mut mcp,
        "memory_write",
        json!({"action":"remember","content":"second recollection","scope":"other"}),
    )
    .await;
    ok(&saved_second);
    let second = &saved_second["structuredContent"]["ref"];
    let preview = call(
        &mut mcp,
        "memory_forget",
        json!({"action":"preview","refs":[reference, second],"scope":"other"}),
    )
    .await;
    assert!(ok(&preview).contains(body));
    assert!(text(&preview).contains("Claims supported by these Memories"));
    assert!(text(&preview).contains("Remaining Claims are kept"));
    assert!(text(&preview).contains("only when knowledge generation is enabled"));
    assert!(text(&preview).contains("not automatically restored"));
    let value = &preview["structuredContent"];
    assert_eq!(value["scope"], "other");
    assert_eq!(value["items"].as_array().unwrap().len(), 2);
    let execute = &value["nextCalls"][0]["arguments"];
    assert_eq!(next(text(&preview)).as_ref(), Some(execute));
    let mut changed = execute.clone();
    changed["refs"] = json!([second]);
    let refused = call(&mut mcp, "memory_forget", changed).await;
    error(&refused, "CONFIRMATION_REQUIRED");
    assert!(text(&refused).contains("preview again"));
    let stale_preview = call(
        &mut mcp,
        "memory_forget",
        json!({"action":"preview","refs":[reference],"scope":"other"}),
    )
    .await;
    ok(&stale_preview);
    let stale_execute = stale_preview["structuredContent"]["nextCalls"][0]["arguments"].clone();
    let forgotten = call(&mut mcp, "memory_forget", execute.clone()).await;
    ok(&forgotten);
    let refs = forgotten["structuredContent"]["forgotten"]
        .as_array()
        .unwrap();
    assert_eq!(refs.len(), 2);
    assert!(refs.contains(reference) && refs.contains(second));
    let result = read(&mut mcp, json!({"action":"get","ref":reference})).await;
    assert!(ok(&result).contains("No readable record"));
    let rejected = call(&mut mcp, "memory_forget", stale_execute).await;
    error(&rejected, "preview again");
    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn long_memory_get_crosses_worker_body_chunks_without_losing_scalars() {
    let db = TestDb::new();
    let work = db.scope("work");
    let _ = db.scope("other");
    let body = "星🙂創".repeat(35_000);
    let memory = db.memory(work, &body);
    let (_home, worker, mut mcp) = start_server(&db, false).await;
    let (markdown, within, across) = read_all(
        &mut mcp,
        json!({"action":"get","ref":ref_for(memory),"charBudget":12000}),
        12000,
    )
    .await;
    assert!(within && across);
    let reconstructed: String = markdown
        .lines()
        .filter_map(|line| line.strip_prefix("> "))
        .collect();
    assert_eq!(reconstructed, body);
    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn administrative_actions_use_worker_ids_and_export_cutoff() {
    let db = TestDb::new();
    let work = db.scope("work");
    let _ = db.scope("other");
    let memory = db.memory(work, "export me");
    let claim = db.claim(work, "exportable claim", &[memory]);
    let topic = db.topic(work, "topic to rebuild", &[claim]);
    let (_home, worker, mut mcp) = start_server(&db, true).await;

    let export = call(
        &mut mcp,
        "memory_admin",
        json!({"action":"export","ids":[memory.to_string()]}),
    )
    .await;
    assert!(ok(&export).contains("export me"));
    assert_eq!(export["structuredContent"]["truncated"], false);
    let cutoff = call(
        &mut mcp,
        "memory_admin",
        json!({"action":"export","ids":[memory.to_string()],"knownAt":"1970-01-01T00:00:00Z"}),
    )
    .await;
    assert!(!ok(&cutoff).contains("export me"));
    let rebuild = call(
        &mut mcp,
        "memory_admin",
        json!({"action":"topic.rebuild","id":topic.to_string(),"scope":work.to_string()}),
    )
    .await;
    // Without a generation Provider the Topic is kept instead of deleted.
    error(&rebuild, "GENERATION_NOT_SELECTED");
    let preview = call(&mut mcp, "memory_admin", json!({"action":"memory.forget","mode":"preview","targets":[{"kind":"memory","id":memory.to_string()}]})).await;
    ok(&preview);
    let value = &preview["structuredContent"];
    let executed = call(&mut mcp, "memory_admin", json!({
        "action":"memory.forget","mode":"execute","scope":value["scope"],"ids":[memory.to_string()],"confirmation":value["confirmation"],
    })).await;
    ok(&executed);
    assert_eq!(
        executed["structuredContent"]["ids"],
        json!([memory.to_string()])
    );
    worker.shutdown().await.unwrap();
}

#[test]
fn invalid_ref_and_cursor_never_decode_to_worker_inputs() {
    use super::reference;
    for bad in [
        "m_short",
        "t_abcdef012345432189abcdef01234567",
        "e_abcdef012345432189abcdef01234567_+1",
    ] {
        assert!(reference::parse(&json!(bad)).is_err(), "{bad}");
    }
    assert!(Cursor::decode("m1.e30", "find").is_none());
    assert!(Cursor::decode("m1.e30=", "find").is_none());
}

#[test]
fn forget_scope_names_include_the_capture_destination_with_capture_off() {
    let session = json!({
        "readScopes":[{"id":"private","name":"shared"},{"id":"note","name":"project"},{"id":"log","name":"project-log"}],
        "writeScopes":[{"id":"note","name":"project"}],
        "capture":false,
        "captureScope":{"id":"log","name":"project-log"}
    });
    let forget = super::writes::forget_scopes(&session);
    for (name, id) in [("project", "note"), ("project-log", "log")] {
        assert_eq!(
            super::writes::resolve_scope(forget.clone(), name, "request").unwrap(),
            id
        );
    }
    assert!(super::writes::resolve_scope(forget, "shared", "request").is_err());
}

// Serve one framed Worker reply and return the request that produced it.
async fn reply_to_read(peer: &mut tokio::io::DuplexStream, value: &Value) -> Value {
    let request = reconnect::receive(peer).await;
    reconnect::reply(
        peer,
        &request,
        &json!({"ok":true,"requestId":request["requestId"],"value":value}),
    )
    .await;
    request
}

#[tokio::test]
async fn conversation_search_is_scoped_before_ranking_and_rechecks_the_anchor() {
    use memnive_core::{ConversationId, testing::TestMemory};
    let db = TestDb::new();
    let work = db.scope("work");
    let other = db.scope("other");
    let private = db.scope("private");
    let group = ConversationId::from_bytes([7; 16]);
    let save = |scope, body: &str| {
        ref_for(db.memory_with(&TestMemory {
            conversation_id: Some(group),
            ..TestMemory::new(scope, body)
        }))
    };
    let anchor = save(work, "proposal");
    let answer = save(work, &format!("nebula accepted {}", "星".repeat(1300)));
    let foreign = save(other, "nebula nebula nebula rejected");
    let hidden = save(private, "nebula private");
    let solo = ref_for(db.memory(work, "nebula ungrouped"));
    let (_home, worker, mut mcp) = start_server(&db, false).await;
    let query = |r: &str| json!({"action":"search","query":"nebula","conversationOf":r,"limit":1});
    let selected = read(&mut mcp, query(&anchor)).await;
    let timeline = json!({"action":"search","timeline":true,"query":"nebula","scopes":["work"]});
    let history = read(&mut mcp, timeline.clone()).await;
    assert!(!ok(&history).contains("private") && !ok(&history).contains("rejected"));
    assert_eq!(refs(ok(&selected)).collect::<Vec<_>>(), [answer.as_str()]);
    let label = |result: &Value| {
        ok(result)
            .lines()
            .find_map(|s| s.strip_prefix("Conversation: "))
            .unwrap()
            .to_owned()
    };
    let other_result = read(&mut mcp, query(&foreign)).await;
    assert_ne!(label(&selected), label(&other_result));
    let mut early = query(&anchor);
    early["knownAt"] = json!("1970-01-01T00:00:00Z");
    let mut restricted = query(&foreign);
    restricted["scopes"] = json!(["work"]);
    for input in [early, restricted, query(&solo), query(&hidden)] {
        let empty = read(&mut mcp, input).await;
        assert!(ok(&empty).contains("No records on this page"), "{empty}");
    }
    let mut paged = query(&anchor);
    paged["charBudget"] = json!(1200);
    let first = read(&mut mcp, paged).await;
    let follow = next(ok(&first)).expect("a long excerpt requires continuation");
    let rest = read(&mut mcp, follow.clone()).await;
    assert_eq!(label(&selected), label(&rest));
    let preview = call(
        &mut mcp,
        "memory_forget",
        json!({"action":"preview","refs":[anchor],"scope":"work"}),
    )
    .await;
    ok(&preview);
    let execute = preview["structuredContent"]["nextCalls"][0]["arguments"].clone();
    ok(&call(&mut mcp, "memory_forget", execute).await);
    error(&read(&mut mcp, follow).await, "SEARCH_CHANGED");
    let mut forgotten = timeline;
    forgotten["conversationOf"] = json!(anchor);
    assert!(ok(&read(&mut mcp, forgotten).await).contains("No records on this page"));
    assert!(ok(&read(&mut mcp, query(&anchor)).await).contains("No records on this page"));
    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn search_shows_nearby_user_words_within_the_hit_scope_and_snapshot() {
    let home = tempfile::tempdir().unwrap();
    let (mut mcp, mut peer) = reconnect::connected(home.path());
    let at = "2025-01-02T03:04:05.000Z";
    let scope = "01900000-0000-4000-8000-000000000001";
    let proposal = "01900000-0000-4000-8000-000000000002";
    let reply = "01900000-0000-4000-8000-000000000003";
    let worker = tokio::spawn(async move {
        let turn = |id: &str, speaker: &str, body: &str| {
            json!({
                "ref":{"kind":"memory","id":id}, "text":body, "truncated":false,
                "attributes":{"inputId":id,"speaker":speaker,"savedAt":at,"savedTimeZone":"UTC"}
            })
        };
        let anchor = turn(proposal, "assistant", "案");
        let search = json!({
            "knownAt":at,"diagnostics":[],"candidates":1,
            "searchRoute":{"semantic":"disabled","lexical":true},
            "hits":[{"scopeId":scope,"ref":anchor["ref"],"at":at,"lexical":1,"unverified":false,
                "record":{"kind":"memory","attributes":anchor["attributes"],
                    "excerpt":{"text":"案".repeat(1000),"start":0,"end":1000,"total":1000,
                    "omittedBefore":false,"omittedAfter":false}}}]
        });
        for changed in [false, false, true] {
            let request = reply_to_read(&mut peer, &search).await;
            assert_eq!(request["method"], "memory.search");
            let answer = if changed {
                "訂正".to_owned()
            } else {
                "除外".repeat(81)
            };
            let context = json!({"knownAt":at,"context":{
                "scopeId":scope,"anchor":0,"moreBefore":false,"moreAfter":false,
                "items":[anchor,turn(reply,"user",&answer)]
            }});
            let lookup = reply_to_read(&mut peer, &context).await;
            assert_eq!(lookup["method"], "memory.context");
            assert_eq!(
                lookup["params"],
                json!({
                    "target":anchor["ref"], "scopes":[scope], "knownAt":at, "before":0,"after":4
                })
            );
        }
    });
    let first = mcp
        .call_tool(
            "memory_read",
            json!({
                "action":"search","query":"案","charBudget":1200
            }),
        )
        .await;
    assert!(ok(&first).contains("Speaker: `assistant`"));
    assert!(ok(&first).chars().count() <= 1200);
    let mut follow = next(ok(&first)).unwrap();
    follow["charBudget"] = json!(6000);
    let rest = mcp.call_tool("memory_read", follow.clone()).await;
    let body = ok(&rest);
    assert!(body.contains("Speaker: `user`") && body.contains("context only"));
    assert!(body.contains(&format!("After: `{}`", ref_for(proposal))));
    assert!(body.contains(&format!("Ref: `{}`", ref_for(reply))));
    assert!(body.contains("Use get") && body.contains(&format!("{}…", "除外".repeat(80))));
    error(
        &mcp.call_tool("memory_read", follow).await,
        "SEARCH_CHANGED",
    );
    worker.await.unwrap();
}

#[tokio::test]
async fn conversation_reads_replay_the_worker_snapshot_and_detect_changes() {
    let home = tempfile::tempdir().unwrap();
    let at = "2020-06-01T00:00:00.000Z";
    let id = "01900000-0000-4000-8000-000000000001";
    let reference = json!({"kind":"memory","id":id});
    let attrs = json!({"inputId":id,"savedAt":at,"savedTimeZone":"UTC"});
    let body = "星".repeat(1500);
    let excerpt = json!({"text":body,"start":0,"end":1500,"total":1500,"omittedBefore":false,"omittedAfter":false});
    let end = json!({"ref":reference,"attributes":attrs,"at":at,"excerpt":excerpt});
    let hit = json!({"ref":reference,"at":at,"scopeId":id,"record":{"kind":"memory","attributes":attrs},"excerpt":excerpt});
    let search_hit = json!({"ref":reference,"at":at,"scopeId":id,"lexical":1,"unverified":false,
        "record":{"kind":"memory","attributes":attrs,"excerpt":excerpt}});
    let context = json!({"scopeId":id,"items":[{"ref":reference,"attributes":attrs,"text":body,"truncated":false}],
        "anchor":0,"moreBefore":false,"moreAfter":false});
    let recent = json!({"scopeId":id,"conversationId":id,"memories":1,"first":end,"last":end});
    for (input, mut output) in [
        (
            json!({"action":"context","ref":ref_for(id)}),
            json!({"context":context}),
        ),
        (
            json!({"action":"recent"}),
            json!({"conversations":[recent]}),
        ),
        (
            json!({"action":"recent","query":"星"}),
            json!({"hits":[search_hit],"candidates":1,"diagnostics":[],
            "searchRoute":{"lexical":true,"semantic":"disabled"}}),
        ),
        (
            json!({"action":"remembered"}),
            json!({"hits":[hit],"diagnostics":[]}),
        ),
    ] {
        let action = input["action"].as_str().unwrap();
        let method = format!("memory.{action}");
        let (mut mcp, mut peer) = reconnect::connected(home.path());
        output["knownAt"] = json!(at);
        let initial_time = (action == "recent").then(|| {
            mcp.connected_at
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
        });
        let worker = tokio::spawn(async move {
            for page in 0..3 {
                if page == 2 {
                    if output.get("context").is_some() {
                        output["context"] = Value::Null;
                    } else if let Some(list) = output.get_mut("conversations") {
                        list[0]["memories"] = json!(2);
                    } else {
                        output["hits"] = json!([]);
                    }
                }
                let request = reply_to_read(&mut peer, &output).await;
                assert_eq!(request["method"], method);
                let expected = if page == 0 {
                    initial_time.as_deref()
                } else {
                    Some(at)
                };
                assert_eq!(request["params"]["knownAt"].as_str(), expected);
            }
        });
        let mut input = input;
        input["charBudget"] = json!(1100);
        let first = mcp.call_tool("memory_read", input).await;
        let mut follow = next(ok(&first)).expect("budget splits the Worker result");
        follow["charBudget"] = json!(6000);
        let rest = mcp.call_tool("memory_read", follow.clone()).await;
        assert!(ok(&rest).contains('星'));
        assert!(next(ok(&rest)).is_none());
        error(
            &mcp.call_tool("memory_read", follow).await,
            "SEARCH_CHANGED",
        );
        worker.await.unwrap();
    }
}

#[tokio::test]
async fn remembered_continues_worker_pages_with_the_original_time_arguments() {
    let home = tempfile::tempdir().unwrap();
    let at = "2020-06-01T00:00:00.000Z";
    for requested in [None, Some("2099-01-01T00:00:00Z")] {
        let (mut mcp, mut peer) = reconnect::connected(home.path());
        let worker = tokio::spawn(async move {
            for page in 0..3 {
                let id = if page == 0 {
                    "01900000-0000-4000-8000-000000000001"
                } else {
                    "01900000-0000-4000-8000-000000000002"
                };
                let mut value = json!({"hits":[{
                    "ref":{"kind":"memory","id":id},"scopeId":id,"at":at,
                    "record":{"kind":"memory","attributes":{"inputId":id,"savedAt":at,"savedTimeZone":"UTC"}},
                    "excerpt":{"text":"A","start":0,"end":1,"total":1,"omittedAfter":false,"omittedBefore":false}
                }],"knownAt":at,"diagnostics":[]});
                if page == 0 {
                    value["nextCursor"] = json!("second-page");
                }
                let request = reply_to_read(&mut peer, &value).await;
                assert_eq!(request["method"], "memory.remembered");
                assert_eq!(request["params"]["knownAt"].as_str(), requested);
                assert_eq!(
                    request["params"]["cursor"].as_str(),
                    (page != 0).then_some("second-page")
                );
            }
        });
        let mut initial = json!({"action":"remembered","limit":1});
        if let Some(time) = requested {
            initial["knownAt"] = json!(time);
        }
        let first = mcp.call_tool("memory_read", initial).await;
        let follow = next(ok(&first)).unwrap();
        let cursor = Cursor::decode(follow["cursor"].as_str().unwrap(), "remembered").unwrap();
        assert_eq!(cursor.input["knownAt"], at);
        let rest = mcp.call_tool("memory_read", follow).await;
        assert_ne!(
            refs(ok(&first)).next().unwrap(),
            refs(ok(&rest)).next().unwrap()
        );
        assert!(next(ok(&rest)).is_none());
        worker.await.unwrap();
    }
}

#[tokio::test]
async fn cui_live_list_read_write_forget_and_structured_errors() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    MemoryKeyStore::for_home(home)
        .unwrap()
        .ensure_base_keys()
        .unwrap();
    let paths = PlatformPaths::for_home(home).unwrap();
    ensure_private_directory(&paths.root.join("data")).unwrap();
    memnive_core::Core::open(paths.database)
        .unwrap()
        .create_scope("work", &[], &[], &Cancel::new())
        .unwrap();
    let worker = Worker::start_initialized(home, None).await.unwrap();
    let options = ConnectionOptions {
        conversations: None,
        persona: Default::default(),
        has_hooks: false,
        project_path: home.to_owned(),
        connection: "directory".into(),
        session: None,
        access: MemoryAccess {
            read_scopes: vec!["work".into()],
            write_scopes: vec!["work".into()],
            write_scope: Some("work".into()),
            capture_scope: None,
        },
        admin: false,
    };
    let mut missing = options.clone();
    missing.persona = memnive_protocol::access::PersonaSelection::Explicit("missing".into());
    let error = reconnect::with_worker(&worker, McpServer::connect_for_tools(home, missing, None))
        .await
        .err()
        .expect("missing persona rejected at hello");
    let rejection = error
        .get_ref()
        .unwrap()
        .downcast_ref::<super::WorkerRejection>()
        .unwrap()
        .cui_error();
    assert!(memnive_protocol::contract::cui_tools_list().is_valid(&rejection));
    assert_eq!(rejection["error"]["code"], "NOT_FOUND");
    assert!(rejection["error"]["requestId"].is_string());
    let mut tools = reconnect::with_worker(
        &worker,
        McpServer::connect_for_tools(home, options.clone(), None),
    )
    .await
    .unwrap();
    assert!(tools.hello.get("externalSessionId").is_none());
    let list = tools.cui_list().await;
    assert!(memnive_protocol::contract::cui_tools_list().is_valid(&list));
    assert_eq!(list["tools"].as_array().unwrap().len(), 3);
    for action in ["persona_context", "persona_turn"] {
        assert!(!list.to_string().contains(action));
    }
    let read = list["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "memory_read")
        .unwrap();
    assert!(read.get("outputSchema").is_none());
    let mut call = async |name: &str, input| {
        let output = tools.cui_call(name, input).await;
        assert!(
            memnive_protocol::contract::cui_tool_call().is_valid(&output),
            "{output}"
        );
        output
    };
    let session = call("memory_read", json!({"action":"session"})).await;
    assert_eq!(session["ok"], true, "{session}");
    assert_eq!(
        session["structuredContent"]["allowedTools"],
        json!(super::MEMORY_TOOLS)
    );
    assert_eq!(session["structuredContent"]["writeScopes"], json!(["work"]));
    let denied = call(
        "memory_persona_context",
        json!({"conversationId":"chat","turnId":"1","query":"Orion"}),
    )
    .await;
    assert_eq!(denied["error"]["code"], "SCOPE_DENIED", "{denied}");
    let denied = call("memory_write", json!({"action":"persona_turn","conversationId":"chat","turnId":"1","prompt":"Orion","reply":"stars"})).await;
    assert_eq!(denied["error"]["code"], "SCOPE_DENIED", "{denied}");
    let search = call("memory_read", json!({"action":"search","query":"Orion"})).await;
    assert_eq!(search["ok"], true, "{search}");
    assert!(search.get("structuredContent").is_none());
    let error = call("memory_read", json!({"action":"get"})).await;
    assert_eq!(error["error"]["code"], "INVALID_ARGUMENT");
    assert!(error["error"]["requestId"].is_string());
    let saved = call(
        "memory_write",
        json!({"action":"remember","content":"orchid"}),
    )
    .await;
    let reference = &saved["structuredContent"]["ref"];
    assert!(reference.is_string(), "{saved}");
    let mut retry =
        reconnect::with_worker(&worker, McpServer::connect_for_tools(home, options, None))
            .await
            .unwrap();
    let repeated = retry
        .cui_call(
            "memory_write",
            json!({"action":"remember","content":"orchid"}),
        )
        .await;
    assert_eq!(
        repeated["structuredContent"]["ref"], *reference,
        "{repeated}"
    );
    let read = call("memory_read", json!({"action":"get","ref":reference})).await;
    assert!(read["text"].as_str().unwrap().contains("orchid"));
    let preview = call(
        "memory_forget",
        json!({"action":"preview","refs":[reference]}),
    )
    .await;
    let execute = preview["structuredContent"]["nextCalls"][0]["arguments"].clone();
    let forgotten = call("memory_forget", execute).await;
    assert_eq!(
        forgotten["structuredContent"]["forgotten"],
        json!([reference])
    );
    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn cui_offline_upstream_rejects_list_status_and_capture_without_spooling() {
    let home = tempfile::tempdir().unwrap();
    for action in ["list", "status", "capture"] {
        let (mut tools, mut peer) = reconnect::connected(home.path());
        tools.tool_source = Some("cli".into());
        let request = async {
            if action == "list" {
                tools.cui_list().await
            } else if action == "status" {
                tools
                    .cui_call("memory_read", json!({"action":"status"}))
                    .await
            } else {
                let input = json!({"action":"capture","conversationId":"chat","speaker":"user","content":"offline"});
                tools.cui_call("memory_write", input).await
            }
        };
        let offline = async {
            let query = reconnect::receive(&mut peer).await;
            assert_eq!(query["method"], "session.get");
            let failure = super::failure(
                query["requestId"].as_str().unwrap(),
                "STORAGE_UNAVAILABLE",
                "The upstream Worker is unavailable.",
                true,
            );
            reconnect::reply(&mut peer, &query, &failure).await;
        };
        let (result, ()) = tokio::join!(request, offline);
        let schema = if action == "list" {
            memnive_protocol::contract::cui_tools_list()
        } else {
            memnive_protocol::contract::cui_tool_call()
        };
        assert!(schema.is_valid(&result), "{result}");
        assert_eq!(result["error"]["code"], "STORAGE_UNAVAILABLE");
        assert_eq!(result["error"]["retryable"], true);
    }
    assert!(!home.path().join(".memnive/capture").exists());
}

#[tokio::test]
async fn cui_unavailable_persona_actions_are_retryable() {
    let home = tempfile::tempdir().unwrap();
    let (mut tools, mut peer) = reconnect::connected(home.path());
    tools.tool_source = Some("cli".into());
    for (name, input) in [
        (
            "memory_write",
            json!({"action":"persona_turn","conversationId":"chat","turnId":"1","prompt":"Orion","reply":"stars"}),
        ),
        (
            "memory_persona_context",
            json!({"conversationId":"chat","turnId":"1","query":"Orion"}),
        ),
    ] {
        let unavailable = async {
            let query = reconnect::receive(&mut peer).await;
            assert_eq!(query["method"], "session.get");
            let mut session = reconnect::session();
            session["diagnostics"] = json!([{"code":"PERSONA_UNAVAILABLE","values":{}}]);
            reconnect::reply(
                &mut peer,
                &query,
                &json!({"ok":true,"requestId":query["requestId"],"value":session}),
            )
            .await;
        };
        let (result, ()) = tokio::join!(tools.cui_call(name, input), unavailable);
        assert_eq!(result["error"]["code"], "FAILED_PRECONDITION", "{result}");
        assert_eq!(result["error"]["retryable"], true);
    }
}

#[tokio::test]
async fn cui_relay_errors_only_expose_the_public_kind() {
    use tokio::io::AsyncWriteExt;
    let home = tempfile::tempdir().unwrap();
    for kind in [
        "UpstreamUnavailable",
        "RelayIncompatible",
        "RelayRejected",
        "RelayWriteUnknown",
        "Private",
    ] {
        let (mut tools, mut peer) = reconnect::connected(home.path());
        tools.tool_source = Some("cli".into());
        let retryable = kind == "UpstreamUnavailable";
        let worker = async {
            let query = reply_to_read(&mut peer, &reconnect::session()).await;
            assert_eq!(query["method"], "session.get");
            let write = reconnect::receive(&mut peer).await;
            assert_eq!(write["method"], "memory.remember");
            let reply = json!({"jsonrpc":"2.0","id":write["id"],"error":{
                "code":-32004,"message":"Relay failed","data":{
                    "code":"STORAGE_UNAVAILABLE","reason":"DATABASE_USAGE_UNAVAILABLE",
                    "requestId":write["requestId"],"retryable":retryable,
                    "values":{"kind":kind,"token":"private-token","state":"unreachable"}
                }
            }});
            peer.write_all(&memnive_protocol::frame::encode_frame(&reply).unwrap())
                .await
                .unwrap();
        };
        let (result, ()) = tokio::join!(
            tools.cui_call(
                "memory_write",
                json!({"action":"remember","content":"hello"})
            ),
            worker
        );
        assert!(memnive_protocol::contract::cui_tool_call().is_valid(&result));
        let error = &result["error"];
        assert_eq!(error["code"], "STORAGE_UNAVAILABLE", "{result}");
        assert_eq!(error["retryable"], retryable);
        if kind == "Private" {
            assert!(error.get("details").is_none());
        } else {
            assert_eq!(error["details"], json!({"kind":kind}));
        }
    }
}

#[tokio::test]
async fn keyed_remember_sends_only_the_write_and_preserves_validation_errors() {
    let home = home_with_keys();
    use crate::api::memory::INVALID_MEMORY_PARAMETERS;
    for message in [
        INVALID_MEMORY_PARAMETERS,
        "Persona notes do not support retryKey",
    ] {
        let (mut tools, mut peer) = reconnect::connected(home.path());
        tools.http = Some(super::HttpPolicy::Standard);
        let input = json!({"action":"remember","content":"note","idempotencyKey":"one"});
        let worker = async {
            let write = reconnect::receive(&mut peer).await;
            assert_eq!(write["method"], "memory.remember");
            assert_eq!(write["params"]["retryKey"].as_str().unwrap().len(), 64);
            assert!(write["params"].get("conversationId").is_none());
            let error = super::failure(
                write["requestId"].as_str().unwrap(),
                "INVALID_ARGUMENT",
                message,
                false,
            );
            reconnect::reply(&mut peer, &write, &error).await;
        };
        let (result, ()) = tokio::join!(tools.cui_call("memory_write", input), worker);
        assert_eq!(result["error"]["code"], "INVALID_ARGUMENT", "{result}");
        let detail = result["error"]["message"].as_str().unwrap();
        if message == INVALID_MEMORY_PARAMETERS {
            assert!(detail.contains("idempotencyKey") && detail.contains("restart"));
        } else {
            assert_eq!(detail, message);
        }
    }
}

#[tokio::test]
async fn cui_oversized_turn_is_rejected_before_writing_the_frame() {
    let home = home_with_keys();
    let (mut tools, mut peer) = reconnect::connected(home.path());
    tools.tool_source = Some("cli".into());
    let mut session = reconnect::session();
    session["writeScopes"][0]["name"] = json!("psynive-0123456789abcdef0123456789abcdef");
    let text = format!("hi{}", "\u{1}".repeat(699_040));
    let input = json!({"action":"persona_turn","conversationId":"chat","turnId":"one","prompt":text,"reply":text});
    assert!(input.to_string().len() < memnive_protocol::frame::MAX_JSON_PAYLOAD_BYTES);
    let (result, query) = tokio::time::timeout(std::time::Duration::from_secs(30), async {
        tokio::join!(
            tools.cui_call("memory_write", input),
            reply_to_read(&mut peer, &session)
        )
    })
    .await
    .unwrap();
    assert_eq!(query["method"], "session.get");
    assert_eq!(result["error"]["code"], "PAYLOAD_TOO_LARGE", "{result}");
    assert_eq!(result["error"]["retryable"], false);
    assert!(tools.client.is_some());
}

#[tokio::test]
async fn capture_turn_stops_on_policy_change_but_continues_after_a_duplicate() {
    let home = home_with_keys();
    for reason in ["captureOff", "captureScopeUnset", "alreadyCaptured"] {
        let (mut tools, mut peer) = reconnect::connected(home.path());
        tools.tool_source = Some("cli".into());
        let input = json!({"action":"capture_turn","conversationId":"chat","turnId":"one","prompt":"question","reply":"answer"});
        let skipped = json!({"status":"skipped","stored":false,"reason":reason});
        let worker = async {
            let mut session = reconnect::session();
            session["capture"] = true.into();
            session["captureScope"] = session["readScopes"][0].clone();
            reply_to_read(&mut peer, &session).await;
            let user = reply_to_read(&mut peer, &skipped).await;
            assert_eq!(user["params"]["speaker"], "user");
            if reason == "alreadyCaptured" {
                let assistant = reply_to_read(
                    &mut peer,
                    &json!({"id":"01900000-0000-4000-8000-000000000001"}),
                )
                .await;
                assert_eq!(assistant["params"]["speaker"], "assistant");
            }
        };
        let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::join!(tools.cui_call("memory_write", input), worker)
        })
        .await
        .unwrap();
        let pair = &result["structuredContent"];
        assert_eq!(pair["user"], skipped, "{result}");
        if reason == "alreadyCaptured" {
            assert_eq!(pair["assistant"]["status"], "stored");
        } else {
            assert_eq!(pair["assistant"], skipped);
        }
    }
}

#[tokio::test]
async fn capture_turn_returns_a_tool_error_if_the_user_message_fails() {
    let home = home_with_keys();
    let (mut tools, mut peer) = reconnect::connected(home.path());
    tools.tool_source = Some("cli".into());
    let input = json!({"action":"capture_turn","conversationId":"chat","turnId":"one","prompt":"question","reply":"answer"});
    let worker = async {
        let mut session = reconnect::session();
        session["capture"] = true.into();
        session["captureScope"] = session["readScopes"][0].clone();
        reply_to_read(&mut peer, &session).await;
        let user = reconnect::receive(&mut peer).await;
        assert_eq!(user["params"]["speaker"], "user");
        let failure = super::failure(
            user["requestId"].as_str().unwrap(),
            "STORAGE_UNAVAILABLE",
            "Storage unavailable.",
            true,
        );
        reconnect::reply(&mut peer, &user, &failure).await;
    };
    let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        tokio::join!(tools.cui_call("memory_write", input), worker)
    })
    .await
    .unwrap();
    assert_eq!(result["ok"], false, "{result}");
    assert_eq!(result["error"]["code"], "STORAGE_UNAVAILABLE");
}

#[tokio::test]
async fn capture_turn_masks_each_message_and_reports_partial_worker_failure() {
    let home = home_with_keys();
    let (mut tools, mut peer) = reconnect::connected(home.path());
    tools.tool_source = Some("cli".into());
    let secret = "ghp_synthetic12345678901234567890";
    let input = json!({"action":"capture_turn","conversationId":"private-chat","turnId":"private-turn",
        "prompt":format!("question {secret}"),"reply":format!("answer {secret}")});
    let worker = async {
        let mut session = reconnect::session();
        session["capture"] = true.into();
        session["captureScope"] = session["readScopes"][0].clone();
        assert_eq!(
            reply_to_read(&mut peer, &session).await["method"],
            "session.get"
        );
        let user = reply_to_read(
            &mut peer,
            &json!({"id":"01900000-0000-4000-8000-000000000001"}),
        )
        .await;
        let assistant = reconnect::receive(&mut peer).await;
        for (request, role, body) in [
            (&user, "user", "question"),
            (&assistant, "assistant", "answer"),
        ] {
            assert_eq!(request["method"], "memory.capture");
            assert_eq!(request["params"]["speaker"], role);
            assert_eq!(request["params"]["sourceTag"], "cli");
            let wire = request.to_string();
            assert!(wire.contains(body));
            assert!(!wire.contains(secret) && !wire.contains("private-"));
        }
        let failure = super::failure(
            assistant["requestId"].as_str().unwrap(),
            "STORAGE_UNAVAILABLE",
            "Storage unavailable.",
            true,
        );
        reconnect::reply(&mut peer, &assistant, &failure).await;
    };
    let (output, ()) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        tokio::join!(tools.cui_call("memory_write", input), worker)
    })
    .await
    .unwrap();
    assert!(
        memnive_protocol::contract::cui_tool_call().is_valid(&output),
        "{output}"
    );
    let pair = &output["structuredContent"];
    assert!(pair["user"]["ref"].is_string(), "{output}");
    assert_eq!(pair["assistant"]["status"], "failed");
    assert_eq!(pair["assistant"]["error"]["code"], "STORAGE_UNAVAILABLE");
    assert_eq!(pair["assistant"]["error"]["retryable"], true);
    assert_eq!(
        serde_json::from_str::<Value>(output["text"].as_str().unwrap()).unwrap(),
        *pair
    );
}

#[tokio::test]
async fn capture_turn_checks_masked_reply_size_before_sending_the_prompt() {
    let home = home_with_keys();
    let (mut tools, mut peer) = reconnect::connected(home.path());
    tools.tool_source = Some("cli".into());
    let reply = format!(
        "{} ghp_synthetic12345678901234567890",
        " ".repeat(1_048_540)
    );
    let input = json!({"action":"capture_turn","conversationId":"chat","turnId":"one","prompt":"hello","reply":reply});
    let mut session = reconnect::session();
    session["capture"] = true.into();
    session["captureScope"] = session["readScopes"][0].clone();
    let (result, query) = tokio::time::timeout(std::time::Duration::from_secs(30), async {
        tokio::join!(
            tools.cui_call("memory_write", input),
            reply_to_read(&mut peer, &session)
        )
    })
    .await
    .unwrap();
    assert_eq!(query["method"], "session.get");
    assert_eq!(result["error"]["code"], "INVALID_ARGUMENT", "{result}");
    assert!(
        result["error"]["message"]
            .as_str()
            .unwrap()
            .contains("after redaction")
    );
}

#[tokio::test]
async fn help_needs_no_worker_and_rejects_invalid_paths() {
    let home = tempfile::tempdir().unwrap();
    let mut server = server_without_worker(home.path())
        .with_help(|path| path.is_empty().then(|| "CLI help".into()));
    let result = server
        .call_tool("memory_read", json!({"action":"help"}))
        .await;
    assert_eq!(ok(&result), "CLI help");
    assert!(result.get("structuredContent").is_none());
    for command in [json!(["unknown"]), json!([1]), json!("persona")] {
        let result = server
            .call_tool("memory_read", json!({"action":"help","command":command}))
            .await;
        assert_eq!(result["isError"], true, "{result}");
        assert!(text(&result).contains("INVALID_ARGUMENT"), "{result}");
    }
}
