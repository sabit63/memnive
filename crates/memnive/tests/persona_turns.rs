use super::*;
use crate::{
    capture::{Store, persona::Action, persona_links::Destination},
    hook::{Host, capture_event},
    platform::config::select_persona as bind,
};

fn stage(
    paths: &PlatformPaths,
    store: &Store,
    turn: &str,
    name: &str,
    capture: Option<&MemoryAccess>,
) -> Action {
    stage_host(paths, store, Host::ClaudeCode, turn, name, capture)
}

const HOSTS: [Host; 3] = [Host::ClaudeCode, Host::Codex, Host::Agy];

fn stage_host(
    paths: &PlatformPaths,
    store: &Store,
    host: Host,
    turn: &str,
    name: &str,
    capture: Option<&MemoryAccess>,
) -> Action {
    let transcript = paths.home.join("transcript.jsonl");
    let input = if host == Host::Gemini {
        let event = if name == "Stop" {
            "AfterAgent"
        } else {
            "BeforeAgent"
        };
        json!({"cwd":paths.home,"session_id":"session","hook_event_name":event,
            "prompt":"private question","prompt_response":"private answer"})
    } else if host == Host::Agy {
        use crate::history::{agy_step, write_steps};
        let index = turn.parse().unwrap();
        let mut rows = vec![agy_step(index, "USER_INPUT", "private question")];
        if name == "Stop" {
            rows.push(agy_step(index + 1, "PLANNER_RESPONSE", "private answer"));
        }
        write_steps(&paths.home.join("transcript_full.jsonl"), &rows);
        let event = if name == "Stop" {
            "Stop"
        } else {
            "PreInvocation"
        };
        json!({"cwd":paths.home,"conversationId":"session","rootConversationId":"session",
            "hookEventName":event,"transcriptPath":transcript,"invocationNum":0})
    } else {
        if host == Host::Codex {
            fs::write(
                &transcript,
                r#"{"type":"session_meta","payload":{"source":"cli","originator":"codex-tui"}}"#,
            )
            .unwrap();
        }
        json!({"cwd":paths.home,"session_id":"session","turn_id":turn,"hook_event_name":name,
            "transcript_path":transcript,"prompt":"private question","last_assistant_message":"private answer"})
    };
    let event = if host == Host::Gemini {
        crate::hook::gemini::normalize(store, &input)
            .unwrap()
            .unwrap()
    } else {
        let event = capture_event(host, &input).unwrap().unwrap();
        assert_eq!(event.turn, turn);
        event
    };
    let action = store.stage_persona(&event).unwrap();
    if let Some(access) = capture {
        let result = store
            .enqueue(
                host.permission_source(),
                &json!({"memoryAccess":access}),
                &event.into_record().unwrap(),
            )
            .unwrap();
        assert_eq!(result["status"], "queued");
    }
    action
}

fn drain_work(dispatcher: &CoreDispatcher<'_>, store: &Store) -> io::Result<()> {
    while let Some(entry) = store.next(&mut None)? {
        capture_queue::deliver(
            &dispatcher.work,
            store,
            dispatcher.core().unwrap(),
            dispatcher.environment_id().unwrap(),
            &Cancel::new(),
            &entry,
            |path| {
                Ok(
                    crate::directory_settings::resolve_memnive(&dispatcher.paths.home, path)?
                        .unwrap()
                        .settings,
                )
            },
        )?;
    }
    Ok(())
}

fn expire_receipts(paths: &PlatformPaths, store: &Store) {
    store
        .cleanup_old_turns(chrono::Utc::now().timestamp_millis() + 2 * 86_400_000)
        .unwrap();
    for dir in ["capture/receipts", "capture/persona/receipts"] {
        let path = paths.root.join(dir);
        assert!(!path.exists() || fs::read_dir(path).unwrap().next().is_none());
    }
}

fn work_ids(dispatcher: &CoreDispatcher<'_>, scope: Uuid) -> Vec<Uuid> {
    dispatcher
        .core()
        .unwrap()
        .export_memories(
            ScopeId::from_bytes(*scope.as_bytes()),
            100,
            None,
            &Cancel::new(),
        )
        .unwrap()
        .memories
        .into_iter()
        .map(|m| Uuid::from_bytes(*m.attributes.input_id.as_bytes()))
        .collect()
}

fn setup(paths: &PlatformPaths) -> (CoreDispatcher<'_>, Store, Uuid, MemoryAccess) {
    let mut dispatcher = open(paths);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let log = named_log(&mut dispatcher, &mut admin, "archive", &[]);
    let scope: Uuid = log["scopeId"].as_str().unwrap().parse().unwrap();
    let access = MemoryAccess {
        read_scopes: vec!["archive".into()],
        capture_scope: Some("archive".into()),
        ..Default::default()
    };
    DirectoryStore::for_home(&paths.home)
        .unwrap()
        .upsert(None, &paths.home, true, &access)
        .unwrap();
    let store = Store::for_home(&paths.home).unwrap();
    for id in ["mira", "yuki"] {
        let seed = json!({"name":id,"profile":"Evening star","beliefs":[]});
        dispatcher.call(
            &mut admin,
            "admin.persona.create",
            json!({"personaId":id,"seedJson":seed.to_string(),"dryRun":false}),
        );
    }
    (dispatcher, store, scope, access)
}

fn index(paths: &PlatformPaths) -> rusqlite::Connection {
    rusqlite::Connection::open(paths.root.join("capture/persona-links.v1.sqlite")).unwrap()
}

fn persona_hello(paths: &PlatformPaths) -> Value {
    json!({
        "protocolVersion":1, "connectionKind":"scoped",
        "client":{"kind":"mcp","adapterId":"codex"},
        "projectPath":paths.home, "externalSessionId":"session",
    })
}

fn assert_persona_retry(d: &CoreDispatcher<'_>) {
    let delay = d.persona_retry_delay().expect("background persona retry");
    assert!(!delay.is_zero() && delay <= std::time::Duration::from_secs(5));
}

#[test]
fn persona_explicit_hello_keeps_work_access_during_archival() {
    let (_temp, paths) = home();
    let (mut d, _, scope, access) = setup(&paths);
    let mut input = persona_hello(&paths);
    input["memoryAccess"] = json!(access);
    input["personaSelection"] = json!(PersonaSelection::Explicit("mira".into()));
    fs::create_dir_all(paths.discard_stage()).unwrap();
    let (mut session, _) = hello(&mut d, input);
    for params in [json!({"workOnly":true}), json!({})] {
        let result = d.call(&mut session, "session.get", params);
        assert_eq!(result["readScopes"][0]["id"], json!(scope));
        assert_eq!(
            result["diagnostics"],
            json!([{"code":"PERSONA_UNAVAILABLE","values":{}}])
        );
    }
    fs::remove_dir(paths.discard_stage()).unwrap();
    d.recover_personas();
    let recovered = d.call(&mut session, "session.get", json!({}));
    assert_eq!(recovered["writeScopes"].as_array().unwrap().len(), 1);
    assert_eq!(recovered["diagnostics"], json!([]));
    // An unrelated resolution error must retain its own classification.
    fs::write(paths.root.join("config.json"), "{").unwrap();
    let error = d
        .with_directory_persona(&paths.home, |_, _| Ok(()))
        .unwrap_err();
    assert_ne!(error.code, "CONFLICT");
}

#[test]
fn persona_http_errors_preserve_work_access_and_report_unavailable() {
    let (_temp, paths) = home();
    let (mut d, _, scope, access) = setup(&paths);
    let mut input = persona_hello(&paths);
    input["memoryAccess"] = json!(access);
    input["personaSelection"] = json!(PersonaSelection::Explicit("mira".into()));
    let (mut session, _) = hello(&mut d, input);
    let work = d.call(&mut session, "session.get", json!({"workOnly":true}));
    assert_eq!(work["readScopes"][0]["id"], json!(scope));
    fs::rename(paths.root.join("personas/mira"), paths.root.join("removed")).unwrap();
    for code in ["NOT_FOUND", "CONFLICT"] {
        if code == "CONFLICT" {
            fs::create_dir_all(paths.discard_stage()).unwrap();
        }
        d.expect_error(
            code,
            &mut session,
            "persona.http-context",
            json!({"session":"a".repeat(64),"turn":"b".repeat(64),"query":"hello"}),
        );
        d.expect_error(code, &mut session, "persona.http-turn",
            json!({"session":"a".repeat(64),"turn":"b".repeat(64),"fingerprint":"c".repeat(64),"prompt":"hello","reply":"world"}));
        let result = d.call(&mut session, "session.get", json!({}));
        assert_eq!(result["readScopes"], work["readScopes"]);
        assert_eq!(d.call(&mut session, "session.get", json!({})), result);
        let logs = crate::worker_logs::read(&paths.root.join("logs"), &json!({})).unwrap();
        assert_eq!(
            logs["items"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|entry| entry["code"] == "PERSONA_UNAVAILABLE"
                    && entry["message"].as_str().unwrap().contains(code))
                .count(),
            1,
            "{logs}"
        );
        assert_eq!(
            result["diagnostics"],
            json!([{"code":"PERSONA_UNAVAILABLE","values":{}}])
        );
        assert_eq!(
            d.call(&mut session, "session.get", json!({"workOnly":true})),
            work
        );
    }
}

#[test]
fn persona_access_logs_internal_causes_and_resets_the_warning_after_recovery() {
    let (_temp, paths) = home();
    let (mut d, _, _, access) = setup(&paths);
    let mut input = persona_hello(&paths);
    input["memoryAccess"] = json!(access);
    input["personaSelection"] = json!(PersonaSelection::Explicit("mira".into()));
    let (mut session, _) = hello(&mut d, input.clone());
    input["personaSelection"] = json!(PersonaSelection::Disabled);
    let (mut work_only, _) = hello(&mut d, input);
    let receipt = paths.root.join("personas/mira/creation.v1.json");
    let original = fs::read(&receipt).unwrap();
    for _ in 0..2 {
        fs::write(&receipt, b"{").unwrap();
        for _ in 0..2 {
            let result = d.call(&mut session, "session.get", json!({}));
            assert_eq!(result["diagnostics"][0]["code"], "PERSONA_UNAVAILABLE");
            d.call(&mut work_only, "session.get", json!({}));
        }
        fs::write(&receipt, &original).unwrap();
        d.call(&mut session, "session.get", json!({}));
    }
    let logs = fs::read_to_string(paths.root.join("logs/worker.v1.jsonl")).unwrap();
    assert_eq!(logs.matches("PERSONA_UNAVAILABLE").count(), 2, "{logs}");
    assert!(logs.contains("persona access:"), "{logs}");
}

#[test]
fn persona_hello_initializes_only_the_requested_generation_without_changing_config() {
    let (_temp, paths) = home();
    let (mut d, _, _, _) = setup(&paths);
    let config_path = paths.root.join("config.json");
    let mut settings = d.config().unwrap();
    settings.persona_id = Some("mira".into());
    settings.persona_learning.insert("mira".into(), true);
    settings.persona_embedding.insert("mira".into(), true);
    config::save(&config_path, &settings).unwrap();
    let before = fs::read(&config_path).unwrap();
    assert_eq!(d.persona_generation("yuki"), None);
    let mut input = persona_hello(&paths);
    input["personaSelection"] = json!(PersonaSelection::Explicit("yuki".into()));
    let (mut explicit, _) = hello(&mut d, input);
    let notes = d
        .persona_generation("yuki")
        .expect("hello must initialize notes");
    assert_eq!(d.persona_generation("mira"), None);
    assert_eq!(fs::read(&config_path).unwrap(), before);

    let (mut inherited, _) = hello(&mut d, persona_hello(&paths));
    let current = d.call(&mut inherited, "session.get", json!({}));
    let default = d.persona_generation("mira").unwrap();
    assert_ne!(default, notes);
    assert_eq!(current["writeScopes"][0]["id"], json!(default));
    let selected = d.call(&mut explicit, "session.get", json!({}));
    assert_eq!(selected["writeScopes"][0]["id"], json!(notes));
    assert_eq!(selected["readScopes"], selected["writeScopes"]);
    assert_eq!(fs::read(&config_path).unwrap(), before);
    d.expect_error(
        "INVALID_ARGUMENT",
        &mut explicit,
        "memory.remember",
        json!({"scope":notes,"body":"For Yuki","retryKey":"a".repeat(64)}),
    );
    d.call(
        &mut explicit,
        "memory.remember",
        json!({"scope":notes,"body":"For Yuki"}),
    );
    d.expect_error(
        "SCOPE_DENIED",
        &mut inherited,
        "memory.find",
        json!({"scopes":[notes],"words":"Yuki"}),
    );

    fs::rename(paths.root.join("personas/yuki"), paths.root.join("removed")).unwrap();
    let gone = d.call(&mut explicit, "session.get", json!({}));
    assert_eq!(gone["readScopes"], json!([]));
    assert_eq!(gone["writeScopes"], json!([]));
    d.expect_error(
        "SCOPE_DENIED",
        &mut explicit,
        "memory.remember",
        json!({"scope":default,"body":"No fallback"}),
    );
    assert_eq!(d.call(&mut inherited, "session.get", json!({})), current);
}

#[test]
fn persona_profiles_share_a_worker_and_respect_the_same_uninit_boundary() {
    let (_temp, paths) = home();
    let (mut d, _, _, _) = setup(&paths);
    let mut admin = cli(&mut d, "global-admin");
    let seed = json!({"name":"sora","profile":"Blue sky","beliefs":[]});
    d.call(
        &mut admin,
        "admin.persona.create",
        json!({"personaId":"sora","seedJson":seed.to_string(),"dryRun":false}),
    );
    bind(&paths, Some("mira"));
    let mut profiles = [
        ("gemini", PersonaSelection::Inherit, Some("mira")),
        (
            "claude-code",
            PersonaSelection::Explicit("yuki".into()),
            Some("yuki"),
        ),
        (
            "codex",
            PersonaSelection::Explicit("sora".into()),
            Some("sora"),
        ),
        (
            "personal:directory",
            PersonaSelection::Explicit("yuki".into()),
            Some("yuki"),
        ),
        ("personal:directory", PersonaSelection::Inherit, None),
        ("codex", PersonaSelection::Disabled, None),
    ]
    .map(|(adapter, selection, expected)| {
        let mut input = persona_hello(&paths);
        input["client"]["adapterId"] = json!(adapter);
        input["personaSelection"] = json!(selection);
        (hello(&mut d, input).0, expected)
    });
    for (client, expected) in &mut profiles {
        let status = d.call(client, "session.get", json!({}));
        if let Some(id) = expected {
            assert_eq!(
                status["writeScopes"][0]["id"],
                json!(d.persona_generation(id).unwrap())
            );
        } else {
            assert_eq!(status["readScopes"], json!([]));
        }
    }
    let store = DirectoryStore::for_home(&paths.home).unwrap();
    store
        .upsert(
            store.inventory().unwrap().revision.as_deref(),
            &paths.home,
            false,
            &MemoryAccess::default(),
        )
        .unwrap();
    for (mut client, _) in profiles {
        assert_eq!(
            d.call(&mut client, "session.get", json!({}))["readScopes"],
            json!([])
        );
    }
}

#[test]
fn persona_hello_rejects_invalid_missing_or_unfinished_personas_and_unsupported_clients() {
    let (_temp, paths) = home();
    let (mut d, _, _, _) = setup(&paths);
    bind(&paths, Some("mira"));
    let creation = paths.root.join("personas/yuki/creation.v1.json");
    let mut state: Value = serde_json::from_slice(&fs::read(&creation).unwrap()).unwrap();
    state["complete"] = json!(false);
    fs::write(creation, serde_json::to_vec(&state).unwrap()).unwrap();
    let mut input = persona_hello(&paths);
    for (id, code) in [
        ("../mira", "INVALID_ARGUMENT"),
        ("", "INVALID_ARGUMENT"),
        ("missing", "NOT_FOUND"),
        ("yuki", "NOT_FOUND"),
    ] {
        input["personaSelection"] = json!({"mode":"explicit","personaId":id});
        let mut session = Session::default();
        d.expect_error(code, &mut session, "system.hello", input.clone());
        assert!(session.closed);
    }
    input["personaSelection"] = json!({"mode":"explicit","personaId":"mira"});
    for client in [json!({"kind":"cli"}), json!({"kind":"dashboard"})] {
        input["client"] = client;
        d.expect_error(
            "INVALID_ARGUMENT",
            &mut Session::default(),
            "system.hello",
            input.clone(),
        );
    }
    assert_eq!(d.persona_generation("mira"), None);
}

#[test]
fn inherited_hello_initializes_only_the_effective_directory_selection() {
    let (_temp, paths) = home();
    let (mut d, _, _, _) = setup(&paths);
    let mut config = d.config().unwrap();
    config.persona_id = Some("mira".into());
    config
        .persona_directories
        .insert(match_key(&paths.home).unwrap(), Some("yuki".into()));
    config::save(&paths.root.join("config.json"), &config).unwrap();
    let mut input = persona_hello(&paths);
    input["personaSelection"] = json!(PersonaSelection::Inherit);
    hello(&mut d, input);
    let notes = d.persona_generation("yuki").expect("initialized at hello");
    hello(&mut d, persona_hello(&paths));
    assert_eq!(d.persona_generation("yuki"), Some(notes));
    assert_eq!(d.persona_generation("mira"), None);
}

#[test]
fn inherited_hello_reports_notes_failure_and_recovery_retries_without_reads() {
    let (_temp, paths) = home();
    let (mut d, _, _, access) = setup(&paths);
    bind(&paths, Some("mira"));
    let db = rusqlite::Connection::open(&paths.database).unwrap();
    db.execute_batch(
        "CREATE TRIGGER block_notes BEFORE INSERT ON scope
        BEGIN SELECT RAISE(ABORT, 'blocked'); END;",
    )
    .unwrap();
    let mut input = persona_hello(&paths);
    input["memoryAccess"] = json!(access);
    let (mut session, _) = hello(&mut d, input);
    let work = d.call(&mut session, "session.get", json!({"workOnly":true}));
    assert_eq!(
        work["diagnostics"],
        json!([{"code":"PERSONA_UNAVAILABLE","values":{}}])
    );
    assert_eq!(d.persona_generation("mira"), None);
    assert_persona_retry(&d);
    d.recover_personas();
    assert_persona_retry(&d);
    db.execute_batch("DROP TRIGGER block_notes").unwrap();
    d.recover_personas();
    let notes = d.persona_generation("mira").expect("startup recovery");
    assert_eq!(d.persona_retry_delay(), None);
    d.recover_personas();
    assert_eq!(d.persona_generation("mira"), Some(notes));
    assert_eq!(d.persona_generation("yuki"), None);
}

#[test]
fn persona_hello_inherits_the_live_default_unless_disabled() {
    let (_temp, paths) = home();
    let (mut d, _, _, _) = setup(&paths);
    bind(&paths, Some("mira"));
    let mut input = persona_hello(&paths);
    let (mut omitted, _) = hello(&mut d, input.clone());
    input["personaSelection"] = json!(PersonaSelection::Inherit);
    let (mut inherited, _) = hello(&mut d, input.clone());
    input["personaSelection"] = json!(PersonaSelection::Disabled);
    let (mut disabled, _) = hello(&mut d, input);
    for id in ["mira", "yuki"] {
        bind(&paths, Some(id));
        d.recover_personas();
        let session = d.call(&mut omitted, "session.get", json!({}));
        assert_eq!(
            session["writeScopes"][0]["id"],
            json!(d.persona_generation(id).unwrap())
        );
        assert_eq!(d.call(&mut inherited, "session.get", json!({})), session);
        let off = d.call(&mut disabled, "session.get", json!({}));
        assert_eq!(off["readScopes"], json!([]));
        assert_eq!(off["writeScopes"], json!([]));
    }
}

#[test]
fn inherited_tool_turn_rejects_tickets_for_another_persona_or_generation() {
    let (_temp, paths) = home();
    let (mut d, store, _, access) = setup(&paths);
    bind(&paths, Some("mira"));
    let (mut client, _) = hello(
        &mut d,
        json!({
            "protocolVersion":1,"connectionKind":"scoped",
            "client":{"kind":"mcp","adapterId":crate::host::TOOL_ADAPTER},
            "projectPath":paths.home,"memoryAccess":access
        }),
    );
    let context = d.call(
        &mut client,
        "persona.http-context",
        json!({
            "session":"a".repeat(64),"turn":"b".repeat(64),"query":"hello"
        }),
    );
    let mut turn = json!({
        "session":"a".repeat(64),"turn":"b".repeat(64),"fingerprint":"c".repeat(64),
        "prompt":"hello","reply":"world","contextTicket":context["contextTicket"]
    });
    bind(&paths, Some("yuki"));
    d.expect_error("CONFLICT", &mut client, "persona.http-turn", turn.clone());
    // A known ticket from a previous Notes Scope must also block the write.
    let ticket = store
        .issue_remote_turn(
            &"d".repeat(64),
            "yuki",
            Uuid::new_v4(),
            d.restore_epoch().unwrap(),
            &"e".repeat(40),
            std::time::Instant::now() + std::time::Duration::from_secs(5),
        )
        .unwrap()
        .unwrap();
    turn["contextTicket"] = json!(ticket);
    d.expect_error("CONFLICT", &mut client, "persona.http-turn", turn.clone());
    turn["contextTicket"] = json!(Uuid::new_v4());
    turn["fingerprint"] = json!("f".repeat(64));
    turn["reply"] = json!("new reply");
    assert_eq!(
        d.call(&mut client, "persona.http-turn", turn)["contextSupplied"],
        false
    );
}

#[test]
fn persona_hello_hook_context_requires_the_selected_turn_binding() {
    let (_temp, paths) = home();
    let (mut d, store, _, _) = setup(&paths);
    bind(&paths, Some("yuki"));
    let Action::Context(turn) = stage(&paths, &store, "1", "UserPromptSubmit", None) else {
        panic!("missing persona turn")
    };
    let mut input = persona_hello(&paths);
    input["client"] = json!({"kind":"hook"});
    input["personaSelection"] = json!(PersonaSelection::Explicit("missing".into()));
    d.expect_error(
        "NOT_FOUND",
        &mut Session::default(),
        "system.hello",
        input.clone(),
    );
    for (default, selection, visible) in [
        ("mira", PersonaSelection::Explicit("yuki".into()), true),
        ("mira", PersonaSelection::Inherit, false),
        ("yuki", PersonaSelection::Disabled, false),
        ("yuki", PersonaSelection::Explicit("mira".into()), false),
    ] {
        bind(&paths, Some(default));
        input["personaSelection"] = json!(selection);
        let (mut hook, _) = hello(&mut d, input.clone());
        assert_eq!(
            d.persona_generation("yuki"),
            None,
            "Hook hello must not initialize notes"
        );
        let output = d.call(&mut hook, "persona.context", json!({"turnKey":turn.key}));
        assert_eq!(output["context"].is_string(), visible, "{selection:?}");
    }
}

fn dashboard_delete_execution(plan: &Value) -> Value {
    json!({
        "schemaVersion":1,"operation":"admin.persona.delete",
        "expectedConfigRevision":plan["configRevision"],
        "input":{"personaId":"mira","dryRun":false,
            "expectedConfigRevision":plan["configRevision"],
            "expectedDeleteDigest":plan["deleteDigest"]}
    })
}

#[test]
fn dashboard_persona_delete_rejects_stale_digest_then_archives_reviewed_persona() {
    const ENVELOPE: &str = "dashboard.admin.execute.v1";
    let (_temp, paths) = home();
    let (mut d, store, _, _) = setup(&paths);
    bind(&paths, Some("mira"));
    let _lease = serve(&mut d);
    let (mut writer, _) = hello(
        &mut d,
        json!({"protocolVersion":1,"connectionKind":"global-admin","client":{"kind":"dashboard"}}),
    );
    let delete = "admin.persona.delete";
    let preview = json!({
        "schemaVersion":1,"operation":delete,"input":{"personaId":"mira","dryRun":true}
    });
    let plan = returned(
        delete,
        &d.send(&mut writer, ENVELOPE, preview.clone())["result"],
    );
    let revision = d.config().unwrap().revision;
    assert_eq!(plan["configRevision"], revision);
    stage(&paths, &store, "late", "UserPromptSubmit", None);
    d.expect_error(
        "CONFLICT",
        &mut writer,
        ENVELOPE,
        dashboard_delete_execution(&plan),
    );
    assert!(paths.root.join("personas/mira").is_dir());
    assert!(!paths.root.join("discarded-personas").exists());

    let current = returned(delete, &d.send(&mut writer, ENVELOPE, preview)["result"]);
    assert_eq!(current["configRevision"], revision);
    assert_ne!(current["deleteDigest"], plan["deleteDigest"]);
    let result = returned(
        delete,
        &d.send(&mut writer, ENVELOPE, dashboard_delete_execution(&current))["result"],
    );
    assert_eq!(result["configRevision"], revision + 1);
    assert_eq!(d.config().unwrap().revision, revision + 1);
    assert!(!paths.root.join("personas/mira").exists());
    assert!(std::path::Path::new(result["archivePath"].as_str().unwrap()).is_dir());
}

#[test]
fn dashboard_persona_selection_requires_the_reviewed_revision_and_stays_local() {
    const ENVELOPE: &str = "dashboard.admin.execute.v1";
    const LIST: &str = "admin.persona.inventory";
    const SELECT: &str = "admin.persona.select";
    let (_temp, paths) = home();
    let (mut d, _, scope, _) = setup(&paths);
    let _lease = serve(&mut d);
    let mut dashboard = |kind: &str| {
        hello(
            &mut d,
            json!({
                "protocolVersion":1,"connectionKind":kind,"client":{"kind":"dashboard"}
            }),
        )
        .0
    };
    let mut reader = dashboard("system-read");
    let mut writer = dashboard("global-admin");
    let (mut scoped, _) = hello(
        &mut d,
        json!({"protocolVersion":1,"connectionKind":"scoped","client":{"kind":"dashboard"},"scopeId":scope}),
    );
    let list = json!({"schemaVersion":1,"operation":LIST,"input":{}});
    let select = |id: Option<&str>, revision: &Value| {
        json!({
            "schemaVersion":1,"operation":SELECT,"expectedConfigRevision":revision,
            "input":{"personaId":id,"dryRun":false,"expectedConfigRevision":revision}
        })
    };
    let inventory = returned(LIST, &d.send(&mut reader, ENVELOPE, list.clone())["result"]);
    assert_eq!(inventory["personas"].as_array().unwrap().len(), 2);
    assert!(inventory["personaId"].is_null());
    let first = select(Some("mira"), &inventory["configRevision"]);
    d.expect_error("SCOPE_DENIED", &mut scoped, ENVELOPE, list.clone());
    d.expect_error("SCOPE_DENIED", &mut scoped, ENVELOPE, first.clone());
    d.expect_error("SCOPE_DENIED", &mut reader, ENVELOPE, first.clone());
    let mut missing_revision = first.clone();
    missing_revision
        .as_object_mut()
        .unwrap()
        .remove("expectedConfigRevision");
    d.expect_error("CONFLICT", &mut writer, ENVELOPE, missing_revision);
    let selected = returned(SELECT, &d.send(&mut writer, ENVELOPE, first)["result"]);
    let saved = || {
        config::read_optional(&paths.root.join("config.json"))
            .unwrap()
            .unwrap()
            .persona_id
    };
    assert_eq!(saved().as_deref(), Some("mira"));
    let mut admin = cli(&mut d, "global-admin");
    d.call(
        &mut admin,
        SELECT,
        select(Some("yuki"), &selected["configRevision"])["input"].take(),
    );
    d.expect_error(
        "CONFLICT",
        &mut writer,
        ENVELOPE,
        select(None, &selected["configRevision"]),
    );
    let current = returned(LIST, &d.send(&mut reader, ENVELOPE, list.clone())["result"]);
    assert_eq!(current["personaId"], "yuki");
    let off = select(None, &current["configRevision"]);
    returned(SELECT, &d.send(&mut writer, ENVELOPE, off)["result"]);
    assert!(saved().is_none());

    let inputs: Value =
        serde_json::from_str(include_str!("../src/worker/operation_inputs.json")).unwrap();
    for operation in [
        "admin.persona.create",
        "admin.persona.export",
        "admin.persona.recover",
        "admin.persona.discard",
    ] {
        assert!(!crate::dashboard_protocol::is_admin_operation(operation));
        d.expect_error(
            "INVALID_ARGUMENT",
            &mut writer,
            ENVELOPE,
            json!({
                "schemaVersion":1,"operation":operation,"input":inputs[operation]
            }),
        );
    }
    let delete = "admin.persona.delete";
    let preview = json!({
        "schemaVersion":1,"operation":delete,"input":{"personaId":"mira","dryRun":true}
    });
    let plan = returned(
        delete,
        &d.send(&mut writer, ENVELOPE, preview.clone())["result"],
    );
    let execute = dashboard_delete_execution(&plan);
    let settings = terminal_settings();
    crate::WorkerSettings::replace(&paths, Some(&settings)).unwrap();
    d.expect_error("SCOPE_DENIED", &mut writer, ENVELOPE, preview);
    d.expect_error("SCOPE_DENIED", &mut writer, ENVELOPE, execute);
    d.expect_error("SCOPE_DENIED", &mut reader, ENVELOPE, list.clone());
    let change = select(Some("mira"), &json!(d.config().unwrap().revision));
    d.expect_error("SCOPE_DENIED", &mut writer, ENVELOPE, change);
}

#[test]
fn dashboard_icon_updates_match_inventory_and_bad_images_do_not_hide_the_persona() {
    const ENVELOPE: &str = "dashboard.admin.execute.v1";
    const UPDATE: &str = "admin.persona.icon.update";
    const LIST: &str = "admin.persona.inventory";
    let (_temp, paths) = home();
    let (mut d, _, _, _) = setup(&paths);
    let _lease = serve(&mut d);
    let mut dashboard = |kind: &str| {
        hello(
            &mut d,
            json!({
                "protocolVersion":1,"connectionKind":kind,"client":{"kind":"dashboard"}
            }),
        )
        .0
    };
    let mut reader = dashboard("system-read");
    let mut writer = dashboard("global-admin");
    let mut admin = cli(&mut d, "global-admin");
    let list = json!({"schemaVersion":1,"operation":LIST,"input":{}});
    let revision = d.config().unwrap().revision;
    let update = |icon: Value| {
        json!({
            "schemaVersion":1,"operation":UPDATE,"expectedConfigRevision":revision,
            "input":{"personaId":"mira","icon":icon}
        })
    };
    let set = update(json!(crate::worker::tests::icon(42)));
    d.expect_error("SCOPE_DENIED", &mut reader, ENVELOPE, set.clone());
    let saved = returned(UPDATE, &d.send(&mut writer, ENVELOPE, set)["result"]);
    assert!(saved["icon"].as_str().unwrap().starts_with("iVBOR"));
    d.expect_error(
        "INVALID_ARGUMENT",
        &mut admin,
        UPDATE,
        json!({"personaId":"mira","icon":"broken!"}),
    );
    let inventory = returned(LIST, &d.send(&mut reader, ENVELOPE, list.clone())["result"]);
    assert_eq!(inventory["personas"][0]["icon"], saved["icon"]);
    let template = d.call(
        &mut admin,
        "admin.persona.export",
        json!({"personaId":"mira"}),
    );
    assert!(!template["templateJson"].as_str().unwrap().contains("icon"));
    let db = rusqlite::Connection::open(paths.root.join("personas/mira/persona.db")).unwrap();
    for sql in [
        "UPDATE persona_icon SET png = X'010203'",
        "ALTER TABLE persona_icon RENAME COLUMN png TO damaged",
    ] {
        db.execute(sql, []).unwrap();
        for inventory in [
            returned(LIST, &d.send(&mut reader, ENVELOPE, list.clone())["result"]),
            d.call(&mut admin, LIST, json!({})),
        ] {
            assert_eq!(inventory["personas"][0]["available"], true);
            assert_eq!(inventory["personas"][0]["icon"], Value::Null);
        }
    }
    let cleared = returned(
        UPDATE,
        &d.send(&mut writer, ENVELOPE, update(Value::Null))["result"],
    );
    assert!(cleared["icon"].is_null());
}

#[test]
fn inventory_isolates_unreadable_personas_and_reports_learning_independently() {
    let (_temp, paths) = home();
    let (mut dispatcher, _, _, _) = setup(&paths);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let mut settings = dispatcher.config().unwrap();
    settings.persona_learning.insert("yuki".into(), true);
    config::save(&paths.root.join("config.json"), &settings).unwrap();
    fs::write(paths.root.join("personas/mira/persona.db"), b"broken").unwrap();
    let inventory = dispatcher.call(&mut admin, "admin.persona.inventory", json!({}));
    assert_eq!(
        inventory["personas"],
        json!([
            {"personaId":"mira","seedName":null,"icon":null,"embeddingEnabled":false,"workBoundary":false,"learningEnabled":false,"available":false},
            {"personaId":"yuki","seedName":"yuki","icon":null,"embeddingEnabled":false,"workBoundary":false,"learningEnabled":true,"available":true}
        ])
    );
    assert_eq!(dispatcher.config().unwrap().revision, settings.revision);
}

#[test]
fn cancelled_persona_creation_keeps_the_revision_and_publishes_no_intent() {
    let (_temp, paths) = home();
    let d = open(&paths);
    bind(&paths, None);
    let config = paths.root.join("config.json");
    let settings = fs::read(&config).unwrap();
    let seed = json!({"name":"new","profile":"New persona","beliefs":[]});
    let input = json!({"personaId":"mira","seedJson":seed.to_string(),"dryRun":false});
    d.cancel.cancel();
    assert_eq!(d.create_persona(&input).unwrap_err().code, "CANCELLED");
    assert_eq!(fs::read(config).unwrap(), settings);
    assert!(!paths.root.join("personas/mira/creation.v1.json").exists());
}

#[test]
fn persona_recovery_rejects_a_stop_on_the_same_reviewed_turn() {
    let (_temp, paths) = home();
    let (mut d, store, _, _) = setup(&paths);
    let mut admin = cli(&mut d, "global-admin");
    let method = "admin.persona.recover";
    bind(&paths, Some("mira"));
    stage(&paths, &store, "late", "UserPromptSubmit", None);
    bind(&paths, None);
    fs::remove_dir_all(paths.root.join("personas/mira")).unwrap();
    let before = d.call(&mut admin, method, json!({"dryRun":true}));
    assert_eq!(before["totalUndeliverableTurns"], 1);
    assert!(matches!(
        stage(&paths, &store, "late", "Stop", None),
        Action::Wake
    ));
    let stale = d.send(&mut admin, method, json!({"dryRun":false,
        "discardUndeliverableTurns":true,"expectedUndeliverableDigest":before["undeliverableDigest"]}));
    assert_error("CONFLICT", &stale);
    assert_eq!(stale["error"]["data"]["reason"], "CONFIRMATION_REQUIRED");
    assert!(stale["error"]["data"]["values"]["discardedCount"].is_null());
    let after = d.call(&mut admin, method, json!({"dryRun":true}));
    assert_eq!(after["totalUndeliverableTurns"], 1);
    assert_ne!(before["undeliverableDigest"], after["undeliverableDigest"]);
}

#[test]
fn recovery_rechecks_exact_keys_and_retires_only_reviewed_undeliverable_turns() {
    let (_temp, paths) = home();
    let (mut d, store, _, _) = setup(&paths);
    let mut admin = cli(&mut d, "global-admin");
    let recover = "admin.persona.recover";
    let stage_prompt = |id, turn| {
        bind(&paths, Some(id));
        let Action::Context(request) = stage(&paths, &store, turn, "UserPromptSubmit", None) else {
            panic!("missing prompt")
        };
        request.key
    };
    let live = stage_prompt("yuki", "live");
    let first = stage_prompt("mira", "old");
    stage(&paths, &store, "old", "Stop", None);
    bind(&paths, None);
    fs::remove_dir_all(paths.root.join("personas/mira")).unwrap();
    let preview = d.call(&mut admin, recover, json!({"dryRun":true}));
    assert_eq!(
        preview["undeliverableTurns"],
        json!([{"personaId":"mira","count":1}])
    );
    let create = json!({"personaId":"mira","dryRun":false,
        "seedJson":json!({"name":"New","profile":"New","beliefs":[]}).to_string()});
    d.expect_error(
        "CONFLICT",
        &mut admin,
        "admin.persona.create",
        create.clone(),
    );
    let mut discard = json!({"dryRun":false,"discardUndeliverableTurns":true,
        "personaId":"mira","expectedUndeliverableDigest":preview["undeliverableDigest"]});
    let pending = paths
        .root
        .join(format!("capture/persona/pending/{first}.json"));
    let aside = pending.with_extension("aside");
    fs::rename(&pending, &aside).unwrap();
    stage_prompt("mira", "second");
    bind(&paths, None);
    let replacement = d.call(&mut admin, recover, json!({"dryRun":true}));
    assert_eq!(replacement["totalUndeliverableTurns"], 1);
    assert_ne!(
        replacement["undeliverableDigest"],
        preview["undeliverableDigest"]
    );
    let stale = d.send(&mut admin, recover, discard.clone());
    assert_error("CONFLICT", &stale);
    assert_eq!(stale["error"]["data"]["reason"], "CONFIRMATION_REQUIRED");
    fs::rename(aside, pending).unwrap();
    d.expect_error("CONFLICT", &mut admin, recover, discard.clone());
    assert_eq!(store.persona_keys().unwrap().count(), 3);
    let dir = paths.root.join("personas/yuki");
    fs::rename(dir.join("creation.v1.json"), dir.join("saved")).unwrap();
    let plan = d.call(&mut admin, recover, json!({"dryRun":true}));
    assert_eq!(
        plan["undeliverableTurns"],
        json!([{"personaId":"mira","count":2},{"personaId":"yuki","count":1}])
    );
    assert_eq!(plan["totalUndeliverableTurns"], 3);
    let filtered = d.call(
        &mut admin,
        recover,
        json!({"dryRun":true,"personaId":"mira"}),
    );
    assert_eq!(filtered["totalUndeliverableTurns"], 2);
    assert_ne!(plan["undeliverableDigest"], filtered["undeliverableDigest"]);
    discard["expectedUndeliverableDigest"] = filtered["undeliverableDigest"].clone();
    let remote = paths.root.join("capture/remote-save-pending.v1.json");
    fs::create_dir(&remote).unwrap();
    d.expect_error("INTERNAL", &mut admin, recover, json!({"dryRun":true}));
    let result = d.call(&mut admin, recover, discard);
    assert!(result.get("remoteSavePending").is_none());
    fs::remove_dir(remote).unwrap();
    assert_eq!(
        result["undeliverableTurns"],
        json!([{"personaId":"yuki","count":1}])
    );
    assert_eq!(
        store
            .persona_keys()
            .unwrap()
            .collect::<io::Result<Vec<_>>>()
            .unwrap(),
        [live]
    );
    let receipt = fs::read_to_string(
        paths
            .root
            .join(format!("capture/persona/forgotten/{first}.json")),
    )
    .unwrap();
    assert!(receipt.contains("discarded") && !receipt.contains("private question"));
    fs::rename(dir.join("saved"), dir.join("creation.v1.json")).unwrap();
    let result = d.call(&mut admin, recover, json!({"dryRun":true}));
    assert_eq!(result["totalUndeliverableTurns"], 0);
    assert_eq!(result["undeliverableDigest"], Value::Null);
    d.expect_error(
        "CONFLICT",
        &mut admin,
        recover,
        json!({"dryRun":false,"discardUndeliverableTurns":true,"expectedUndeliverableDigest":""}),
    );
    d.call(&mut admin, "admin.persona.create", create);
    bind(&paths, Some("mira"));
    expire_receipts(&paths, &store);
    assert!(matches!(
        stage(&paths, &store, "old", "UserPromptSubmit", None),
        Action::None
    ));
}

#[test]
fn persona_recovery_reports_the_first_batch_on_turn_changes_or_archival_conflict() {
    use crate::capture::persona_links::ForgetIntent;
    for event in ["forget", "stop", "archive"] {
        let (_temp, paths) = home();
        let (mut d, store, scope, _) = setup(&paths);
        let mut admin = cli(&mut d, "global-admin");
        let method = "admin.persona.recover";
        bind(&paths, Some("mira"));
        let mut turns = Vec::new();
        for i in 0..17 {
            let name = format!("turn-{i}");
            let Action::Context(request) = stage(&paths, &store, &name, "UserPromptSubmit", None)
            else {
                panic!("missing prompt");
            };
            turns.push((request.key, name));
        }
        bind(&paths, None);
        fs::remove_dir_all(paths.root.join("personas/mira")).unwrap();
        let before = d.call(&mut admin, method, json!({"dryRun":true}));
        assert_eq!(before["totalUndeliverableTurns"], 17);
        let (last, name) = turns.into_iter().max().unwrap();
        let key = last.clone();
        let hook_paths = paths.clone();
        CoreDispatcher::between_discard_batches(move || {
            let hook = Store::local(&hook_paths).unwrap();
            if event == "archive" {
                fs::create_dir_all(hook_paths.discard_stage()).unwrap();
            } else if event == "forget" {
                hook.begin_forgetting(&ForgetIntent {
                    scope,
                    originals: Vec::new(),
                    pending: [(key, None)].into(),
                    saved: Default::default(),
                })
                .unwrap();
            } else {
                assert!(matches!(
                    stage(&hook_paths, &hook, &name, "Stop", None),
                    Action::Wake
                ));
            }
        });
        let response = d.send(&mut admin, method, json!({"dryRun":false,
            "discardUndeliverableTurns":true,"expectedUndeliverableDigest":before["undeliverableDigest"]}));
        assert_error("CONFLICT", &response);
        let data = &response["error"]["data"];
        if event == "archive" {
            assert_eq!(data["reason"], "PERSONA_ARCHIVAL_PENDING");
        } else {
            assert_eq!(data["reason"], "CONFIRMATION_REQUIRED");
        }
        assert_eq!(data["values"], json!({"discardedCount":16}));
        assert_eq!(
            store
                .persona_keys()
                .unwrap()
                .collect::<io::Result<Vec<_>>>()
                .unwrap(),
            [last]
        );
    }
}

#[test]
fn recovery_batches_exclude_pending_and_saved_keys_even_after_preview() {
    use crate::capture::persona_links::ForgetIntent;
    let (_temp, paths) = home();
    let (mut d, store, scope, _) = setup(&paths);
    bind(&paths, Some("mira"));
    let mut keys = Vec::new();
    for i in 0..20 {
        let Action::Context(request) = stage(
            &paths,
            &store,
            &format!("turn-{i}"),
            "UserPromptSubmit",
            None,
        ) else {
            panic!("missing prompt");
        };
        keys.push(request.key);
    }
    bind(&paths, None);
    fs::remove_dir_all(paths.root.join("personas/mira")).unwrap();
    let preview = json!({"dryRun":true});
    let before = d.persona_recover(&preview).unwrap();
    assert_eq!(before["totalUndeliverableTurns"], 20);
    let saved = keys.pop().unwrap();
    let pending = keys.pop().unwrap();
    store
        .begin_forgetting(&ForgetIntent {
            scope,
            originals: Vec::new(),
            pending: [(pending.clone(), None)].into(),
            saved: [("mira".into(), vec![saved.clone()])].into(),
        })
        .unwrap();
    let mut discard = json!({"dryRun":false,"discardUndeliverableTurns":true,
        "expectedUndeliverableDigest":before["undeliverableDigest"]});
    assert_eq!(
        d.persona_recover(&discard).unwrap_err().reason,
        Some("CONFIRMATION_REQUIRED")
    );
    let plan = d.persona_recover(&preview).unwrap();
    keys.sort_unstable();
    let turns: Vec<_> = keys
        .iter()
        .map(|key| {
            let bytes = fs::read(
                paths
                    .root
                    .join(format!("capture/persona/pending/{key}.json")),
            )
            .unwrap();
            ("mira", key, crate::encoding::sha256_hex(bytes))
        })
        .collect();
    assert_eq!(plan["totalUndeliverableTurns"], 18);
    assert_eq!(
        plan["undeliverableDigest"],
        crate::encoding::sha256_hex(serde_json::to_vec(&turns).unwrap())
    );
    discard["expectedUndeliverableDigest"] = plan["undeliverableDigest"].clone();
    let result = d.persona_recover(&discard).unwrap();
    assert_eq!(result["totalUndeliverableTurns"], 0);
    let remaining = store
        .persona_keys()
        .unwrap()
        .collect::<io::Result<std::collections::HashSet<_>>>()
        .unwrap();
    assert_eq!(remaining, std::collections::HashSet::from([saved, pending]));
}

#[test]
fn pending_turns_block_recreation_before_and_after_delivery_starts() {
    let (_temp, paths) = home();
    let (mut d, store, _, _) = setup(&paths);
    let mut admin = cli(&mut d, "global-admin");
    bind(&paths, Some("mira"));
    let Action::Context(request) = stage(&paths, &store, "pair", "UserPromptSubmit", None) else {
        panic!("missing prompt")
    };
    bind(&paths, None);
    let dir = paths.root.join("personas/mira");
    fs::remove_dir_all(&dir).unwrap();
    let config = paths.root.join("config.json");
    let pending = paths
        .root
        .join(format!("capture/persona/pending/{}.json", request.key));
    let seed = json!({"name":"new","profile":"New persona","beliefs":[]});
    let mut rejected = |code: &str| {
        let before = fs::read(&pending).unwrap();
        let settings = fs::read(&config).unwrap();
        for dry in [true, false] {
            let input = json!({"personaId":"mira","seedJson":seed.to_string(),"dryRun":dry});
            let reply = d.send(&mut admin, "admin.persona.create", input);
            assert_error(code, &reply);
            if code == "CONFLICT" {
                assert_eq!(
                    reply["error"]["data"]["values"],
                    json!({"kind":"PendingPersonaTurns","personaId":"mira"})
                );
            }
            assert!(!dir.exists());
            assert_eq!(fs::read(&pending).unwrap(), before);
            assert_eq!(fs::read(&config).unwrap(), settings);
        }
    };
    rejected("CONFLICT");
    assert!(matches!(
        stage(&paths, &store, "pair", "Stop", None),
        Action::Wake
    ));
    rejected("CONFLICT");
    let binding = crate::platform::persona::PersonaBinding {
        persona_id: "mira".into(),
    };
    assert!(
        store
            .persona_pair(&request.key, Some(&binding))
            .unwrap()
            .unwrap()
            .started
    );
    rejected("CONFLICT");
    fs::write(&pending, b"broken").unwrap();
    rejected("INTERNAL");
}

#[test]
fn recreation_ignores_forgotten_turns_and_other_personas_pending_turns() {
    let (_temp, paths) = home();
    let (mut d, store, scope, _) = setup(&paths);
    bind(&paths, Some("mira"));
    let Action::Context(request) = stage(&paths, &store, "old", "UserPromptSubmit", None) else {
        panic!("missing prompt")
    };
    store.cancel_persona_turns(&mut crate::capture::persona_links::ForgetIntent {
        scope,
        originals: vec![],
        pending: [(request.key.clone(), Some("mira".into()))].into(),
        saved: Default::default(),
    });
    let marker = paths
        .root
        .join(format!("capture/persona/forgotten/{}.json", request.key));
    bind(&paths, Some("yuki"));
    let Action::Context(other) = stage(&paths, &store, "other", "UserPromptSubmit", None) else {
        panic!("missing prompt")
    };
    fs::remove_dir_all(paths.root.join("personas/mira")).unwrap();
    let mut admin = cli(&mut d, "global-admin");
    let seed = json!({"name":"new","profile":"New persona","beliefs":[]});
    for dry in [true, false] {
        d.call(
            &mut admin,
            "admin.persona.create",
            json!({"personaId":"mira","seedJson":seed.to_string(),"dryRun":dry}),
        );
    }
    assert!(marker.is_file());
    assert!(
        store
            .persona_prompt(&other.key, "session")
            .unwrap()
            .is_some()
    );
}

#[test]
fn recreation_invalidates_reviews_for_an_unselected_persona_without_grants() {
    let (_temp, paths) = home();
    let (mut d, _, _, _) = setup(&paths);
    let mut admin = cli(&mut d, "global-admin");
    let revision = d.config().unwrap().revision;
    let mut reviews = [
        ("admin.persona.select", json!({"personaId":"mira"})),
        (
            "admin.persona.learning",
            json!({"personaId":"mira","action":"on"}),
        ),
        (
            "admin.persona.embedding",
            json!({"personaId":"mira","action":"on"}),
        ),
    ];
    for (method, input) in &mut reviews {
        input["dryRun"] = json!(true);
        let preview = d.call(&mut admin, method, input.clone());
        assert_eq!(preview["configRevision"], revision);
        input["dryRun"] = json!(false);
        input["expectedConfigRevision"] = preview["configRevision"].clone();
    }
    fs::remove_dir_all(paths.root.join("personas/mira")).unwrap();
    let seed = json!({"name":"new","profile":"New persona","beliefs":[]});
    let mut input = json!({"personaId":"mira","seedJson":seed.to_string(),"dryRun":true});
    d.call(&mut admin, "admin.persona.create", input.clone());
    assert_eq!(d.config().unwrap().revision, revision);
    input["dryRun"] = json!(false);
    d.call(&mut admin, "admin.persona.create", input);
    assert_eq!(d.config().unwrap().revision, revision + 1);
    for (method, input) in reviews {
        d.expect_error("CONFLICT", &mut admin, method, input);
    }
    let config = d.config().unwrap();
    assert!(config.persona_id.is_none());
    assert!(!config.learns("mira"));
    assert!(!config.embeds("mira"));
}

#[tokio::test]
async fn only_a_local_hook_hello_delivers_persona_turns() {
    let (_temp, paths) = home();
    let (mut d, store, _, access) = setup(&paths);
    let _lease = serve(&mut d);
    bind(&paths, Some("mira"));
    drop(d);
    let (send, commands) = std::sync::mpsc::channel();
    let client = WorkerClient::new(send);
    let worker = client.clone();
    let worker_paths = paths.clone();
    let thread = std::thread::spawn(move || {
        let mut d = open(&worker_paths);
        crate::worker::runtime::dispatch(&mut d, &worker, &commands, None);
    });
    // A subsequent request fences both startup recovery and post-reply delivery.
    let mut reader = client.connect().await.unwrap();
    let hello = |kind| {
        request(
            "system.hello",
            json!({
                "protocolVersion":1, "connectionKind":"scoped", "projectPath":paths.home,
                "client":{"kind":kind,"adapterId":crate::capture::persona::WAKE_ADAPTER},
                "memoryAccess":access
            }),
            Uuid::now_v7(),
        )
    };
    let response = reader.request(hello("mcp")).await.unwrap();
    assert!(
        valid_hello_output(&response.value["result"]),
        "{response:?}"
    );
    let Action::Context(prompt) = stage(&paths, &store, "wake", "UserPromptSubmit", None) else {
        panic!("missing prompt");
    };
    stage(&paths, &store, "wake", "Stop", None);
    let pending = || store.persona_pair(&prompt.key, None).unwrap().is_some();
    let (_signal, peer) = terminal_peer();
    let mut remote = client.connect().await.unwrap();
    let response = remote
        .prepared(
            hello("hook"),
            Cancel::new(),
            None,
            relay::Context::Peer(peer.environment, peer.revoked),
        )
        .await
        .unwrap();
    assert!(
        valid_hello_output(&response.value["result"]),
        "{response:?}"
    );
    reader
        .request(request("session.get", json!({}), Uuid::now_v7()))
        .await
        .unwrap();
    let after_peer = pending();
    let mut local = client.connect().await.unwrap();
    let response = local.request(hello("hook")).await.unwrap();
    client.stop();
    thread.join().unwrap();
    assert!(
        valid_hello_output(&response.value["result"]),
        "{response:?}"
    );
    assert!(after_peer, "a peer hello delivered the pending turn");
    assert!(!pending());
    let saved: String = index(&paths)
        .query_row(
            "SELECT persona FROM committed WHERE turn = ?",
            [&prompt.key],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(saved, "mira");
}

#[test]
fn persona_recovery_backs_off_until_clean_and_restarts_at_five_seconds() {
    use std::time::Duration;
    let (_temp, paths) = home();
    let (mut d, _, _, _) = setup(&paths);
    bind(&paths, Some("missing"));
    for seconds in [5, 10, 20, 40, 80, 160, 300, 300] {
        let start = Instant::now();
        d.recover_personas();
        let deadline = d.persona_retry_at.get().unwrap();
        let delay = Duration::from_secs(seconds);
        assert!(deadline >= start + delay && deadline <= Instant::now() + delay);
    }
    bind(&paths, None);
    d.recover_personas();
    assert!(d.persona_retry_delay().is_none());
    bind(&paths, Some("missing"));
    d.recover_personas();
    assert_persona_retry(&d);
}

#[test]
fn slow_persona_recovery_leaves_a_full_retry_interval_and_services_stop_before_due_delivery() {
    use std::time::Duration;
    let (_temp, paths) = home();
    let (mut d, store, _, _) = setup(&paths);
    bind(&paths, Some("mira"));
    let Action::Context(turn) =
        stage_host(&paths, &store, Host::Agy, "1", "UserPromptSubmit", None)
    else {
        panic!("missing prompt")
    };
    stage_host(&paths, &store, Host::Agy, "1", "Stop", None);
    // Startup schedules a notes retry before waiting on Mira's release.
    bind(&paths, Some("missing"));
    let db = rusqlite::Connection::open(paths.root.join("personas/mira/persona.db")).unwrap();
    db.execute_batch("BEGIN IMMEDIATE").unwrap();
    let (send, commands) = std::sync::mpsc::channel();
    let client = WorkerClient::new(send);
    client.stop();
    store.set_test_delivery_time(&turn.key, chrono::Utc::now().timestamp_millis() + 300);
    let release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(600));
        let unlocking = Instant::now();
        db.execute_batch("ROLLBACK").unwrap();
        unlocking
    });
    crate::worker::runtime::dispatch(&mut d, &client, &commands, None);
    let unlocked = release.join().unwrap();
    assert!(d.persona_retry_at.get().unwrap() >= unlocked + Duration::from_secs(5));
    // The staged turn became due inside the pass. Stop must win the next slot.
    assert_eq!(d.persona_delivery_delay(), Some(Duration::ZERO));
    assert!(store.persona_pair(&turn.key, None).unwrap().is_some());
}

#[test]
fn failed_persona_scan_schedules_a_short_retry() {
    let (_temp, paths) = home();
    let (mut d, store, _, _) = setup(&paths);
    bind(&paths, Some("mira"));
    stage(&paths, &store, "pending", "UserPromptSubmit", None);
    let pending = paths.root.join("capture/persona/pending");
    let saved = pending.with_extension("saved");
    fs::rename(&pending, &saved).unwrap();
    fs::write(&pending, "blocked").unwrap();
    d.drain_personas();
    assert!(d.persona_delivery_delay().is_none());
    assert_persona_retry(&d);
    fs::remove_file(&pending).unwrap();
    fs::rename(saved, pending).unwrap();
    d.drain_personas();
    assert!(d.persona_retry_delay().is_none());
    assert!(d.persona_delivery_delay().is_none());
}

#[test]
fn idle_worker_recovers_and_drains_a_staged_agy_reply_at_its_deadline() {
    let (_temp, paths) = home();
    let (mut d, store, _, _) = setup(&paths);
    bind(&paths, Some("mira"));
    let Action::Context(request) =
        stage_host(&paths, &store, Host::Agy, "1", "UserPromptSubmit", None)
    else {
        panic!("missing prompt")
    };
    stage_host(&paths, &store, Host::Agy, "1", "Stop", None);
    d.drain_personas();
    assert!(d.persona_delivery_delay().is_some());
    assert!(store.persona_pair(&request.key, None).unwrap().is_none());
    drop(d);

    let mut d = open(&paths);
    let (send, commands) = std::sync::mpsc::channel();
    let client = WorkerClient::new(send);
    let at = chrono::Utc::now().timestamp_millis() + 250;
    store.set_test_delivery_time(&request.key, at);
    crate::worker::runtime::dispatch(
        &mut d,
        &client,
        &commands,
        Some(std::time::Duration::from_millis(1)),
    );
    assert!(chrono::Utc::now().timestamp_millis() >= at);
    assert!(d.persona_delivery_delay().is_none());
    let saved: String = index(&paths)
        .query_row(
            "SELECT persona FROM committed WHERE turn = ?",
            [&request.key],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(saved, "mira");
}

#[test]
fn selection_at_prompt_fixes_the_destination_across_switch_and_restart() {
    for host in HOSTS {
        check_switch(host);
    }
}

fn check_switch(host: Host) {
    let (_temp, paths) = home();
    let (dispatcher, store, _, _) = setup(&paths);
    let prompt = |id, turn| {
        bind(&paths, Some(id));
        let Action::Context(request) =
            stage_host(&paths, &store, host, turn, "UserPromptSubmit", None)
        else {
            panic!("missing prompt")
        };
        request.key
    };
    let first = prompt("mira", "1");
    let second = prompt("yuki", "3");
    for turn in ["1", "3"] {
        stage_host(&paths, &store, host, turn, "Stop", None);
    }
    if host == Host::Agy {
        prompt("yuki", "5");
    }
    drop(dispatcher);
    let mut dispatcher = open(&paths);
    dispatcher.recover_personas();
    for (id, own, other) in [("mira", &first, &second), ("yuki", &second, &first)] {
        let dir = paths.root.join("personas").join(id);
        let persona =
            psynive_core::SharedPersona::open(&dir, dispatcher.shared_core().unwrap().clone())
                .unwrap();
        let saved = |key| {
            persona
                .turn_inputs("memnive-user", &crate::capture::persona::utterance_key(key))
                .unwrap()
                .is_some()
        };
        assert!(saved(own));
        assert!(!saved(other));
    }
}

#[test]
fn identical_session_and_turn_ids_keep_distinct_work_links_and_persona_pairs() {
    let (_temp, paths) = home();
    let (mut d, store, scope, access) = setup(&paths);
    bind(&paths, Some("mira"));
    let keys = HOSTS.map(|host| {
        let Action::Context(request) =
            stage_host(&paths, &store, host, "7", "UserPromptSubmit", Some(&access))
        else {
            panic!("missing prompt from {host:?}")
        };
        request.key
    });
    assert_eq!(keys.iter().collect::<BTreeSet<_>>().len(), HOSTS.len());
    for host in HOSTS.into_iter().rev() {
        assert!(matches!(
            stage_host(&paths, &store, host, "7", "Stop", Some(&access)),
            Action::Wake
        ));
    }
    stage_host(&paths, &store, Host::Agy, "9", "UserPromptSubmit", None);
    for key in &keys {
        let pair = store.persona_pair(key, None).unwrap().unwrap();
        assert_eq!(pair.prompt.text, "private question");
        assert_eq!(pair.reply.unwrap().text, "private answer");
    }
    drain_work(&d, &store).unwrap();
    let ids = work_ids(&d, scope);
    assert_eq!(ids.len(), 6);
    d.drain_personas();
    let turns = store.persona_turns(scope, &ids).unwrap();
    assert_eq!(turns.len(), 3);
    let persona = psynive_core::SharedPersona::open(
        &paths.root.join("personas/mira"),
        d.shared_core().unwrap().clone(),
    )
    .unwrap();
    for (i, key) in keys.iter().enumerate() {
        for id in [ids[i], ids[5 - i]] {
            let linked = store.persona_turns(scope, &[id]).unwrap();
            assert_eq!(linked[0].turn, *key);
            assert_eq!(linked[0].destination, Destination::Committed("mira".into()));
            assert!(
                persona
                    .turn_inputs("memnive-user", &linked[0].utterance_key)
                    .unwrap()
                    .is_some()
            );
        }
    }
}

#[test]
fn either_save_order_survives_cleanup_restart_and_rebinding() {
    for work_first in [true, false] {
        let (_temp, paths) = home();
        let (mut dispatcher, store, scope, access) = setup(&paths);
        let root = paths.root.join("capture/persona");
        assert!(matches!(
            stage(
                &paths,
                &store,
                "work-only",
                "UserPromptSubmit",
                Some(&access)
            ),
            Action::None
        ));
        drain_work(&dispatcher, &store).unwrap();
        assert!(!root.exists());

        assert!(!paths.root.join("capture/persona-links.v1.sqlite").exists());
        bind(&paths, Some("mira"));
        let Action::Context(first) =
            stage(&paths, &store, "pair", "UserPromptSubmit", Some(&access))
        else {
            panic!("missing prompt")
        };
        stage(&paths, &store, "pair", "Stop", Some(&access));
        if work_first {
            drain_work(&dispatcher, &store).unwrap();
            let ids = work_ids(&dispatcher, scope);
            let pending = store.persona_turns(scope, &ids).unwrap();
            assert_eq!(pending.len(), 1);
            assert_eq!(pending[0].destination, Destination::Pending("mira".into()));
        } else {
            dispatcher.drain_personas();
            let count: i64 = index(&paths)
                .query_row("SELECT count(*) FROM originals", [], |row| row.get(0))
                .unwrap();
            assert_eq!(count, 0);
            bind(&paths, None);
            bind(&paths, Some("yuki"));
        }
        expire_receipts(&paths, &store);
        drop(store);
        drop(dispatcher);
        let mut dispatcher = open(&paths);
        let store = Store::for_home(&paths.home).unwrap();
        store.cleanup_on_startup().unwrap();
        if work_first {
            // Simulate a failed link write after SDK commit. The signed pair must survive.
            index(&paths).execute_batch("CREATE TRIGGER block_commit BEFORE INSERT ON committed BEGIN SELECT RAISE(ABORT,'blocked'); END;").unwrap();
            dispatcher.drain_personas();
            assert!(root.join(format!("pending/{}.json", first.key)).exists());
            let db =
                rusqlite::Connection::open(paths.root.join("personas/mira/persona.db")).unwrap();
            let count: i64 = db
                .query_row("SELECT count(*) FROM shared_turn", [], |row| row.get(0))
                .unwrap();
            assert_eq!(count, 1);
            let ids = work_ids(&dispatcher, scope);
            let pending = store.persona_turns(scope, &ids).unwrap();
            assert_eq!(pending[0].destination, Destination::Pending("mira".into()));
            index(&paths)
                .execute_batch("DROP TRIGGER block_commit")
                .unwrap();
            drop(db);
            drop(dispatcher);
            bind(&paths, None);
            bind(&paths, Some("yuki"));
            dispatcher = open(&paths);
            dispatcher.drain_personas();
        } else {
            drain_work(&dispatcher, &store).unwrap();
        }
        expire_receipts(&paths, &store);
        drop(store);
        drop(dispatcher);

        let dispatcher = open(&paths);
        let store = Store::for_home(&paths.home).unwrap();
        store.cleanup_on_startup().unwrap();
        let ids = work_ids(&dispatcher, scope);
        assert_eq!(ids.len(), 3);
        assert!(store.persona_turns(scope, &ids[..1]).unwrap().is_empty());
        assert!(
            store
                .persona_turns(Uuid::now_v7(), &ids)
                .unwrap()
                .is_empty()
        );
        let turns = store.persona_turns(scope, &ids).unwrap();
        assert_eq!(turns.len(), 1);
        for id in &ids[1..] {
            assert_eq!(store.persona_turns(scope, &[*id, *id]).unwrap(), turns);
        }
        let turn = &turns[0];
        assert_eq!(turn.turn, first.key);
        assert_eq!(turn.destination, Destination::Committed("mira".into()));
        let dir = paths.root.join("personas/mira");
        let persona =
            psynive_core::SharedPersona::open(&dir, dispatcher.shared_core().unwrap().clone())
                .unwrap();
        assert!(
            persona
                .turn_inputs("memnive-user", &turn.utterance_key)
                .unwrap()
                .is_some()
        );
        assert!(matches!(
            stage(&paths, &store, "pair", "UserPromptSubmit", None),
            Action::None
        ));
        let data = fs::read(paths.root.join("capture/persona-links.v1.sqlite")).unwrap();
        assert!(!String::from_utf8_lossy(&data).contains("private"));
    }
}

#[test]
fn blocked_publication_never_resaves_a_forgotten_original() {
    for marker in [false, true] {
        let (_temp, paths) = home();
        let (mut dispatcher, store, scope, access) = setup(&paths);
        bind(&paths, Some("mira"));
        stage(&paths, &store, "pair", "UserPromptSubmit", Some(&access));
        stage(&paths, &store, "pair", "Stop", None);
        dispatcher.drain_personas();
        let db = index(&paths);
        db.execute_batch("CREATE TRIGGER block_link BEFORE INSERT ON originals BEGIN SELECT RAISE(ABORT,'blocked'); END;").unwrap();

        let entry = store.next(&mut None).unwrap().unwrap();
        drain_work(&dispatcher, &store).unwrap();
        assert!(!store.has_pending().unwrap());
        let ids = work_ids(&dispatcher, scope);
        assert_eq!(ids.len(), 1);
        assert_eq!(
            store
                .turn_receipt(&entry.prepared)
                .unwrap()
                .inputs
                .get(&ids[0]),
            Some(&scope)
        );
        assert_eq!(
            store.persona_turns(scope, &ids).unwrap()[0].destination,
            Destination::Committed("mira".into())
        );
        if marker {
            let record = crate::capture::Record {
                source: "claude-code".into(),
                session: "session".into(),
                turn: "pair".into(),
                directory: paths.home.to_str().unwrap().into(),
                body: crate::capture::Content::ForgetTurn,
            };
            store
                .enqueue(Host::ClaudeCode.permission_source(), &json!({}), &record)
                .unwrap();
            capture_queue::expire_forgotten_turns(
                &dispatcher.work,
                &store,
                dispatcher.core().unwrap(),
                dispatcher.environment_id().unwrap(),
                &Cancel::new(),
                chrono::Utc::now().timestamp_millis(),
            )
            .unwrap();
        } else {
            dispatcher
                .core()
                .unwrap()
                .forget(
                    ScopeId::from_bytes(*scope.as_bytes()),
                    &[memnive_core::InputId::from_bytes(*ids[0].as_bytes())],
                    &Cancel::new(),
                )
                .unwrap();
        }
        assert!(work_ids(&dispatcher, scope).is_empty());
        drop(store);
        drop(dispatcher);
        db.execute_batch("DROP TRIGGER block_link").unwrap();
        drop(db);

        let dispatcher = open(&paths);
        let store = Store::for_home(&paths.home).unwrap();
        store.cleanup_on_startup().unwrap();
        drain_work(&dispatcher, &store).unwrap();
        expire_receipts(&paths, &store);
        assert!(work_ids(&dispatcher, scope).is_empty());
        assert_eq!(
            store.persona_turns(scope, &ids).unwrap()[0].destination,
            Destination::Committed("mira".into())
        );
    }
}

#[test]
fn replay_after_failed_staging_links_the_previously_receipted_input() {
    let (_temp, paths) = home();
    let (mut dispatcher, store, scope, access) = setup(&paths);
    bind(&paths, Some("mira"));
    let root = paths.root.join("capture/persona");
    fs::write(&root, b"blocked").unwrap();
    let input = json!({"cwd":paths.home, "session_id":"session", "turn_id":"pair",
        "hook_event_name":"UserPromptSubmit", "prompt":"private question"});
    let event = capture_event(Host::ClaudeCode, &input).unwrap().unwrap();
    assert!(store.stage_persona(&event).is_err());
    store
        .enqueue(
            Host::ClaudeCode.permission_source(),
            &json!({"memoryAccess":access}),
            &event.into_record().unwrap(),
        )
        .unwrap();
    fs::remove_file(root).unwrap();
    drain_work(&dispatcher, &store).unwrap();
    let ids = work_ids(&dispatcher, scope);
    assert_eq!(ids.len(), 1);
    assert_eq!(
        store.persona_turns(scope, &ids).unwrap()[0].destination,
        Destination::Unstaged
    );

    stage(&paths, &store, "pair", "UserPromptSubmit", None);
    assert_eq!(
        store.persona_turns(scope, &ids).unwrap()[0].destination,
        Destination::Pending("mira".into())
    );
    stage(&paths, &store, "pair", "Stop", None);
    dispatcher.drain_personas();
    expire_receipts(&paths, &store);
    let turns = store.persona_turns(scope, &ids).unwrap();
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].destination, Destination::Committed("mira".into()));
}

#[cfg(feature = "mcp")]
#[path = "persona_notes.rs"]
mod persona_notes;

#[path = "persona_restore.rs"]
mod persona_restore;

#[test]
fn incomplete_persona_recovery_rechecks_references_and_limits_the_archive() {
    use crate::capture::persona_links::ForgetIntent;
    let (_temp, paths) = home();
    let (mut d, store, scope, _) = setup(&paths);
    let mut admin = cli(&mut d, "global-admin");
    let method = "admin.persona.recover";
    let personas = paths.root.join("personas");
    for id in ["first", "second"] {
        ensure_private_directory(&personas.join(id)).unwrap();
    }
    let plan = json!({"dryRun":true,"personaId":"first"});
    let discard = |preview: Value| {
        json!({"dryRun":false,"discardIncompletePersonas":true,
        "personaId":"first","expectedIncompletePersonasDigest":preview["incompletePersonasDigest"]})
    };
    let all = d.call(&mut admin, method, json!({"dryRun":true}));
    assert_eq!(
        all["incompletePersonas"],
        json!([{"personaId":"first"},{"personaId":"second"}])
    );
    d.expect_error("CONFLICT", &mut admin, method, discard(all));
    for field in ["selection", "learning", "embedding"] {
        let mut settings = d.config().unwrap();
        settings.persona_id = (field == "selection").then(|| "first".into());
        settings.persona_learning.clear();
        settings.persona_embedding.clear();
        if field == "learning" {
            settings.persona_learning.insert("first".into(), true);
        }
        if field == "embedding" {
            settings.persona_embedding.insert("first".into(), true);
        }
        config::save(&paths.root.join("config.json"), &settings).unwrap();
        let apply = discard(d.persona_recover(&plan).unwrap());
        assert_eq!(d.persona_recover(&apply).unwrap_err().code, "CONFLICT");
    }
    let mut settings = d.config().unwrap();
    settings.persona_embedding.clear();
    config::save(&paths.root.join("config.json"), &settings).unwrap();
    bind(&paths, Some("first"));
    assert!(matches!(
        stage(&paths, &store, "staged", "UserPromptSubmit", None),
        Action::Context(_)
    ));
    bind(&paths, None);
    let review = d.persona_recover(&plan).unwrap();
    let apply = discard(review.clone());
    assert_eq!(d.persona_recover(&apply).unwrap_err().code, "CONFLICT");
    d.persona_recover(
        &json!({"dryRun":false,"personaId":"first","discardUndeliverableTurns":true,
        "expectedUndeliverableDigest":review["undeliverableDigest"]}),
    )
    .unwrap();
    let intent = store
        .begin_forgetting(&ForgetIntent {
            scope,
            originals: Vec::new(),
            pending: [("a".repeat(64), Some("first".into()))].into(),
            saved: Default::default(),
        })
        .unwrap();
    assert_eq!(d.persona_recover(&apply).unwrap_err().code, "CONFLICT");
    store.end_forgetting(intent).unwrap();
    let urgent = paths.root.join("capture/forget-urgent");
    ensure_private_directory(&urgent).unwrap();
    fs::write(urgent.join(".DS_Store"), b"stray").unwrap();
    for extension in ["json", "invalid"] {
        let marker = urgent.join(format!("{}.{extension}", Uuid::new_v4()));
        fs::write(&marker, b"broken").unwrap();
        assert_eq!(d.persona_recover(&apply).unwrap_err().code, "CONFLICT");
        fs::remove_file(marker).unwrap();
    }
    assert!(!paths.incomplete_journal().exists());
    let result = d.call(&mut admin, method, apply);
    assert!(
        Path::new(result["archivePath"].as_str().unwrap())
            .join("personas/first")
            .exists()
    );
    assert!(personas.join("second").exists());
}

#[test]
fn http_recovery_after_capture_off_on_cannot_save_pending_originals() {
    let (_temp, paths) = home();
    let (mut d, store, log, access) = setup(&paths);
    let mut input = persona_hello(&paths);
    input["memoryAccess"] = json!(access);
    input["personaSelection"] = json!(PersonaSelection::Explicit("mira".into()));
    let (mut session, _) = hello(&mut d, input);
    let pair = json!({"session":"a".repeat(64),"turn":"b".repeat(64),"fingerprint":"c".repeat(64),
        "prompt":"hello","reply":"world"});
    let db = rusqlite::Connection::open(&paths.database).unwrap();
    db.execute_batch(&format!("CREATE TRIGGER interrupt BEFORE INSERT ON memory_input WHEN new.scope_id=x'{}' BEGIN SELECT RAISE(ABORT,'blocked'); END;",log.simple())).unwrap();
    assert!(
        d.send(&mut session, "persona.http-turn", pair.clone())
            .get("error")
            .is_some()
    );
    assert_eq!(store.persona_keys().unwrap().count(), 1);
    assert_persona_retry(&d);
    assert!(work_ids(&d, log).is_empty());
    let mut admin = cli(&mut d, "global-admin");
    for enabled in [false, true] {
        d.call(
            &mut admin,
            "admin.scope.update",
            json!({"scopeId":log,"allowCapture":enabled}),
        );
    }
    db.execute_batch("DROP TRIGGER interrupt").unwrap();
    d.recover_personas();
    assert_eq!(d.persona_retry_delay(), None);
    assert_eq!(store.persona_keys().unwrap().count(), 0);
    assert_eq!(
        d.call(&mut session, "persona.http-turn", pair)["captured"],
        false
    );
    assert!(work_ids(&d, log).is_empty());
    assert_eq!(store.persona_keys().unwrap().count(), 0);
}

#[test]
fn persona_delete_rechecks_revision_and_signed_turns_then_preserves_work_and_other_personas() {
    let (_temp, paths) = home();
    let (mut d, store, scope, access) = setup(&paths);
    let mut admin = cli(&mut d, "global-admin");
    let method = "admin.persona.delete";
    let preview = json!({"personaId":"mira","dryRun":true});
    let execute = |plan: &Value| {
        json!({"personaId":"mira","dryRun":false,
        "expectedConfigRevision":plan["configRevision"], "expectedDeleteDigest":plan["deleteDigest"]})
    };
    for id in ["mira", "yuki"] {
        bind(&paths, Some(id));
        stage(&paths, &store, id, "UserPromptSubmit", Some(&access));
        stage(&paths, &store, id, "Stop", Some(&access));
    }
    drain_work(&d, &store).unwrap();
    d.drain_personas();
    let work = work_ids(&d, scope);
    assert!(!work.is_empty());
    let committed = |id| {
        index(&paths)
            .query_row(
                "SELECT count(*) FROM committed WHERE persona=?",
                [id],
                |row| row.get::<_, i64>(0),
            )
            .unwrap()
    };
    assert_eq!(committed("mira"), 1);
    let before = d.call(&mut admin, method, preview.clone());
    bind(&paths, Some("mira"));
    d.expect_error("CONFLICT", &mut admin, method, execute(&before));
    stage(&paths, &store, "late", "UserPromptSubmit", None);
    let before = d.call(&mut admin, method, preview.clone());
    assert_eq!(before["pendingTurns"], 1);
    stage(&paths, &store, "late", "Stop", None);
    d.expect_error("CONFLICT", &mut admin, method, execute(&before));
    assert!(store.has_pending_persona_turn("mira").unwrap());
    assert!(!paths.root.join("discarded-personas").exists());
    let plan = d.call(&mut admin, method, preview);
    let result = d.call(&mut admin, method, execute(&plan));
    assert_eq!(result["pendingTurns"], 1);
    assert!(!store.has_pending_persona_turn("mira").unwrap());
    assert_eq!(committed("mira"), 0);
    assert_eq!(committed("yuki"), 1);
    assert_eq!(work_ids(&d, scope), work);
    assert!(paths.root.join("personas/yuki/persona.db").is_file());
    assert!(!paths.root.join("personas/mira").exists());
    d.call(
        &mut admin,
        "admin.persona.create",
        json!({"personaId":"mira","dryRun":false,
        "seedJson":json!({"name":"New","profile":"New","beliefs":[]}).to_string()}),
    );
    bind(&paths, Some("mira"));
    expire_receipts(&paths, &store);
    for turn in ["mira", "late"] {
        assert!(matches!(
            stage(&paths, &store, turn, "UserPromptSubmit", None),
            Action::None
        ));
    }
}

#[test]
fn persona_delete_accepts_pending_only_and_incomplete_targets() {
    let (_temp, paths) = home();
    let (mut d, store, _, _) = setup(&paths);
    bind(&paths, Some("mira"));
    stage(&paths, &store, "pending", "UserPromptSubmit", None);
    bind(&paths, Some("yuki"));
    fs::rename(paths.root.join("personas/mira"), paths.home.join("removed")).unwrap();
    crate::platform::ensure_private_directory(&paths.root.join("personas/partial")).unwrap();
    let mut admin = cli(&mut d, "global-admin");
    for id in ["mira", "partial"] {
        let method = "admin.persona.delete";
        let preview = json!({"personaId":id,"dryRun":true});
        let plan = d.call(&mut admin, method, preview.clone());
        assert_eq!(plan["directoryPresent"], id == "partial");
        assert_eq!(plan["pendingTurns"], u64::from(id == "mira"));
        d.call(&mut admin, method, json!({"personaId":id,"dryRun":false,
            "expectedConfigRevision":plan["configRevision"], "expectedDeleteDigest":plan["deleteDigest"]}));
        d.expect_error("NOT_FOUND", &mut admin, method, preview);
        assert_eq!(d.config().unwrap().persona_id.as_deref(), Some("yuki"));
    }
}
