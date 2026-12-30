//! Exercise the installed Hook command with two isolated homes and a real relay.
use super::*;
use memnive::WorkerSettings;

async fn admin(server: &Worker) -> WorkerConnection {
    let mut peer = server.connect().await.unwrap();
    let hello =
        json!({"protocolVersion":1,"connectionKind":"global-admin","client":{"kind":"cli"}});
    call(&mut peer, "system.hello", hello).await;
    peer
}

async fn unselected_server(home: &Path) -> (Worker, u16) {
    let port = std::net::TcpListener::bind(("127.0.0.1", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    memnive::host_setup::bootstrap(home).unwrap();
    let paths = PlatformPaths::for_home(home).unwrap();
    WorkerSettings::replace(&paths, Some(&WorkerSettings::serve(port).unwrap())).unwrap();
    let server = embedded_worker(home).await;
    persona::create(&server, "mira").await;
    (server, port)
}

async fn serve(home: &Path) -> (Worker, u16) {
    let (server, port) = unselected_server(home).await;
    {
        let mut peer = admin(&server).await;
        let inventory = call(&mut peer, "admin.persona.inventory", json!({})).await;
        let result = call(
            &mut peer,
            "admin.persona.select",
            json!({
                "personaId":"mira", "dryRun":false,
                "expectedConfigRevision":inventory["result"]["value"]["configRevision"]
            }),
        )
        .await;
        assert_eq!(result["result"]["ok"], true, "{result}");
    }
    (server, port)
}

async fn online(home: &Path, old: &WorkerSettings) -> WorkerSettings {
    let next = old
        .online(&PlatformPaths::for_home(home).unwrap())
        .await
        .unwrap();
    switch(home, old, &next);
    next
}

fn switch(home: &Path, old: &WorkerSettings, next: &WorkerSettings) {
    let store = Store::for_home(home).unwrap();
    store
        .change_destination(old, Some(next), &store.prepare_switch().unwrap(), false)
        .unwrap();
}

async fn join(home: &Path, server: &Worker, port: u16) -> WorkerSettings {
    memnive::host_setup::bootstrap(home).unwrap();
    let paths = PlatformPaths::for_home(home).unwrap();
    let issued = call(&mut admin(server).await, "admin.remote.code", json!({})).await;
    let code = issued["result"]["value"]["code"].as_str().unwrap();
    let old = WorkerSettings::join(&paths, "127.0.0.1".into(), port, code.into())
        .await
        .unwrap();
    WorkerSettings::replace(&paths, Some(&old)).unwrap();
    online(home, &old).await
}

async fn submit(home: &Path, host: Host, id: &str, turn: &str, stop: bool) -> Value {
    let name = if stop { "Stop" } else { "UserPromptSubmit" };
    let input = match host {
        Host::ClaudeCode => {
            let mut event = raw_event(name);
            event["prompt_id"] = json!(turn);
            event["prompt"] = json!(format!("retention policy {turn}"));
            event
        }
        Host::Codex => {
            let path = home.join("transcript.jsonl");
            fs::write(
                &path,
                r#"{"type":"session_meta","payload":{"source":"cli","originator":"codex-tui"}}"#,
            )
            .unwrap();
            json!({"session_id":"chat","cwd":home,"transcript_path":path,"turn_id":turn,
                "hook_event_name":name,"prompt":"question","last_assistant_message":"answer"})
        }
        Host::Gemini => {
            json!({"session_id":"chat","cwd":home,"transcript_path":home.join("missing.json"),
            "hook_event_name":if stop {"AfterAgent"} else {"BeforeAgent"},"timestamp":"2026-12-23T00:00:00Z",
            "prompt":"question","prompt_response":"answer","stop_hook_active":false})
        }
        Host::Agy => {
            let question = json!({"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"<USER_REQUEST> question </USER_REQUEST>"});
            let answer = json!({"step_index":1,"type":"PLANNER_RESPONSE","content":"answer"});
            let transcript = if stop {
                format!("{question}\n{answer}\n")
            } else {
                format!("{question}\n")
            };
            fs::write(home.join("transcript_full.jsonl"), transcript).unwrap();
            json!({"hookEventName":if stop {"Stop"} else {"PreInvocation"},"conversationId":"chat",
                "rootConversationId":"chat","cwd":home,"transcriptPath":home.join("transcript.jsonl"),"invocationNum":0})
        }
    };
    hook_output(hook_command(home, host, id, Some(home)), &input).await
}

async fn finish_agy_second_turn(home: &Path, id: &str) {
    let path = home.join("transcript_full.jsonl");
    let mut transcript = fs::read_to_string(&path).unwrap();
    transcript.push_str(
        r#"{"step_index":2,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"<USER_REQUEST> next question </USER_REQUEST>"}
"#,
    );
    fs::write(path, transcript).unwrap();

    for event in ["PreInvocation", "Stop"] {
        let input = json!({"hookEventName":event,"conversationId":"chat",
            "rootConversationId":"chat","cwd":home,"transcriptPath":home.join("transcript.jsonl"),"invocationNum":0});
        let response = hook_output(hook_command(home, Host::Agy, id, Some(home)), &input).await;
        if event == "Stop" {
            assert_eq!(response, json!({}));
        }
    }
}

async fn delivered(terminal: &Path, destination: &Path, name: &str, count: i64) {
    let store = Store::for_home(terminal).unwrap();
    tokio::time::timeout(Duration::from_secs(15), async {
        while !store.pending().unwrap().empty()
            || persona::supplied_turns(destination, name) < count
        {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(persona::supplied_turns(destination, name), count);
    assert_eq!(persona::traces(destination, name), count);
}

#[tokio::test]
async fn all_four_hook_commands_receive_and_save_one_server_turn_each() {
    let a = temporary_home();
    let (server, port) = serve(a.path()).await;
    for (index, host) in [Host::ClaudeCode, Host::Codex, Host::Agy, Host::Gemini]
        .into_iter()
        .enumerate()
    {
        let b = temporary_home();
        let home = fs::canonicalize(b.path()).unwrap();
        let id = register(&home, host);
        join(&home, &server, port).await;
        let terminal = worker(&home).await;
        let response = submit(&home, host, &id, "first", false).await;
        let text = if host == Host::Agy {
            &response["injectSteps"][0]["systemMessage"]["systemMessage"]
        } else {
            &response["hookSpecificOutput"]["additionalContext"]
        };
        assert!(
            text.as_str()
                .is_some_and(|t| t.contains("星空の案内人 mira")),
            "{host:?} {response}"
        );
        assert_eq!(submit(&home, host, &id, "first", true).await, json!({}));
        if host == Host::Agy {
            finish_agy_second_turn(&home, &id).await;
        }
        delivered(&home, a.path(), "mira", index as i64 + 1).await;
        terminal.shutdown().await.unwrap();
    }
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn disconnected_hook_preserves_confirmed_turn_and_still_captures_new_work() {
    let a = temporary_home();
    let (server, port) = serve(a.path()).await;
    create_common_scope(&server).await;
    let b = temporary_home();
    let home = fs::canonicalize(b.path()).unwrap();
    let host = Host::ClaudeCode;
    let id = register(&home, host);
    enable_capture(&home, true);
    join(&home, &server, port).await;
    let terminal = worker(&home).await;
    let send = async |turn: &str, stop| submit(&home, host, &id, turn, stop).await;
    assert!(
        send("connected", false)
            .await
            .to_string()
            .contains("星空の案内人 mira")
    );
    server.shutdown().await.unwrap();
    send("connected", true).await;
    assert_eq!(send("unreachable", false).await, json!({}));
    send("unreachable", true).await;
    let server = embedded_worker(a.path()).await;
    delivered(&home, a.path(), "mira", 1).await;
    let mut reader = server.connect().await.unwrap();
    let hello = json!({"protocolVersion":1,"connectionKind":"scoped","client":{"kind":"mcp","adapterId":"personal:directory"},"projectPath":a.path(),"externalSessionId":"reader","memoryAccess":access()});
    call(&mut reader, "system.hello", hello).await;
    wait_for_hits(&mut reader, &home, "unreachable", 1).await;
    drop(reader);
    terminal.shutdown().await.unwrap();
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn explicit_offline_ends_an_open_turn_and_keeps_completed_pairs_at_origin() {
    let a = temporary_home();
    let (server, port) = serve(a.path()).await;
    let b = temporary_home();
    let home = fs::canonicalize(b.path()).unwrap();
    let host = Host::ClaudeCode;
    let id = register(&home, host);
    let local = embedded_worker(&home).await;
    persona::create(&local, "local").await;
    persona::select(&home, Some("local"));
    local.shutdown().await.unwrap();
    let settings = join(&home, &server, port).await;
    let terminal = worker(&home).await;
    let send = async |turn: &str, stop| submit(&home, host, &id, turn, stop).await;
    for turn in ["completed", "open"] {
        let response = send(turn, false).await.to_string();
        assert!(response.contains("Respond as mira."));
        assert!(response.contains("星空の案内人 mira"));
    }
    server.shutdown().await.unwrap();
    send("completed", true).await;
    terminal.shutdown().await.unwrap();
    assert_eq!(
        Store::for_home(&home).unwrap().pending().unwrap().captures,
        1
    );
    let offline = settings.offline();
    switch(&home, &settings, &offline);
    let local = worker(&home).await;
    assert_eq!(send("open", false).await, json!({}));
    send("open", true).await;
    assert!(
        send("standalone", false)
            .await
            .to_string()
            .contains("星空の案内人 local")
    );
    send("standalone", true).await;
    delivered(&home, &home, "local", 1).await;
    local.shutdown().await.unwrap();
    let server = embedded_worker(a.path()).await;
    online(&home, &offline).await;
    let terminal = worker(&home).await;
    assert_eq!(send("open", false).await, json!({}));
    send("open", true).await;
    delivered(&home, a.path(), "mira", 1).await;
    terminal.shutdown().await.unwrap();
    server.shutdown().await.unwrap();
}

#[cfg(unix)]
include!("../common/remote_policy.rs");

#[cfg(unix)]
#[tokio::test]
async fn unselected_policy_and_disabled_directory_skip_hook_context_entirely() {
    for selected in [false, true] {
        let b = temporary_home();
        let home = fs::canonicalize(b.path()).unwrap();
        let id = register(&home, Host::ClaudeCode);
        cached_persona_policy(&home, selected);
        persona::select(&home, Some("local"));
        let paths = PlatformPaths::for_home(&home).unwrap();
        let status = async || {
            let output =
                crate::cli_invoke::invoke(&home, &["persona", "status", "--json"], None).await;
            assert!(output.status.success(), "{output:?}");
            serde_json::from_slice::<Value>(&output.stdout).unwrap()["data"].take()
        };
        if selected {
            assert_eq!(
                status().await,
                json!({"selected":"local","effective":null,"reason":"remote","directoryEnabled":true,"explicitIntegrations":[],"serverConversation":"active","source":"home","personaDirectory":null})
            );
            DirectoryStore::for_home(&home)
                .unwrap()
                .upsert(None, &home, false, &MemoryAccess::default())
                .unwrap();
            assert_eq!(status().await["serverConversation"], "disabled");
        } else {
            assert_eq!(status().await["serverConversation"], "unselected");
        }
        // No capture scope. Even a rejected query would need to start a terminal Worker.
        assert_eq!(
            submit(&home, Host::ClaudeCode, &id, "skip", false).await,
            json!({})
        );
        assert!(!paths.worker_lock.exists());
        let settings = WorkerSettings::read(&paths).unwrap().unwrap();
        assert!(
            !paths
                .root
                .join(format!(
                    "capture-{}/persona/pending",
                    settings.registration().unwrap()
                ))
                .exists()
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn replayed_prompt_command_stays_closed_after_offline_and_online() {
    let b = temporary_home();
    let home = fs::canonicalize(b.path()).unwrap();
    let host = Host::ClaudeCode;
    let id = register(&home, host);
    cached_persona_policy(&home, true);
    persona::select(&home, Some("local"));
    let paths = PlatformPaths::for_home(&home).unwrap();
    let settings = WorkerSettings::read(&paths).unwrap().unwrap();
    let store = Store::for_home(&home).unwrap();
    let mut input = raw_event("UserPromptSubmit");
    input["cwd"] = json!(home);
    let event = memnive::claude_code_hook::normalize(&input, home.to_str())
        .unwrap()
        .unwrap();
    let request = store.begin_remote_prompt(&event).unwrap().unwrap();
    assert!(
        store
            .finish_remote_context(request, Some(Uuid::new_v4()))
            .unwrap()
    );

    let offline = settings.offline();
    for (old, next) in [(&settings, &offline), (&offline, &settings)] {
        switch(&home, old, next);
        for stop in [false, true] {
            assert_eq!(submit(&home, host, &id, "prompt-1", stop).await, json!({}));
        }
        assert!(!paths.worker_lock.exists());
        assert!(Store::for_home(&home).unwrap().pending().unwrap().empty());
    }
}

#[cfg(unix)]
#[tokio::test]
async fn offline_leave_requires_consent_for_a_pair_and_a_cancellation() {
    use memnive::{
        capture::{Content, Record},
        claude_code_hook::normalize,
    };
    let b = temporary_home();
    let home = fs::canonicalize(b.path()).unwrap();
    cached_persona_policy(&home, true);
    memnive::host_setup::bootstrap(&home).unwrap();
    let host = Host::ClaudeCode;
    let store = Store::for_home(&home).unwrap();
    let paths = PlatformPaths::for_home(&home).unwrap();
    let settings = WorkerSettings::read(&paths).unwrap().unwrap();
    for turn in ["pair", "cancel"] {
        let event = |name| {
            let mut event = raw_event(name);
            event["cwd"] = json!(home);
            event["prompt_id"] = json!(turn);
            event
        };
        let request = store
            .begin_remote_prompt(
                &normalize(&event("UserPromptSubmit"), home.to_str())
                    .unwrap()
                    .unwrap(),
            )
            .unwrap()
            .unwrap();
        assert!(
            store
                .finish_remote_context(request, Some(Uuid::new_v4()))
                .unwrap()
        );
        assert!(
            store
                .stage_remote_stop(&normalize(&event("Stop"), home.to_str()).unwrap().unwrap())
                .unwrap()
        );
    }
    switch(&home, &settings, &settings.offline());
    Store::for_home(&home)
        .unwrap()
        .enqueue(
            host.permission_source(),
            &json!({"memoryAccess":MemoryAccess::default()}),
            &Record {
                source: host.source().into(),
                session: "claude-session".into(),
                turn: "cancel".into(),
                directory: home.to_str().unwrap().into(),
                body: Content::ForgetTurn,
            },
        )
        .unwrap();
    let denied =
        crate::cli_invoke::invoke(&home, &["remote", "leave", "--json", "--yes"], None).await;
    assert!(!denied.status.success());
    assert!(
        String::from_utf8_lossy(&denied.stdout)
            .contains("1 pending captures and 1 pending forget requests"),
        "{denied:?}"
    );
    let result = crate::cli_invoke::invoke(
        &home,
        &["remote", "leave", "--discard-pending", "--json", "--yes"],
        None,
    )
    .await;
    assert!(result.status.success(), "{result:?}");
    let result: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(result["data"]["discardedCaptures"], 1);
    assert_eq!(result["data"]["discardedForgets"], 1);
    assert_eq!(result["issues"][0]["code"], "DISCARD_PENDING");
    assert!(store.pending().unwrap().empty());
    assert!(!paths.worker_lock.exists());
}

#[tokio::test]
async fn relay_persona_without_home_default_initializes_notes_on_first_hook() {
    let a = temporary_home();
    let (server, port) = unselected_server(a.path()).await;
    let b = temporary_home();
    let home = fs::canonicalize(b.path()).unwrap();
    let id = register(&home, Host::ClaudeCode);
    join(&home, &server, port).await;
    let terminal = worker(&home).await;
    let args = ["--persona", "mira"];
    for name in ["UserPromptSubmit", "Stop"] {
        let mut command = hook_command(&home, Host::ClaudeCode, &id, Some(&home));
        command.args(args);
        let response = hook_output(command, &raw_event(name)).await;
        if name == "UserPromptSubmit" {
            assert!(
                response.to_string().contains("星空の案内人 mira"),
                "{response}"
            );
        }
    }
    delivered(&home, a.path(), "mira", 1).await;
    let text = persona::stdio_session(&home, &args, None).await;
    assert!(
        text.contains("(persona notes)") && text.contains("(persona conversation"),
        "{text}"
    );
    assert!(
        !persona::stdio_session(&home, &["--host", "gemini"], None)
            .await
            .contains("(persona notes)")
    );
    assert!(!home.join(".memnive/personas").exists());
    terminal.shutdown().await.unwrap();
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn relay_persona_isolates_default_explicit_disabled_and_missing() {
    use persona::{scope_before, stdio_session};
    let a = temporary_home();
    let (server, port) = serve(a.path()).await;
    persona::create(&server, "yuki").await;
    let b = temporary_home();
    let home = fs::canonicalize(b.path()).unwrap();
    let id = register(&home, Host::ClaudeCode);
    join(&home, &server, port).await;
    let terminal = worker(&home).await;
    let inherited = ["--host", "gemini"];
    let explicit = ["--persona", "yuki"];
    let disabled = ["--host", "gemini", "--no-persona"];
    let missing = ["--persona", "missing"];
    let (default, selected, off) = tokio::join!(
        stdio_session(&home, &inherited, None),
        stdio_session(&home, &explicit, None),
        stdio_session(&home, &disabled, None),
    );
    let notes = "` (persona notes)";
    assert_ne!(
        scope_before(&default, notes),
        scope_before(&selected, notes)
    );
    assert!(!off.contains("(persona notes)"));
    let rejected = with_stdin(persona::serve_command(&home, &missing, None), b"").await;
    assert!(!rejected.status.success());
    assert!(
        String::from_utf8_lossy(&rejected.stderr).contains("NOT_FOUND"),
        "{rejected:?}"
    );

    let run = async |turn: &str, name: &str, args: &[&str]| {
        let mut event = raw_event(name);
        event["prompt_id"] = json!(turn);
        if name == "PostToolUse" {
            event["tool_name"] = json!("mcp__memnive__memory_forget");
        }
        let mut command = hook_command(&home, Host::ClaudeCode, &id, Some(&home));
        command.args(args);
        let output = with_stdin(command, event.to_string().as_bytes()).await;
        assert!(output.status.success(), "{output:?}");
        let body: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(
            String::from_utf8_lossy(&output.stderr).contains("NOT_FOUND"),
            args == missing,
            "{output:?}"
        );
        body
    };
    for (turn, args) in [("missing", &missing[..]), ("off", &["--no-persona"][..])] {
        assert_eq!(run(turn, "UserPromptSubmit", args).await, json!({}));
    }
    let (first, second) = tokio::join!(
        run("first", "UserPromptSubmit", &[]),
        run("second", "UserPromptSubmit", &explicit),
    );
    assert!(first.to_string().contains("星空の案内人 mira"), "{first}");
    assert!(second.to_string().contains("星空の案内人 yuki"), "{second}");
    // Changing the launch selection after context delivery must not reroute either ticket.
    run("second", "Stop", &[]).await;
    run("first", "Stop", &explicit).await;
    delivered(&home, a.path(), "mira", 1).await;
    delivered(&home, a.path(), "yuki", 1).await;
    let default = stdio_session(&home, &inherited, None).await;
    let selected = stdio_session(&home, &explicit, None).await;
    let conversation = "` (persona conversation";
    assert_ne!(
        scope_before(&default, conversation),
        scope_before(&selected, conversation)
    );
    run("second", "PostToolUse", &explicit).await;
    tokio::time::timeout(Duration::from_secs(15), async {
        while persona::traces(a.path(), "yuki") != 0 {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(persona::traces(a.path(), "mira"), 1);
    server.shutdown().await.unwrap();
    let offline = with_stdin(persona::serve_command(&home, &explicit, None), b"").await;
    assert!(!offline.status.success(), "{offline:?}");
    assert!(
        String::from_utf8_lossy(&offline.stderr).contains("STORAGE_UNAVAILABLE"),
        "{offline:?}"
    );
    terminal.shutdown().await.unwrap();
}

#[tokio::test]
async fn terminal_directory_cli_switches_the_next_hook_prompt_and_reports_its_source() {
    let a = temporary_home();
    let (server, port) = serve(a.path()).await;
    persona::create(&server, "yuki").await;
    let b = temporary_home();
    let home = fs::canonicalize(b.path()).unwrap();
    let id = register(&home, Host::ClaudeCode);
    join(&home, &server, port).await;
    let terminal = worker(&home).await;
    let cli = async |args: &[&str]| {
        let args = [&["persona"][..], args, &["--json"]].concat();
        let output = crate::cli_invoke::invoke(&home, &args, None).await;
        assert!(output.status.success(), "{args:?} {output:?}");
        serde_json::from_slice::<Value>(&output.stdout).unwrap()["data"].take()
    };
    let send = async |turn: &str, stop| submit(&home, Host::ClaudeCode, &id, turn, stop).await;
    cli(&["use", "yuki", "--directory", "--yes"]).await;
    let path = memnive::platform::directories::match_key(&home).unwrap();
    let list = cli(&["list"]).await;
    assert_eq!(list["personaDirectories"], json!({(path.clone()):"yuki"}));
    assert_eq!(list["personas"].as_array().unwrap().len(), 2);
    assert_eq!(list["personaId"], "mira");
    let status = cli(&["status"]).await;
    assert_eq!(status["selected"], "yuki");
    assert_eq!(status["source"], "directory");
    assert_eq!(status["personaDirectory"], path);
    assert_eq!(status["serverConversation"], "active");
    assert!(
        send("selected", false)
            .await
            .to_string()
            .contains("星空の案内人 yuki")
    );
    send("selected", true).await;
    delivered(&home, a.path(), "yuki", 1).await;
    cli(&["off", "--directory", ".", "--yes"]).await;
    assert_eq!(cli(&["status"]).await["serverConversation"], "disabled");
    assert_eq!(send("disabled", false).await, json!({}));
    send("disabled", true).await;
    cli(&["use", "--inherit", "--directory", "--yes"]).await;
    assert_eq!(cli(&["list"]).await["personaDirectories"], json!({}));
    assert!(
        send("default", false)
            .await
            .to_string()
            .contains("星空の案内人 mira")
    );
    send("default", true).await;
    delivered(&home, a.path(), "mira", 1).await;
    assert_eq!(persona::supplied_turns(a.path(), "yuki"), 1);
    terminal.shutdown().await.unwrap();
    server.shutdown().await.unwrap();
}
