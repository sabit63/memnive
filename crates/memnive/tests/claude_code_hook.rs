//! Claude Code integration uses only temporary homes and synthetic Hook events.

use memnive::{
    Worker, WorkerConnection,
    capture::Store,
    hook::Host,
    ipc::LocalListener,
    keys::MemoryKeyStore,
    platform::{PlatformPaths, WorkerLease, directories::DirectoryStore},
};
use memnive_protocol::{
    access::MemoryAccess,
    frame::{FrameDecoder, encode_frame},
};
use serde_json::{Value, json};
use std::{fs, path::Path, process::Stdio, sync::Arc, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use uuid::Uuid;

pub(super) fn temporary_home() -> tempfile::TempDir {
    #[cfg(unix)]
    {
        tempfile::Builder::new()
            .prefix("mn-cc-")
            .tempdir_in("/tmp")
            .unwrap()
    }
    #[cfg(windows)]
    {
        tempfile::tempdir().unwrap()
    }
}
pub(super) fn access() -> MemoryAccess {
    MemoryAccess {
        read_scopes: vec!["common".into(), "common-log".into()],
        write_scopes: vec!["common".into()],
        write_scope: Some("common".into()),
        capture_scope: Some("common-log".into()),
    }
}
pub(super) fn register(home: &Path, host: Host) -> String {
    let id = Uuid::now_v7().to_string();
    let root = PlatformPaths::for_home(home).unwrap().root;
    std::fs::create_dir_all(&root).unwrap();
    let (host_name, adapter_version, host_version, file) = match host {
        Host::Gemini => ("gemini", "1.0.0", "unknown", ".gemini/settings.json"),
        Host::Agy => ("agy", "1.1.0", "1.5.22", ".gemini/config/hooks.json"),
        Host::ClaudeCode => ("claude_code", "2.0.0", "2.1.322", ".claude/settings.json"),
        Host::Codex => ("codex", "1.3.0", "0.154.0", ".codex/config.toml"),
    };
    let mut record = json!({
        "integrationId":id,"adapterId":host.source(),"adapterVersion":adapter_version,"adapterApiVersion":1,
        "host":host_name,"hostVersion":host_version,"target":"user","components":["hook"],
        "createdAt":"2026-11-12T00:00:00Z","managed":{"hook":{"locator":format!("user:{file}"),
            "path":home.join(file),"fileExisted":false,"managedContentSha256":"a".repeat(64)}}
    });
    if matches!(host, Host::Gemini | Host::Agy) {
        let file = if host == Host::Agy {
            ".gemini/config/mcp_config.json"
        } else {
            file
        };
        record["components"] = json!(["hook", "mcp"]);
        record["managed"]["mcp"] = json!({"locator":format!("user:{file}"),"path":home.join(file),"fileExisted":false,"managedContentSha256":"b".repeat(64)});
    }
    let path = root.join("integrations.v1.json");
    std::fs::write(
        &path,
        json!({"schemaVersion":1,"records":[record]}).to_string(),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    #[cfg(windows)]
    {
        crate::test_private::protect(&root);
        crate::test_private::protect(&path);
    }
    // Ensure the fixture itself passes the same strict inventory reader as CLI.
    assert_eq!(memnive::host_setup::integrations(home).unwrap().len(), 1);
    id
}
fn raw_event(name: &str) -> Value {
    let mut input = json!({"session_id":"claude-session","hook_event_name":name,"prompt_id":"prompt-1",
        "cwd":"/deliberately/ignored/sub","scratchpad_dir":"/scratch","effort":"high","duration_ms":17,
        "model":null,"permission_mode":"future-mode","mcp_server":{},"background_tasks":[],"session_crons":[]});
    let extra = match name {
        "UserPromptSubmit" => json!({"prompt":"retention policy"}),
        "Stop" => {
            json!({"last_assistant_message":"Claude synthetic assistant answer","stop_hook_active":false})
        }
        "PostToolUse" | "PostToolUseFailure" => {
            json!({"tool_name":"Read","tool_use_id":"tool-1","tool_input":{},"tool_response":"synthetic tool result"})
        }
        _ => json!({}),
    };
    input
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    input
}
async fn hook(home: &Path, id: &str, project: Option<&Path>, input: &Value) -> Value {
    hook_output(hook_command(home, Host::ClaudeCode, id, project), input).await
}
pub(super) fn hook_command(
    home: &Path,
    host: Host,
    id: &str,
    project: Option<&Path>,
) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_memnive"));
    command.arg("__hook");
    if host != Host::Codex {
        command.args(["--host", host.source()]);
    }
    command
        .args(["--connection", id])
        .arg("--home")
        .arg(home)
        .current_dir(home)
        .env_clear()
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("PATH", home.join("no-executables"))
        .env("MEMNIVE_READ_SCOPES", "forbidden")
        .env("MEMNIVE_WRITE_SCOPES", "forbidden")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(project) = project {
        command.env("CLAUDE_PROJECT_DIR", project);
    }
    command
}
async fn with_stdin(mut command: tokio::process::Command, input: &[u8]) -> std::process::Output {
    let mut child = command.spawn().unwrap();
    child.stdin.take().unwrap().write_all(input).await.unwrap();
    tokio::time::timeout(Duration::from_secs(15), child.wait_with_output())
        .await
        .unwrap()
        .unwrap()
}
pub(super) async fn hook_output(command: tokio::process::Command, input: &Value) -> Value {
    let output = with_stdin(command, &serde_json::to_vec(input).unwrap()).await;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}
pub(super) async fn call(peer: &mut WorkerConnection, method: &str, input: Value) -> Value {
    peer.request(
        json!({"jsonrpc":"2.0","id":1,"requestId":Uuid::now_v7(),"method":method,"params":input}),
    )
    .await
    .unwrap()
    .value
}
pub(super) async fn worker(home: &Path) -> Worker {
    let mut worker = embedded_worker(home).await;
    worker.listen().await.unwrap();
    worker
}
async fn prepare_hook_policy(home: &Path) {
    let worker = embedded_worker(home).await;
    create_common_scope(&worker).await;
    worker.shutdown().await.unwrap();
    // Keep the signed policy and keys, but detect any Worker startup by the Hook.
    for dir in ["run", "data"] {
        let path = home.join(".memnive").join(dir);
        if path.exists() {
            fs::rename(path, home.join(dir)).unwrap();
        }
    }
}
pub(super) async fn embedded_worker(home: &Path) -> Worker {
    MemoryKeyStore::for_home(home)
        .unwrap()
        .ensure_base_keys()
        .unwrap();
    Worker::start_initialized(home, None).await.unwrap()
}
#[cfg(unix)]
#[tokio::test]
async fn non_unicode_environment_is_not_reported_by_the_codex_hook() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

    let home = temporary_home();
    let event = json!({
        "hook_event_name": "UserPromptSubmit", "cwd": home.path(), "session_id": "session",
        "turn_id": "turn", "transcript_path": null, "prompt": "capture this prompt"
    });
    let id = register(home.path(), Host::Codex);
    let mut command = hook_command(home.path(), Host::Codex, &id, None);
    command.env("CODEX_HOME", OsStr::from_bytes(b"private-value-\xff"));
    assert_eq!(hook_output(command, &event).await, json!({}));
}

#[tokio::test]
async fn invalid_utf8_is_discarded_by_both_hooks_and_reported_by_tool_call() {
    let fixture = temporary_home();
    let home = fixture.path();
    enable_capture(home, true);
    let mut event = raw_event("UserPromptSubmit");
    event["cwd"] = json!(home);
    event["turn_id"] = json!("turn");
    event["prompt"] = json!("#");
    let mut bytes = serde_json::to_vec(&event).unwrap();
    *bytes.iter_mut().find(|byte| **byte == b'#').unwrap() = 0xff;
    for host in [Host::Codex, Host::ClaudeCode] {
        let id = register(home, host);
        let output = with_stdin(hook_command(home, host, &id, Some(home)), &bytes).await;
        assert!(output.status.success());
        assert_eq!(output.stdout, b"{}\n");
        assert!(!home.join(".memnive/capture").exists());
    }

    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_memnive"));
    command
        .args(["tool", "call", "memory_read", "--home"])
        .arg(home)
        .current_dir(home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let output = with_stdin(command, b"{\"query\":\"\xff\"}").await;
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stderr.is_empty());
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(memnive_protocol::contract::cui_tool_call().is_valid(&result));
    assert_eq!(result["error"]["code"], "INVALID_ARGUMENT");
}

#[tokio::test]
async fn unregistered_connection_returns_empty_without_starting_worker() {
    let home = temporary_home();
    let id = Uuid::now_v7().to_string();
    let mut event = raw_event("UserPromptSubmit");
    event["cwd"] = json!(home.path());
    event["turn_id"] = json!("turn");
    event["transcript_path"] = Value::Null;
    for host in [Host::ClaudeCode, Host::Codex] {
        let command = hook_command(home.path(), host, &id, Some(home.path()));
        assert_eq!(hook_output(command, &event).await, json!({}));
    }
    assert!(!home.path().join(".memnive").exists());
}

#[test]
fn invalid_hook_arguments_return_empty_without_starting_worker() {
    let home = temporary_home();
    for args in [
        ["__hook", "--bogus"].as_slice(),
        &["__hook", "--host", "other"],
    ] {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_memnive"))
            .args(args)
            .current_dir(home.path())
            .env("HOME", home.path())
            .env("USERPROFILE", home.path())
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(0), "{args:?}");
        assert_eq!(output.stdout, b"{}\n", "{args:?}");
        assert!(!home.path().join(".memnive").exists(), "{args:?}");
    }
}

#[tokio::test]
async fn uninitialized_directory_and_missing_project_return_empty_without_starting_worker() {
    let home = temporary_home();
    let id = register(home.path(), Host::ClaudeCode);
    for project in [Some(home.path()), None] {
        assert_eq!(
            hook(home.path(), &id, project, &raw_event("UserPromptSubmit")).await,
            json!({})
        );
        assert!(!home.path().join(".memnive/run").exists());
        assert!(!home.path().join(".memnive/data").exists());
        assert!(!home.path().join(".memnive/capture").exists());
    }
}

#[tokio::test]
async fn both_hosts_ignore_unsupported_events_and_capture_opt_out_reads_input_but_skips_capture() {
    let home = temporary_home();
    let home = home.path();
    enable_capture(home, true);
    let mut codex_tool = json!({"cwd":home,"session_id":"session","transcript_path":null,"model":"synthetic",
        "permission_mode":"default","turn_id":"turn","hook_event_name":"PostToolUse",
        "tool_name":"Read","tool_input":{},"tool_use_id":"tool","tool_response":"old"});
    for host in [Host::Codex, Host::ClaudeCode] {
        let id = register(home, host);
        if host == Host::ClaudeCode {
            codex_tool = raw_event("PostToolUse");
        }
        assert_eq!(
            hook_output(hook_command(home, host, &id, Some(home)), &codex_tool).await,
            json!({})
        );
        let mut input = if host == Host::ClaudeCode {
            raw_event("UserPromptSubmit")
        } else {
            json!({"cwd":home,"session_id":"session","transcript_path":null,"model":"synthetic",
                "permission_mode":"default","turn_id":"turn","hook_event_name":"UserPromptSubmit","prompt":""})
        };
        input["prompt"] = json!("x".repeat(200 * 1024));
        let mut command = hook_command(home, host, &id, Some(home));
        command.env("MEMNIVE_NO_CAPTURE", "1");
        let output = hook_output(command, &input).await;
        assert_eq!(output, json!({}));
        for name in ["run", "data", "capture"] {
            assert!(!home.join(".memnive").join(name).exists(), "{name}");
        }
    }
}

#[tokio::test]
async fn rejected_inputs_are_counted_only_for_registered_initialized_projects() {
    let home = temporary_home();
    let id = register(home.path(), Host::ClaudeCode);
    let mut input = raw_event("UserPromptSubmit");
    input.as_object_mut().unwrap().remove("prompt_id");
    let path = home.path().join(".memnive/capture/rejections.json");
    assert_eq!(
        hook(home.path(), &id, Some(home.path()), &input).await,
        json!({})
    );
    assert!(!path.exists());
    DirectoryStore::for_home(home.path())
        .unwrap()
        .upsert(None, home.path(), true, &access())
        .unwrap();
    prepare_hook_policy(home.path()).await;
    let ignored_events = [
        "PostToolUse",
        "SessionStart",
        "PreCompact",
        "PostCompact",
        "SessionEnd",
    ]
    .map(|name| (Some(home.path()), raw_event(name)));
    for (project, ignored) in [(None, input.clone()), (Some(home.path()), Value::Null)]
        .into_iter()
        .chain(ignored_events)
    {
        assert_eq!(hook(home.path(), &id, project, &ignored).await, json!({}));
        assert!(!path.exists());
    }
    for connection in [Uuid::now_v7().to_string(), id.clone()] {
        let unknown = connection != id;
        assert_eq!(
            hook(home.path(), &connection, Some(home.path()), &input).await,
            json!({})
        );
        if unknown {
            assert!(!path.exists());
        }
    }
    let recorded: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(
        recorded["sources"]["claude-code"]["missingPromptId"]["count"],
        1
    );
    assert!(
        recorded["sources"]["claude-code"]["missingPromptId"]["lastAt"]
            .as_i64()
            .unwrap()
            > 0
    );
    for name in [
        "UserPromptSubmit",
        "Stop",
        "PostToolUse",
        "PostToolUseFailure",
    ] {
        let mut input = raw_event(name);
        input.as_object_mut().unwrap().remove("prompt_id");
        assert_eq!(
            hook(home.path(), &id, Some(home.path()), &input).await,
            json!({})
        );
    }
    let mut invalid = raw_event("UserPromptSubmit");
    invalid.as_object_mut().unwrap().remove("session_id");
    let command = hook_command(home.path(), Host::ClaudeCode, &id, Some(home.path()));
    assert_eq!(hook_output(command, &invalid).await, json!({}));
    let store = Store::for_home(home.path()).unwrap();
    let counts = store.rejections("claude-code").unwrap();
    assert_eq!(
        counts[&memnive::capture::RejectionReason::MissingPromptId].count,
        5
    );
    assert_eq!(
        counts[&memnive::capture::RejectionReason::InvalidEvent].count,
        1
    );
    assert!(!home.path().join(".memnive/run").exists());
    assert!(!home.path().join(".memnive/data").exists());
}

#[tokio::test]
async fn rejection_recording_failure_still_returns_empty_successfully() {
    let home = temporary_home();
    let id = register(home.path(), Host::ClaudeCode);
    DirectoryStore::for_home(home.path())
        .unwrap()
        .upsert(None, home.path(), true, &access())
        .unwrap();
    prepare_hook_policy(home.path()).await;
    let store = Store::for_home(home.path()).unwrap();
    store
        .record_rejection(
            "claude-code",
            memnive::capture::RejectionReason::MissingPromptId,
            100,
        )
        .unwrap();
    // A directory in place of the file makes recording fail with an I/O error.
    let path = home.path().join(".memnive/capture/rejections.json");
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    let mut input = raw_event("UserPromptSubmit");
    input.as_object_mut().unwrap().remove("prompt_id");
    assert_eq!(
        hook(home.path(), &id, Some(home.path()), &input).await,
        json!({})
    );
    assert!(path.is_dir());
    assert!(!home.path().join(".memnive/run").exists());
}

#[tokio::test]
async fn hook_can_get_session_but_cannot_search_save_or_change_settings() {
    let home = temporary_home();
    let worker = worker(home.path()).await;
    let mut peer = worker.connect().await.unwrap();
    let hello = json!({"protocolVersion":1,"connectionKind":"scoped","client":{"kind":"hook","adapterId":"personal:directory"},"projectPath":home.path(),"externalSessionId":"claude-session","memoryAccess":access()});
    assert!(
        call(&mut peer, "system.hello", hello)
            .await
            .get("result")
            .is_some()
    );
    assert_eq!(
        call(&mut peer, "session.get", json!({})).await["result"]["ok"],
        true
    );
    for (method, input) in [
        ("memory.search", json!({"query":"memory"})),
        ("memory.find", json!({"words":"memory"})),
        ("memory.remember", json!({"body":"blocked"})),
        ("admin.scope.list", json!({})),
    ] {
        assert_eq!(
            call(&mut peer, method, input).await["error"]["data"]["code"],
            "SCOPE_DENIED",
            "{method}"
        );
    }
    worker.shutdown().await.unwrap();
}

pub(super) async fn create_common_scope(worker: &Worker) {
    let mut admin = worker.connect().await.unwrap();
    let hello =
        json!({"protocolVersion":1,"connectionKind":"global-admin","client":{"kind":"cli"}});
    assert!(
        call(&mut admin, "system.hello", hello)
            .await
            .get("result")
            .is_some()
    );
    let main = call(&mut admin, "admin.scope.create", json!({"name":"common"})).await;
    let log = call(
        &mut admin,
        "admin.scope.create",
        json!({"logOf":main["result"]["value"]["scopeId"],"allowCapture":true}),
    )
    .await;
    let renamed = call(
        &mut admin,
        "admin.scope.update",
        json!({"scopeId":log["result"]["value"]["scopeId"],"name":"common-log"}),
    )
    .await;
    assert_eq!(renamed["result"]["ok"], true, "{renamed}");
}

pub(super) async fn wait_for_hits(
    reader: &mut WorkerConnection,
    home: &Path,
    word: &str,
    expected: usize,
) {
    let store = Store::for_home(home).unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let found = call(reader, "memory.find", json!({"words":word})).await;
        // The record is saved before its receipt removes it from the queue.
        if found["result"]["value"]["hits"]
            .as_array()
            .is_some_and(|hits| hits.len() == expected)
            && store.pending().unwrap().captures == 0
        {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "{found}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

pub(super) fn pending(home: &Path) -> usize {
    fs::read_dir(home.join(".memnive/capture/pending")).map_or(0, Iterator::count)
}

pub(super) fn enable_capture(home: &Path, capture: bool) {
    let mut grant = access();
    if !capture {
        grant.capture_scope = None;
    }
    DirectoryStore::for_home(home)
        .unwrap()
        .upsert(None, home, true, &grant)
        .unwrap();
}

#[tokio::test]
async fn hook_only_sends_worker_hello_after_capture_attempt() {
    let fixture = temporary_home();
    let home = fs::canonicalize(fixture.path()).unwrap();
    let id = register(&home, Host::ClaudeCode);
    enable_capture(&home, true);
    MemoryKeyStore::for_home(&home)
        .unwrap()
        .ensure_base_keys()
        .unwrap();
    let paths = PlatformPaths::for_home(&home).unwrap();
    let lease = Arc::new(WorkerLease::acquire(&paths).unwrap());
    let mut listener = LocalListener::bind(lease).await.unwrap();
    let serve_hello = async {
        let mut peer = listener.accept().await.unwrap();
        let mut decoder = FrameDecoder::default();
        let mut bytes = [0; 1024];
        let hello = loop {
            let count = peer.read(&mut bytes).await.unwrap();
            assert!(count > 0, "Hook closed the connection before sending hello");
            let mut messages = decoder.push(&bytes[..count]).unwrap();
            if let Some(hello) = messages.pop() {
                assert!(messages.is_empty());
                break hello;
            }
        };
        assert_eq!(hello["method"], "system.hello");
        assert_eq!(hello["params"]["client"]["kind"], "hook");
        assert!(home.join(".memnive/capture/pending").is_dir());
        let reply = json!({
            "jsonrpc":"2.0","id":hello["id"],
            "result":{"protocolVersion":1,"connectionKind":"scoped"},
        });
        peer.write_all(&encode_frame(&reply).unwrap())
            .await
            .unwrap();
        assert_eq!(
            peer.read(&mut bytes).await.unwrap(),
            0,
            "Hook sent a second request"
        );
    };
    let input = raw_event("UserPromptSubmit");
    let (output, hello) = tokio::join!(
        hook(&home, &id, Some(&home), &input),
        tokio::time::timeout(Duration::from_secs(10), serve_hello)
    );
    hello.unwrap();
    assert_eq!(output, json!({}));
}

#[tokio::test]
async fn hook_queues_capture_and_the_worker_saves_it() {
    let fixture = temporary_home();
    let home = fs::canonicalize(fixture.path()).unwrap();
    let id = register(&home, Host::ClaudeCode);
    enable_capture(&home, true);
    let worker = worker(&home).await;
    create_common_scope(&worker).await;

    for (index, flag) in [None, Some(""), Some("0"), Some("true")]
        .into_iter()
        .enumerate()
    {
        let mut command = hook_command(&home, Host::ClaudeCode, &id, Some(&home));
        if let Some(flag) = flag {
            command.env("MEMNIVE_NO_CAPTURE", flag);
        }
        let mut prompt = raw_event("UserPromptSubmit");
        prompt["prompt_id"] = json!(format!("turn-{index}"));
        prompt["prompt"] = json!(format!("retention policy {index}"));
        let expected = if index == 2 {
            json!({"hookSpecificOutput": {
                "hookEventName":"UserPromptSubmit", "additionalContext":memnive::hook::NUDGE_MESSAGE
            }})
        } else {
            json!({})
        };
        assert_eq!(hook_output(command, &prompt).await, expected);
    }

    let mut stop = raw_event("Stop");
    stop["prompt_id"] = json!("turn-3");
    stop["last_assistant_message"] = json!("The windsock is ready.");
    assert_eq!(hook(&home, &id, Some(&home), &stop).await, json!({}));

    let mut reader = worker.connect().await.unwrap();
    let hello = json!({"protocolVersion":1,"connectionKind":"scoped","client":{"kind":"mcp","adapterId":"personal:directory"},"projectPath":home,"externalSessionId":"reader","memoryAccess":access()});
    assert!(
        call(&mut reader, "system.hello", hello)
            .await
            .get("result")
            .is_some()
    );
    // The Worker drains the queue in the background.
    wait_for_hits(&mut reader, &home, "retention", 4).await;
    wait_for_hits(&mut reader, &home, "windsock", 1).await;
    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn hook_does_not_report_capture_without_a_destination_scope() {
    let fixture = temporary_home();
    let home = fs::canonicalize(fixture.path()).unwrap();
    let id = register(&home, Host::ClaudeCode);
    enable_capture(&home, true);
    let worker = worker(&home).await;
    let output = hook(&home, &id, Some(&home), &raw_event("UserPromptSubmit")).await;
    assert_eq!(output, json!({}));
    assert_eq!(pending(&home), 0);
    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn hook_stays_quiet_without_starting_the_worker_where_capture_is_off() {
    let fixture = temporary_home();
    let home = fs::canonicalize(fixture.path()).unwrap();
    let id = register(&home, Host::ClaudeCode);
    enable_capture(&home, false);
    let output = hook(&home, &id, Some(&home), &raw_event("UserPromptSubmit")).await;
    assert_eq!(output, json!({}));
    assert!(!home.join(".memnive/run").exists());
    assert!(!home.join(".memnive/capture").exists());
}

#[tokio::test]
async fn serve_rejects_access_flags_without_reading_environment_or_starting_worker() {
    let home = temporary_home();
    for flag in [
        "--read-scopes=common",
        "--write-scopes=common",
        "--default-scope=common",
        "--capture-scope=common-log",
    ] {
        let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_memnive"));
        command
            .args(["serve", "--host", "claude-code", "--home"])
            .arg(home.path())
            .arg(flag)
            .current_dir(home.path())
            .env_clear()
            .env("HOME", home.path())
            .env("USERPROFILE", home.path())
            .stdin(Stdio::null())
            .kill_on_drop(true);
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt;
            command.env(
                "MEMNIVE_READ_SCOPES",
                std::ffi::OsString::from_vec(vec![0xff]),
            );
        }
        let output = tokio::time::timeout(Duration::from_secs(5), command.output())
            .await
            .unwrap()
            .unwrap();
        assert!(!output.status.success(), "{flag}");
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(
            error.contains("cannot be combined with access flags"),
            "{error}"
        );
        assert!(!home.path().join(".memnive").exists());
    }
}

pub(super) mod persona;
mod remote_persona;

#[tokio::test]
async fn data_home_rejects_foreign_hooks_and_routes_registered_events_to_the_data_directory() {
    let user = temporary_home();
    let data = temporary_home();
    let (home, target) = (user.path(), data.path());
    let root = target.join(".memnive");
    let inventory = root.join("integrations.v1.json");
    register(target, Host::ClaudeCode);
    let before = fs::read(&inventory).unwrap();
    let command = || {
        let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_memnive"));
        cmd.env_clear()
            .env("HOME", home)
            .env("USERPROFILE", home)
            .env("PATH", home.join("bin"))
            .current_dir(home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    };
    let install = async || {
        command()
            .args(["install", "--json", "--data-home"])
            .arg(target)
            .output()
            .await
            .unwrap()
    };
    let refused = install().await;
    assert_eq!(refused.status.code(), Some(78));
    assert!(String::from_utf8_lossy(&refused.stdout).contains("connect remove claude-code"));
    assert_eq!(fs::read(&inventory).unwrap(), before);
    assert!(!home.join(".memnive").exists());
    fs::remove_file(&inventory).unwrap();
    let installed = install().await;
    assert!(installed.status.success(), "{installed:?}");
    let id = register(home, Host::ClaudeCode);
    DirectoryStore::for_home(home)
        .unwrap()
        .upsert(None, home, true, &access())
        .unwrap();
    let worker = embedded_worker(home).await;
    create_common_scope(&worker).await;
    worker.shutdown().await.unwrap();
    let mut event = raw_event("UserPromptSubmit");
    event.as_object_mut().unwrap().remove("prompt_id");
    let mut hook = command();
    hook.args(["__hook", "--host", "claude-code", "--connection", &id])
        .env("CLAUDE_PROJECT_DIR", home);
    assert_eq!(hook_output(hook, &event).await, json!({}));
    assert!(root.join("capture/rejections.json").is_file());
    assert!(!home.join(".memnive/capture").exists());
}
