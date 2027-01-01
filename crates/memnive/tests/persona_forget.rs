use super::*;
use memnive_core::InputId;
use memnive_protocol::relay::{CaptureReply as Reply, CaptureRequest as Request};

const PARTNER: &str = "memnive-user";

fn sdk(d: &CoreDispatcher<'_>, id: &str) -> SharedPersona {
    SharedPersona::open(
        &d.paths.root.join("personas").join(id),
        d.shared_core().unwrap().clone(),
    )
    .unwrap()
}

fn db(paths: &PlatformPaths) -> rusqlite::Connection {
    rusqlite::Connection::open(paths.root.join("personas/mira/persona.db")).unwrap()
}

fn conversation_len(d: &CoreDispatcher<'_>, scope: ScopeId) -> usize {
    d.core()
        .unwrap()
        .export_memories(scope, 100, None, &Cancel::new())
        .unwrap()
        .memories
        .len()
}

fn capture_pair(d: &CoreDispatcher<'_>, store: &Store, access: &MemoryAccess) -> String {
    let Action::Context(request) = stage(d.paths, store, "pair", "UserPromptSubmit", Some(access))
    else {
        panic!("missing prompt")
    };
    stage(d.paths, store, "pair", "Stop", Some(access));
    drain_work(d, store).unwrap();
    request.key
}

fn private_pair(d: &CoreDispatcher<'_>, key: &str) -> (ScopeId, [InputId; 2]) {
    let persona = sdk(d, "mira");
    let (u, r) = persona
        .turn_inputs(PARTNER, &crate::capture::persona::utterance_key(key))
        .unwrap()
        .unwrap();
    let scope = persona
        .scope_bindings(&Cancel::new())
        .unwrap()
        .into_iter()
        .find(|(_, p)| *p == ScopePurpose::Conversation(PARTNER.into()))
        .unwrap()
        .0;
    (scope, [u, r])
}

// SharedPersona has no learning entry point. Model the SDK's stored result
// with a real origin trace, without running reflection or invoking a model.
fn learn(paths: &PlatformPaths) {
    db(paths)
        .execute_batch(
            "
        INSERT INTO belief(statement,is_seed,partner_id) VALUES ('Derived belief',0,'memnive-user');
        INSERT INTO belief_trace(belief_id,trace_id,origin,stance)
        SELECT last_insert_rowid(),trace_id,1,'support' FROM experience_trace;
    ",
        )
        .unwrap();
}

fn worker_preview(d: &mut CoreDispatcher<'_>, mcp: &mut Session, scope: Uuid, id: Uuid) -> Value {
    d.call(
        mcp,
        "memory.forget",
        json!({"mode":"preview","scope":scope,"targets":[{"kind":"memory","id":id}]}),
    )
}

fn execute(preview: &Value) -> Value {
    json!({"mode":"execute","scope":preview["scope"],"ids":[preview["items"][0]["id"]],"confirmation":preview["confirmation"]})
}

#[test]
fn persona_confirmation_survives_other_previews_and_worker_restart() {
    let (_temp, paths) = home();
    let (mut d, store, scope, access) = setup(&paths);
    bind(&paths, Some("mira"));
    capture_pair(&d, &store, &access);
    d.drain_personas();
    let id = work_ids(&d, scope)[0];
    let mut mcp = claude(&mut d, &json!(access));
    let original = worker_preview(&mut d, &mut mcp, scope, id);
    assert_eq!(original["notices"][1]["code"], "PERSONA_TURNS");

    // Change just the value link so 257 distinct plans use the same work ID.
    let db = db(&paths);
    db.execute_batch("INSERT INTO value_trace SELECT 'v',trace_id,'support' FROM experience_trace")
        .unwrap();
    for n in 0..257 {
        db.execute("UPDATE value_trace SET value_id=?", [format!("v{n}")])
            .unwrap();
        worker_preview(&mut d, &mut mcp, scope, id);
    }
    d.expect_error("CONFLICT", &mut mcp, "memory.forget", execute(&original));
    db.execute_batch("DELETE FROM value_trace").unwrap();
    drop(db);
    d = restart_server(d);
    let mut mcp = claude(&mut d, &json!(access));
    d.call(&mut mcp, "memory.forget", execute(&original));
    assert!(!work_ids(&d, scope).contains(&id));
    assert!(sdk(&d, "mira").list_traces(PARTNER).unwrap().is_empty());
}

#[test]
fn local_bundle_restore_invalidates_persona_forget_even_for_an_identical_plan() {
    let (_temp, paths) = home();
    let (mut d, store, scope, access) = setup(&paths);
    bind(&paths, Some("mira"));
    capture_pair(&d, &store, &access);
    d.drain_personas();
    let id = work_ids(&d, scope)[0];
    let mut admin = cli(&mut d, "global-admin");
    let bundle = d.call(
        &mut admin,
        "admin.backup.create",
        json!({"kind":"manual","format":"local-bundle"}),
    );
    let backup = &bundle["backupId"];
    // Cover both the initial epoch and a subsequent UUID-to-UUID rotation.
    for _ in 0..2 {
        let mut mcp = claude(&mut d, &json!(access));
        let original = worker_preview(&mut d, &mut mcp, scope, id);
        assert_eq!(original["notices"][1]["code"], "PERSONA_TURNS");
        let restore = "admin.backup.restore";
        let plan = d.call(
            &mut admin,
            restore,
            json!({"backupId":backup,"dryRun":true}),
        );
        d.call(&mut admin, restore, json!({"backupId":backup,"confirmedBackupId":backup,
            "expectedConfigRevision":plan["configRevision"],"confirmedManifestDigest":plan["manifestDigest"]}));
        admin = cli(&mut d, "global-admin");
        let mut mcp = claude(&mut d, &json!(access));
        let stale = d.send(&mut mcp, "memory.forget", execute(&original));
        assert_error("CONFLICT", &stale);
        assert_eq!(stale["error"]["data"]["reason"], "CONFIRMATION_REQUIRED");
        assert!(work_ids(&d, scope).contains(&id));
        let fresh = worker_preview(&mut d, &mut mcp, scope, id);
        assert_eq!(fresh["items"], original["items"]);
        assert_eq!(fresh["notices"], original["notices"]);
    }
}

#[tokio::test]
async fn either_work_original_forgets_the_pair_and_belief_but_keeps_the_note() {
    for selected in [0, 1] {
        let (_temp, paths) = home();
        let (mut d, store, scope, access) = setup(&paths);
        bind(&paths, Some("mira"));
        let key = capture_pair(&d, &store, &access);
        sdk(&d, "mira")
            .record_note(PARTNER, "Keep this note", 1, &Cancel::new())
            .unwrap();
        d.drain_personas();
        let (conversation, pair) = private_pair(&d, &key);
        let ids = work_ids(&d, scope);
        assert_eq!(ids.len(), 2);
        let current = context_value(&mut d, &store, "current", "session");
        let current = current.as_str().unwrap();
        assert!(current.contains("Keep this note"));
        assert!(!current.contains("private question") && !current.contains("private answer"));
        let before = context(&mut d, &store, "before");
        assert!(before.contains("private question") && before.contains("private answer"));
        bind(&paths, Some("yuki"));
        let mut mcp = claude(&mut d, &json!(access));
        let reference = format!("m_{}", ids[selected].simple());
        let request = json!({"action":"preview","refs":[reference],"scope":"archive"});
        let old = tool(&mut d, &mut mcp, "memory_forget", request.clone()).await;
        let stale = &old["structuredContent"]["nextCalls"][0]["arguments"];
        assert_eq!(stale["scope"], "archive", "{old}");
        learn(&paths);
        let refused = tool(&mut d, &mut mcp, "memory_forget", stale.clone()).await;
        assert_eq!(refused["isError"], true, "{refused}");
        assert!(refused.to_string().contains("preview again"), "{refused}");
        assert_eq!(work_ids(&d, scope), ids);
        assert_eq!(sdk(&d, "mira").list_traces(PARTNER).unwrap().len(), 1);
        let preview = tool(&mut d, &mut mcp, "memory_forget", request).await;
        let text = preview["content"][0]["text"].as_str().unwrap();
        assert!(
            text.contains("both the utterance and reply")
                && text.contains("1 belief, 1 belief or value link and 1 trace"),
            "{text}"
        );
        let bodies = ["private question", "private answer"];
        assert!(text.contains(bodies[selected]));
        assert!(!preview.to_string().contains(bodies[1 - selected]));
        assert!(!preview.to_string().contains("Derived belief"));
        let call = preview["structuredContent"]["nextCalls"][0]["arguments"].clone();
        bind(&paths, None);
        let done = tool(&mut d, &mut mcp, "memory_forget", call).await;
        assert_eq!(
            done["structuredContent"]["forgotten"],
            json!([reference]),
            "{done}"
        );
        assert_eq!(work_ids(&d, scope), [ids[1 - selected]]);
        for id in pair {
            assert!(
                d.core()
                    .unwrap()
                    .get(conversation, id, &Cancel::new())
                    .unwrap()
                    .is_none()
            );
        }
        assert!(sdk(&d, "mira").list_traces(PARTNER).unwrap().is_empty());
        assert_eq!(
            db(&paths)
                .query_row("SELECT count(*) FROM belief", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            0
        );
        bind(&paths, Some("mira"));
        // Check retention and deletion in a fresh session so delta suppression cannot mask either.
        let after = context_value(&mut d, &store, "after", "verify-forgotten");
        let after = after.as_str().unwrap();
        assert!(after.contains("Keep this note"));
        assert!(!after.contains("private question") && !after.contains("private answer"));
    }
}

#[test]
fn pending_turn_cannot_be_delivered_or_replayed_after_restart() {
    let (_temp, paths) = home();
    let (mut d, store, scope, access) = setup(&paths);
    bind(&paths, Some("mira"));
    let key = capture_pair(&d, &store, &access);
    let mut mcp = claude(&mut d, &json!(access));
    let id = work_ids(&d, scope)[0];
    let preview = worker_preview(&mut d, &mut mcp, scope, id);
    assert_eq!(preview["notices"][1]["code"], "PERSONA_PENDING");
    d.call(&mut mcp, "memory.forget", execute(&preview));
    assert!(store.persona_pair(&key, None).unwrap().is_none());
    drop(d);
    expire_receipts(&paths, &store);
    store.cleanup_on_startup().unwrap();
    let mut d = open(&paths);
    d.drain_personas();
    for event in ["UserPromptSubmit", "Stop"] {
        assert!(matches!(
            stage(&paths, &store, "pair", event, None),
            Action::None
        ));
    }
    d.drain_personas();
    assert!(
        sdk(&d, "mira")
            .turn_inputs(PARTNER, &crate::capture::persona::utterance_key(&key))
            .unwrap()
            .is_none()
    );
}

fn assert_snapshot_blocked(d: &CoreDispatcher<'_>) {
    let snapshot = d.paths.root.join("snapshot");
    fs::create_dir(&snapshot).unwrap();
    let Err(error) = d.snapshot(Some(&snapshot), &Cancel::new()) else {
        panic!("snapshot included an unfinished forget");
    };
    assert!(
        error
            .to_string()
            .contains("Local forget requests are pending"),
        "{error}"
    );
    assert!(!snapshot.join("backup").exists());
}

#[test]
fn recovery_finishes_before_scopes_are_offered_in_either_order() {
    for persona_first in [true, false] {
        let (_temp, paths) = home();
        let (mut d, store, scope, access) = setup(&paths);
        bind(&paths, Some("mira"));
        let key = capture_pair(&d, &store, &access);
        d.drain_personas();
        let (conversation, pair) = private_pair(&d, &key);
        let ids = work_ids(&d, scope);
        let mut mcp = claude(&mut d, &json!(access));
        let preview = worker_preview(&mut d, &mut mcp, scope, ids[0]);
        let work = rusqlite::Connection::open(&paths.database).unwrap();
        let persona = db(&paths);
        if persona_first {
            work.execute_batch(&format!("CREATE TRIGGER interrupt BEFORE DELETE ON memory_input WHEN old.scope_id=x'{}' BEGIN SELECT RAISE(ABORT,'blocked'); END;",scope.simple())).unwrap();
        } else {
            persona.execute_batch("CREATE TRIGGER interrupt BEFORE INSERT ON forgotten_input BEGIN SELECT RAISE(ABORT,'blocked'); END;").unwrap();
        }
        let accepted = d.send(&mut mcp, "memory.forget", execute(&preview));
        assert_error("FAILED_PRECONDITION", &accepted);
        let data = &accepted["error"]["data"];
        assert_eq!(data["reason"], "CAPTURE_DELIVERY_FAILED");
        assert_eq!(data["retryable"], false);
        assert_eq!(data["values"]["kind"], "ForgettingAccepted");
        assert_eq!(
            data["values"]["ids"],
            if persona_first {
                json!([])
            } else {
                json!([ids[0]])
            }
        );
        assert_eq!(store.unfinished_forgetting().unwrap().len(), 1);
        assert_eq!(store.pending_forgets().unwrap(), 1);
        assert_eq!(store.prepare_switch().unwrap().pending.forgets, 1);
        assert!(Store::refuse_pending_forgets(&paths).is_err());
        assert_snapshot_blocked(&d);
        assert_eq!(
            work_ids(&d, scope),
            if persona_first {
                ids.clone()
            } else {
                vec![ids[1]]
            }
        );
        assert_eq!(
            sdk(&d, "mira").list_traces(PARTNER).unwrap().is_empty(),
            persona_first
        );
        drop(d);
        let mut d = open(&paths);
        d.drain_personas();
        let mut mcp = claude(&mut d, &json!(access));
        assert_eq!(
            d.call(&mut mcp, "session.get", json!({}))["writeScopes"],
            json!([])
        );
        if persona_first {
            work.execute_batch("DROP TRIGGER interrupt").unwrap();
        } else {
            assert_eq!(work_ids(&d, scope), [ids[1]]);
            persona.execute_batch("DROP TRIGGER interrupt").unwrap();
        }
        drop(work);
        drop(persona);
        drop(d);
        let mut d = open(&paths);
        d.drain_personas();
        assert!(store.unfinished_forgetting().unwrap().is_empty());
        Store::refuse_pending_forgets(&paths).unwrap();
        let mut mcp = claude(&mut d, &json!(access));
        assert_eq!(
            d.call(&mut mcp, "session.get", json!({}))["writeScopes"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(work_ids(&d, scope), [ids[1]]);
        for id in pair {
            assert!(
                d.core()
                    .unwrap()
                    .get(conversation, id, &Cancel::new())
                    .unwrap()
                    .is_none()
            );
        }
        let again = worker_preview(&mut d, &mut mcp, scope, ids[1]);
        d.call(&mut mcp, "memory.forget", execute(&again));
        assert!(work_ids(&d, scope).is_empty());
    }
}

#[test]
fn forget_preview_distinguishes_a_broken_persona_from_a_missing_one() {
    let (_temp, paths) = home();
    let (mut d, store, scope, access) = setup(&paths);
    bind(&paths, Some("mira"));
    capture_pair(&d, &store, &access);
    d.drain_personas();
    let id = work_ids(&d, scope)[0];
    let mut mcp = claude(&mut d, &json!(access));
    let dir = paths.root.join("personas/mira");
    fs::write(dir.join("persona.db"), b"broken database").unwrap();
    d.expect_error(
        "INTERNAL",
        &mut mcp,
        "memory.forget",
        json!({"mode":"preview","scope":scope,"targets":[{"kind":"memory","id":id}]}),
    );
    assert!(work_ids(&d, scope).contains(&id));
    fs::remove_dir_all(dir).unwrap();
    let preview = worker_preview(&mut d, &mut mcp, scope, id);
    assert!(
        preview["notices"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["code"] == "PERSONA_UNAVAILABLE")
    );
}

#[tokio::test]
async fn unavailable_persona_warns_and_work_only_keeps_the_old_preview() {
    for linked in [false, true] {
        let (_temp, paths) = home();
        let (mut d, store, scope, access) = setup(&paths);
        if linked {
            bind(&paths, Some("mira"));
            capture_pair(&d, &store, &access);
            d.drain_personas();
            fs::remove_dir_all(paths.root.join("personas/mira")).unwrap();
        } else {
            stage(&paths, &store, "solo", "UserPromptSubmit", Some(&access));
            drain_work(&d, &store).unwrap();
        }
        let id = work_ids(&d, scope)[0];
        let mut mcp = claude(&mut d, &json!(access));
        let preview = tool(
            &mut d,
            &mut mcp,
            "memory_forget",
            json!({"action":"preview","refs":[format!("m_{}",id.simple())]}),
        )
        .await;
        assert_eq!(
            preview
                .to_string()
                .contains("persona copy could not be reached"),
            linked,
            "{preview}"
        );
        assert_eq!(
            preview["structuredContent"]["notices"]
                .as_array()
                .unwrap()
                .len(),
            if linked { 2 } else { 1 }
        );
        let call = preview["structuredContent"]["nextCalls"][0]["arguments"].clone();
        assert_eq!(
            tool(&mut d, &mut mcp, "memory_forget", call).await["isError"],
            false
        );
        assert!(!work_ids(&d, scope).contains(&id));
    }
}

#[test]
fn persona_releases_old_text_without_a_config_file() {
    let (_temp, paths) = home();
    let (mut d, store, _, _) = setup(&paths);
    bind(&paths, Some("mira"));
    let config = paths.root.join("config.json");
    let Action::Context(first) = stage(&paths, &store, "first", "UserPromptSubmit", None) else {
        panic!("missing prompt")
    };
    stage(&paths, &store, "first", "Stop", None);
    d.drain_personas();
    let (scope, pair) = private_pair(&d, &first.key);
    for i in 0..20 {
        for event in ["UserPromptSubmit", "Stop"] {
            stage(&paths, &store, &format!("later-{i}"), event, None);
        }
    }
    // The signed prompts already identify the persona. Recovery and retention
    // can finish even if the selection file disappears before delivery.
    fs::remove_file(&config).unwrap();
    d.drain_personas();
    assert!(!config.exists());
    assert_eq!(conversation_len(&d, scope), 40);
    for id in pair {
        assert!(
            d.core()
                .unwrap()
                .get(scope, id, &Cancel::new())
                .unwrap()
                .is_none()
        );
    }
}

#[test]
fn direct_forget_does_not_report_acceptance_before_marker_commit() {
    let (_temp, paths) = home();
    let (mut d, _, _, access) = setup(&paths);
    bind(&paths, Some("mira"));
    let mut mcp = claude(&mut d, &json!(access));
    let notes = d.persona_generation("mira").unwrap();
    let id = sdk(&d, "mira")
        .record_note(PARTNER, "keep", 1, &Cancel::new())
        .unwrap();
    let preview = worker_preview(&mut d, &mut mcp, notes, Uuid::from_bytes(*id.as_bytes()));
    db(&paths).execute_batch("CREATE TRIGGER stop_marker BEFORE INSERT ON forgotten_input BEGIN SELECT RAISE(ABORT, 'blocked'); END;").unwrap();
    let result = d.send(&mut mcp, "memory.forget", execute(&preview));
    assert_error("INTERNAL", &result);
    assert_ne!(
        result["error"]["data"]["values"]["kind"],
        "ForgettingAccepted"
    );
    assert_eq!(work_ids(&d, notes), [Uuid::from_bytes(*id.as_bytes())]);
}

#[test]
fn background_recovery_finishes_direct_forgetting_without_a_queued_turn() {
    let (_temp, paths) = home();
    let (mut d, store, _, access) = setup(&paths);
    bind(&paths, Some("mira"));
    let mut mcp = claude(&mut d, &json!(access));
    let notes = d.persona_generation("mira").unwrap();
    let id = sdk(&d, "mira")
        .record_note(PARTNER, "private", 1, &Cancel::new())
        .unwrap();
    let preview = worker_preview(&mut d, &mut mcp, notes, Uuid::from_bytes(*id.as_bytes()));
    let work = rusqlite::Connection::open(&paths.database).unwrap();
    work.execute_batch(
        "CREATE TRIGGER stop_delete BEFORE DELETE ON memory_input
        BEGIN SELECT RAISE(ABORT, 'blocked'); END;",
    )
    .unwrap();
    let accepted = d.send(&mut mcp, "memory.forget", execute(&preview));
    assert_error("FAILED_PRECONDITION", &accepted);
    let data = &accepted["error"]["data"];
    assert_eq!(data["retryable"], false);
    assert_eq!(data["reason"], "CAPTURE_DELIVERY_FAILED");
    assert_eq!(
        data["values"],
        json!({"kind":"ForgettingAccepted","ids":[id.to_string()]})
    );
    let pending = || {
        db(&paths)
            .query_row(
                "SELECT memory_cleaned = 0 FROM forgotten_input WHERE input_id = ?",
                [id],
                |row| row.get::<_, bool>(0),
            )
            .unwrap()
    };
    assert!(pending());
    assert!(store.unfinished_forgetting().unwrap().is_empty());
    assert!(d.persona_delivery_delay().is_none());
    assert_persona_retry(&d);
    // A Hook wake can scan an empty queue before the cleanup deadline.
    d.drain_personas();
    assert_persona_retry(&d);
    bind(&paths, None);
    d.recover_personas();
    assert!(pending());
    assert_persona_retry(&d);
    work.execute_batch("DROP TRIGGER stop_delete").unwrap();
    d.recover_personas();
    assert!(!pending());
    assert!(work_ids(&d, notes).is_empty());
    assert_eq!(d.persona_retry_delay(), None);
}

#[test]
fn startup_releases_unbound_personas_and_failed_release_retries_after_forget() {
    use psynive_core::{ContextDelivery, TurnMessage};

    let (_temp, paths) = home();
    let (d, store, scope, access) = setup(&paths);
    let cancel = Cancel::new();
    // Stop after SDK commit, without a pending delivery or a selected persona.
    let saved = |id| {
        let persona = sdk(&d, id);
        for i in 0..21 {
            persona
                .commit_turn(
                    PARTNER,
                    "session",
                    TurnMessage {
                        text: "private question",
                        occurred_at: i,
                        dedupe_key: Some(&format!("u-{i}")),
                    },
                    TurnMessage {
                        text: "private answer",
                        occurred_at: i,
                        dedupe_key: Some(&format!("r-{i}")),
                    },
                    ContextDelivery::NotSupplied,
                    &cancel,
                )
                .unwrap();
        }
        persona.scope_bindings(&cancel).unwrap()[0].0
    };
    let mira = saved("mira");
    let yuki = saved("yuki");
    drop(d);
    let persona = db(&paths);
    persona
        .execute_batch(
            "CREATE TRIGGER interrupt BEFORE UPDATE OF text_state ON shared_turn
             BEGIN SELECT RAISE(ABORT,'private question'); END;",
        )
        .unwrap();
    let mut d = open(&paths);
    let warnings = || {
        let log = fs::read_to_string(paths.root.join("logs/worker.v1.jsonl")).unwrap();
        assert!(!log.contains("private question") && !log.contains("private answer"));
        assert!(!log.contains("PERSONA_DELIVERY_FAILED"));
        log.matches("PERSONA_RELEASE_FAILED").count()
    };
    d.recover_personas();
    assert_eq!(conversation_len(&d, yuki), 40);
    assert_eq!(conversation_len(&d, mira), 42);
    assert_eq!(warnings(), 1);
    assert_persona_retry(&d);
    d.recover_personas();
    assert_eq!(warnings(), 1);

    bind(&paths, Some("mira"));
    let key = capture_pair(&d, &store, &access);
    d.drain_personas();
    assert!(store.persona_pair(&key, None).unwrap().is_none());
    assert_eq!(conversation_len(&d, mira), 44);
    assert_eq!(warnings(), 1);
    let mut mcp = claude(&mut d, &json!(access));
    let ids = work_ids(&d, scope);
    let preview = worker_preview(&mut d, &mut mcp, scope, ids[0]);
    d.call(&mut mcp, "memory.forget", execute(&preview));
    assert_eq!(work_ids(&d, scope), [ids[1]]);
    assert!(store.unfinished_forgetting().unwrap().is_empty());
    assert_eq!(conversation_len(&d, mira), 42);
    assert_eq!(warnings(), 1);

    persona.execute_batch("DROP TRIGGER interrupt").unwrap();
    let preview = worker_preview(&mut d, &mut mcp, scope, ids[1]);
    d.call(&mut mcp, "memory.forget", execute(&preview));
    assert_eq!(conversation_len(&d, mira), 40);
    assert_eq!(warnings(), 1);
}

#[test]
fn released_pair_still_reaches_provenance_and_equal_counts_cannot_reuse_a_ticket() {
    let (_temp, paths) = home();
    let (mut d, store, scope, access) = setup(&paths);
    bind(&paths, Some("mira"));
    let key = capture_pair(&d, &store, &access);
    d.drain_personas();
    let (conversation, pair) = private_pair(&d, &key);
    let selected = work_ids(&d, scope)[0];
    for i in 0..20 {
        for event in ["UserPromptSubmit", "Stop"] {
            stage(&paths, &store, &format!("later-{i}"), event, Some(&access));
        }
    }
    drain_work(&d, &store).unwrap();
    let originals = work_ids(&d, scope);
    assert_eq!(originals.len(), 42);
    let cancel = Cancel::new();
    let before = d.snapshot(None, &cancel).unwrap().0;
    d.drain_personas();
    // Releasing text must not fail an export of a work Scope in progress.
    assert_eq!(
        d.snapshot(None, &cancel).unwrap().0.deletions,
        before.deletions
    );
    assert_eq!(work_ids(&d, scope), originals);
    let core = d.core().unwrap();
    assert_eq!(conversation_len(&d, conversation), 40);
    for id in pair {
        assert!(core.get(conversation, id, &cancel).unwrap().is_none());
    }
    // Evidence linked before release would keep both originals.
    let persona = db(&paths);
    persona
        .execute(
            "INSERT INTO value_trace SELECT 'one',trace_id,'support'
             FROM experience_trace WHERE input_id=?",
            [pair[0]],
        )
        .unwrap();
    let mut mcp = claude(&mut d, &json!(access));
    let old = worker_preview(&mut d, &mut mcp, scope, selected);
    persona
        .execute_batch("UPDATE value_trace SET value_id='two'")
        .unwrap();
    let new = worker_preview(&mut d, &mut mcp, scope, selected);
    assert_eq!(old["notices"], new["notices"]);
    assert_eq!(new["notices"][1]["values"]["links"], 1);
    d.expect_error("CONFLICT", &mut mcp, "memory.forget", execute(&old));
    assert!(work_ids(&d, scope).contains(&selected));
    d.call(&mut mcp, "memory.forget", execute(&new));
    let remaining = sdk(&d, "mira").list_traces(PARTNER).unwrap();
    assert_eq!(remaining.len(), 20);
    assert!(remaining.iter().all(|trace| trace.input_id != pair[0]));
    assert_eq!(
        persona
            .query_row(
                "SELECT count(*) FROM recorded_input WHERE input_id IN (?,?)",
                pair,
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        0
    );
    assert_eq!(
        persona
            .query_row("SELECT count(*) FROM value_trace", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn mcp_cancels_a_queued_pair_without_delivering_it_during_scope_lookup() {
    for host in HOSTS {
        check_queued_forget(host).await;
    }
}

async fn check_queued_forget(host: Host) {
    let (_temp, paths) = home();
    let (mut d, store, scope, access) = setup(&paths);
    bind(&paths, Some("mira"));
    let Action::Context(prompt) =
        stage_host(&paths, &store, host, "1", "UserPromptSubmit", Some(&access))
    else {
        panic!("missing prompt")
    };
    stage_host(&paths, &store, host, "1", "Stop", Some(&access));
    drain_work(&d, &store).unwrap();
    let mut mcp = host_mcp(&mut d, host, &json!(access));
    let id = work_ids(&d, scope)[1];
    let preview = host_tool(
        &mut d,
        &mut mcp,
        host,
        "memory_forget",
        json!({"action":"preview","refs":[format!("m_{}",id.simple())]}),
    )
    .await;
    assert!(
        preview
            .to_string()
            .contains("neither the utterance nor the reply"),
        "{preview}"
    );
    let call = preview["structuredContent"]["nextCalls"][0]["arguments"].clone();
    let result = host_tool(&mut d, &mut mcp, host, "memory_forget", call).await;
    assert_eq!(result["isError"], false, "{result}");
    d.drain_personas();
    assert!(
        sdk(&d, "mira")
            .turn_inputs(
                PARTNER,
                &crate::capture::persona::utterance_key(&prompt.key)
            )
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn cui_cancels_a_queued_pair_without_delivering_it_during_scope_lookup() {
    let (_temp, paths) = home();
    let (mut d, store, scope, access) = setup(&paths);
    bind(&paths, Some("mira"));
    let key = capture_pair(&d, &store, &access);
    let id = work_ids(&d, scope)[1];
    let (mut session, _) = hello(
        &mut d,
        json!({
            "protocolVersion":1,"connectionKind":"scoped",
            "client":{"kind":"mcp","adapterId":crate::host::TOOL_ADAPTER},
            "projectPath":paths.home,"memoryAccess":access
        }),
    );
    let mut forget = async |input| {
        crate::mcp::mcp_peer::tool(&paths.home, None, "memory_forget", input, |request| {
            if request["method"] == "session.get" {
                assert_eq!(request["params"], json!({"workOnly":true}));
            }
            crate::worker::runtime::receive(&mut session, &mut d, request)
                .unwrap()
                .0
                .value
        })
        .await
    };
    let preview = forget(json!({"action":"preview","refs":[format!("m_{}",id.simple())]})).await;
    assert!(
        preview
            .to_string()
            .contains("neither the utterance nor the reply"),
        "{preview}"
    );
    let result = forget(preview["structuredContent"]["nextCalls"][0]["arguments"].clone()).await;
    assert_eq!(result["ok"], true, "{result}");
    d.drain_personas();
    assert!(store.persona_pair(&key, None).unwrap().is_none());
    assert!(
        sdk(&d, "mira")
            .turn_inputs(PARTNER, &crate::capture::persona::utterance_key(&key))
            .unwrap()
            .is_none()
    );
}

#[test]
fn interrupted_sdk_delivery_is_repaired_then_forgotten_even_after_rebinding() {
    for interrupt_sdk in [true, false] {
        let (_temp, paths) = home();
        let (mut d, store, scope, access) = setup(&paths);
        bind(&paths, Some("mira"));
        let key = capture_pair(&d, &store, &access);
        let persona = db(&paths);
        let links = index(&paths);
        if interrupt_sdk {
            // Core saved both inputs, then SDK provenance rolled back.
            persona.execute_batch("CREATE TRIGGER interrupt BEFORE INSERT ON shared_turn BEGIN SELECT RAISE(ABORT,'blocked'); END;").unwrap();
        } else {
            // SDK committed, then the Worker failed to publish the index row.
            links.execute_batch("CREATE TRIGGER interrupt BEFORE INSERT ON committed BEGIN SELECT RAISE(ABORT,'blocked'); END;").unwrap();
        }
        d.drain_personas();
        assert!(store.persona_pair(&key, None).unwrap().is_some());
        if interrupt_sdk {
            persona.execute_batch("DROP TRIGGER interrupt").unwrap();
        } else {
            links.execute_batch("DROP TRIGGER interrupt").unwrap();
        }
        bind(&paths, Some("yuki"));
        let mut mcp = claude(&mut d, &json!(access));
        let ids = work_ids(&d, scope);
        let preview = worker_preview(&mut d, &mut mcp, scope, ids[0]);
        assert_eq!(preview["notices"][1]["values"]["traces"], 1);
        let (conversation, pair) = private_pair(&d, &key);
        d.call(&mut mcp, "memory.forget", execute(&preview));
        d.drain_personas();
        assert!(store.persona_pair(&key, None).unwrap().is_none());
        for id in pair {
            assert!(
                d.core()
                    .unwrap()
                    .get(conversation, id, &Cancel::new())
                    .unwrap()
                    .is_none()
            );
        }
        assert!(sdk(&d, "mira").list_traces(PARTNER).unwrap().is_empty());
    }
}

#[test]
fn a_mixed_selection_checks_all_personas_before_deleting_and_counts_each_pair_once() {
    let (_temp, paths) = home();
    let (mut d, store, scope, access) = setup(&paths);
    for id in ["mira", "yuki"] {
        bind(&paths, Some(id));
        for event in ["UserPromptSubmit", "Stop"] {
            stage(&paths, &store, id, event, Some(&access));
        }
        drain_work(&d, &store).unwrap();
        d.drain_personas();
    }
    let ids = work_ids(&d, scope);
    assert_eq!(ids.len(), 4);
    let mut mcp = claude(&mut d, &json!(access));
    let targets: Vec<_> = ids
        .iter()
        .map(|id| json!({"kind":"memory","id":id}))
        .collect();
    let preview = json!({"mode":"preview","scope":scope,"targets":targets});
    let old = d.call(&mut mcp, "memory.forget", preview.clone());
    assert_eq!(old["notices"][1]["values"]["turns"], 2);
    let request = |preview: &Value| json!({"mode":"execute","scope":scope,"ids":ids,"confirmation":preview["confirmation"]});
    // Freeze the plan at the last check inside execute, then change only
    // the second persona before the Worker can apply it.
    let work_scope = ScopeId::from_bytes(*scope.as_bytes());
    let inputs: Vec<_> = ids
        .iter()
        .map(|id| InputId::from_bytes(*id.as_bytes()))
        .collect();
    let plan = d
        .turn_plan(work_scope, &inputs.iter().copied().collect())
        .unwrap();
    rusqlite::Connection::open(paths.root.join("personas/yuki/persona.db"))
        .unwrap()
        .execute_batch(
            "INSERT INTO value_trace SELECT 'new',trace_id,'support' FROM experience_trace;",
        )
        .unwrap();
    let error = d.forget_turns(work_scope, &inputs, plan).unwrap_err();
    assert_eq!(error.reason, Some("CONFIRMATION_REQUIRED"));
    assert!(store.unfinished_forgetting().unwrap().is_empty());
    assert_eq!(sdk(&d, "yuki").list_traces(PARTNER).unwrap().len(), 1);
    d.expect_error("CONFLICT", &mut mcp, "memory.forget", request(&old));
    assert_eq!(sdk(&d, "mira").list_traces(PARTNER).unwrap().len(), 1);
    assert_eq!(work_ids(&d, scope), ids);
    let new = d.call(&mut mcp, "memory.forget", preview);
    d.call(&mut mcp, "memory.forget", request(&new));
    assert!(work_ids(&d, scope).is_empty());
    for id in ["mira", "yuki"] {
        assert!(sdk(&d, id).list_traces(PARTNER).unwrap().is_empty());
    }
}

#[test]
fn missing_or_expired_staging_cannot_replay_a_forgotten_work_turn() {
    for failed in [true, false] {
        let (_temp, paths) = home();
        let (mut d, store, scope, access) = setup(&paths);
        bind(&paths, Some("mira"));
        let root = paths.root.join("capture/persona");
        if failed {
            fs::write(&root, b"blocked").unwrap();
            let input = json!({"cwd":paths.home,"session_id":"session","turn_id":"pair",
                "hook_event_name":"UserPromptSubmit","prompt":"private question"});
            let event = capture_event(Host::ClaudeCode, &input).unwrap().unwrap();
            assert!(store.stage_persona(&event).is_err());
            store
                .enqueue(
                    Host::ClaudeCode.permission_source(),
                    &json!({"memoryAccess":access}),
                    &event.into_record().unwrap(),
                )
                .unwrap();
            fs::remove_file(&root).unwrap();
        } else {
            stage(&paths, &store, "pair", "UserPromptSubmit", Some(&access));
        }
        bind(&paths, None);
        drain_work(&d, &store).unwrap();
        expire_receipts(&paths, &store);
        let id = work_ids(&d, scope)[0];
        let key = store.persona_turns(scope, &[id]).unwrap().remove(0).turn;
        let mut mcp = claude(&mut d, &json!(access));
        let preview = worker_preview(&mut d, &mut mcp, scope, id);
        d.call(&mut mcp, "memory.forget", execute(&preview));
        drop(d);
        expire_receipts(&paths, &store);
        let marker = fs::read_to_string(root.join(format!("forgotten/{key}.json"))).unwrap();
        assert!(!marker.contains("private question"));
        bind(&paths, Some("yuki"));
        let mut d = open(&paths);
        for event in ["UserPromptSubmit", "Stop"] {
            assert!(matches!(
                stage(&paths, &store, "pair", event, None),
                Action::None
            ));
        }
        d.drain_personas();
        assert!(
            sdk(&d, "yuki")
                .turn_inputs(PARTNER, &crate::capture::persona::utterance_key(&key))
                .unwrap()
                .is_none()
        );
    }
}

#[test]
fn damaged_receipts_and_restore_epoch_do_not_affect_manual_or_unlinked_work_forgets() {
    let (_temp, paths) = home();
    let (mut d, store, scope, grant) = setup(&paths);
    bind(&paths, Some("mira"));
    capture_pair(&d, &store, &grant);
    d.drain_personas();
    bind(&paths, None);
    stage(&paths, &store, "solo", "UserPromptSubmit", Some(&grant));
    drain_work(&d, &store).unwrap();
    let mut admin = cli(&mut d, "global-admin");
    let manual = project(&mut d, &mut admin, "work");
    let mut writer = claude(&mut d, &access(&["work"], &["work"], Some("work")));
    let saved = d.call(&mut writer, "memory.remember", json!({"body":"manual"}));
    let mut log = claude(&mut d, &json!(grant));
    fs::write(paths.root.join(relay::config::RESTORE_EPOCH), b"broken").unwrap();
    fs::write(
        paths
            .root
            .join(format!("capture/receipts/turn-{}.json", "a".repeat(64))),
        b"broken",
    )
    .unwrap();
    // Unlinked originals must not have to wait for a Hook either.
    let _lock = store.lock().unwrap();
    for (session, scope, id) in [
        (&mut log, scope, work_ids(&d, scope)[2]),
        (
            &mut writer,
            manual.parse().unwrap(),
            saved["id"].as_str().unwrap().parse().unwrap(),
        ),
    ] {
        let preview = worker_preview(&mut d, session, scope, id);
        assert_eq!(
            preview["notices"],
            json!([{"code":"KNOWLEDGE_REBUILT","values":{}}])
        );
        assert_eq!(
            d.call(session, "memory.forget", execute(&preview))["ids"],
            json!([id])
        );
    }
    assert_eq!(sdk(&d, "mira").list_traces(PARTNER).unwrap().len(), 1);
}

#[test]
fn recovery_isolates_unavailable_personas_and_quarantines_invalid_intents() {
    use crate::capture::persona_links::ForgetIntent;
    let (_temp, paths) = home();
    let (mut d, store, scope, grant) = setup(&paths);
    let mut saved = BTreeMap::new();
    for id in ["mira", "yuki"] {
        bind(&paths, Some(id));
        let Action::Context(turn) = stage(&paths, &store, id, "UserPromptSubmit", Some(&grant))
        else {
            panic!("missing prompt")
        };
        stage(&paths, &store, id, "Stop", Some(&grant));
        drain_work(&d, &store).unwrap();
        d.drain_personas();
        saved.insert(id.to_owned(), vec![turn.key]);
    }
    let intent = ForgetIntent {
        scope,
        originals: work_ids(&d, scope),
        pending: BTreeMap::new(),
        saved,
    };
    store.begin_forgetting(&intent).unwrap();
    let dir = paths.root.join("capture/persona/forgetting");
    for bad in [b"broken".as_slice(), br#"{"payload":{},"mac":"wrong"}"#] {
        let id = store.begin_forgetting(&intent).unwrap();
        fs::write(dir.join(format!("{id}.json")), bad).unwrap();
    }
    drop(d);
    let offline = paths.root.join("personas/offline");
    let mira = paths.root.join("personas/mira");
    fs::rename(&mira, &offline).unwrap();
    let mut d = open(&paths);
    d.drain_personas();
    let mut mcp = claude(&mut d, &json!(grant));
    assert_eq!(
        d.call(&mut mcp, "session.get", json!({}))["writeScopes"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(sdk(&d, "yuki").list_traces(PARTNER).unwrap().is_empty());
    assert!(work_ids(&d, scope).is_empty());
    let pending = store.unfinished_forgetting().unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].1.saved.keys().collect::<Vec<_>>(), ["mira"]);
    assert_eq!(
        fs::read_dir(dir)
            .unwrap()
            .filter(|item| item.as_ref().unwrap().path().extension().unwrap() == "invalid")
            .count(),
        2
    );
    assert!(
        fs::read_to_string(paths.root.join("logs/worker.v1.jsonl"))
            .unwrap()
            .contains("PERSONA_FORGET_INVALID")
    );
    fs::rename(offline, mira).unwrap();
    bind(&paths, Some("mira"));
    d.recover_personas();
    assert_eq!(
        d.call(&mut mcp, "session.get", json!({}))["writeScopes"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(sdk(&d, "mira").list_traces(PARTNER).unwrap().is_empty());
    assert!(store.unfinished_forgetting().unwrap().is_empty());
    assert!(Store::refuse_pending_forgets(&paths).is_err());
    assert_snapshot_blocked(&d);
}

#[test]
fn recovery_preserves_started_turns_for_later_and_already_accepted_forgets() {
    for accepted in [false, true] {
        let (_temp, paths) = home();
        let (mut d, store, scope, grant) = setup(&paths);
        bind(&paths, Some("mira"));
        let key = capture_pair(&d, &store, &grant);
        let links = index(&paths);
        // The SDK committed, but publication of the destination was interrupted.
        links.execute_batch("CREATE TRIGGER interrupt BEFORE INSERT ON committed BEGIN SELECT RAISE(ABORT,'blocked'); END;").unwrap();
        d.drain_personas();
        let (conversation, pair) = private_pair(&d, &key);
        let id = work_ids(&d, scope)[0];
        assert!(store.persona_turns(scope, &[id]).unwrap()[0].started);
        if accepted {
            store
                .begin_forgetting(&crate::capture::persona_links::ForgetIntent {
                    scope,
                    originals: vec![id],
                    pending: [(key.clone(), Some("mira".into()))].into(),
                    saved: [("mira".into(), vec![key.clone()])].into(),
                })
                .unwrap();
        }
        let offline = paths.root.join("personas/offline");
        let mira = paths.root.join("personas/mira");
        fs::rename(&mira, &offline).unwrap();
        let mut admin = cli(&mut d, "global-admin");
        let method = "admin.persona.recover";
        let plan = d.call(&mut admin, method, json!({"dryRun":true}));
        if accepted {
            assert_eq!(plan["undeliverableTurns"], json!([]));
            assert_eq!(plan["undeliverableDigest"], Value::Null);
            assert!(store.persona_pair(&key, None).unwrap().is_some());
        } else {
            assert_eq!(plan["totalUndeliverableTurns"], 1);
            d.call(
                &mut admin,
                method,
                json!({"dryRun":false,"discardUndeliverableTurns":true,
                "expectedUndeliverableDigest":plan["undeliverableDigest"]}),
            );
            expire_receipts(&paths, &store);
            assert_eq!(
                store.persona_turns(scope, &[id]).unwrap()[0].destination,
                Destination::Suppressed("mira".into())
            );
        }
        fs::rename(offline, mira).unwrap();
        if accepted {
            d.drain_personas();
        } else {
            assert!(matches!(
                stage(&paths, &store, "pair", "UserPromptSubmit", None),
                Action::None
            ));
            let mut mcp = claude(&mut d, &json!(grant));
            let preview = worker_preview(&mut d, &mut mcp, scope, id);
            assert_eq!(preview["notices"][1]["values"]["traces"], 1);
            d.call(&mut mcp, "memory.forget", execute(&preview));
        }
        assert!(store.unfinished_forgetting().unwrap().is_empty());
        assert!(!work_ids(&d, scope).contains(&id));
        for input in pair {
            assert!(
                d.core()
                    .unwrap()
                    .get(conversation, input, &Cancel::new())
                    .unwrap()
                    .is_none()
            );
        }
    }
}

#[test]
fn unavailable_started_delivery_keeps_its_destination_for_the_other_original() {
    let (_temp, paths) = home();
    let (mut d, store, scope, grant) = setup(&paths);
    bind(&paths, Some("mira"));
    let key = capture_pair(&d, &store, &grant);
    let links = index(&paths);
    links.execute_batch("CREATE TRIGGER interrupt BEFORE INSERT ON committed BEGIN SELECT RAISE(ABORT,'blocked'); END;").unwrap();
    d.drain_personas();
    let (conversation, pair) = private_pair(&d, &key);
    let ids = work_ids(&d, scope);
    let offline = paths.root.join("personas/offline");
    let mira = paths.root.join("personas/mira");
    fs::rename(&mira, &offline).unwrap();
    let mut mcp = claude(&mut d, &json!(grant));
    let preview = worker_preview(&mut d, &mut mcp, scope, ids[0]);
    assert_eq!(preview["notices"][1]["code"], "PERSONA_UNAVAILABLE");
    d.call(&mut mcp, "memory.forget", execute(&preview));
    assert!(store.persona_pair(&key, None).unwrap().is_none());
    drop(d);
    expire_receipts(&paths, &store);
    fs::rename(offline, mira).unwrap();
    bind(&paths, Some("yuki"));
    let mut d = open(&paths);
    d.drain_personas();
    let mut mcp = claude(&mut d, &json!(grant));
    let preview = worker_preview(&mut d, &mut mcp, scope, ids[1]);
    assert_eq!(preview["notices"][1]["values"]["traces"], 1);
    d.call(&mut mcp, "memory.forget", execute(&preview));
    for id in pair {
        assert!(
            d.core()
                .unwrap()
                .get(conversation, id, &Cancel::new())
                .unwrap()
                .is_none()
        );
    }
}

#[tokio::test]
async fn admitted_forget_reports_the_pending_side_without_claiming_unfinished_work() {
    for work_pending in [true, false] {
        let (_temp, paths) = home();
        let (mut d, store, scope, grant) = setup(&paths);
        bind(&paths, Some("mira"));
        capture_pair(&d, &store, &grant);
        d.drain_personas();
        let reference = format!("m_{}", work_ids(&d, scope)[0].simple());
        let mut mcp = claude(&mut d, &json!(grant));
        let preview = tool(
            &mut d,
            &mut mcp,
            "memory_forget",
            json!({"action":"preview","refs":[reference]}),
        )
        .await;
        let request = preview["structuredContent"]["nextCalls"][0]["arguments"].clone();
        let db = if work_pending {
            let db = rusqlite::Connection::open(&paths.database).unwrap();
            db.execute_batch(&format!("CREATE TRIGGER interrupt BEFORE DELETE ON memory_input WHEN old.scope_id=x'{}' BEGIN SELECT RAISE(ABORT,'blocked'); END;",scope.simple())).unwrap();
            db
        } else {
            let db = db(&paths);
            db.execute_batch("CREATE TRIGGER interrupt BEFORE INSERT ON forgotten_input BEGIN SELECT RAISE(ABORT,'blocked'); END;").unwrap();
            db
        };
        let result = tool(&mut d, &mut mcp, "memory_forget", request).await;
        assert_eq!(result["isError"], false, "{result}");
        let text = result["content"][0]["text"].as_str().unwrap();
        assert!(
            text.contains("Forgetting accepted") && text.contains("will complete automatically"),
            "{result}"
        );
        assert!(
            text.contains(if work_pending {
                "Work Scope deletion is pending"
            } else {
                "Persona deletion is pending"
            }),
            "{result}"
        );
        assert_eq!(
            result["structuredContent"]["forgotten"],
            if work_pending {
                json!([])
            } else {
                json!([reference])
            }
        );
        db.execute_batch("DROP TRIGGER interrupt").unwrap();
        d.drain_personas();
        assert!(store.unfinished_forgetting().unwrap().is_empty());
    }
}

#[test]
fn another_local_mcp_client_forgets_indexed_turns_without_persona_access() {
    check_work_forget(None);
}

#[test]
fn peer_requests_resume_forgetting_without_learning_or_a_hook() {
    for still_blocked in [false, true] {
        let (_temp, paths) = home();
        let (mut d, store, scope, access) = setup(&paths);
        let _lease = serve(&mut d);
        bind(&paths, Some("mira"));
        assert!(!d.config().unwrap().learns("mira"));
        let key = capture_pair(&d, &store, &access);
        d.recover_personas();
        let (conversation, pair) = private_pair(&d, &key);

        let (_signal, peer) = terminal_peer();
        d.context = relay::Context::Peer(peer.environment, peer.revoked);
        let mut remote = claude(&mut d, &json!(access));
        d.context = relay::Context::Operation {
            time_zone: None,
            persona_enabled: false,
        };
        let id = work_ids(&d, scope)[0];
        let preview = worker_preview(&mut d, &mut remote, scope, id);
        let persona = db(&paths);
        persona.execute_batch("CREATE TRIGGER interrupt BEFORE INSERT ON forgotten_input BEGIN SELECT RAISE(ABORT,'blocked'); END;").unwrap();
        let accepted = d.send(&mut remote, "memory.forget", execute(&preview));
        assert_eq!(
            accepted["error"]["data"]["values"]["kind"], "ForgettingAccepted",
            "{accepted}"
        );
        assert!(!work_ids(&d, scope).contains(&id));
        assert_eq!(store.unfinished_forgetting().unwrap().len(), 1);
        if still_blocked {
            let first = Instant::now();
            for _ in 0..3 {
                d.call(&mut remote, "session.get", json!({}));
            }
            let logs = fs::read_to_string(paths.root.join("logs/worker.v1.jsonl")).unwrap();
            assert_eq!(logs.matches("persona forget recovery").count(), 1, "{logs}");
            assert_eq!(store.unfinished_forgetting().unwrap().len(), 1);
            let retry = d.forget_retry_at.get().unwrap();
            assert!(retry >= first + std::time::Duration::from_secs(5));
            // Elapse the cooldown without sleeping or running recovery ourselves.
            d.forget_retry_at.set(Some(Instant::now()));
        }
        persona.execute_batch("DROP TRIGGER interrupt").unwrap();
        d.call(&mut remote, "session.get", json!({}));
        assert!(d.forget_retry_at.get().is_none());
        assert!(store.unfinished_forgetting().unwrap().is_empty());
        for input in pair {
            assert!(
                d.core()
                    .unwrap()
                    .get(conversation, input, &Cancel::new())
                    .unwrap()
                    .is_none()
            );
        }
    }
}

#[test]
fn peer_forgets_saved_and_pending_turns_after_server_changes_selection() {
    let (_signal, peer) = terminal_peer();
    check_work_forget(Some(&peer));
}

fn check_work_forget(peer: Option<&relay::WorkerPeer>) {
    for committed in [false, true] {
        let (_temp, paths) = home();
        let (mut d, store, scope, grant) = setup(&paths);
        let _lease = peer.map(|_| serve(&mut d));
        bind(&paths, Some("mira"));
        let Action::Context(prompt) =
            stage(&paths, &store, "pair", "UserPromptSubmit", Some(&grant))
        else {
            panic!("missing prompt");
        };
        drain_work(&d, &store).unwrap();
        let pair = committed.then(|| {
            stage(&paths, &store, "pair", "Stop", Some(&grant));
            drain_work(&d, &store).unwrap();
            d.drain_personas();
            learn(&paths);
            private_pair(&d, &prompt.key)
        });
        let adapter = if let Some(peer) = peer {
            bind(&paths, Some("yuki"));
            d.context = relay::Context::Peer(peer.environment.clone(), peer.revoked.clone());
            Host::Codex.source()
        } else {
            "personal:codex"
        };
        let (mut other, _) = hello(
            &mut d,
            json!({
                "protocolVersion":1, "connectionKind":"scoped",
                "client":{"kind":"mcp","adapterId":adapter}, "projectPath":paths.home,
                "externalSessionId":"other", "memoryAccess":grant
            }),
        );
        d.context = if peer.is_some() {
            relay::Context::Operation {
                time_zone: None,
                persona_enabled: true,
            }
        } else {
            relay::Context::Local
        };
        let session = d.call(&mut other, "session.get", json!({"workOnly":true}));
        assert!(session.get("personaConversation").is_none());
        assert_eq!(
            session["readScopes"],
            json!([{"id":scope,"name":"archive"}])
        );
        assert_eq!(session["writeScopes"], json!([]));
        let id = work_ids(&d, scope)[0];
        let preview = d.call(
            &mut other,
            "memory.forget",
            json!({
                "mode":"preview","targets":[{"kind":"memory","id":id}]
            }),
        );
        for hidden in [
            "mira",
            "yuki",
            "psynive-",
            "private answer",
            "Derived belief",
        ] {
            assert!(!preview.to_string().contains(hidden), "{preview}");
        }
        let effect = &preview["notices"][1];
        if committed {
            assert_eq!(effect["code"], "PERSONA_TURNS");
            assert_eq!(effect["values"]["beliefs"], 1);
        } else {
            assert_eq!(effect["code"], "PERSONA_PENDING");
        }
        assert_eq!(
            d.call(&mut other, "memory.forget", execute(&preview))["ids"],
            json!([id])
        );
        assert!(!work_ids(&d, scope).contains(&id));
        if let Some((conversation, ids)) = pair {
            for input in ids {
                assert!(
                    d.core()
                        .unwrap()
                        .get(conversation, input, &Cancel::new())
                        .unwrap()
                        .is_none()
                );
            }
            assert!(sdk(&d, "mira").list_traces(PARTNER).unwrap().is_empty());
        } else {
            assert!(matches!(
                stage(&paths, &store, "pair", "Stop", None),
                Action::None
            ));
            d.drain_personas();
            assert!(
                sdk(&d, "mira")
                    .turn_inputs(
                        PARTNER,
                        &crate::capture::persona::utterance_key(&prompt.key)
                    )
                    .unwrap()
                    .is_none()
            );
        }
    }
}

#[test]
fn peer_bulk_deletions_leave_persona_turns_intact() {
    for operation in ["period", "purge", "delete"] {
        let (_temp, paths) = home();
        let (mut d, store, scope, grant) = setup(&paths);
        let _lease = serve(&mut d);
        bind(&paths, Some("mira"));
        let key = capture_pair(&d, &store, &grant);
        d.drain_personas();
        let (conversation, _) = private_pair(&d, &key);
        let (_signal, peer) = terminal_peer();
        d.context = relay::Context::Peer(peer.environment, peer.revoked);
        let mut admin = cli(&mut d, "global-admin");
        d.context = relay::Context::Local;
        if operation == "delete" {
            let preview = d.call(
                &mut admin,
                "admin.scope.delete.preview",
                json!({"scopeId":scope}),
            );
            d.call(&mut admin, "admin.scope.delete", deletion_input(&preview));
            assert!(
                !d.current_scopes()
                    .unwrap()
                    .iter()
                    .any(|s| s.id.as_bytes() == scope.as_bytes())
            );
        } else {
            let mut input = json!({"scopeId":scope,"confirmedScopeId":scope,"dryRun":false});
            if operation == "period" {
                input["period"] = json!({"from":records::date(0)});
            }
            let purge = d.call(&mut admin, "admin.data.purge", input);
            assert_eq!(purge["recordCount"], 2);
        }
        assert_eq!(conversation_len(&d, conversation), 2);
        assert_eq!(sdk(&d, "mira").list_traces(PARTNER).unwrap().len(), 1);
    }
}

#[test]
fn disabled_peer_cannot_access_server_personas_or_cancel_them_through_capture() {
    use memnive_protocol::relay::{CaptureReply, CaptureRequest};
    let (_temp, paths) = home();
    let (mut d, store, scope, grant) = setup(&paths);
    let _lease = serve(&mut d);
    bind(&paths, Some("mira"));
    let key = capture_pair(&d, &store, &grant);
    d.drain_personas();
    let (conversation, pair) = private_pair(&d, &key);
    let mut local = claude(&mut d, &json!(grant));
    let session = d.call(&mut local, "session.get", json!({}));
    let notes = &session["writeScopes"][0]["id"];
    assert!(notes.is_string());
    assert_eq!(
        session["personaConversation"]["id"],
        conversation.to_string()
    );
    let (_signal, peer) = terminal_peer();
    d.context = relay::Context::Peer(peer.environment.clone(), peer.revoked.clone());
    let mut mcp = claude(&mut d, &json!(grant));
    let mut admin = cli(&mut d, "global-admin");
    let (mut hook, _) = hello(
        &mut d,
        json!({
            "protocolVersion":1,"connectionKind":"scoped","client":{"kind":"hook"},
            "projectPath":paths.home,"externalSessionId":"session","memoryAccess":grant
        }),
    );
    d.context = relay::Context::Operation {
        time_zone: None,
        persona_enabled: false,
    };
    let session = d.call(&mut mcp, "session.get", json!({}));
    assert!(!session.to_string().contains("psynive-"));
    assert!(session.get("personaConversation").is_none());
    for id in [notes.clone(), json!(conversation.to_string())] {
        d.expect_error(
            "SCOPE_DENIED",
            &mut mcp,
            "memory.find",
            json!({"scopes":[id],"words":"private"}),
        );
        d.expect_error(
            "SCOPE_DENIED",
            &mut mcp,
            "memory.remember",
            json!({"scope":id,"body":"blocked"}),
        );
    }
    d.expect_error("SCOPE_DENIED", &mut mcp, "memory.forget", json!({
        "mode":"preview","scope":conversation.to_string(),"targets":[{"kind":"memory","id":pair[0].to_string()}]
    }));
    d.context = relay::Context::Operation {
        time_zone: None,
        persona_enabled: true,
    };
    assert_eq!(
        d.call(&mut mcp, "session.get", json!({}))["personaConversation"]["id"],
        conversation.to_string()
    );
    assert!(
        d.call(&mut mcp, "session.get", json!({"workOnly":true}))
            .get("personaConversation")
            .is_none()
    );
    d.expect_error(
        "SCOPE_DENIED",
        &mut hook,
        "persona.context",
        json!({"turnKey":key}),
    );
    let mut config = d.config().unwrap();
    let path = crate::platform::directories::match_key(&paths.home).unwrap();
    config.persona_directories.insert(path, None);
    crate::platform::config::save(&paths.root.join("config.json"), &config).unwrap();
    let inventory = d.call(&mut admin, "admin.persona.inventory", json!({}));
    assert_eq!(inventory["personaId"], "mira");
    assert_eq!(inventory["personaDirectories"], json!({}));
    d.expect_error(
        "SCOPE_DENIED",
        &mut admin,
        "admin.persona.select",
        json!({"personaId":"yuki","dryRun":true}),
    );

    let original = work_ids(&d, scope)[0];
    let reply = d
        .relay_capture(
            &peer,
            CaptureRequest::Forget {
                deliveries: vec![],
                inputs: [
                    (original.to_string(), scope.to_string()),
                    (pair[0].to_string(), conversation.to_string()),
                ]
                .into(),
            },
            None,
            std::time::Instant::now(),
        )
        .unwrap();
    assert!(matches!(reply, CaptureReply::Forgotten));
    assert!(!work_ids(&d, scope).contains(&original));
    assert_eq!(conversation_len(&d, conversation), 2);
    assert_eq!(sdk(&d, "mira").list_traces(PARTNER).unwrap().len(), 1);
}

#[tokio::test]
async fn persona_conversation_is_readable_only_by_name_across_folders() {
    let (_temp, paths) = home();
    let (mut d, store, _, _) = setup(&paths);
    bind(&paths, Some("mira"));
    let mut mcp = claude(&mut d, &json!(MemoryAccess::default()));
    let before = tool(&mut d, &mut mcp, "memory_read", json!({"action":"session"})).await;
    assert!(!before.to_string().contains("Capture scope:"));

    let other = paths.home.join("other");
    fs::create_dir(&other).unwrap();
    for kind in ["UserPromptSubmit", "Stop"] {
        let input = json!({"cwd":other,"session_id":"other","turn_id":"prior",
            "hook_event_name":kind,"prompt":"private question","last_assistant_message":"private answer"});
        let event = capture_event(Host::ClaudeCode, &input).unwrap().unwrap();
        store.stage_persona(&event).unwrap();
    }
    d.drain_personas();
    let session = tool(&mut d, &mut mcp, "memory_read", json!({"action":"session"})).await;
    let text = session["content"][0]["text"].as_str().unwrap();
    let line = text
        .lines()
        .find(|s| s.starts_with("Capture scope: "))
        .unwrap();
    let name = line.split('`').nth(1).unwrap();
    assert!(name.starts_with("psynive-") && text.matches(name).count() == 1);
    assert_eq!(
        line,
        format!(
            "Capture scope: `{name}` (persona conversation across folders; searched only when named in scopes, to find turns the persona should forget. For a turn also in a work log, select the work log: the persona forgets it too.)"
        )
    );
    let write = json!({"action":"remember","scope":name,"content":"Blocked"});
    assert_eq!(
        tool(&mut d, &mut mcp, "memory_write", write).await["isError"],
        true
    );

    let mut reference = Value::Null;
    for action in ["find", "search", "get", "context", "recent", "remembered"] {
        let mut input = match action {
            "find" => json!({"action":action,"words":"question"}),
            "search" => json!({"action":action,"query":"question"}),
            "get" | "context" => json!({"action":action,"ref":reference}),
            _ => json!({"action":action}),
        };
        let hidden = tool(&mut d, &mut mcp, "memory_read", input.clone()).await;
        assert_eq!(hidden["isError"], false, "{hidden}");
        assert!(!hidden.to_string().contains("private"), "{hidden}");
        if matches!(action, "recent" | "remembered") {
            continue;
        }
        input["scopes"] = json!([name]);
        let read = tool(&mut d, &mut mcp, "memory_read", input).await;
        let text = read["content"][0]["text"].as_str().unwrap();
        assert!(
            text.contains("private question") && text.contains("Speaker: `user`"),
            "{text}"
        );
        assert!(!text.contains(PARTNER));
        if action == "find" {
            reference = json!(
                text.split("Ref: `")
                    .nth(1)
                    .unwrap()
                    .split('`')
                    .next()
                    .unwrap()
            );
        }
        if action == "context" {
            assert!(
                text.contains("private answer") && text.contains("Speaker: `mira`"),
                "{text}"
            );
        }
    }
    let request = json!({"action":"preview","refs":[reference]});
    for adapter in [
        "personal:codex",
        "personal:agy",
        "personal:claude-code",
        "personal:directory",
    ] {
        let (mut client, _) = hello(
            &mut d,
            json!({
                "protocolVersion":1, "connectionKind":"scoped", "projectPath":paths.home,
                "client":{"kind":"mcp","adapterId":adapter}, "memoryAccess":MemoryAccess::default()
            }),
        );
        let status = d.call(&mut client, "session.get", json!({}));
        assert!(status.get("personaConversation").is_none());
        let attempt = tool(&mut d, &mut client, "memory_forget", request.clone()).await;
        assert_eq!(attempt["isError"], true, "{attempt}");
    }
    let preview = tool(&mut d, &mut mcp, "memory_forget", request).await;
    assert_eq!(preview["structuredContent"]["scope"], name, "{preview}");
    let call = preview["structuredContent"]["nextCalls"][0]["arguments"].clone();
    let done = tool(&mut d, &mut mcp, "memory_forget", call).await;
    assert_eq!(
        done["structuredContent"]["forgotten"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[tokio::test]
async fn persona_conversation_forgets_either_side_and_rechecks_learning_without_touching_work() {
    for selected in [0, 1] {
        let (_temp, paths) = home();
        let (mut d, store, scope, access) = setup(&paths);
        bind(&paths, Some("mira"));
        let key = capture_pair(&d, &store, &access);
        d.drain_personas();
        let (conversation, pair) = private_pair(&d, &key);
        let originals = work_ids(&d, scope);
        sdk(&d, "mira")
            .record_note(PARTNER, "Keep this note", 1, &Cancel::new())
            .unwrap();
        let mut mcp = claude(&mut d, &json!(access));
        let session = d.call(&mut mcp, "session.get", json!({}));
        let name = &session["personaConversation"]["name"];
        assert_eq!(
            session["personaConversation"]["id"],
            conversation.to_string()
        );
        assert_eq!(session["captureScope"]["name"], "archive");
        let work = d.call(&mut mcp, "session.get", json!({"workOnly":true}));
        assert!(work.get("personaConversation").is_none());
        let refs = pair.map(|id| format!("m_{}", Uuid::from_bytes(*id.as_bytes()).simple()));
        let mut request = json!({"action":"preview","refs":[refs[selected]]});
        if selected == 1 {
            request["scope"] = name.clone();
        }
        let old = tool(&mut d, &mut mcp, "memory_forget", request.clone()).await;
        let stale = &old["structuredContent"]["nextCalls"][0]["arguments"];
        assert_eq!(stale["scope"], *name, "{old}");
        learn(&paths);
        let refused = tool(&mut d, &mut mcp, "memory_forget", stale.clone()).await;
        assert_eq!(refused["isError"], true, "{refused}");
        assert!(refused.to_string().contains("preview again"), "{refused}");
        assert_eq!(conversation_len(&d, conversation), 2);

        let preview = tool(&mut d, &mut mcp, "memory_forget", request).await;
        let text = preview["content"][0]["text"].as_str().unwrap();
        for expected in [
            "private question",
            "private answer",
            "1 turn",
            "1 belief, 1 belief or value link and 1 trace",
            "work logs and all persona notes will remain",
        ] {
            assert!(text.contains(expected), "{text}");
        }
        let call = preview["structuredContent"]["nextCalls"][0]["arguments"].clone();
        if selected == 1 {
            d = restart_server(d);
            mcp = claude(&mut d, &json!(access));
        }
        let done = tool(&mut d, &mut mcp, "memory_forget", call).await;
        let forgotten = done["structuredContent"]["forgotten"].as_array().unwrap();
        assert_eq!(forgotten.len(), 2);
        assert!(refs.iter().all(|r| forgotten.contains(&json!(r))));
        assert_eq!(conversation_len(&d, conversation), 0);
        assert!(sdk(&d, "mira").list_traces(PARTNER).unwrap().is_empty());
        assert_eq!(
            db(&paths)
                .query_row("SELECT count(*) FROM belief", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            0
        );
        assert_eq!(work_ids(&d, scope), originals);
        assert!(context(&mut d, &store, "after").contains("Keep this note"));
    }
}

#[test]
fn persona_conversation_can_forget_a_single_original_without_a_turn_record() {
    use psynive_core::{ContextDelivery, TurnMessage};
    let (_temp, paths) = home();
    let (mut d, _, _, _) = setup(&paths);
    bind(&paths, Some("mira"));
    let mut mcp = claude(&mut d, &json!(MemoryAccess::default()));
    db(&paths).execute_batch("CREATE TRIGGER interrupt BEFORE INSERT ON shared_turn BEGIN SELECT RAISE(ABORT,'blocked'); END;").unwrap();
    let message = |text| TurnMessage {
        text,
        occurred_at: 1,
        dedupe_key: Some(text),
    };
    assert!(
        sdk(&d, "mira")
            .commit_turn(
                PARTNER,
                "prior",
                message("question"),
                message("answer"),
                ContextDelivery::Supplied,
                &Cancel::new()
            )
            .is_err()
    );
    let session = d.call(&mut mcp, "session.get", json!({}));
    let scope = session["personaConversation"]["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let ids = work_ids(&d, scope);
    assert_eq!(ids.len(), 2);
    let preview = worker_preview(&mut d, &mut mcp, scope, ids[0]);
    assert_eq!(preview["notices"][0]["values"]["turns"], 0);
    assert_eq!(preview["items"].as_array().unwrap().len(), 1);
    d.call(&mut mcp, "memory.forget", execute(&preview));
    assert_eq!(work_ids(&d, scope), [ids[1]]);
}

#[cfg(unix)]
#[test]
fn forget_permissions_block_access_until_repaired() {
    use std::os::unix::fs::PermissionsExt;
    let (_temp, paths) = home();
    let (mut d, store, scope, grant) = setup(&paths);
    bind(&paths, Some("mira"));
    let key = capture_pair(&d, &store, &grant);
    d.drain_personas();
    let ticket = store
        .begin_forgetting(&crate::capture::persona_links::ForgetIntent {
            scope,
            originals: work_ids(&d, scope),
            pending: BTreeMap::new(),
            saved: [("mira".into(), vec![key])].into(),
        })
        .unwrap();
    let path = paths
        .root
        .join(format!("capture/persona/forgetting/{ticket}.json"));
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(
        store.unfinished_forgetting().err().unwrap().kind(),
        io::ErrorKind::PermissionDenied
    );
    let mut mcp = claude(&mut d, &json!(grant));
    assert_eq!(
        d.call(&mut mcp, "session.get", json!({}))["writeScopes"],
        json!([])
    );
    d.drain_personas();
    assert!(path.is_file());
    assert_eq!(work_ids(&d, scope).len(), 2);
    assert_eq!(sdk(&d, "mira").list_traces(PARTNER).unwrap().len(), 1);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(
        d.call(&mut mcp, "session.get", json!({}))["writeScopes"],
        json!([])
    );
    assert!(path.is_file());
    d.recover_personas();
    assert_eq!(
        d.call(&mut mcp, "session.get", json!({}))["writeScopes"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(sdk(&d, "mira").list_traces(PARTNER).unwrap().is_empty());
    assert!(work_ids(&d, scope).is_empty());
    assert_eq!(store.pending_persona_forgets().unwrap(), 0);
}

#[test]
fn recovery_retires_a_missing_turn_after_recreating_the_persona() {
    let (_temp, paths) = home();
    let (mut d, store, scope, grant) = setup(&paths);
    bind(&paths, Some("mira"));
    let key = capture_pair(&d, &store, &grant);
    d.drain_personas();
    assert_eq!(sdk(&d, "mira").list_traces(PARTNER).unwrap().len(), 1);
    store
        .begin_forgetting(&crate::capture::persona_links::ForgetIntent {
            scope,
            originals: Vec::new(),
            pending: [(key.clone(), Some("mira".into()))].into(),
            saved: [("mira".into(), vec![key])].into(),
        })
        .unwrap();
    fs::remove_dir_all(paths.root.join("personas/mira")).unwrap();
    d.drain_personas();
    assert_eq!(store.pending_persona_forgets().unwrap(), 1);
    bind(&paths, None);
    let mut admin = cli(&mut d, "global-admin");
    let seed = json!({"name":"mira","profile":"New persona","beliefs":[]});
    d.call(
        &mut admin,
        "admin.persona.create",
        json!({"personaId":"mira","seedJson":seed.to_string(),"dryRun":false}),
    );
    bind(&paths, Some("mira"));
    d.drain_personas();
    assert_eq!(store.pending_persona_forgets().unwrap(), 0);
    assert!(
        fs::read_to_string(paths.root.join("logs/worker.v1.jsonl"))
            .unwrap()
            .contains("PERSONA_FORGET_MISSING_TURN")
    );
    assert!(context(&mut d, &store, "next").contains("New persona"));
}

#[test]
fn post_tool_forget_recovers_started_and_committed_pairs() {
    for interrupted in [false, true] {
        let (_temp, paths) = home();
        let (mut d, store, _, grant) = setup(&paths);
        bind(&paths, Some("mira"));
        let key = capture_pair(&d, &store, &grant);
        let persona = db(&paths);
        if interrupted {
            persona.execute_batch("CREATE TRIGGER interrupt BEFORE INSERT ON shared_turn BEGIN SELECT RAISE(ABORT,'blocked'); END;").unwrap();
        }
        d.drain_personas();
        let input = json!({"cwd":paths.home,"session_id":"session","turn_id":"pair",
            "hook_event_name":"PostToolUse","tool_name":"mcp__memnive__memory_forget",
            "tool_use_id":"request","tool_input":{},"tool_response":"done"});
        let record = capture_event(Host::ClaudeCode, &input)
            .unwrap()
            .unwrap()
            .into_record()
            .unwrap();
        store
            .enqueue(Host::ClaudeCode.permission_source(), &json!({}), &record)
            .unwrap();
        assert_eq!(store.pending_persona_forgets().unwrap(), 1);
        if interrupted {
            d.drain_personas();
            assert!(store.persona_pair(&key, None).unwrap().is_some());
            persona.execute_batch("DROP TRIGGER interrupt").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let file = paths
                    .root
                    .join(format!("capture/persona/pending/{key}.json"));
                fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
                d.drain_personas();
                assert_eq!(
                    store.unfinished_forgetting().unwrap()[0].1.saved["mira"],
                    std::slice::from_ref(&key)
                );
                fs::set_permissions(file, fs::Permissions::from_mode(0o600)).unwrap();
            }
        } else {
            assert_eq!(sdk(&d, "mira").list_traces(PARTNER).unwrap().len(), 1);
        }
        drop(persona);
        drop(d);
        bind(&paths, Some("yuki"));
        let mut d = open(&paths);
        d.drain_personas();
        assert_eq!(store.pending_persona_forgets().unwrap(), 0);
        assert!(store.persona_pair(&key, None).unwrap().is_none());
        let (conversation, _) = private_pair(&d, &key);
        assert_eq!(conversation_len(&d, conversation), 0);
        assert!(sdk(&d, "mira").list_traces(PARTNER).unwrap().is_empty());
    }
}

#[test]
fn forget_waits_for_the_link_after_core_save() {
    use std::time::{Duration, Instant};
    let (_temp, paths) = home();
    let (mut d, store, scope, grant) = setup(&paths);
    bind(&paths, Some("mira"));
    stage(&paths, &store, "pair", "UserPromptSubmit", Some(&grant));
    stage(&paths, &store, "pair", "Stop", None);
    d.drain_personas();
    let mut mcp = claude(&mut d, &json!(grant));
    let entry = store.next(&mut None).unwrap().unwrap();
    let core = d.shared_core().unwrap().clone();
    let environment = d.environment_id().unwrap();
    let work = d.work.clone();
    // Block write_turn_receipt, the first queue lock after Core::save.
    let file_lock = store.lock().unwrap();
    std::thread::scope(|threads| {
        let save = threads.spawn(|| {
            capture_queue::deliver(
                &work,
                &store,
                &core,
                environment,
                &Cancel::new(),
                &entry,
                |_| unreachable!(),
            )
        });
        let until = Instant::now() + Duration::from_secs(2);
        let id = loop {
            if let Some(id) = work_ids(&d, scope).first() {
                break *id;
            }
            assert!(Instant::now() < until);
            std::thread::sleep(Duration::from_millis(5));
        };
        assert!(
            store
                .turn_receipt(&entry.prepared)
                .unwrap()
                .inputs
                .is_empty()
        );
        threads.spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            drop(file_lock);
        });
        let preview = worker_preview(&mut d, &mut mcp, scope, id);
        assert_eq!(preview["notices"][1]["code"], "PERSONA_TURNS");
        d.call(&mut mcp, "memory.forget", execute(&preview));
        save.join().unwrap().unwrap();
    });
    assert!(work_ids(&d, scope).is_empty());
    assert!(sdk(&d, "mira").list_traces(PARTNER).unwrap().is_empty());
}

// Leave exactly the disk state after Core committed but before the Worker
// recorded the returned ID. The restart must recover from the signed entry.
fn save_queued_input(d: &CoreDispatcher<'_>, entry: &crate::capture::Entry, body: &str) -> Uuid {
    let crate::capture::Destination::Bound(scope) = &entry.scope else {
        panic!("unbound capture");
    };
    let chunk = &entry.prepared.body.chunks[0];
    let conversation = imports::conversation(&entry.prepared.identity).unwrap();
    let input = memnive_core::SaveInput {
        environment_id: d.environment_id().unwrap(),
        time_zone: None,
        scope_id: ScopeId::from_bytes(*scope.id.as_bytes()),
        speaker: Some(chunk.speaker.clone()),
        body: body.into(),
        occurred_at: Some(entry.created_at),
        source_tag: Some(entry.source.clone()),
        conversation_id: Some(conversation),
        dedupe_key: Some(
            format!(
                "memnive-capture:{conversation}:{}:{}",
                chunk.event, chunk.index
            )
            .into_bytes(),
        ),
    };
    Uuid::from_bytes(
        *d.core()
            .unwrap()
            .save(&input, &Cancel::new())
            .unwrap()
            .as_bytes(),
    )
}

#[test]
fn local_save_restart_repairs_the_pair_before_forget_preview() {
    let (_temp, paths) = home();
    let (scope, grant, id, conversation, pair) = {
        let (mut d, store, scope, grant) = setup(&paths);
        bind(&paths, Some("mira"));
        let Action::Context(request) =
            stage(&paths, &store, "pair", "UserPromptSubmit", Some(&grant))
        else {
            panic!("missing prompt");
        };
        stage(&paths, &store, "pair", "Stop", None);
        d.drain_personas();
        let (conversation, pair) = private_pair(&d, &request.key);
        let entry = store.next(&mut None).unwrap().unwrap();
        let id = save_queued_input(&d, &entry, "private question");
        assert!(store.persona_turns(scope, &[id]).unwrap().is_empty());
        (scope, grant, id, conversation, pair)
    };
    let mut d = open(&paths);
    let store = Store::for_home(&paths.home).unwrap();
    let mut mcp = claude(&mut d, &json!(grant));
    let preview = worker_preview(&mut d, &mut mcp, scope, id);
    assert_eq!(preview["notices"][1]["code"], "PERSONA_TURNS");
    d.call(&mut mcp, "memory.forget", execute(&preview));
    assert!(work_ids(&d, scope).is_empty());
    for input in pair {
        assert!(
            d.core()
                .unwrap()
                .get(conversation, input, &Cancel::new())
                .unwrap()
                .is_none()
        );
    }
    drain_work(&d, &store).unwrap();
    assert!(work_ids(&d, scope).is_empty());
}

#[test]
fn local_save_restart_after_receipt_cannot_replay_a_forgotten_input() {
    for marker in [false, true] {
        let (_temp, paths) = home();
        let (scope, grant, id) = {
            let (d, store, scope, grant) = setup(&paths);
            stage(&paths, &store, "solo", "UserPromptSubmit", Some(&grant));
            let entry = store.next(&mut None).unwrap().unwrap();
            if marker {
                store
                    .enqueue(
                        Host::ClaudeCode.permission_source(),
                        &json!({}),
                        &crate::capture::Record {
                            directory: paths.home.to_str().unwrap().into(),
                            source: "claude-code".into(),
                            session: "session".into(),
                            turn: "solo".into(),
                            body: crate::capture::Content::ForgetTurn,
                        },
                    )
                    .unwrap();
            }
            let id = save_queued_input(&d, &entry, "private question");
            let mut turn = store.work_turn_receipt(&entry).unwrap();
            assert!(!turn.persona_bound);
            turn.inputs.insert(id, scope);
            store.write_turn_receipt(&entry.prepared, &turn).unwrap();
            assert_eq!(store.pending_forgets().unwrap(), u64::from(marker));
            (scope, grant, id)
        };
        let mut d = open(&paths);
        let store = Store::for_home(&paths.home).unwrap();
        assert!(store.has_pending().unwrap());
        if marker {
            capture_queue::expire_forgotten_turns(
                &d.work,
                &store,
                d.core().unwrap(),
                d.environment_id().unwrap(),
                &Cancel::new(),
                chrono::Utc::now().timestamp_millis(),
            )
            .unwrap();
        } else {
            let mut mcp = claude(&mut d, &json!(grant));
            let preview = worker_preview(&mut d, &mut mcp, scope, id);
            d.call(&mut mcp, "memory.forget", execute(&preview));
        }
        assert!(work_ids(&d, scope).is_empty());
        // Drain without another marker poll so a temporary resurrection is visible.
        drain_work(&d, &store).unwrap();
        assert!(work_ids(&d, scope).is_empty());
    }
}

fn work_bodies(d: &CoreDispatcher<'_>, scope: Uuid) -> Vec<String> {
    d.core()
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
        .map(|memory| memory.body)
        .collect()
}

#[test]
fn local_save_duplicate_behind_another_entry_cannot_restore_a_forgotten_input() {
    use crate::capture::{Content, Record};

    for deferred in [false, true] {
        let (_temp, paths) = home();
        let (mut d, store, scope, grant) = setup(&paths);
        let record = |body| Record {
            directory: paths.home.to_str().unwrap().into(),
            source: Host::Codex.source().into(),
            session: "session".into(),
            turn: "pair".into(),
            body,
        };
        let question = record(Content::User {
            content: "question".into(),
        });
        let enqueue = |record: &Record| {
            store
                .enqueue(
                    Host::Codex.permission_source(),
                    &json!({"memoryAccess":grant}),
                    record,
                )
                .unwrap()
        };
        let first = enqueue(&question);
        drain_work(&d, &store).unwrap();
        let id = work_ids(&d, scope)[0];

        // Recovery before deletion sees only the answer at the head of the conversation.
        let answer = enqueue(&record(Content::Assistant {
            content: "answer".into(),
        }));
        let duplicate = if deferred {
            store.enqueue_deferred_codex(&question).unwrap()
        } else {
            enqueue(&question)
        };
        assert_eq!(duplicate["status"], "queued");
        assert_ne!(duplicate["captureId"], first["captureId"]);
        let mut mcp = claude(&mut d, &json!(grant));
        let preview = worker_preview(&mut d, &mut mcp, scope, id);
        d.call(&mut mcp, "memory.forget", execute(&preview));
        assert!(work_ids(&d, scope).is_empty());
        let deliver = |entry: &crate::capture::Entry| {
            capture_queue::deliver(
                &d.work,
                &store,
                d.core().unwrap(),
                d.environment_id().unwrap(),
                &Cancel::new(),
                entry,
                |_| {
                    Ok(crate::directory_settings::DirectorySettings {
                        connection: None,
                        access: grant.clone(),
                    })
                },
            )
            .unwrap();
        };
        let next = store.next(&mut None).unwrap().unwrap();
        assert_eq!(answer["captureId"], next.id.to_string());
        deliver(&next);
        let next = store.next(&mut None).unwrap().unwrap();
        assert_eq!(duplicate["captureId"], next.id.to_string());
        assert_eq!(
            matches!(next.scope, crate::capture::Destination::AwaitingSettings(_)),
            deferred
        );
        deliver(&next);
        assert!(!store.has_pending().unwrap());
        assert_eq!(work_bodies(&d, scope), ["answer"]);
    }
}

#[test]
fn local_save_suppresses_duplicates_admitted_after_forget_until_receipt_cleanup() {
    let (_temp, paths) = home();
    let (mut d, store, scope, grant) = setup(&paths);
    let enqueue = || stage(&paths, &store, "solo", "UserPromptSubmit", Some(&grant));
    enqueue();
    drain_work(&d, &store).unwrap();
    let id = work_ids(&d, scope)[0];
    let mut mcp = claude(&mut d, &json!(grant));
    let preview = worker_preview(&mut d, &mut mcp, scope, id);
    d.call(&mut mcp, "memory.forget", execute(&preview));
    assert!(work_ids(&d, scope).is_empty());

    enqueue();
    drain_work(&d, &store).unwrap();
    assert!(!store.has_pending().unwrap());
    assert!(work_ids(&d, scope).is_empty());

    enqueue();
    expire_receipts(&paths, &store);
    drain_work(&d, &store).unwrap();
    assert_eq!(work_bodies(&d, scope), ["private question"]);
}

#[test]
fn forget_marker_recovers_only_its_own_conversation_before_deleting() {
    use crate::capture::{Content, Record};

    let (_temp, paths) = home();
    let (d, store, scope, grant) = setup(&paths);
    let enqueue = |session: &str, body| {
        store
            .enqueue(
                Host::ClaudeCode.permission_source(),
                &json!({"memoryAccess":grant}),
                &Record {
                    directory: paths.home.to_str().unwrap().into(),
                    source: "claude-code".into(),
                    session: session.into(),
                    turn: "pair".into(),
                    body,
                },
            )
            .unwrap()
    };
    let sweep = || {
        capture_queue::expire_forgotten_turns(
            &d.work,
            &store,
            d.core().unwrap(),
            d.environment_id().unwrap(),
            &Cancel::new(),
            chrono::Utc::now().timestamp_millis(),
        )
    };
    // Only the question has a receipt. The answer committed just before the marker.
    stage(&paths, &store, "pair", "UserPromptSubmit", Some(&grant));
    drain_work(&d, &store).unwrap();
    stage(&paths, &store, "pair", "Stop", Some(&grant));
    let entry = store.next(&mut None).unwrap().unwrap();
    let answer = save_queued_input(&d, &entry, "private answer");
    enqueue("session", Content::ForgetTurn);
    let other = enqueue(
        "other",
        Content::User {
            content: "unrelated".into(),
        },
    );
    let receipts = paths.root.join("capture/receipts");
    let own = receipts.join(format!("{}.json", entry.id));
    let unrelated = receipts.join(format!("{}.json", other["captureId"].as_str().unwrap()));
    fs::create_dir(&own).unwrap();
    fs::create_dir(&unrelated).unwrap();
    assert!(sweep().is_err());
    assert_eq!(work_ids(&d, scope).len(), 2);

    fs::remove_dir(own).unwrap();
    sweep().unwrap();
    assert_eq!(work_ids(&d, scope), [answer]);
    assert_eq!(
        store
            .turn_receipt(&entry.prepared)
            .unwrap()
            .inputs
            .get(&answer),
        Some(&scope)
    );
    assert!(!store.still_pending(&entry).unwrap());
    sweep().unwrap();
    assert!(work_ids(&d, scope).is_empty());
    assert_eq!(store.pending_forgets().unwrap(), 0);
    assert!(unrelated.is_dir());
}

#[test]
fn local_save_revocation_only_links_matching_committed_content() {
    for body in [None, Some("private question"), Some("conflicting body")] {
        let (_temp, paths) = home();
        let (scope, grant, saved) = {
            let (mut d, store, scope, grant) = setup(&paths);
            bind(&paths, Some("mira"));
            stage(&paths, &store, "pair", "UserPromptSubmit", Some(&grant));
            stage(&paths, &store, "pair", "Stop", None);
            d.drain_personas();
            let entry = store.next(&mut None).unwrap().unwrap();
            (
                scope,
                grant,
                body.map(|text| save_queued_input(&d, &entry, text)),
            )
        };
        let directories = DirectoryStore::for_home(&paths.home).unwrap();
        let revision = directories.inventory().unwrap().revision;
        directories
            .upsert(revision.as_deref(), &paths.home, false, &grant)
            .unwrap();
        let d = open(&paths);
        let store = Store::for_home(&paths.home).unwrap();
        let entry = store.next(&mut None).unwrap().unwrap();
        drain_work(&d, &store).unwrap();
        assert!(!store.has_pending().unwrap());
        assert_eq!(work_ids(&d, scope), saved.as_slice());
        let turn = store.turn_receipt(&entry.prepared).unwrap();
        let links = store.persona_turns(scope, saved.as_slice()).unwrap();
        if body == Some("private question") {
            assert_eq!(turn.inputs.get(&saved.unwrap()), Some(&scope));
            assert!(turn.completed_entries.values().eq([&entry.id]));
            assert_eq!(links[0].destination, Destination::Committed("mira".into()));
        } else {
            assert!(turn.inputs.is_empty() && links.is_empty());
            assert!(turn.completed_entries.is_empty());
        }
    }
}

#[test]
fn local_save_failed_receipt_blocks_forget_and_both_purges_until_repaired() {
    for operation in ["forget", "all", "period"] {
        let (_temp, paths) = home();
        let (mut d, store, scope, grant) = setup(&paths);
        // Execute must recheck the queue even when the preview predated the failure.
        let mut mcp = claude(&mut d, &json!(grant));
        let previous = unit5::save(&d, &scope.to_string(), "earlier input");
        let previous = Uuid::from_bytes(*previous.as_bytes());
        let ticket = execute(&worker_preview(&mut d, &mut mcp, scope, previous));
        bind(&paths, Some("mira"));
        stage(&paths, &store, "pair", "UserPromptSubmit", Some(&grant));
        stage(&paths, &store, "pair", "Stop", None);
        d.drain_personas();
        let entry = store.next(&mut None).unwrap().unwrap();
        let mut admin = cli(&mut d, "global-admin");
        // The first queue lock after selection for this bound turn is the
        // receipt write. Fail it without a timeout or a Worker restart.
        let lock = paths.root.join("capture/queue.lock");
        fs::remove_file(&lock).unwrap();
        fs::create_dir(&lock).unwrap();
        assert!(
            capture_queue::deliver(
                &d.work,
                &store,
                d.core().unwrap(),
                d.environment_id().unwrap(),
                &Cancel::new(),
                &entry,
                |_| unreachable!()
            )
            .is_err()
        );
        let id = work_ids(&d, scope)[1];
        fs::remove_dir(lock).unwrap();
        // Leave the queue readable but interrupt the signed link write on recovery.
        let link = paths
            .root
            .join(format!("capture/persona-linking/{scope}-{id}.json"));
        fs::remove_file(&link).unwrap();
        fs::create_dir(&link).unwrap();
        assert!(
            store
                .turn_receipt(&entry.prepared)
                .unwrap()
                .inputs
                .is_empty()
        );
        d.expect_error(
            "INTERNAL",
            &mut mcp,
            "memory.forget",
            json!({"mode":"preview","targets":[{"kind":"memory","id":id}]}),
        );
        d.expect_error("INTERNAL", &mut mcp, "memory.forget", ticket.clone());
        let mut purge = json!({"scopeId":scope,"confirmedScopeId":scope,"dryRun":true});
        if operation == "period" {
            purge["period"] = json!({"from":records::date(0)});
        }
        d.call(&mut admin, "admin.data.purge", purge.clone());
        purge["dryRun"] = json!(false);
        d.expect_error("INTERNAL", &mut admin, "admin.data.purge", purge.clone());
        assert_eq!(work_ids(&d, scope), [previous, id]);
        assert!(store.has_pending().unwrap());
        fs::remove_dir(link).unwrap();
        if operation == "forget" {
            d.call(&mut mcp, "memory.forget", ticket);
            assert_eq!(work_ids(&d, scope), [id]);
            assert!(!store.has_pending().unwrap());
            let preview = worker_preview(&mut d, &mut mcp, scope, id);
            assert_eq!(preview["notices"][1]["code"], "PERSONA_TURNS");
            d.call(&mut mcp, "memory.forget", execute(&preview));
        } else {
            assert_eq!(
                d.call(&mut admin, "admin.data.purge", purge)["recordCount"],
                2
            );
        }
        assert!(work_ids(&d, scope).is_empty());
        drain_work(&d, &store).unwrap();
        assert!(work_ids(&d, scope).is_empty());
    }
}

#[test]
fn local_save_selected_before_forget_is_rechecked_after_settings() {
    let (_temp, paths) = home();
    let (mut d, store, scope, grant) = setup(&paths);
    stage_host(
        &paths,
        &store,
        Host::Codex,
        "solo",
        "UserPromptSubmit",
        Some(&grant),
    );
    let entry = store.next(&mut None).unwrap().unwrap();
    let id = save_queued_input(&d, &entry, "private question");
    let mut mcp = claude(&mut d, &json!(grant));
    let work = d.work.clone();
    let core = d.shared_core().unwrap().clone();
    let environment = d.environment_id().unwrap();
    std::thread::scope(|threads| {
        let (selected, ready) = std::sync::mpsc::sync_channel(0);
        let (resume, settings) = std::sync::mpsc::sync_channel(0);
        let store = &store;
        let retry = threads.spawn(move || {
            capture_queue::deliver(
                &work,
                store,
                &core,
                environment,
                &Cancel::new(),
                &entry,
                |_| {
                    selected.send(()).unwrap();
                    settings.recv().unwrap();
                    Ok(crate::directory_settings::DirectorySettings {
                        connection: None,
                        access: grant,
                    })
                },
            )
        });
        ready.recv().unwrap();
        let preview = worker_preview(&mut d, &mut mcp, scope, id);
        d.call(&mut mcp, "memory.forget", execute(&preview));
        assert!(!store.has_pending().unwrap());
        assert!(work_ids(&d, scope).is_empty());
        resume.send(()).unwrap();
        retry.join().unwrap().unwrap();
    });
    assert!(work_ids(&d, scope).is_empty());
}

#[test]
fn server_forget_by_input_finishes_local_save_before_deletion() {
    let (_temp, paths) = home();
    let (mut d, store, scope, grant) = setup(&paths);
    let _lease = serve(&mut d);
    let (_signal, peer) = terminal_peer();
    stage(&paths, &store, "solo", "UserPromptSubmit", Some(&grant));
    let entry = store.next(&mut None).unwrap().unwrap();
    let id = save_queued_input(&d, &entry, "private question");
    let request = Request::Forget {
        deliveries: Vec::new(),
        inputs: [(id.to_string(), scope.to_string())].into(),
    };
    assert!(matches!(
        d.relay_capture(&peer, request, None, Instant::now()),
        Ok(Reply::Forgotten)
    ));
    assert!(work_ids(&d, scope).is_empty());
    drain_work(&d, &store).unwrap();
    assert!(work_ids(&d, scope).is_empty());
}

#[test]
fn interrupted_finish_uses_the_staged_link_and_never_resaves_after_forget() {
    let (_temp, paths) = home();
    let (mut d, store, scope, grant) = setup(&paths);
    bind(&paths, Some("mira"));
    stage(&paths, &store, "pair", "UserPromptSubmit", Some(&grant));
    stage(&paths, &store, "pair", "Stop", None);
    d.drain_personas();
    let entry = store.next(&mut None).unwrap().unwrap();
    // Hold the receipt write until Core has committed and still_pending has
    // checked the terminal path. Obstruct only finish_work, then let it run.
    let terminal = paths
        .root
        .join(format!("capture/receipts/{}.json", entry.id));
    let lock = store.lock().unwrap();
    let core = d.core().unwrap();
    let work = &d.work;
    let environment = d.environment_id().unwrap();
    std::thread::scope(|threads| {
        let save = threads.spawn(|| {
            capture_queue::deliver(
                work,
                &store,
                core,
                environment,
                &Cancel::new(),
                &entry,
                |_| unreachable!(),
            )
        });
        while work_ids(&d, scope).is_empty() {
            assert!(
                !save.is_finished(),
                "delivery stopped before Core saved the input"
            );
            std::thread::yield_now();
        }
        fs::create_dir(&terminal).unwrap();
        drop(lock);
        assert!(save.join().unwrap().is_err());
    });
    let id = work_ids(&d, scope)[0];
    let turn = store.turn_receipt(&entry.prepared).unwrap();
    assert_eq!(turn.inputs.get(&id), Some(&scope));
    assert!(turn.completed_entries.values().eq([&entry.id]));
    assert!(store.has_pending().unwrap());
    fs::remove_dir(terminal).unwrap();
    drop(d);
    let mut d = open(&paths);
    let store = Store::for_home(&paths.home).unwrap();
    store.cleanup_on_startup().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let staged = paths.root.join("capture/persona-linking");
        fs::set_permissions(&staged, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            store.persona_turns(scope, &[id]).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        fs::set_permissions(&staged, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let mut mcp = claude(&mut d, &json!(grant));
    let preview = worker_preview(&mut d, &mut mcp, scope, id);
    assert_eq!(preview["notices"][1]["code"], "PERSONA_TURNS");
    d.call(&mut mcp, "memory.forget", execute(&preview));
    drain_work(&d, &store).unwrap();
    assert!(work_ids(&d, scope).is_empty());
    assert!(sdk(&d, "mira").list_traces(PARTNER).unwrap().is_empty());
}

#[test]
fn remote_work_replays_restore_links_and_forgetting_precedes_the_pair() {
    check_remote_link(LinkCase::Replay);
}

#[test]
fn forget_repairs_unstaged_remote_links_before_preview_and_execute() {
    check_remote_link(LinkCase::StageFailure);
}

#[test]
fn remote_save_restart_forgets_before_work_and_persona_replay() {
    check_remote_link(LinkCase::Restart);
}

#[test]
fn staged_remote_links_allow_other_devices_to_save_and_forget_without_publication() {
    check_remote_link(LinkCase::PublicationFailure);
}

#[derive(Clone, Copy)]
enum LinkCase {
    Replay,
    StageFailure,
    Restart,
    PublicationFailure,
}

struct RemoteTurn {
    scope: String,
    epoch: String,
    turn: String,
    ticket: String,
    occurred_at: i64,
}

impl RemoteTurn {
    fn issue(d: &mut CoreDispatcher<'_>, peer: &relay::WorkerPeer) -> Self {
        crate::worker::dispatcher::capture_queue::reconcile_epochs(d.paths, true).unwrap();
        let mut admin = cli(d, "global-admin");
        let revision = d.config().unwrap().revision;
        d.call(
            &mut admin,
            "admin.persona.select",
            json!({"personaId":"mira","dryRun":false,"expectedConfigRevision":revision}),
        );
        let Reply::Policy {
            scopes,
            persona_generation,
            ..
        } = d
            .relay_capture(peer, Request::Policy, None, Instant::now())
            .unwrap()
        else {
            panic!("policy")
        };
        let identity = "b".repeat(64);
        let turn = "c".repeat(64);
        let Reply::PersonaContext { ticket, .. } = d
            .relay_capture(
                peer,
                Request::PersonaContext {
                    persona_id: None,
                    turn: turn.clone(),
                    identity,
                    generation: persona_generation.unwrap(),
                    query: "question".into(),
                    budget_ms: 1250,
                },
                None,
                Instant::now(),
            )
            .unwrap()
        else {
            panic!("context")
        };
        Self {
            scope: scopes[0].id.clone(),
            epoch: scopes[0].epoch.clone(),
            turn,
            ticket,
            occurred_at: chrono::Utc::now().timestamp_millis(),
        }
    }

    fn save(&self, delivery: &str) -> Request {
        Request::Save {
            persona_turn: Some(self.turn.clone()),
            delivery: delivery.repeat(64),
            scope: self.scope.clone(),
            epoch: self.epoch.clone(),
            identity: "b".repeat(64),
            event: "event".into(),
            index: 0,
            speaker: "user".into(),
            content: "question".into(),
            source: "codex".into(),
            occurred_at: self.occurred_at,
            time_zone: "UTC".into(),
        }
    }

    fn stage_before_save(&self, d: &CoreDispatcher<'_>, peer: &relay::WorkerPeer, store: &Store) {
        let env = &peer.environment;
        d.core()
            .unwrap()
            .register_environment(
                env.id.parse().unwrap(),
                &memnive_core::EnvironmentInfo {
                    name: env.name.clone(),
                    os: env.os.clone(),
                    os_version: env.os_version.clone(),
                },
                &Cancel::new(),
            )
            .unwrap();
        let conversation = imports::conversation(&"b".repeat(64)).unwrap();
        let turn = index(d.paths)
            .query_row("SELECT turn FROM remote_turns", [], |r| r.get(0))
            .unwrap();
        store
            .stage_remote_save(&crate::capture::RemoteSave {
                receipt: crate::capture::RemoteDelivery {
                    device: peer.registration.clone(),
                    delivery: "a".repeat(64),
                    scope: self.scope.clone(),
                    persona_turn: Some(turn),
                },
                environment: peer.environment.id.parse().unwrap(),
                conversation: Uuid::from_bytes(*conversation.as_bytes()),
                dedupe_key: format!("memnive-capture:{conversation}:event:0"),
                time_zone: "UTC".into(),
                speaker: "user".into(),
                body: "question".into(),
                occurred_at: self.occurred_at,
                source: "codex".into(),
            })
            .unwrap();
    }
}

fn restart_server(mut d: CoreDispatcher<'_>) -> CoreDispatcher<'_> {
    let paths = d.paths;
    let registry = d.registry.take();
    drop(d);
    let mut d = open(paths);
    d.registry = registry;
    d
}

fn interrupt_remote_link(d: &mut CoreDispatcher<'_>, peer: &relay::WorkerPeer, save: Request) {
    let staged = d.paths.root.join("capture/persona-linking");
    if staged.exists() {
        fs::remove_dir(&staged).unwrap();
    }
    fs::write(&staged, b"not a directory").unwrap();
    assert!(d.relay_capture(peer, save, None, Instant::now()).is_err());
    assert!(d.pending_delivery.is_some());
    assert!(
        Store::local(d.paths)
            .unwrap()
            .pending_remote_save()
            .unwrap()
            .is_some()
    );
}

fn check_remote_link(case: LinkCase) {
    let (_temp, paths) = home();
    let (mut d, store, scope, access) = setup(&paths);
    let _lease = serve(&mut d);
    let (_signal, peer) = terminal_peer();
    let remote = RemoteTurn::issue(&mut d, &peer);
    let db = index(&paths);
    let save = |delivery: &str| remote.save(delivery);
    let staged = paths.root.join("capture/persona-linking");
    match case {
        LinkCase::Replay => {
            for delivery in ["a", "a", "d"] {
                db.execute("DELETE FROM originals", []).unwrap();
                let Reply::Stored { id } = d
                    .relay_capture(&peer, save(delivery), None, Instant::now())
                    .unwrap()
                else {
                    panic!("save")
                };
                let ids = work_ids(&d, scope);
                assert_eq!(ids, vec![id.parse::<Uuid>().unwrap()]);
                let links: i64 = db.query_row(
                    "SELECT count(*) FROM originals JOIN remote_turns USING(turn) WHERE input=?",
                    [ids[0].as_bytes()],
                    |r| r.get(0),
                ).unwrap();
                assert_eq!(links, 1);
            }
        }
        LinkCase::StageFailure => interrupt_remote_link(&mut d, &peer, save("a")),
        LinkCase::Restart => {
            interrupt_remote_link(&mut d, &peer, save("a"));
            fs::remove_file(&staged).unwrap();
            d = restart_server(d);
            assert!(store.pending_remote_save().unwrap().is_none());
        }
        LinkCase::PublicationFailure => {
            db.execute_batch("CREATE TRIGGER block_link BEFORE INSERT ON originals BEGIN SELECT RAISE(ABORT,'blocked'); END;").unwrap();
            assert!(matches!(
                d.relay_capture(&peer, save("a"), None, Instant::now())
                    .unwrap(),
                Reply::Stored { .. }
            ));
            assert!(d.pending_delivery.is_none());
            let (_other_signal, other) = terminal_peer();
            let mut unrelated = save("e");
            if let Request::Save {
                persona_turn,
                identity,
                ..
            } = &mut unrelated
            {
                *persona_turn = None;
                *identity = "f".repeat(64);
            }
            assert!(matches!(
                d.relay_capture(&other, unrelated, None, Instant::now())
                    .unwrap(),
                Reply::Stored { .. }
            ));
            assert_eq!(work_ids(&d, scope).len(), 2);
            let forget = Request::Forget {
                deliveries: vec!["e".repeat(64)],
                inputs: Default::default(),
            };
            assert!(matches!(
                d.relay_capture(&other, forget, None, Instant::now())
                    .unwrap(),
                Reply::Forgotten
            ));
            assert_eq!(work_ids(&d, scope).len(), 1);
        }
    }
    let mut mcp = claude(&mut d, &json!(access));
    let id = work_ids(&d, scope)[0];
    if matches!(case, LinkCase::StageFailure) {
        let request = json!({"mode":"preview","scope":scope,"targets":[{"kind":"memory","id":id}]});
        let failed = d.send(&mut mcp, "memory.forget", request);
        assert!(failed["error"].is_object(), "{failed}");
        assert_eq!(work_ids(&d, scope), vec![id]);
        fs::remove_file(&staged).unwrap();
    }
    // No delivery retry from the terminal before this forget.
    let preview = worker_preview(&mut d, &mut mcp, scope, id);
    assert!(preview.to_string().contains("PERSONA_PENDING"), "{preview}");
    if matches!(case, LinkCase::StageFailure) {
        db.execute("DELETE FROM originals", []).unwrap();
        interrupt_remote_link(&mut d, &peer, save("d"));
        let failed = d.send(&mut mcp, "memory.forget", execute(&preview));
        assert!(failed["error"].is_object(), "{failed}");
        assert_eq!(work_ids(&d, scope), vec![id]);
        fs::remove_file(&staged).unwrap();
    }
    d.call(&mut mcp, "memory.forget", execute(&preview));
    assert!(work_ids(&d, scope).is_empty());
    assert!(matches!(
        d.relay_capture(&peer, save("a"), None, Instant::now()),
        Ok(Reply::Stored { id: saved }) if saved == id.to_string()
    ));
    assert!(work_ids(&d, scope).is_empty());
    let key: String = db
        .query_row("SELECT turn FROM remote_turns", [], |r| r.get(0))
        .unwrap();
    assert!(
        paths
            .root
            .join(format!("capture/persona/forgotten/{key}.json"))
            .exists()
    );
    let occurred_at = remote.occurred_at;
    let prompt = Request::PersonaPrompt {
        turn: remote.turn,
        ticket: remote.ticket,
        text: "question".into(),
        occurred_at,
    };
    let answer = crate::capture::persona::Message {
        text: "answer".into(),
        occurred_at,
    };
    assert!(matches!(
        d.relay_capture(&peer, prompt, Some(answer), Instant::now())
            .unwrap(),
        Reply::Forgotten
    ));
    d.drain_personas();
    assert!(sdk(&d, "mira").list_traces(PARTNER).unwrap().is_empty());
}

#[test]
fn relay_capture_rejects_invalid_speaker_and_out_of_range_times_before_staging() {
    let (_temp, paths) = home();
    let (mut d, _, scope, _) = setup(&paths);
    let _lease = serve(&mut d);
    let (_signal, peer) = terminal_peer();
    let remote = RemoteTurn::issue(&mut d, &peer);
    let future = 253_402_300_800_000;
    for (name, time) in [("system", 1), ("user", future), ("assistant", -1)] {
        let mut save = remote.save("a");
        if let Request::Save {
            speaker,
            occurred_at,
            ..
        } = &mut save
        {
            *speaker = name.into();
            *occurred_at = time;
        }
        assert!(matches!(
            d.relay_capture(&peer, save, None, Instant::now()),
            Ok(Reply::Invalid)
        ));
        assert!(d.pending_delivery.is_none());
    }
    for (prompt, reply) in [(future, 1), (1, future), (-1, 1), (1, -1)] {
        let request = Request::PersonaPrompt {
            turn: remote.turn.clone(),
            ticket: remote.ticket.clone(),
            text: "question".into(),
            occurred_at: prompt,
        };
        let answer = crate::capture::persona::Message {
            text: "answer".into(),
            occurred_at: reply,
        };
        assert!(matches!(
            d.relay_capture(&peer, request, Some(answer), Instant::now()),
            Ok(Reply::Invalid)
        ));
    }
    assert!(work_ids(&d, scope).is_empty());
    assert!(Store::persona_queue(&paths).unwrap().is_none());
}

#[test]
fn purge_finishes_unstarted_http_pairs_before_recovery() {
    use crate::capture::persona::{Admission, HttpLog, HttpPair, Message, Turn};
    for bounded in [false, true] {
        let (_temp, paths) = home();
        let (mut d, store, scope, _) = setup(&paths);
        bind(&paths, Some("mira"));
        let generation = d.initialize_persona("mira").unwrap();
        d.publish_capture();
        let epoch = d
            .config()
            .unwrap()
            .scope_permission(ScopeId::from_bytes(scope.into_bytes()))
            .capture_epoch
            .unwrap();
        let mut turn = Turn::pair(
            "a".repeat(64),
            crate::platform::persona::PersonaBinding {
                persona_id: "mira".into(),
            },
            generation,
            "b".repeat(40),
            Message {
                text: "question".into(),
                occurred_at: 1,
            },
            Message {
                text: "answer".into(),
                occurred_at: 2,
            },
            false,
        );
        turn.http = Some(HttpPair {
            fingerprint: "c".repeat(64),
            log: Some(HttpLog {
                scope,
                epoch: Some(epoch),
                session: Some("d".repeat(64)),
                source_tag: None,
                environment: Uuid::from_bytes(*d.environment_id().unwrap().as_bytes()),
                time_zone: Some("UTC".into()),
            }),
        });
        assert!(matches!(
            store.receive_pair(&turn).unwrap(),
            Admission::Pending
        ));
        assert!(
            !store
                .pending_http_pair(&turn.key, scope)
                .unwrap()
                .unwrap()
                .started
        );
        let mut admin = cli(&mut d, "global-admin");
        let mut input = json!({"scopeId":scope,"confirmedScopeId":scope});
        if bounded {
            input["period"] = json!({"from":records::date(2)});
        }
        let purged = d.call(&mut admin, "admin.data.purge", input);
        assert_eq!(purged["recordCount"], if bounded { 1 } else { 2 });
        assert!(store.pending_http_pair(&turn.key, scope).unwrap().is_none());
        let mut d = restart_server(d);
        d.recover_personas();
        d.drain_personas();
        assert!(matches!(
            store.receive_pair(&turn).unwrap(),
            Admission::Committed
        ));
        assert_eq!(work_ids(&d, scope).len(), usize::from(bounded));
    }
}

#[test]
fn remote_save_restart_forgets_by_delivery_alone() {
    let (_temp, paths) = home();
    let (mut d, _, scope, _) = setup(&paths);
    let _lease = serve(&mut d);
    let (_signal, peer) = terminal_peer();
    let remote = RemoteTurn::issue(&mut d, &peer);
    interrupt_remote_link(&mut d, &peer, remote.save("a"));
    assert_eq!(work_ids(&d, scope).len(), 1);
    fs::remove_file(paths.root.join("capture/persona-linking")).unwrap();
    let mut d = restart_server(d);
    let forget = Request::Forget {
        deliveries: vec!["a".repeat(64)],
        inputs: Default::default(),
    };
    assert!(matches!(
        d.relay_capture(&peer, forget, None, Instant::now()),
        Ok(Reply::Forgotten)
    ));
    assert!(work_ids(&d, scope).is_empty());
    assert!(matches!(
        d.relay_capture(&peer, remote.save("a"), None, Instant::now()),
        Ok(Reply::Forgotten)
    ));
    assert!(work_ids(&d, scope).is_empty());
}

#[test]
fn remote_save_restart_before_commit_requires_current_permission() {
    let (_temp, paths) = home();
    let (mut d, store, scope, _) = setup(&paths);
    let _lease = serve(&mut d);
    let (_signal, peer) = terminal_peer();
    let remote = RemoteTurn::issue(&mut d, &peer);
    remote.stage_before_save(&d, &peer, &store);
    let mut d = restart_server(d);
    assert!(work_ids(&d, scope).is_empty());
    assert!(store.pending_remote_save().unwrap().is_none());
    let mut admin = cli(&mut d, "global-admin");
    d.call(
        &mut admin,
        "admin.scope.update",
        json!({"scopeId":scope,"allowCapture":false}),
    );
    assert!(matches!(
        d.relay_capture(&peer, remote.save("a"), None, Instant::now()),
        Ok(Reply::Revoked)
    ));
    assert!(work_ids(&d, scope).is_empty());
}

#[test]
fn remote_save_restart_does_not_link_conflicting_content() {
    let (_temp, paths) = home();
    let (mut d, store, scope, _) = setup(&paths);
    let _lease = serve(&mut d);
    let (_signal, peer) = terminal_peer();
    let remote = RemoteTurn::issue(&mut d, &peer);
    let mut original = remote.save("b");
    if let Request::Save {
        persona_turn,
        content,
        ..
    } = &mut original
    {
        *persona_turn = None;
        *content = "original".into();
    }
    let Ok(Reply::Stored { id }) = d.relay_capture(&peer, original, None, Instant::now()) else {
        panic!("original");
    };
    // Stop just after staging a different body for the same event.
    remote.stage_before_save(&d, &peer, &store);
    let mut d = restart_server(d);
    assert!(store.pending_remote_save().unwrap().is_none());
    assert!(matches!(
        d.relay_capture(&peer, remote.save("a"), None, Instant::now()),
        Ok(Reply::Invalid)
    ));
    assert!(store.pending_remote_save().unwrap().is_none());
    let id: Uuid = id.parse().unwrap();
    assert_eq!(work_ids(&d, scope), [id]);
    assert!(store.persona_turns(scope, &[id]).unwrap().is_empty());
    let original = d
        .core()
        .unwrap()
        .get(
            ScopeId::from_bytes(*scope.as_bytes()),
            InputId::from_bytes(*id.as_bytes()),
            &Cancel::new(),
        )
        .unwrap()
        .unwrap();
    assert_eq!(original.body, "original");
}

#[test]
fn remote_save_restart_blocks_forget_and_purge_until_receipt_commits() {
    let (_temp, paths) = home();
    let (mut d, store, scope, access) = setup(&paths);
    let _lease = serve(&mut d);
    let (_signal, peer) = terminal_peer();
    let remote = RemoteTurn::issue(&mut d, &peer);
    interrupt_remote_link(&mut d, &peer, remote.save("a"));
    let id = work_ids(&d, scope)[0];
    fs::remove_file(paths.root.join("capture/persona-linking")).unwrap();
    let ledger =
        rusqlite::Connection::open(paths.root.join("worker-deliveries.v1.sqlite")).unwrap();
    ledger
        .execute_batch(
            "CREATE TRIGGER stop_receipt BEFORE INSERT ON deliveries
        BEGIN SELECT RAISE(ABORT, 'stop after linking'); END;",
        )
        .unwrap();
    let mut d = restart_server(d);
    assert_eq!(store.persona_turns(scope, &[id]).unwrap().len(), 1);
    assert!(store.pending_remote_save().unwrap().is_some());
    let mut mcp = claude(&mut d, &json!(access));
    d.expect_error(
        "INTERNAL",
        &mut mcp,
        "memory.forget",
        json!({"mode":"preview","scope":scope,"targets":[{"kind":"memory","id":id}]}),
    );
    let mut admin = cli(&mut d, "global-admin");
    let mut purge = json!({"scopeId":scope,"confirmedScopeId":scope});
    for period in [false, true] {
        if period {
            purge["period"] = json!({"from":records::date(0)});
        }
        purge["dryRun"] = json!(true);
        d.call(&mut admin, "admin.data.purge", purge.clone());
        purge["dryRun"] = json!(false);
        d.expect_error("INTERNAL", &mut admin, "admin.data.purge", purge.clone());
    }
    assert_eq!(work_ids(&d, scope), [id]);
    ledger.execute_batch("DROP TRIGGER stop_receipt").unwrap();
    let mut d = restart_server(d);
    assert!(store.pending_remote_save().unwrap().is_none());
    assert_eq!(work_ids(&d, scope), [id]);
    assert_eq!(store.persona_turns(scope, &[id]).unwrap().len(), 1);
    let mut admin = cli(&mut d, "global-admin");
    assert_eq!(
        d.call(&mut admin, "admin.data.purge", purge)["recordCount"],
        1
    );
    assert!(matches!(
        d.relay_capture(&peer, remote.save("a"), None, Instant::now()),
        Ok(Reply::Stored { id: saved }) if saved == id.to_string()
    ));
    assert!(work_ids(&d, scope).is_empty());
}

#[test]
fn recovery_quarantines_only_the_confirmed_remote_save_and_unblocks_delivery() {
    let (_temp, paths) = home();
    let (mut d, _, scope, access) = setup(&paths);
    let _lease = serve(&mut d);
    let (_signal, peer) = terminal_peer();
    let remote = RemoteTurn::issue(&mut d, &peer);
    interrupt_remote_link(&mut d, &peer, remote.save("a"));
    let id = work_ids(&d, scope)[0];
    fs::remove_file(paths.root.join("capture/persona-linking")).unwrap();
    let path = paths.root.join("capture/remote-save-pending.v1.json");
    let method = "admin.persona.recover";
    let mut admin = cli(&mut d, "global-admin");
    let status = d.call(&mut admin, method, json!({"dryRun":true}));
    assert_eq!(
        status["remoteSavePending"],
        json!({"present":true,"damaged":false,"digest":crate::encoding::sha256_hex(fs::read(&path).unwrap())})
    );
    fs::write(&path, b"broken").unwrap();
    let mut d = restart_server(d);
    let mut admin = cli(&mut d, "global-admin");
    let mut mcp = claude(&mut d, &json!(access));
    let preview = json!({"mode":"preview","scope":scope,"targets":[{"kind":"memory","id":id}]});
    d.expect_error("INTERNAL", &mut mcp, "memory.forget", preview.clone());
    let purge = json!({"scopeId":scope,"confirmedScopeId":scope});
    d.expect_error("INTERNAL", &mut admin, "admin.data.purge", purge.clone());
    let status = d.call(&mut admin, method, json!({"dryRun":true}));
    assert_eq!(
        status["remoteSavePending"],
        json!({"present":true,"damaged":true,"digest":crate::encoding::sha256_hex(b"broken")})
    );
    let mut input = json!({"dryRun":false,"discardRemoteSave":true});
    d.expect_error("INVALID_ARGUMENT", &mut admin, method, input.clone());
    assert_eq!(fs::read(&path).unwrap(), b"broken");
    input["expectedRemoteSaveDigest"] = status["remoteSavePending"]["digest"].clone();
    fs::write(&path, b"swapped").unwrap();
    let stale = d.send(&mut admin, method, input.clone());
    assert_error("CONFLICT", &stale);
    assert_eq!(stale["error"]["data"]["reason"], "CONFIRMATION_REQUIRED");
    assert_eq!(fs::read(&path).unwrap(), b"swapped");
    fs::write(&path, b"broken").unwrap();
    let pending = paths.root.join("capture/persona/pending");
    fs::create_dir_all(pending.parent().unwrap()).unwrap();
    if pending.exists() {
        fs::remove_dir(&pending).unwrap();
    }
    fs::write(&pending, b"unreadable turn queue").unwrap();
    d.expect_error("INTERNAL", &mut admin, method, json!({"dryRun":true}));
    let result = d.call(&mut admin, method, input.clone());
    assert!(result.get("undeliverableTurns").is_none());
    fs::remove_file(pending).unwrap();
    assert_eq!(
        result["remoteSavePending"],
        json!({"present":false,"damaged":false,"digest":null})
    );
    assert!(d.pending_delivery.is_none());
    assert!(!path.exists());
    assert_eq!(fs::read(path.with_extension("invalid")).unwrap(), b"broken");
    assert!(
        fs::read_to_string(paths.root.join("logs/worker.v1.jsonl"))
            .unwrap()
            .contains("REMOTE_SAVE_PENDING_DISCARDED")
    );
    d.expect_error("CONFLICT", &mut admin, method, input);
    d.call(&mut mcp, "memory.forget", preview);
    assert!(matches!(
        d.relay_capture(&peer, remote.save("b"), None, Instant::now()),
        Ok(Reply::Stored { .. })
    ));
    d.call(&mut admin, "admin.data.purge", purge);
    assert!(work_ids(&d, scope).is_empty());
}

#[test]
fn remote_save_restart_keeps_an_unverified_record_and_blocks_delivery() {
    let (_temp, paths) = home();
    let (mut d, store, scope, _) = setup(&paths);
    let _lease = serve(&mut d);
    let (_signal, peer) = terminal_peer();
    let remote = RemoteTurn::issue(&mut d, &peer);
    interrupt_remote_link(&mut d, &peer, remote.save("a"));
    let id = work_ids(&d, scope)[0];
    fs::remove_file(paths.root.join("capture/persona-linking")).unwrap();
    let path = paths.root.join("capture/remote-save-pending.v1.json");
    let signed = fs::read(&path).unwrap();
    let mut damaged: Value = serde_json::from_slice(&signed).unwrap();
    damaged["payload"]["body"] = json!("changed");
    let damaged = serde_json::to_vec(&damaged).unwrap();
    fs::write(&path, &damaged).unwrap();
    let mut d = restart_server(d);
    let forget = || Request::Forget {
        deliveries: vec!["a".repeat(64)],
        inputs: Default::default(),
    };
    for request in [remote.save("b"), forget()] {
        assert!(
            d.relay_capture(&peer, request, None, Instant::now())
                .is_err()
        );
        assert_eq!(fs::read(&path).unwrap(), damaged);
    }
    assert_eq!(work_ids(&d, scope), [id]);
    fs::write(&path, signed).unwrap();
    assert!(matches!(
        d.relay_capture(&peer, forget(), None, Instant::now()),
        Ok(Reply::Forgotten)
    ));
    assert!(store.pending_remote_save().unwrap().is_none());
    assert!(work_ids(&d, scope).is_empty());
}

#[test]
fn session_get_repairs_remote_delivery_before_retrying_accepted_forget() {
    check_remote_delivery_before_forget(|d, reader| {
        d.forget_retry_at.set(Some(Instant::now()));
        d.call(reader, "session.get", json!({}));
    });
}

#[test]
fn background_recovery_repairs_remote_delivery_before_retrying_accepted_forget() {
    let mut delays = [5, 10].into_iter();
    check_remote_delivery_before_forget(|d, _| {
        assert!(d.persona_delivery_delay().is_none());
        let expected = std::time::Duration::from_secs(delays.next().unwrap());
        assert_eq!(d.persona_backoff.get(), expected);
        let delay = d.persona_retry_delay().unwrap();
        assert!(!delay.is_zero() && delay <= expected);
        d.recover_personas();
    });
}

fn check_remote_delivery_before_forget(
    mut retry: impl FnMut(&mut CoreDispatcher<'_>, &mut Session),
) {
    let (_temp, paths) = home();
    let (mut d, store, scope, access) = setup(&paths);
    let _lease = serve(&mut d);
    let (signal, peer) = terminal_peer();
    let remote = RemoteTurn::issue(&mut d, &peer);
    let Ok(Reply::Stored { id }) = d.relay_capture(&peer, remote.save("a"), None, Instant::now())
    else {
        panic!("first delivery");
    };
    let first = id.parse().unwrap();
    let mut mcp = claude(&mut d, &json!(access));
    let preview = worker_preview(&mut d, &mut mcp, scope, first);
    let work = rusqlite::Connection::open(&paths.database).unwrap();
    work.execute_batch(
        "CREATE TRIGGER stop_delete BEFORE DELETE ON memory_input
        BEGIN SELECT RAISE(ABORT, 'work deletion blocked'); END;",
    )
    .unwrap();
    let accepted = d.send(&mut mcp, "memory.forget", execute(&preview));
    assert_eq!(
        accepted["error"]["data"]["values"]["kind"], "ForgettingAccepted",
        "{accepted}"
    );
    assert_eq!(
        store.unfinished_forgetting().unwrap()[0].1.originals,
        [first]
    );

    let ledger =
        rusqlite::Connection::open(paths.root.join("worker-deliveries.v1.sqlite")).unwrap();
    ledger
        .execute_batch(
            "CREATE TRIGGER stop_receipt BEFORE INSERT ON deliveries
        BEGIN SELECT RAISE(ABORT, 'receipt blocked'); END;",
        )
        .unwrap();
    let mut second = remote.save("b");
    if let Request::Save {
        event,
        persona_turn,
        ..
    } = &mut second
    {
        *event = "other".into();
        *persona_turn = None;
    }
    assert!(
        d.relay_capture(&peer, second, None, Instant::now())
            .is_err()
    );
    drop(signal);
    work.execute_batch("DROP TRIGGER stop_delete").unwrap();
    drop(work);
    let ids = work_ids(&d, scope);
    assert_eq!(ids.len(), 2);
    let mut d = restart_server(d);
    d.recover_personas();
    assert!(d.forget_retry_at.get().is_some());
    let mut reader = claude(&mut d, &json!(access));
    retry(&mut d, &mut reader);
    assert_eq!(work_ids(&d, scope), ids);
    assert!(store.pending_remote_save().unwrap().is_some());
    assert!(d.forget_retry_at.get().is_some());

    ledger.execute_batch("DROP TRIGGER stop_receipt").unwrap();
    retry(&mut d, &mut reader);
    assert!(store.pending_remote_save().unwrap().is_none());
    assert!(store.unfinished_forgetting().unwrap().is_empty());
    assert!(d.forget_retry_at.get().is_none());
    let remaining = work_ids(&d, scope);
    assert_eq!(remaining.len(), 1);
    assert_ne!(remaining[0], first);
    assert!(ids.contains(&remaining[0]));
}

#[test]
fn deferred_forget_records_persona_progress_when_the_environment_is_unavailable() {
    let (_temp, paths) = home();
    let (mut d, store, scope, grant) = setup(&paths);
    bind(&paths, Some("mira"));
    let key = capture_pair(&d, &store, &grant);
    d.drain_personas();
    let originals = work_ids(&d, scope);
    assert!(!originals.is_empty());
    store
        .begin_forgetting(&crate::capture::persona_links::ForgetIntent {
            scope,
            originals: originals.clone(),
            pending: Default::default(),
            saved: [("mira".into(), vec![key])].into(),
        })
        .unwrap();
    let local = std::mem::replace(
        &mut d.local,
        Err(io::Error::other("environment unavailable")),
    );
    assert!(d.resume_forgetting(None).is_err());
    let pending = store.unfinished_forgetting().unwrap();
    assert!(pending[0].1.saved["mira"].is_empty());
    assert_eq!(pending[0].1.originals, originals);
    assert_eq!(work_ids(&d, scope), originals);
    assert!(
        fs::read_to_string(paths.root.join("logs/worker.v1.jsonl"))
            .unwrap()
            .contains("persona forget delivery lock: environment unavailable")
    );
    d.local = local;
    d.resume_forgetting(None).unwrap();
    assert!(work_ids(&d, scope).is_empty());
    assert!(store.unfinished_forgetting().unwrap().is_empty());
}

#[test]
fn deferred_forget_waits_for_capture_recovery_before_deleting_originals() {
    let (_temp, paths) = home();
    let (d, store, scope, _) = setup(&paths);
    let input = unit5::save(&d, &scope.to_string(), "pending original");
    let original = Uuid::from_bytes(*input.as_bytes());
    store
        .begin_forgetting(&crate::capture::persona_links::ForgetIntent {
            scope,
            originals: vec![original],
            pending: Default::default(),
            saved: Default::default(),
        })
        .unwrap();
    let pending = paths.root.join("capture/pending");
    fs::remove_dir(&pending).unwrap();
    fs::write(&pending, b"block capture recovery").unwrap();
    assert!(d.resume_forgetting(None).is_err());
    assert_eq!(work_ids(&d, scope), [original]);
    assert_eq!(
        store.unfinished_forgetting().unwrap()[0].1.originals,
        [original]
    );
    fs::remove_file(pending).unwrap();
    d.resume_forgetting(None).unwrap();
    assert!(work_ids(&d, scope).is_empty());
    assert!(store.unfinished_forgetting().unwrap().is_empty());
}

#[test]
fn shutdown_repairs_a_pending_save_before_closing_core() {
    let (_temp, paths) = home();
    let (mut d, store, _, _) = setup(&paths);
    let _lease = serve(&mut d);
    let (_signal, peer) = terminal_peer();
    let remote = RemoteTurn::issue(&mut d, &peer);
    // Recovery must consult Core to distinguish a crash before save.
    remote.stage_before_save(&d, &peer, &store);
    d.pending_delivery = Some(relay_capture::PendingDelivery::CheckFile);
    let threads = d.start_work().unwrap();
    let (_, commands) = std::sync::mpsc::channel();
    crate::worker::runtime::finish_work(&mut d, &commands, threads);
    assert!(store.pending_remote_save().unwrap().is_none());
    assert!(d.core().is_err());
}

#[test]
fn remote_save_restart_only_clears_staged_file_after_receipt_commits() {
    let (_temp, paths) = home();
    let (mut d, store, scope, _) = setup(&paths);
    let _lease = serve(&mut d);
    let (_signal, peer) = terminal_peer();
    let remote = RemoteTurn::issue(&mut d, &peer);
    let Ok(Reply::Stored { id }) = d.relay_capture(&peer, remote.save("a"), None, Instant::now())
    else {
        panic!("delivery");
    };
    let id: Uuid = id.parse().unwrap();
    let links = store.persona_turns(scope, &[id]).unwrap();
    assert_eq!(links.len(), 1);
    let ledger =
        rusqlite::Connection::open(paths.root.join("worker-deliveries.v1.sqlite")).unwrap();
    let count = || {
        ledger
            .query_row("SELECT count(*) FROM deliveries", [], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap()
    };
    assert_eq!(count(), 1);
    // Even an otherwise idempotent INSERT would fire this trigger.
    ledger
        .execute_batch(
            "CREATE TRIGGER no_replay BEFORE INSERT ON deliveries
        BEGIN SELECT RAISE(ABORT, 'receipt already committed'); END;",
        )
        .unwrap();
    assert!(store.pending_remote_save().unwrap().is_none());
    remote.stage_before_save(&d, &peer, &store);
    assert!(store.pending_remote_save().unwrap().is_some());
    let d = restart_server(d);
    assert!(store.pending_remote_save().unwrap().is_none());
    assert_eq!(work_ids(&d, scope), [id]);
    assert_eq!(store.persona_turns(scope, &[id]).unwrap(), links);
    assert_eq!(count(), 1);
}
