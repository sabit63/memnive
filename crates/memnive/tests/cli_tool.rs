use super::{claude_code_hook as fixture, cli_invoke::invoke};
use memnive_protocol::contract;
use serde_json::{Value, json};
use std::{path::Path, time::Duration};

async fn tool(home: &Path, args: &[&str], stdin: Option<Value>, ok: bool) -> Value {
    let output = invoke(home, args, stdin.as_ref()).await;
    let result: Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|error| panic!("{error}: {output:?}"));
    assert_eq!(output.status.code(), Some(i32::from(!ok)), "{result}");
    assert_eq!(result["ok"], ok, "{result}");
    let schema = if args[1] == "list" {
        contract::cui_tools_list()
    } else {
        contract::cui_tool_call()
    };
    assert!(schema.is_valid(&result), "{result}");
    result
}

#[tokio::test]
async fn invalid_input_and_uninitialized_home_never_queue_capture() {
    let home = fixture::temporary_home();
    let home = home.path();
    for source in [
        "codex",
        "claude-code",
        "agy",
        "gemini",
        "mcp-http",
        "Bad",
        ".bad",
        "a b",
        &"a".repeat(65),
    ] {
        let error = tool(home, &["tool", "list", "--source", source], None, false).await;
        assert_eq!(error["error"]["code"], "INVALID_ARGUMENT");
    }
    for args in [
        &["tool", "call", "memory_read", "--json", "{"][..],
        &[
            "tool",
            "call",
            "memory_write",
            "--source",
            "codex",
            "--json",
            "{}",
        ],
        &["tool", "list", "--persona", "../invalid"],
        &["tool", "list", "--write-scopes", "work"],
        &["tool", "list", "--dir", "missing"],
    ] {
        let error = tool(home, args, None, false).await;
        assert_eq!(error["error"]["code"], "INVALID_ARGUMENT");
    }
    assert_unavailable(home, "FAILED_PRECONDITION").await;
    assert!(!home.join(".memnive/capture").exists());
}

async fn assert_unavailable(home: &Path, code: &str) {
    let list = tool(home, &["tool", "list"], None, false).await;
    let call = tool(
        home,
        &["tool", "call", "memory_write"],
        Some(json!({
            "action":"capture","conversationId":"chat","speaker":"user","content":"offline"
        })),
        false,
    )
    .await;
    for result in [list, call] {
        assert_eq!(result["error"]["code"], code, "{result}");
        let offline = code == "STORAGE_UNAVAILABLE";
        assert_eq!(result["error"]["retryable"], offline, "{result}");
        if offline {
            assert_eq!(
                result["error"]["details"],
                json!({"kind":"UpstreamUnavailable"})
            );
        }
    }
    assert_eq!(fixture::pending(home), 0);
}

#[tokio::test]
async fn offline_upstream_never_queues_capture() {
    let home = fixture::temporary_home();
    let home = home.path();
    memnive::host_setup::bootstrap(home).unwrap();
    let paths = memnive::platform::PlatformPaths::for_home(home).unwrap();
    let settings = serde_json::from_value(json!({
        "schemaVersion":1,"upstream":{"host":"127.0.0.1","port":1,
        "registrationId":uuid::Uuid::now_v7(),"token":"a".repeat(64)}
    }))
    .unwrap();
    memnive::WorkerSettings::replace(&paths, Some(&settings)).unwrap();
    let worker = fixture::worker(home).await;
    assert_unavailable(home, "STORAGE_UNAVAILABLE").await;
    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn list_and_call_each_start_a_stopped_worker() {
    for args in [
        &["tool", "list"][..],
        &[
            "tool",
            "call",
            "memory_read",
            "--json",
            r#"{"action":"session"}"#,
        ],
    ] {
        let home = fixture::temporary_home();
        let home = home.path();
        super::worker_fixture::initialize_worker_home(home);
        tool(home, args, None, true).await;
        let stopped = invoke(home, &["worker", "stop", "--yes", "--json"], None).await;
        assert!(stopped.status.success(), "{stopped:?}");
        let lock = memnive::platform::PlatformPaths::for_home(home)
            .unwrap()
            .worker_lock;
        tokio::time::timeout(Duration::from_secs(10), async {
            while lock.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("Worker did not exit after stop");
    }
}

#[tokio::test]
async fn argument_errors_are_single_line_and_do_not_echo_input() {
    let home = fixture::temporary_home();
    for (args, expected) in [
        (&["tool", "list", "--typo"][..], "--typo"),
        (&["tool", "call"], "TOOL_NAME"),
        (&["tool", "call", "private\n\x1b[31m"], "TOOL_NAME"),
        (
            &["tool", "list", "private\n\x1b[31m"],
            "unexpected argument",
        ),
    ] {
        let result = tool(home.path(), args, None, false).await;
        assert_eq!(result["error"]["code"], "INVALID_ARGUMENT");
        let message = result["error"]["message"].as_str().unwrap();
        assert!(message.contains(expected), "{message}");
        assert!(!message.contains("private") && !message.chars().any(char::is_control));
    }
}

#[test]
fn failed_call_keeps_its_status_on_a_broken_pipe() {
    let home = fixture::temporary_home();
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let status = std::process::Command::new(env!("CARGO_BIN_EXE_memnive"))
        .args(["tool", "call", "memory_read", "--json", "{"])
        .arg("--home")
        .arg(home.path())
        .stdout(writer)
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(1));
}

#[tokio::test]
async fn directory_and_explicit_tools_use_json_or_stdin() {
    let home = fixture::temporary_home();
    let home = home.path();
    let worker = fixture::worker(home).await;
    fixture::create_common_scope(&worker).await;
    let project = home.join("project");
    std::fs::create_dir(&project).unwrap();
    memnive::platform::directories::DirectoryStore::for_home(home)
        .unwrap()
        .upsert(None, &project, true, &fixture::access())
        .unwrap();
    let list = tool(home, &["tool", "list", "--dir", "project"], None, true).await;
    assert_eq!(list["tools"].as_array().unwrap().len(), 3);
    assert!(!list.to_string().contains("persona_context"));
    let session = tool(
        home,
        &[
            "tool",
            "call",
            "memory_read",
            "--dir",
            "project",
            "--json",
            r#"{"action":"session"}"#,
        ],
        None,
        true,
    )
    .await;
    assert!(session["text"].as_str().unwrap().contains("Capture: true"));
    let permissions = &session["structuredContent"];
    assert_eq!(permissions["text"], session["text"]);
    assert_eq!(permissions["captureEnabled"], true);
    assert_eq!(
        permissions["allowedTools"],
        json!(memnive::mcp::MEMORY_TOOLS)
    );
    let rejected = tool(
        home,
        &["tool", "call", "memory_persona_context", "--dir", "project"],
        Some(json!({"conversationId":"chat","turnId":"one","query":"Orion"})),
        false,
    )
    .await;
    assert_eq!(rejected["error"]["code"], "SCOPE_DENIED");
    let write = &["tool", "call", "memory_write", "--dir", "project"];
    let remember = json!({"action":"remember","content":"orchid"});
    let saved = tool(home, write, Some(remember.clone()), true).await;
    let reference = &saved["structuredContent"]["ref"];
    assert!(reference.is_string());
    let retry = tool(home, write, Some(remember), true).await;
    assert_eq!(retry["structuredContent"]["ref"], *reference);
    let read = tool(
        home,
        &["tool", "call", "memory_read", "--read-scopes", "common"],
        Some(json!({"action":"get","ref":reference})),
        true,
    )
    .await;
    assert!(read["text"].as_str().unwrap().contains("orchid"));
    let input = json!({"action":"preview","refs":[reference]}).to_string();
    let preview = tool(
        home,
        &[
            "tool",
            "call",
            "memory_forget",
            "--dir",
            "project",
            "--json",
            &input,
        ],
        None,
        true,
    )
    .await;
    let execute = preview["structuredContent"]["nextCalls"][0]["arguments"].clone();
    let result = tool(
        home,
        &["tool", "call", "memory_forget", "--dir", "project"],
        Some(execute),
        true,
    )
    .await;
    assert_eq!(result["structuredContent"]["forgotten"], json!([reference]));
    let error = tool(
        home,
        &[
            "tool",
            "call",
            "memory_write",
            "--json",
            r#"{"action":"remember"}"#,
        ],
        None,
        false,
    )
    .await;
    assert_eq!(error["error"]["code"], "INVALID_ARGUMENT");
    assert!(error["error"]["requestId"].is_string());
    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn inherited_persona_tickets_and_capture_across_processes() {
    let home = fixture::temporary_home();
    let home = home.path();
    let worker = fixture::worker(home).await;
    fixture::create_common_scope(&worker).await;
    let mut admin = worker.connect().await.unwrap();
    fixture::call(
        &mut admin,
        "system.hello",
        json!({"protocolVersion":1,"connectionKind":"global-admin","client":{"kind":"cli"}}),
    )
    .await;
    let work = fixture::call(&mut admin, "admin.scope.create", json!({"name":"work"})).await;
    assert_eq!(work["result"]["ok"], true, "{work}");
    fixture::enable_capture(home, true);
    fixture::persona::create(&worker, "mira").await;
    fixture::persona::select(home, Some("mira"));
    for (args, enabled) in [
        (&["tool", "list"][..], true),
        (&["tool", "list", "--no-persona"], false),
        (&["tool", "list", "--persona", "mira"], true),
        (&["tool", "list", "--read-scopes", "work"], false),
        (
            &["tool", "list", "--read-scopes", "work", "--persona", "mira"],
            true,
        ),
    ] {
        let list = tool(home, args, None, true).await;
        assert_eq!(
            list["tools"].as_array().unwrap().len(),
            if enabled { 4 } else { 3 }
        );
        let read = &list["tools"][0];
        assert_eq!(read["name"], "memory_read");
        assert_eq!(read["annotations"]["readOnlyHint"], true);
        assert_eq!(read["annotations"]["idempotentHint"], true);
        assert_eq!(list.to_string().contains("capture_turn"), !enabled);
        for action in ["memory_persona_context", "persona_turn"] {
            assert_eq!(list.to_string().contains(action), enabled);
        }
    }
    let denied = tool(
        home,
        &[
            "tool",
            "call",
            "memory_persona_context",
            "--read-scopes",
            "work",
        ],
        Some(json!({
            "conversationId":"chat","turnId":"denied","query":"Orion"
        })),
        false,
    )
    .await;
    assert_eq!(denied["error"]["code"], "SCOPE_DENIED");
    for (mode, flags) in [
        ("full", &[][..]),
        ("incremental", &["--source", "writer.foo-2_1"]),
    ] {
        let mut read = vec!["tool", "call", "memory_persona_context"];
        read.extend_from_slice(flags);
        let input =
            json!({"conversationId":"chat","turnId":mode,"query":"Orion","contextMode":mode});
        let context = tool(home, &read, Some(input), true).await;
        assert_eq!(context["structuredContent"]["contextKind"], "full");
        assert_eq!(
            serde_json::from_str::<Value>(context["text"].as_str().unwrap()).unwrap(),
            context["structuredContent"]
        );
        let ticket = &context["structuredContent"]["contextTicket"];
        assert!(ticket.is_string());
        let mut write = vec!["tool", "call", "memory_write"];
        write.extend_from_slice(flags);
        let turn = json!({"action":"persona_turn","conversationId":"chat","turnId":mode,"prompt":"Orion","reply":"stars","contextTicket":ticket}).to_string();
        let saved = tool(home, &[&write[..], &["--json", &turn]].concat(), None, true).await;
        assert_eq!(saved["structuredContent"]["contextSupplied"], true);
        assert_eq!(saved["structuredContent"]["captured"], true);
        let capture = json!({"action":"capture","conversationId":"chat","speaker":"user","content":"separate"});
        let saved = tool(home, &write, Some(capture), true).await;
        assert!(saved["structuredContent"]["ref"].is_string());
    }
    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn inherited_persona_rejects_a_ticket_after_switching() {
    let home = fixture::temporary_home();
    let home = home.path();
    let worker = fixture::worker(home).await;
    for id in ["mira", "yuki"] {
        fixture::persona::create(&worker, id).await;
    }
    fixture::persona::select(home, Some("mira"));
    let query = |turn| json!({"conversationId":"chat","turnId":turn,"query":"hello","contextMode":"incremental"});
    let read = &["tool", "call", "memory_persona_context"];
    let write = &["tool", "call", "memory_write"];
    let first = tool(home, read, Some(query("one")), true).await;
    assert_eq!(first["structuredContent"]["contextKind"], "full");
    let next = tool(home, read, Some(query("two")), true).await;
    assert_eq!(
        next["structuredContent"]["contextKind"], "incremental",
        "{next}"
    );
    assert_eq!(
        serde_json::from_str::<Value>(next["text"].as_str().unwrap()).unwrap(),
        next["structuredContent"]
    );
    fixture::persona::select(home, Some("yuki"));
    let mut turn = json!({"action":"persona_turn","conversationId":"chat","turnId":"two","prompt":"hello","reply":"from Mira","contextTicket":next["structuredContent"]["contextTicket"]});
    let failed = tool(home, write, Some(turn.clone()), false).await;
    assert_eq!(failed["error"]["code"], "CONFLICT", "{failed}");
    // A different reply can still be saved for this ID. No turn leaked to Yuki.
    turn["reply"] = json!("from Yuki");
    turn["contextTicket"] = json!(uuid::Uuid::new_v4());
    let saved = tool(home, write, Some(turn), true).await;
    assert_eq!(saved["structuredContent"]["contextSupplied"], false);
    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn persona_turn_fits_stdin_but_exceeds_the_worker_frame() {
    let home = fixture::temporary_home();
    let home = home.path();
    let worker = fixture::worker(home).await;
    fixture::persona::create(&worker, "mira").await;
    fixture::persona::select(home, Some("mira"));
    let limit = memnive_protocol::frame::MAX_JSON_PAYLOAD_BYTES;
    let mut turn = json!({"action":"persona_turn","conversationId":"chat","turnId":"one","prompt":"hi","reply":"ok"});
    // Each control character costs six JSON bytes but only one UTF-16 unit.
    let remaining = limit - turn.to_string().len();
    let escaped = "\u{1}".repeat(remaining / 12);
    turn["prompt"] = json!(format!("hi{escaped}"));
    turn["reply"] = json!(format!("ok{escaped}{}", "x".repeat(remaining % 12)));
    assert_eq!(turn.to_string().len(), limit);
    let result = tool(home, &["tool", "call", "memory_write"], Some(turn), false).await;
    assert_eq!(result["error"]["code"], "PAYLOAD_TOO_LARGE", "{result}");
    assert_eq!(result["error"]["retryable"], false);
    assert!(result["error"]["requestId"].is_string());
    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn registered_codex_lookup_failure_never_falls_back_to_shared_permissions() {
    use memnive::platform::directories::{CodexDirectoryStore, DirectoryStore};
    let home = fixture::temporary_home();
    let home = home.path();
    memnive::host_setup::bootstrap(home).unwrap();
    DirectoryStore::for_home(home)
        .unwrap()
        .upsert(None, home, true, &fixture::access())
        .unwrap();
    CodexDirectoryStore::for_home(home)
        .unwrap()
        .record(home)
        .unwrap();
    let child = home.join("private-project");
    std::fs::create_dir(&child).unwrap();
    // invoke isolates PATH in the empty test home.
    let result = tool(
        home,
        &["tool", "list", "--dir", "private-project"],
        None,
        false,
    )
    .await;
    assert_eq!(result["error"]["code"], "FAILED_PRECONDITION");
    assert_eq!(
        result["error"]["message"],
        "Could not run Codex app-server."
    );
    assert!(!result.to_string().contains("private-project"));
}
