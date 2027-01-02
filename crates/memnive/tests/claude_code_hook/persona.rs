use super::*;
use memnive_core::{Cancel, Core};

pub(crate) fn select(home: &Path, id: Option<&str>) {
    memnive::host_setup::bootstrap(home).unwrap();
    let path = home.join(".memnive/config.json");
    let mut config: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    if let Some(id) = id {
        config["personaId"] = json!(id);
    } else {
        config.as_object_mut().unwrap().remove("personaId");
    }
    config["revision"] = json!(config["revision"].as_u64().unwrap() + 1);
    fs::write(path, config.to_string()).unwrap();
}

pub(crate) async fn create(worker: &Worker, name: &str) {
    create_named(worker, name, name).await;
}

async fn create_named(worker: &Worker, id: &str, name: &str) {
    let mut admin = worker.connect().await.unwrap();
    let hello =
        json!({"protocolVersion":1,"connectionKind":"global-admin","client":{"kind":"cli"}});
    call(&mut admin, "system.hello", hello).await;
    let seed =
        json!({"name":name,"profile":format!("星空の案内人 {name}"),"beliefs":["Always curious"]});
    let result = call(
        &mut admin,
        "admin.persona.create",
        json!({"personaId":id,"seedJson":seed.to_string(),"dryRun":false}),
    )
    .await;
    assert_eq!(result["result"]["ok"], true, "{result}");
}

fn event(kind: &str, turn: &str) -> Value {
    let mut event = raw_event(kind);
    event["prompt_id"] = json!(turn);
    event
}

fn previous_event(kind: &str) -> Value {
    let mut event = raw_event(kind);
    event["session_id"] = json!("previous-session");
    event
}

fn files(home: &Path) -> Vec<std::path::PathBuf> {
    fs::read_dir(home.join(".memnive/capture/persona/pending"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect()
}

#[cfg(unix)]
fn payload(path: &Path) -> Value {
    serde_json::from_slice::<Value>(&fs::read(path).unwrap()).unwrap()["payload"].clone()
}

fn db(home: &Path, name: &str) -> rusqlite::Connection {
    rusqlite::Connection::open(home.join(".memnive/personas").join(name).join("persona.db"))
        .unwrap()
}

pub(crate) fn traces(home: &Path, name: &str) -> i64 {
    db(home, name)
        .query_row("SELECT count(*) FROM experience_trace", [], |r| r.get(0))
        .unwrap()
}

pub(crate) fn supplied_turns(home: &Path, name: &str) -> i64 {
    db(home, name)
        .query_row(
            "SELECT count(*) FROM shared_turn WHERE context_supplied = 1",
            [],
            |r| r.get(0),
        )
        .unwrap()
}

pub(crate) fn originals(home: &Path, name: &str) -> Vec<memnive_core::ExportedMemory> {
    let paths = PlatformPaths::for_home(home).unwrap();
    let dir = paths.root.join("personas").join(name);
    let conversation = psynive_core::ScopePurpose::Conversation("memnive-user".into());
    let (scope, _) = psynive_core::SharedPersona::inspect_scope_bindings(&dir)
        .unwrap()
        .into_iter()
        .find(|(_, purpose)| *purpose == conversation)
        .expect("missing conversation scope");
    let core = Core::open(paths.database).unwrap();
    core.export_memories(scope, 10, None, &Cancel::new())
        .unwrap()
        .memories
}

#[cfg(unix)]
async fn query(worker: &Worker, project: &Path, key: &Value) -> Value {
    let mut peer = worker.connect().await.unwrap();
    let hello = json!({"protocolVersion":1,"connectionKind":"scoped","client":{"kind":"hook","adapterId":"personal:directory"},"projectPath":project,"externalSessionId":"claude-session","memoryAccess":MemoryAccess::default()});
    call(&mut peer, "system.hello", hello).await;
    let result = call(&mut peer, "persona.context", json!({"turnKey":key})).await;
    assert_eq!(result["result"]["ok"], true, "{result}");
    result["result"]["value"]["context"].clone()
}

// Keep the executable's on-demand launcher out of the controlled restart
// window. An unavailable endpoint must still leave a durable signed pair.
#[cfg(unix)]
pub(crate) fn block_endpoint(home: &Path) {
    let socket = PlatformPaths::for_home(home).unwrap().worker_endpoint;
    std::os::unix::fs::symlink(&socket, &socket).unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn duplicate_hooks_and_restart_repair_provenance_even_after_off() {
    let fixture = temporary_home();
    let home = fixture.path();
    let id = register(home, Host::ClaudeCode);
    let worker = embedded_worker(home).await;
    create(&worker, "mira").await;
    worker.shutdown().await.unwrap();
    let mut prompt = raw_event("UserPromptSubmit");
    assert_eq!(hook(home, &id, Some(home), &prompt).await, json!({}));
    assert_eq!(
        hook(home, &id, Some(home), &raw_event("Stop")).await,
        json!({})
    );
    assert!(!home.join(".memnive/capture/persona").exists());
    select(home, Some("mira"));
    db(home,"mira").execute_batch("CREATE TRIGGER interrupt_turn BEFORE INSERT ON recorded_input WHEN NEW.owner='persona' BEGIN SELECT RAISE(ABORT,'interrupted'); END;").unwrap();
    block_endpoint(home);
    let start = tokio::time::Instant::now();
    assert_eq!(hook(home, &id, Some(home), &prompt).await, json!({}));
    assert!(start.elapsed() < Duration::from_secs(1));
    let file = files(home).pop().unwrap();
    let first = payload(&file);
    prompt["prompt"] = json!("replacement prompt");
    hook(home, &id, Some(home), &prompt).await;
    assert_eq!(payload(&file), first);
    let worker = embedded_worker(home).await;
    let context = query(&worker, home, &first["key"]).await;
    assert!(context.as_str().unwrap().contains("星空の案内人 mira"));
    let mut stop = raw_event("Stop");
    hook(home, &id, Some(home), &stop).await;
    let interim = payload(&file);
    stop["last_assistant_message"] = json!("replacement answer");
    hook(home, &id, Some(home), &stop).await;
    let pair = payload(&file);
    assert_eq!(interim["started"], false);
    assert_eq!(interim["prompt"], pair["prompt"]);
    assert_eq!(pair["reply"]["text"], "replacement answer");
    assert_eq!(pair["prompt"], first["prompt"]);
    worker.shutdown().await.unwrap();

    embedded_worker(home).await.shutdown().await.unwrap();
    let before = originals(home, "mira");
    assert_eq!(before.len(), 2);
    for side in ["prompt", "reply"] {
        assert!(before.iter().any(|m| m.body == pair[side]["text"]
            && m.attributes.occurred_at == pair[side]["occurred_at"].as_i64()));
    }
    assert_eq!(traces(home, "mira"), 0);
    assert_eq!(payload(&file)["started"], true);
    select(home, None);
    db(home, "mira")
        .execute_batch("DROP TRIGGER interrupt_turn")
        .unwrap();
    embedded_worker(home).await.shutdown().await.unwrap();
    assert_eq!(originals(home, "mira"), before);
    assert_eq!(traces(home, "mira"), 1);
    assert!(files(home).is_empty());
    select(home, Some("mira"));
    for input in [prompt, stop] {
        hook(home, &id, Some(home), &input).await;
    }
    assert!(files(home).is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn forget_masks_and_configuration_changes_before_commit() {
    let fixture = temporary_home();
    let home = fixture.path();
    let id = register(home, Host::ClaudeCode);
    let worker = embedded_worker(home).await;
    create(&worker, "mira").await;
    select(home, Some("mira"));
    block_endpoint(home);
    let mut prompt = raw_event("UserPromptSubmit");
    prompt["prompt"] = json!("Authorization: Bearer synthetic-credential-123456789");
    hook(home, &id, Some(home), &prompt).await;
    let path = files(home).pop().unwrap();
    let text = fs::read_to_string(&path).unwrap();
    assert!(!text.contains("synthetic-credential"));
    assert!(text.contains("[REDACTED:"));
    let mut forget = raw_event("PostToolUse");
    forget["tool_name"] = json!("mcp__memnive__memory_forget");
    for input in [forget, raw_event("Stop"), prompt, raw_event("Stop")] {
        hook(home, &id, Some(home), &input).await;
        assert!(files(home).is_empty());
    }
    for (i, tool) in ["mcp__psynive__forget_search", "mcp__psynive__forget"]
        .iter()
        .enumerate()
    {
        let turn = format!("forgotten-{i}");
        let mut failed = event("PostToolUseFailure", &turn);
        failed["tool_name"] = json!(tool);
        for input in [
            event("UserPromptSubmit", &turn),
            event("Stop", &turn),
            failed,
        ] {
            hook(home, &id, Some(home), &input).await;
        }
        assert!(files(home).is_empty());
    }
    for kind in ["UserPromptSubmit", "Stop"] {
        hook(home, &id, Some(home), &event(kind, "second")).await;
    }
    assert_eq!(files(home).len(), 1);
    select(home, Some("yuki"));
    worker.shutdown().await.unwrap();
    embedded_worker(home).await.shutdown().await.unwrap();
    assert!(files(home).is_empty());
    assert_eq!(traces(home, "mira"), 1);
}

#[tokio::test]
async fn live_persona_only_then_work_capture_with_one_combined_nudge() {
    let fixture = temporary_home();
    let home = fixture.path();
    let id = register(home, Host::ClaudeCode);
    let worker = worker(home).await;
    create(&worker, "mira").await;
    create(&worker, "yuki").await;
    select(home, Some("mira"));
    let context = async |project: &Path, turn: &str| {
        let output = hook(home, &id, Some(project), &event("UserPromptSubmit", turn)).await;
        output["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let first = hook(home, &id, Some(home), &previous_event("UserPromptSubmit")).await;
    assert!(
        first["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .contains("星空の案内人 mira")
    );
    hook(home, &id, Some(home), &previous_event("Stop")).await;
    let other = home.join("other");
    fs::create_dir(&other).unwrap();
    for (index, (name, visible)) in [("mira", true), ("yuki", false)].into_iter().enumerate() {
        select(home, Some(name));
        let text = context(&other, &format!("other-{index}")).await;
        assert_eq!(text.contains("retention policy"), visible, "{text}");
        assert_eq!(text.contains("Claude synthetic assistant answer"), visible);
    }
    select(home, Some("mira"));
    create_common_scope(&worker).await;
    let store = DirectoryStore::for_home(home).unwrap();
    store
        .upsert(
            store.inventory().unwrap().revision.as_deref(),
            home,
            true,
            &access(),
        )
        .unwrap();
    for i in 1..=3 {
        let turn = format!("work-{i}");
        let output = with_stdin(
            hook_command(home, Host::ClaudeCode, &id, Some(home)),
            &serde_json::to_vec(&event("UserPromptSubmit", &turn)).unwrap(),
        )
        .await;
        assert!(output.status.success());
        let stdout: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert!(!stdout.to_string().contains("metrics"));
        let text = stdout["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap();
        assert!(text.contains("Respond as mira."));
        assert_eq!(text.contains("星空の案内人 mira"), i == 1);
        let nudge = memnive::hook::NUDGE_MESSAGE;
        assert_eq!(text.contains(nudge), i == 3);
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert_eq!(stderr.lines().count(), 1);
        for private in [
            "星空",
            "mira",
            "retention policy",
            "synthetic assistant",
            "Always curious",
        ] {
            assert!(!stderr.contains(private));
        }
        let (summary, metrics) = stderr.trim_end().split_once(" metrics=").unwrap();
        let metrics: Value = serde_json::from_str(metrics).unwrap();
        let nudge_units = if i == 3 {
            nudge.encode_utf16().count()
        } else {
            0
        };
        let context_units = text.encode_utf16().count() - if i == 3 { nudge_units + 2 } else { 0 };
        assert_eq!(
            summary,
            format!(
                "memnive hook output: jsonBytes={} nudgeUnits={nudge_units} contextUnits={context_units}",
                stdout.to_string().len()
            )
        );
        assert_eq!(metrics["totalUnits"], context_units);
        assert_eq!(metrics["nudgeReserved"], nudge.encode_utf16().count() + 2);
        assert_eq!(metrics["sections"]["fixed"]["beliefs"], usize::from(i == 1));
        assert_eq!(metrics["sections"]["beliefs"]["units"], 0);
        assert_eq!(metrics["sections"]["notes"]["units"], 0);
        hook(home, &id, Some(home), &event("Stop", &turn)).await;
    }
    let mut reader = worker.connect().await.unwrap();
    call(&mut reader,"system.hello",json!({"protocolVersion":1,"connectionKind":"scoped","client":{"kind":"cli","adapterId":"personal:directory"},"projectPath":home,"memoryAccess":access()})).await;
    wait_for_hits(&mut reader, home, "retention", 3).await;
    wait_for_hits(&mut reader, home, "synthetic", 3).await;
    drop(reader);
    worker.shutdown().await.unwrap();
    assert_eq!(traces(home, "mira"), 4);
    assert_eq!(supplied_turns(home, "mira"), 4);
    assert_eq!(traces(home, "yuki"), 0);
}

#[cfg(unix)]
#[tokio::test]
async fn seed_named_user_has_distinct_quoted_speakers() {
    let fixture = temporary_home();
    let home = fixture.path();
    let id = register(home, Host::ClaudeCode);
    let worker = embedded_worker(home).await;
    create_named(&worker, "mira", "User").await;
    select(home, Some("mira"));
    block_endpoint(home);
    for kind in ["UserPromptSubmit", "Stop"] {
        hook(home, &id, Some(home), &previous_event(kind)).await;
    }
    worker.shutdown().await.unwrap();
    let worker = embedded_worker(home).await;
    // Wait for startup recovery to remove the prior pair before selecting the
    // pending prompt.
    worker.status().await.unwrap();
    hook(home, &id, Some(home), &event("UserPromptSubmit", "next")).await;
    let key = &payload(&files(home).pop().unwrap())["key"];
    let reply = query(&worker, home, key).await;
    let context = reply.as_str().unwrap();
    assert!(context.starts_with("Respond as User."));
    assert!(!context.contains("memnive-user"));
    for (role, message) in [
        ("User", "retention policy"),
        (
            "Host (no persona context)",
            "Claude synthetic assistant answer",
        ),
    ] {
        assert!(
            context
                .split("\n\n")
                .any(|quote| quote.starts_with(&format!("{role} (")) && quote.contains(message)),
            "{context}"
        );
    }
    worker.shutdown().await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn embedded_context_is_scoped_to_the_binding_and_checks_it_again() {
    let fixture = temporary_home();
    let home = fixture.path();
    let id = register(home, Host::ClaudeCode);
    let worker = embedded_worker(home).await;
    create(&worker, "mira").await;
    create(&worker, "yuki").await;
    select(home, Some("mira"));
    block_endpoint(home);
    for kind in ["UserPromptSubmit", "Stop"] {
        hook(home, &id, Some(home), &previous_event(kind)).await;
    }
    worker.shutdown().await.unwrap();
    let worker = embedded_worker(home).await;
    // Wait for startup recovery to remove the prior pair before selecting the
    // pending prompt by persona. Both records can belong to Mira.
    worker.status().await.unwrap();
    let other = home.join("other");
    fs::create_dir(&other).unwrap();
    for (i, (name, visible)) in [("mira", true), ("yuki", false)].into_iter().enumerate() {
        select(home, Some(name));
        hook(
            home,
            &id,
            Some(&other),
            &event("UserPromptSubmit", &format!("turn-{i}")),
        )
        .await;
        let file = files(home)
            .into_iter()
            .find(|p| {
                let data = payload(p);
                data["binding"] == json!({"personaId":name})
            })
            .unwrap();
        let key = &payload(&file)["key"];
        assert!(query(&worker, home, key).await.is_null());
        let reply = query(&worker, &other, key).await;
        let context = reply.as_str().unwrap();
        assert!(context.contains(&format!("星空の案内人 {name}")));
        assert!(context.starts_with(&format!("Respond as {name}.")));
        assert!(!context.contains("memnive-user"));
        assert_eq!(context.contains("\n\nUser ("), visible);
        for text in ["retention policy", "Claude synthetic assistant answer"] {
            assert_eq!(context.contains(text), visible, "{context}");
        }
        select(home, Some(if visible { "yuki" } else { "mira" }));
        assert!(query(&worker, &other, key).await.is_null());
    }
    worker.shutdown().await.unwrap();
    assert_eq!(traces(home, "mira"), 1);
    assert_eq!(originals(home, "mira").len(), 2);
}

// Report an empty project grant. A missing Codex executable would instead
// exercise deferred work capture, which can wake the Worker independently.
fn mock_codex_settings(home: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let path = home.join("codex");
        fs::write(
            &path,
            r#"#!/bin/sh
read -r initialize
echo '{"id":1,"result":{}}'
read -r initialized
read -r config
echo '{"id":2,"result":{"config":{}}}'
read -r end
"#,
        )
        .unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    #[cfg(windows)]
    // cmd's SET /P can consume both back-to-back writes (initialized
    // and config/read). Queue the two fixed replies and drain until EOF.
    fs::write(
        home.join("codex.cmd"),
        r#"@echo off
echo {"id":1,"result":{}}
echo {"id":2,"result":{"config":{}}}
:drain
set /p "line="
if not errorlevel 1 goto drain
"#
        .replace('\n', "\r\n"),
    )
    .unwrap();
}

fn prompt_without_capture(home: &Path, host: Host) -> Value {
    match host {
        Host::ClaudeCode => raw_event("UserPromptSubmit"),
        Host::Gemini => json!({"hook_event_name":"BeforeAgent","cwd":home,"session_id":"session",
            "timestamp":"2026-12-23T00:00:00Z","prompt":"hello","transcript_path":home.join("chat.json")}),
        Host::Codex => {
            mock_codex_settings(home);
            let path = home.join("transcript.jsonl");
            fs::write(
                &path,
                r#"{"type":"session_meta","payload":{"source":"cli","originator":"Codex CLI"}}"#,
            )
            .unwrap();
            json!({"hook_event_name":"UserPromptSubmit","cwd":home,"session_id":"session",
                "turn_id":"turn","prompt":"hello","transcript_path":path})
        }
        Host::Agy => {
            let row = json!({"step_index":1,"type":"USER_INPUT","source":"USER_EXPLICIT","content":"hello"});
            fs::write(home.join("transcript_full.jsonl"), format!("{row}\n")).unwrap();
            json!({"hookEventName":"PreInvocation","conversationId":"session","rootConversationId":"session",
                "cwd":home,"transcriptPath":home.join("transcript.jsonl"),"invocationNum":0})
        }
    }
}

async fn run_prompt(home: &Path, host: Host, id: &str, input: &Value) -> Value {
    let mut command = hook_command(home, host, id, Some(home));
    #[cfg(windows)]
    command.env("SystemRoot", std::env::var_os("SystemRoot").unwrap());
    command
        .env("PATH", home)
        .env("NODE_ENV", "test")
        .env("MEMNIVE_INTERNAL_IDLE_TIMEOUT_MS", "500");
    hook_output(command, input).await
}

#[tokio::test]
async fn inactive_prompts_do_not_start_a_worker() {
    for host in [Host::ClaudeCode, Host::Codex, Host::Gemini, Host::Agy] {
        let fixture = temporary_home();
        let home = fixture.path();
        let id = register(home, host);
        let input = prompt_without_capture(home, host);
        let quiet = async || {
            assert_eq!(run_prompt(home, host, &id, &input).await, json!({}));
            for dir in ["run", "data", "capture/persona"] {
                assert!(!home.join(".memnive").join(dir).exists(), "{host:?}: {dir}");
            }
        };
        select(home, None);
        quiet().await;
        select(home, Some("mira"));
        if host == Host::Codex {
            let transcript = home.join("transcript.jsonl");
            let direct = fs::read(&transcript).unwrap();
            fs::write(
                &transcript,
                r#"{"type":"session_meta","payload":{"source":"cli","originator":"Claude Code"}}"#,
            )
            .unwrap();
            quiet().await;
            fs::write(transcript, direct).unwrap();
        }
        DirectoryStore::for_home(home)
            .unwrap()
            .upsert(None, home, false, &MemoryAccess::default())
            .unwrap();
        quiet().await;
    }
}

#[tokio::test]
async fn first_prompt_starts_a_worker_without_capture() {
    let mut missing = Vec::new();
    for host in [Host::ClaudeCode, Host::Codex, Host::Gemini, Host::Agy] {
        let fixture = temporary_home();
        let home = fixture.path();
        let id = register(home, host);
        let worker = embedded_worker(home).await;
        create(&worker, "mira").await;
        select(home, Some("mira"));
        worker.shutdown().await.unwrap();

        // Only a new Worker taking ownership can recreate the run directory.
        let run = home.join(".memnive/run");
        fs::rename(&run, home.join("run")).unwrap();
        let input = prompt_without_capture(home, host);
        let output = run_prompt(home, host, &id, &input).await;
        assert!(run.exists(), "{host:?} did not start a Worker");
        let text = if host == Host::Agy {
            &output["injectSteps"][0]["systemMessage"]["systemMessage"]
        } else {
            &output["hookSpecificOutput"]["additionalContext"]
        };
        if !text
            .as_str()
            .is_some_and(|s| s.contains("星空の案内人 mira"))
        {
            missing.push((host, output));
        }
        assert_eq!(pending(home), 0);
        let paths = PlatformPaths::for_home(home).unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while WorkerLease::acquire(&paths).is_err() {
            assert!(tokio::time::Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
    assert!(missing.is_empty(), "Missing persona context: {missing:?}");
}

async fn expect_empty_prompt_within_deadline(home: &Path, response: impl Future<Output = Value>) {
    // Start timing at staging to exclude the OS loading the CLI.
    let deadline = async {
        let pending = home.join(".memnive/capture/persona/pending");
        while !pending.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // Allow for scheduling and flushing the response after the 1,250 ms timeout.
        tokio::time::sleep(Duration::from_millis(1_650)).await;
    };
    tokio::select! {
        output = response => assert_eq!(output, json!({})),
        _ = deadline => panic!("Hook did not return after the persona context timeout"),
        _ = tokio::time::sleep(Duration::from_secs(15)) => panic!("Hook never staged the prompt"),
    }
}

#[cfg(unix)]
#[tokio::test]
async fn failed_worker_start_returns_an_empty_prompt_response_within_the_deadline() {
    let fixture = temporary_home();
    let home = fixture.path();
    let id = register(home, Host::ClaudeCode);
    select(home, Some("mira"));
    // A directory in place of the lock prevents the launched Worker from starting.
    let paths = PlatformPaths::for_home(home).unwrap();
    drop(WorkerLease::acquire(&paths).unwrap());
    fs::create_dir(&paths.worker_lock).unwrap();
    let prompt = raw_event("UserPromptSubmit");
    expect_empty_prompt_within_deadline(home, hook(home, &id, Some(home), &prompt)).await;
    let file = files(home).pop().unwrap();
    assert_eq!(payload(&file)["context_supplied"], false);
}

#[tokio::test]
async fn stop_wakes_an_idle_worker_without_capture() {
    let fixture = temporary_home();
    let home = fixture.path();
    let id = register(home, Host::ClaudeCode);
    let worker = embedded_worker(home).await;
    create(&worker, "mira").await;
    select(home, Some("mira"));
    worker.shutdown().await.unwrap();
    // Stage the prompt without contacting a Worker so only Stop can wake it.
    let prompt = raw_event("UserPromptSubmit");
    let event = memnive::claude_code_hook::normalize(&prompt, home.to_str())
        .unwrap()
        .unwrap();
    let store = Store::for_home(home).unwrap();
    assert!(matches!(
        store.stage_persona(&event).unwrap(),
        memnive::capture::persona::Action::Context(_)
    ));
    let mut command = hook_command(home, Host::ClaudeCode, &id, Some(home));
    command
        .env("NODE_ENV", "test")
        .env("MEMNIVE_INTERNAL_IDLE_TIMEOUT_MS", "0");
    assert_eq!(hook_output(command, &raw_event("Stop")).await, json!({}));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let paths = PlatformPaths::for_home(home).unwrap();
    loop {
        if files(home).is_empty()
            && let Ok(_lease) = WorkerLease::acquire(&paths)
        {
            assert_eq!(traces(home, "mira"), 1);
            assert_eq!(originals(home, "mira").len(), 2);
            break;
        }
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn timed_out_prompt_stays_unsupplied_after_a_successful_retry() {
    let fixture = temporary_home();
    let home = fixture.path();
    let id = register(home, Host::ClaudeCode);
    let worker = embedded_worker(home).await;
    create(&worker, "mira").await;
    select(home, Some("mira"));
    worker.shutdown().await.unwrap();
    let paths = PlatformPaths::for_home(home).unwrap();
    let lease = Arc::new(WorkerLease::acquire(&paths).unwrap());
    let mut listener = LocalListener::bind(lease).await.unwrap();
    let prompt = raw_event("UserPromptSubmit");
    let pending = async {
        let (output, unanswered) =
            tokio::join!(hook(home, &id, Some(home), &prompt), listener.accept());
        unanswered.unwrap();
        output
    };
    expect_empty_prompt_within_deadline(home, pending).await;
    assert_eq!(files(home).len(), 1);
    drop(listener);
    let mut worker = embedded_worker(home).await;
    worker.listen().await.unwrap();
    let retry = hook(home, &id, Some(home), &prompt).await;
    assert!(
        retry["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .contains("星空の案内人 mira")
    );
    hook(home, &id, Some(home), &raw_event("Stop")).await;
    worker.shutdown().await.unwrap();
    assert_eq!(traces(home, "mira"), 1);
    assert_eq!(supplied_turns(home, "mira"), 0);
}

#[cfg(unix)]
#[tokio::test]
async fn transient_settings_failure_and_broken_persona_leave_other_deliveries_intact() {
    let fixture = temporary_home();
    let home = fixture.path();
    let id = register(home, Host::ClaudeCode);
    let worker = embedded_worker(home).await;
    create_common_scope(&worker).await;
    enable_capture(home, true);
    create(&worker, "mira").await;
    create(&worker, "yuki").await;
    worker.shutdown().await.unwrap();
    block_endpoint(home);
    let other = home.join("other");
    fs::create_dir(&other).unwrap();
    for (i, project) in [home, other.as_path(), home].into_iter().enumerate() {
        select(home, Some(if i == 1 { "yuki" } else { "mira" }));
        let turn = format!("turn-{i}");
        let mut prompt = event("UserPromptSubmit", &turn);
        prompt["prompt"] = json!(format!("retention question {i}"));
        let output = hook(home, &id, Some(project), &prompt).await;
        if i == 2 {
            assert_eq!(
                output["hookSpecificOutput"]["additionalContext"],
                memnive::hook::NUDGE_MESSAGE
            );
        } else {
            assert_eq!(output, json!({}));
        }
        let mut stop = event("Stop", &turn);
        stop["last_assistant_message"] = json!(format!("windsock answer {i}"));
        hook(home, &id, Some(project), &stop).await;
    }
    assert_eq!(files(home).len(), 3);
    let settings = home.join(".memnive/directories.v1.json");
    let saved = fs::read(&settings).unwrap();
    fs::write(&settings, b"{").unwrap();
    embedded_worker(home).await.shutdown().await.unwrap();
    assert_eq!(files(home).len(), 3);
    assert_eq!(traces(home, "mira"), 0);
    fs::write(&settings, saved).unwrap();
    let broken = home.join(".memnive/personas/mira");
    fs::rename(&broken, home.join("offline")).unwrap();
    let worker = embedded_worker(home).await;
    let mut reader = worker.connect().await.unwrap();
    call(&mut reader,"system.hello",json!({"protocolVersion":1,"connectionKind":"scoped","client":{"kind":"mcp","adapterId":"personal:directory"},"projectPath":home,"externalSessionId":"reader","memoryAccess":access()})).await;
    wait_for_hits(&mut reader, home, "retention", 3).await;
    wait_for_hits(&mut reader, home, "windsock", 3).await;
    drop(reader);
    worker.shutdown().await.unwrap();
    assert_eq!(traces(home, "yuki"), 1);
    let logs = fs::read_to_string(home.join(".memnive/logs/worker.v1.jsonl")).unwrap();
    assert!(
        logs.lines()
            .any(|line| line.contains("PERSONA_DELIVERY_FAILED") && line.contains("NOT_FOUND"))
    );
    assert!(!logs.contains("retention question"));
    assert_eq!(files(home).len(), 2);
    fs::rename(home.join("offline"), &broken).unwrap();
    embedded_worker(home).await.shutdown().await.unwrap();
    assert!(files(home).is_empty());
    assert_eq!(traces(home, "mira"), 2);
}

#[cfg(unix)]
#[tokio::test]
async fn rejects_invalid_bodies_and_ignores_untrusted_or_excluded_inputs() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = temporary_home();
    let home = fixture.path();
    let id = register(home, Host::ClaudeCode);
    let worker = embedded_worker(home).await;
    create(&worker, "mira").await;
    select(home, Some("mira"));
    worker.shutdown().await.unwrap();
    block_endpoint(home);
    let paths = PlatformPaths::for_home(home).unwrap();
    let registration = Uuid::now_v7();
    let upstream: memnive::WorkerSettings = serde_json::from_value(json!({
        "schemaVersion":1,"offline":false,
        "upstream":{"host":"localhost","port":1,"registrationId":registration,"token":"a".repeat(64)}
    })).unwrap();
    memnive::WorkerSettings::replace(&paths, Some(&upstream)).unwrap();
    hook(home, &id, Some(home), &raw_event("UserPromptSubmit")).await;
    assert!(
        !paths
            .root
            .join(format!("capture-{registration}/persona"))
            .exists()
    );
    memnive::WorkerSettings::replace(&paths, None).unwrap();
    for extra in [
        json!({"agent_id":"other"}),
        json!({"prompt":"<task-notification>done</task-notification>"}),
    ] {
        let mut prompt = raw_event("UserPromptSubmit");
        prompt
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        hook(home, &id, Some(home), &prompt).await;
    }
    let queue = home.join(".memnive/capture/persona");
    assert!(!queue.exists());
    let server = memnive::WorkerSettings::serve(12345).unwrap();
    memnive::WorkerSettings::replace(&paths, Some(&server)).unwrap();
    for (turn, body) in [
        ("empty", String::new()),
        ("too_large", "a ".repeat(524_289)),
    ] {
        hook(home, &id, Some(home), &event("UserPromptSubmit", turn)).await;
        let mut stop = event("Stop", turn);
        stop["last_assistant_message"] = json!(body);
        hook(home, &id, Some(home), &stop).await;
        assert!(files(home).is_empty());
        assert!(
            fs::read_dir(queue.join("receipts"))
                .unwrap()
                .any(|entry| payload(&entry.unwrap().path())["outcome"] == turn)
        );
    }
    for kind in ["UserPromptSubmit", "Stop"] {
        hook(home, &id, Some(home), &raw_event(kind)).await;
    }
    memnive::WorkerSettings::replace(&paths, None).unwrap();
    let file = files(home).pop().unwrap();
    for path in [&file, file.parent().unwrap(), &queue] {
        assert_eq!(fs::metadata(path).unwrap().permissions().mode() & 0o077, 0);
    }
    let mut record: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    record["payload"]["prompt"]["text"] = json!("forged");
    fs::write(&file, serde_json::to_vec(&record).unwrap()).unwrap();
    embedded_worker(home).await.shutdown().await.unwrap();
    assert_eq!(traces(home, "mira"), 0);
}

#[cfg(unix)]
#[tokio::test]
async fn committed_pair_replays_after_receipt_write_failure_without_duplicate_traces() {
    let fixture = temporary_home();
    let home = fixture.path();
    let id = register(home, Host::ClaudeCode);
    let worker = embedded_worker(home).await;
    create(&worker, "mira").await;
    select(home, Some("mira"));
    worker.shutdown().await.unwrap();
    block_endpoint(home);
    for kind in ["UserPromptSubmit", "Stop"] {
        hook(home, &id, Some(home), &raw_event(kind)).await;
    }
    let receipts = home.join(".memnive/capture/persona/receipts");
    let path = files(home).pop().unwrap();
    // Reading a receipt sees a missing parent. Creating it after commit fails.
    std::os::unix::fs::symlink(home.join("missing"), &receipts).unwrap();
    embedded_worker(home).await.shutdown().await.unwrap();
    assert_eq!(traces(home, "mira"), 1);
    assert!(path.is_file());
    let saved = originals(home, "mira");
    fs::remove_file(&receipts).unwrap();
    embedded_worker(home).await.shutdown().await.unwrap();
    assert!(files(home).is_empty());
    assert_eq!(traces(home, "mira"), 1);
    assert_eq!(originals(home, "mira"), saved);
}

pub(super) fn serve_command(
    home: &Path,
    args: &[&str],
    env: Option<&str>,
) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_memnive"));
    command
        .arg("serve")
        .args(args)
        .arg("--home")
        .arg(home)
        .env_clear()
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("CLAUDE_PROJECT_DIR", home)
        .current_dir(home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.env("SystemRoot", std::env::var_os("SystemRoot").unwrap());
    if let Some(id) = env {
        command
            .env("MEMNIVE_PERSONA", id)
            .env("MEMNIVE_MCP_HOST", "codex");
    }
    command
}

async fn stdio_tool(
    home: &Path,
    args: &[&str],
    env: Option<&str>,
    name: &str,
    arguments: Value,
) -> String {
    let requests = [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
            "protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"test","version":"1"}
        }}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":name,"arguments":arguments}}),
    ];
    use tokio::io::{AsyncBufReadExt, BufReader};
    let response: Value = tokio::time::timeout(Duration::from_secs(15), async {
        let mut child = serve_command(home, args, env).spawn().unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut reply = Value::Null;
        for request in requests {
            stdin
                .write_all(format!("{request}\n").as_bytes())
                .await
                .unwrap();
            if request.get("id").is_some() {
                let Some(line) = lines.next_line().await.unwrap() else {
                    drop(stdin);
                    let output = child.wait_with_output().await.unwrap();
                    panic!(
                        "serve {args:?} exited before replying to {request}: {}\n{}",
                        output.status,
                        String::from_utf8_lossy(&output.stderr)
                    );
                };
                reply = serde_json::from_str(&line).unwrap();
                assert_eq!(reply["id"], request["id"], "{reply}");
            }
        }
        drop(stdin);
        assert!(child.wait().await.unwrap().success());
        reply
    })
    .await
    .unwrap();
    assert_ne!(response["result"]["isError"], true, "{response}");
    response["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .to_owned()
}

pub(super) async fn stdio_session(home: &Path, args: &[&str], env: Option<&str>) -> String {
    stdio_tool(home, args, env, "memory_read", json!({"action":"session"})).await
}

pub(super) fn scope_before<'a>(text: &'a str, label: &str) -> &'a str {
    text.split_once(label)
        .unwrap_or_else(|| panic!("{text}"))
        .0
        .rsplit_once('`')
        .unwrap()
        .1
}

#[tokio::test]
async fn persona_stdio_profiles_are_independent_and_cli_overrides_environment() {
    let fixture = temporary_home();
    let home = fixture.path();
    let worker = worker(home).await;
    for id in ["mira", "yuki", "sora"] {
        create(&worker, id).await;
    }
    select(home, Some("mira"));
    let (default, claude, codex, disabled) = tokio::join!(
        stdio_session(home, &["--host", "gemini"], None),
        stdio_session(
            home,
            &["--host", "claude-code", "--persona", "yuki"],
            Some("sora")
        ),
        stdio_session(home, &[], Some("sora")),
        stdio_session(home, &["--no-persona"], Some("sora")),
    );
    let mut notes = std::collections::BTreeSet::new();
    for (id, text) in [("mira", default), ("yuki", claude), ("sora", codex)] {
        let explicit = stdio_session(home, &["--persona", id], None).await;
        assert_eq!(text, explicit);
        assert!(notes.insert(scope_before(&text, "` (persona notes)").to_owned()));
    }
    assert!(!disabled.contains("(persona notes)"));
    assert_eq!(disabled, stdio_session(home, &[], Some("")).await);
    assert_eq!(disabled, stdio_session(home, &[], None).await);
    for args in [
        &["--persona", "missing"][..],
        &["--persona", "mira", "--admin"],
        &["--persona", "mira", "--no-persona"],
    ] {
        let output = with_stdin(serve_command(home, args, None), b"").await;
        assert!(!output.status.success(), "{args:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(if args.len() == 2 {
                "NOT_FOUND"
            } else {
                "--persona"
            })
        );
    }
    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn persona_explicit_hook_without_default_keeps_context_notes_and_conversation_together() {
    let fixture = temporary_home();
    let home = fixture.path();
    let id = register(home, Host::ClaudeCode);
    let worker = worker(home).await;
    create(&worker, "yuki").await;
    let run = async |event: Value| {
        let mut command = hook_command(home, Host::ClaudeCode, &id, Some(home));
        command
            .args(["--persona", "yuki"])
            .env("MEMNIVE_PERSONA", "missing");
        hook_output(command, &event).await
    };
    let mut forget = event("PostToolUse", "forgotten");
    forget["tool_name"] = json!("mcp__memnive__memory_forget");
    run(forget).await;
    assert_eq!(
        fs::read_dir(home.join(".memnive/capture/persona/forgotten"))
            .unwrap()
            .count(),
        1
    );
    assert_eq!(run(event("UserPromptSubmit", "forgotten")).await, json!({}));
    let prompt = run(raw_event("UserPromptSubmit")).await;
    assert!(prompt.to_string().contains("星空の案内人 yuki"), "{prompt}");
    assert_eq!(files(home).len(), 1);
    let mut stop = hook_command(home, Host::ClaudeCode, &id, Some(home));
    stop.env("MEMNIVE_PERSONA", "yuki");
    hook_output(stop, &raw_event("Stop")).await;
    let args = ["--persona", "yuki"];
    let text = stdio_session(home, &args, None).await;
    let notes = scope_before(&text, "` (persona notes)");
    let conversation = scope_before(&text, "` (persona conversation");
    stdio_tool(
        home,
        &args,
        None,
        "memory_write",
        json!({"action":"remember","scope":notes,"content":"Orchid preference"}),
    )
    .await;
    for (scope, word, body) in [
        (notes, "Orchid", "Orchid preference"),
        (
            conversation,
            "synthetic",
            "Claude synthetic assistant answer",
        ),
    ] {
        let read = stdio_tool(
            home,
            &args,
            None,
            "memory_read",
            json!({"action":"find","scopes":[scope],"words":word}),
        )
        .await;
        assert!(read.contains(body), "{read}");
    }
    assert!(
        !stdio_session(home, &["--host", "gemini"], None)
            .await
            .contains("(persona notes)")
    );
    worker.shutdown().await.unwrap();
    assert_eq!(supplied_turns(home, "yuki"), 1);
}

#[tokio::test]
async fn persona_hook_rejects_missing_or_unfinished_and_honors_disabled_directories() {
    let fixture = temporary_home();
    let home = fixture.path();
    let id = register(home, Host::ClaudeCode);
    let worker = embedded_worker(home).await;
    create(&worker, "mira").await;
    create(&worker, "unfinished").await;
    select(home, Some("mira"));
    let file = home.join(".memnive/personas/unfinished/creation.v1.json");
    let mut state: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    state["complete"] = json!(false);
    fs::write(file, state.to_string()).unwrap();
    for persona in ["missing", "unfinished"] {
        let mut command = hook_command(home, Host::ClaudeCode, &id, Some(home));
        command.args(["--persona", persona]);
        let output = with_stdin(
            command,
            raw_event("UserPromptSubmit").to_string().as_bytes(),
        )
        .await;
        assert_eq!(
            serde_json::from_slice::<Value>(&output.stdout).unwrap(),
            json!({})
        );
        assert!(String::from_utf8_lossy(&output.stderr).contains("unavailable or incomplete"));
    }
    let mut command = hook_command(home, Host::ClaudeCode, &id, Some(home));
    command.arg("--no-persona").env("MEMNIVE_PERSONA", "mira");
    assert_eq!(
        hook_output(command, &raw_event("UserPromptSubmit")).await,
        json!({})
    );
    DirectoryStore::for_home(home)
        .unwrap()
        .upsert(None, home, false, &MemoryAccess::default())
        .unwrap();
    let mut command = hook_command(home, Host::ClaudeCode, &id, Some(home));
    command.env("MEMNIVE_PERSONA", "mira");
    assert_eq!(
        hook_output(command, &raw_event("UserPromptSubmit")).await,
        json!({})
    );
    assert!(!home.join(".memnive/capture/persona/pending").exists());
    worker.shutdown().await.unwrap();
    assert_eq!(traces(home, "mira"), 0);
}

#[cfg(feature = "mcp-http")]
#[tokio::test]
async fn persona_http_rejects_missing_and_unfinished_before_listening() {
    let fixture = temporary_home();
    let home = fixture.path();
    let worker = worker(home).await;
    create(&worker, "unfinished").await;
    let file = home.join(".memnive/personas/unfinished/creation.v1.json");
    let mut state: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    state["complete"] = json!(false);
    fs::write(file, state.to_string()).unwrap();
    for (args, env) in [
        (&["--http", "--port", "0", "--persona", "missing"][..], None),
        (&["--http", "--port", "0"][..], Some("unfinished")),
    ] {
        let output = with_stdin(serve_command(home, args, env), b"").await;
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(
            !output.status.success() && error.contains("NOT_FOUND"),
            "{error}"
        );
        assert!(!error.contains("MCP listening") && !home.join(".memnive/mcp.token").exists());
    }
    worker.shutdown().await.unwrap();
}

async fn cli_help(path: &[&str]) -> String {
    let output = tokio::process::Command::new(env!("CARGO_BIN_EXE_memnive"))
        .arg("help")
        .args(path)
        .output()
        .await
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

#[tokio::test]
async fn stdio_help_matches_cli_without_grants_and_with_a_persona() {
    let home = temporary_home();
    let worker = worker(home.path()).await;
    create(&worker, "mira").await;
    for (args, path) in [
        (&["--no-persona"][..], &[][..]),
        (&["--persona", "mira"], &["persona", "use"]),
        (&["--no-persona"], &["serve"]),
        (&["--no-persona"], &["completion"]),
    ] {
        let mut input = json!({"action":"help"});
        if !path.is_empty() {
            input["command"] = json!(path);
        }
        let text = stdio_tool(home.path(), args, None, "memory_read", input).await;
        assert_eq!(text, cli_help(path).await);
    }
    worker.shutdown().await.unwrap();
}

#[cfg(feature = "mcp-http")]
#[tokio::test]
async fn read_only_http_help_matches_cli_without_grants() {
    use tokio::io::{AsyncBufReadExt, BufReader};
    let home = temporary_home();
    let worker = worker(home.path()).await;
    let mut child = serve_command(home.path(), &["--http", "--port", "0", "--read-only"], None)
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
    let line = tokio::time::timeout(Duration::from_secs(15), lines.next_line())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let url = line
        .strip_prefix("MCP listening on ")
        .unwrap_or_else(|| panic!("{line}"));
    let token = fs::read_to_string(home.path().join(".memnive/mcp.token")).unwrap();
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    let post = |body: Value| {
        client
            .post(url)
            .bearer_auth(token.trim())
            .header("content-type", "application/json")
            .body(body.to_string())
    };
    let init = post(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
        "protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"test","version":"1"}
    }})).send().await.unwrap().error_for_status().unwrap();
    let session = init.headers()["mcp-session-id"].clone();
    assert!(init.text().await.unwrap().contains("memory_read help"));
    post(json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
        .header("mcp-session-id", session.clone())
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let result = post(
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{
            "name":"memory_read","arguments":{"action":"help","command":["init"]}
        }}),
    )
    .header("mcp-session-id", session)
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
    let reply: Value = serde_json::from_str(&result.text().await.unwrap()).unwrap();
    assert_eq!(
        reply["result"]["content"][0]["text"],
        cli_help(&["init"]).await
    );
    child.kill().await.unwrap();
    worker.shutdown().await.unwrap();
}
