use super::*;
use crate::{
    capture::{Content, PermissionSource, Record, Store},
    contract_validation::dashboard::Contract,
    platform::open_private_file,
};
use memnive_core::{EnvironmentId, InputId, SaveInput};
use std::{
    io::Write,
    thread,
    time::{Duration, Instant},
};

fn global(dispatcher: &CoreDispatcher<'_>) -> ScopeId {
    dispatcher
        .current_scopes()
        .unwrap()
        .into_iter()
        .find(|scope| scope.name == "global")
        .unwrap()
        .id
}

fn create_log(dispatcher: &mut CoreDispatcher<'_>, name: &str) -> ScopeId {
    let mut admin = cli(dispatcher, "global-admin");
    let scope = named_log(dispatcher, &mut admin, name, &[]);
    scope["scopeId"].as_str().unwrap().parse().unwrap()
}

fn memories(dispatcher: &CoreDispatcher<'_>, scope: ScopeId) -> Vec<memnive_core::ExportedMemory> {
    dispatcher
        .core()
        .unwrap()
        .export_memories(scope, 100, None, &Cancel::new())
        .unwrap()
        .memories
}

fn capture_receipts(paths: &PlatformPaths) -> std::path::PathBuf {
    paths.root.join("capture/receipts")
}

#[test]
fn capture_drains_in_order_deduplicates_and_rechecks_permissions() {
    let (_home, paths) = home();
    let directory = paths.home.join("work");
    fs::create_dir(&directory).unwrap();
    let access = MemoryAccess {
        read_scopes: vec!["global".into(), "archive".into()],
        write_scopes: vec!["global".into()],
        write_scope: Some("global".into()),
        capture_scope: Some("archive".into()),
    };
    let directories = DirectoryStore::for_home(&paths.home).unwrap();
    let revision = directories.upsert(None, &directory, true, &access).unwrap();
    let mut dispatcher = open_with_global(&paths);
    let id = create_log(&mut dispatcher, "archive");
    let store = Store::for_home(&paths.home).unwrap();
    let enqueue = |turn: &str, body: &str| {
        let hello = json!({"client":{"adapterId":"personal:directory"},"memoryAccess":access});
        let record = Record {
            directory: directory.to_str().unwrap().into(),
            source: "claude-code".into(),
            session: "one-conversation".into(),
            turn: turn.into(),
            body: Content::User {
                content: body.into(),
            },
        };
        let receipt = store
            .enqueue(PermissionSource::MemniveDirectories, &hello, &record)
            .unwrap();
        assert_eq!(receipt["status"], "queued");
        receipt["captureId"].as_str().unwrap().to_owned()
    };
    let wait_until_drained = |capture_ids: &[&str]| {
        let until = Instant::now() + Duration::from_secs(6);
        loop {
            let entries_gone = capture_ids.iter().all(|capture_id| {
                !capture_receipts(&paths)
                    .join(format!("{capture_id}.json"))
                    .exists()
            });
            if !store.has_pending().unwrap() && entries_gone {
                break;
            }
            assert!(Instant::now() < until, "capture queue did not drain");
            thread::sleep(Duration::from_millis(20));
        }
    };
    let first = enqueue("first", "first queued body");
    let created_at = store.next(&mut None).unwrap().unwrap().created_at;
    let next = enqueue("next", "second queued body");
    let retry = enqueue("first", "first queued body");
    let orphan = capture_receipts(&paths).join(format!("{}.json", Uuid::new_v4()));
    crate::platform::open_private_file(&orphan, true).unwrap();
    fs::write(&orphan, b"{").unwrap();
    let (stop, capture) = dispatcher.start_capture().unwrap();
    wait_until_drained(&[&first, &next, &retry]);
    assert!(orphan.with_extension("invalid").exists());
    for capture_id in [&first, &next, &retry] {
        assert!(
            !capture_receipts(&paths)
                .join(format!("{capture_id}.json"))
                .exists()
        );
    }
    let saved = memories(&dispatcher, id);
    assert_eq!(saved.len(), 2);
    assert!(memories(&dispatcher, global(&dispatcher)).is_empty());
    assert_eq!(saved[0].attributes.occurred_at, Some(created_at));
    assert_eq!(saved[0].body, "first queued body");
    assert_eq!(saved[1].body, "second queued body");
    assert!(saved[0].attributes.conversation_id.is_some());
    assert_eq!(
        saved[0].attributes.conversation_id,
        saved[1].attributes.conversation_id
    );

    dispatcher.jobs.pause();
    let revoked = enqueue("revoked", "this body was revoked");
    directories
        .upsert(Some(&revision), &directory, false, &access)
        .unwrap();
    dispatcher.resume_core();
    wait_until_drained(&[&revoked]);
    assert!(
        !capture_receipts(&paths)
            .join(format!("{revoked}.json"))
            .exists()
    );
    assert_eq!(memories(&dispatcher, id), saved);
    dispatcher.close_core();
    stop.send(()).unwrap();
    capture.join().unwrap();
}

fn admit_capture(
    store: &Store,
    paths: &PlatformPaths,
    scope: &str,
    session: &str,
    turn: &str,
    body: Content,
) -> Value {
    let record = Record {
        source: "codex".into(),
        directory: paths.home.to_str().unwrap().into(),
        session: session.into(),
        turn: turn.into(),
        body,
    };
    let mut grant = access(&[scope], &[], None);
    grant["captureScope"] = json!(scope);
    store
        .enqueue(
            PermissionSource::DirectoryConfig,
            &json!({"memoryAccess":grant}),
            &record,
        )
        .unwrap()
}

fn queue_capture(
    store: &Store,
    paths: &PlatformPaths,
    scope: &str,
    session: &str,
    turn: &str,
    body: Content,
) -> crate::capture::Entry {
    let queued = admit_capture(store, paths, scope, session, turn, body);
    let entry = store.next(&mut None).unwrap().unwrap();
    assert_eq!(queued["captureId"], entry.id.to_string());
    entry
}

fn deliver_capture(
    dispatcher: &CoreDispatcher<'_>,
    store: &Store,
    entry: &crate::capture::Entry,
    enabled: bool,
) -> std::io::Result<()> {
    capture_queue::deliver(
        &dispatcher.work,
        store,
        dispatcher.core().unwrap(),
        dispatcher.environment_id().unwrap(),
        &Cancel::new(),
        entry,
        |_| {
            let crate::capture::Destination::Bound(scope) = &entry.scope else {
                panic!("expected a bound scope")
            };
            let scope = scope.name.as_str();
            let mut grant = access(&[scope], &[], None);
            if enabled {
                grant["captureScope"] = json!(scope);
            }
            Ok(crate::directory_settings::DirectorySettings {
                connection: None,
                access: MemoryAccess::parse(grant).unwrap(),
            })
        },
    )
}

#[test]
fn standalone_revocation_survives_failed_policy_publication() {
    let (_home, paths) = home();
    let (mut dispatcher, scope, store) = archive_store(&paths);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let entry = queue_capture(
        &store,
        &paths,
        "archive",
        "session",
        "turn",
        user("revoked"),
    );
    let policy = paths.root.join("capture/policy.json");
    let stale = policy.with_extension("stale");
    fs::rename(&policy, &stale).unwrap();
    fs::create_dir(&policy).unwrap();
    let epoch = |d: &CoreDispatcher<'_>| {
        d.config()
            .unwrap()
            .scope_permission(scope)
            .capture_epoch
            .unwrap()
    };
    let mut previous = epoch(&dispatcher);
    for enabled in [false, true] {
        dispatcher.call(
            &mut admin,
            "admin.scope.update",
            json!({"scopeId":scope.to_string(),"allowCapture":enabled}),
        );
        assert!(dispatcher.work.lock().capture.policy_failed);
        assert_ne!(epoch(&dispatcher), previous);
        previous = epoch(&dispatcher);
    }
    fs::remove_dir(&policy).unwrap();
    fs::rename(stale, &policy).unwrap();
    capture_queue::reconcile_epochs(&paths, false).unwrap();
    deliver_capture(&dispatcher, &store, &entry, true).unwrap();
    assert!(!store.has_pending().unwrap());
    assert!(memories(&dispatcher, scope).is_empty());
    dispatcher.publish_capture();
    assert_eq!(
        store.policy().unwrap().scopes[0].scope.epoch,
        previous.to_string()
    );
}

fn archive_store(paths: &PlatformPaths) -> (CoreDispatcher<'_>, ScopeId, Store) {
    let mut dispatcher = open(paths);
    let scope = create_log(&mut dispatcher, "archive");
    (dispatcher, scope, Store::for_home(&paths.home).unwrap())
}

fn user(text: &str) -> Content {
    Content::User {
        content: text.into(),
    }
}

fn expire_now(store: &Store, dispatcher: &CoreDispatcher<'_>) -> bool {
    capture_queue::expire_forgotten_turns(
        &dispatcher.work,
        store,
        dispatcher.core().unwrap(),
        dispatcher.environment_id().unwrap(),
        &Cancel::new(),
        chrono::Utc::now().timestamp_millis(),
    )
    .unwrap()
}

#[test]
fn relay_export_conflicts_with_automatic_forget_and_scope_deletion() {
    use memnive_protocol::relay::Transfer;

    let (_home, paths) = home();
    let mut dispatcher = open_with_global(&paths);
    let scope = create_log(&mut dispatcher, "archive").to_string();
    let store = Store::for_home(&paths.home).unwrap();
    let saved = queue_capture(&store, &paths, "archive", "session", "saved", user("body"));
    deliver_capture(&dispatcher, &store, &saved, true).unwrap();
    let open = |dispatcher: &mut CoreDispatcher<'_>| {
        let input =
            json!({"protocolVersion":1,"connectionKind":"global-admin","client":{"kind":"cli"}});
        hello(dispatcher, input).1["connectionId"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    // Every export ends with this check.
    let error = |dispatcher: &CoreDispatcher<'_>, id: &str| {
        dispatcher
            .jsonl_transfer(
                "admin.data.export",
                &json!({"scopeId":scope}),
                &dispatcher.connections[id],
                Transfer::Environments { ids: Vec::new() },
            )
            .err()
            .map(|error| error.code)
    };
    let forget = |dispatcher: &CoreDispatcher<'_>, turn| {
        admit_capture(
            &store,
            &paths,
            "archive",
            "session",
            turn,
            Content::ForgetTurn,
        );
        expire_now(&store, dispatcher);
    };

    let id = open(&mut dispatcher);
    forget(&dispatcher, "never saved");
    assert!(error(&dispatcher, &id).is_none());
    forget(&dispatcher, "saved");
    assert_eq!(error(&dispatcher, &id).unwrap(), "CONFLICT");

    // The capture thread can still be deleting when an export opens.
    let work = Arc::clone(&dispatcher.work);
    let deletion = work.record_deletion();
    let id = open(&mut dispatcher);
    drop(deletion);
    assert_eq!(error(&dispatcher, &id).unwrap(), "CONFLICT");

    let id = open(&mut dispatcher);
    let (mut admin, _) = hello(
        &mut dispatcher,
        json!({"protocolVersion":1,"connectionKind":"global-admin","client":{"kind":"cli"}}),
    );
    let preview = dispatcher.call(
        &mut admin,
        "admin.scope.delete.preview",
        json!({"scopeId":scope}),
    );
    dispatcher.call(&mut admin, "admin.scope.delete", deletion_input(&preview));
    assert_eq!(error(&dispatcher, &id).unwrap(), "CONFLICT");
}

#[test]
fn forgotten_turn_skips_late_input_and_signals_deletion_without_queueing_a_stop() {
    let (_home, paths) = home();
    let (dispatcher, scope, store) = archive_store(&paths);
    let unrelated = queue_capture(
        &store,
        &paths,
        "archive",
        "session",
        "other",
        user("keep this"),
    );
    deliver_capture(&dispatcher, &store, &unrelated, true).unwrap();
    let saved = memories(&dispatcher, scope);
    let request = queue_capture(
        &store,
        &paths,
        "archive",
        "session",
        "forget",
        user("remove this"),
    );
    deliver_capture(&dispatcher, &store, &request, true).unwrap();
    let admit = |body| admit_capture(&store, &paths, "archive", "session", "forget", body);
    for body in [
        Content::ForgetTurn,
        user("later input"),
        Content::Assistant {
            content: "later answer".into(),
        },
    ] {
        let outcome = admit(body);
        assert!(outcome.get("captureId").is_none());
        assert!(!store.has_pending().unwrap());
    }
    assert_eq!(memories(&dispatcher, scope).len(), 2);
    expire_now(&store, &dispatcher);
    assert_eq!(memories(&dispatcher, scope), saved);
    assert_eq!(
        fs::read_dir(capture_receipts(&paths)).unwrap().count(),
        1,
        "only the other turn retains a receipt"
    );
}

#[test]
fn a_prompt_delivered_after_forget_is_never_saved() {
    let (_home, paths) = home();
    let (dispatcher, scope, store) = archive_store(&paths);
    let entry = queue_capture(
        &store,
        &paths,
        "archive",
        "session",
        "turn",
        user("request"),
    );
    admit_capture(
        &store,
        &paths,
        "archive",
        "session",
        "turn",
        Content::ForgetTurn,
    );

    deliver_capture(&dispatcher, &store, &entry, true).unwrap();
    assert!(memories(&dispatcher, scope).is_empty());

    assert!(expire_now(&store, &dispatcher));
    assert!(memories(&dispatcher, scope).is_empty());

    let assistant = admit_capture(
        &store,
        &paths,
        "archive",
        "session",
        "turn",
        Content::Assistant {
            content: "late answer".into(),
        },
    );
    assert!(assistant.get("captureId").is_none());
    assert!(!store.has_pending().unwrap());
}

#[test]
fn cancelled_capture_recovery_reports_cancellation_and_keeps_the_entry() {
    let (_home, paths) = home();
    let (dispatcher, scope, store) = archive_store(&paths);
    let entry = queue_capture(&store, &paths, "archive", "session", "turn", user("body"));
    let cancel = Cancel::new();
    cancel.cancel();
    let error = capture_queue::lock_for_deletion(
        &dispatcher.work,
        &store,
        dispatcher.core().unwrap(),
        dispatcher.environment_id().unwrap(),
        &cancel,
    )
    .map_err(capture_queue::recovery_error)
    .unwrap_err();
    assert_eq!(error.code, "CANCELLED");
    assert!(store.still_pending(&entry).unwrap());
    assert!(memories(&dispatcher, scope).is_empty());
}

#[test]
fn recovery_checks_each_conversation_head_only_in_its_bound_scope() {
    let (_home, paths) = home();
    let (mut dispatcher, archive, store) = archive_store(&paths);
    let other = create_log(&mut dispatcher, "other");
    let first = queue_capture(&store, &paths, "archive", "a", "first", user("one"));
    admit_capture(&store, &paths, "archive", "a", "next", user("two"));
    let second = admit_capture(&store, &paths, "archive", "b", "first", user("three"));
    let heads = || {
        store
            .pending_for_recovery()
            .unwrap()
            .entries()
            .map(|entry| entry.unwrap().id.to_string())
            .collect::<BTreeSet<_>>()
    };
    let expected = BTreeSet::from([
        first.id.to_string(),
        second["captureId"].as_str().unwrap().into(),
    ]);
    assert_eq!(heads(), expected);

    let conversation = imports::conversation(&first.prepared.identity).unwrap();
    let chunk = &first.prepared.body.chunks[0];
    let mut input = saved_input(
        dispatcher.environment_id().unwrap(),
        other,
        "unrelated".into(),
    );
    input.dedupe_key = Some(
        format!(
            "memnive-capture:{conversation}:{}:{}",
            chunk.event, chunk.index
        )
        .into_bytes(),
    );
    dispatcher
        .core()
        .unwrap()
        .save(&input, &Cancel::new())
        .unwrap();
    let mut admin = cli(&mut dispatcher, "global-admin");
    let scope = archive.to_string();
    let result = dispatcher.call(
        &mut admin,
        "admin.data.purge",
        json!({"scopeId":scope,"confirmedScopeId":scope,"dryRun":false}),
    );
    assert_eq!(result["recordCount"], 0);
    assert_eq!(heads(), expected);
    assert_eq!(memories(&dispatcher, other).len(), 1);
}

#[test]
fn capture_delivery_rechecks_destination_and_policy_omits_knowledge_scopes() {
    let (_home, paths) = home();
    let mut dispatcher = open_with_global(&paths);
    let archive = create_log(&mut dispatcher, "archive");
    let store = Store::for_home(&paths.home).unwrap();
    let entry = queue_capture(
        &store,
        &paths,
        "archive",
        "session",
        "turn",
        user("raw text"),
    );
    let mut admin = cli(&mut dispatcher, "global-admin");
    let preview = dispatcher.call(
        &mut admin,
        "admin.scope.delete.preview",
        json!({"scopeId":archive.to_string()}),
    );
    dispatcher.call(&mut admin, "admin.scope.delete", deletion_input(&preview));
    let replacement = project(&mut dispatcher, &mut admin, "archive");
    let policy: Value =
        serde_json::from_slice(&fs::read(paths.root.join("capture/policy.json")).unwrap()).unwrap();
    assert_eq!(policy["payload"]["scopes"], json!([]));
    deliver_capture(&dispatcher, &store, &entry, true).unwrap();
    assert!(!store.has_pending().unwrap());
    assert!(memories(&dispatcher, replacement.parse().unwrap()).is_empty());
    assert!(memories(&dispatcher, global(&dispatcher)).is_empty());
}

#[test]
fn forgetting_a_turn_after_a_nonempty_stop_removes_both_memories() {
    let (_home, paths) = home();
    let (dispatcher, scope, store) = archive_store(&paths);
    for body in [
        user("question"),
        Content::Assistant {
            content: "answer".into(),
        },
    ] {
        let entry = queue_capture(
            &store,
            &paths,
            "archive",
            "conversation",
            "turn-with-stop",
            body,
        );
        deliver_capture(&dispatcher, &store, &entry, true).unwrap();
    }
    assert!(!store.has_pending().unwrap());
    assert_eq!(memories(&dispatcher, scope).len(), 2);
    admit_capture(
        &store,
        &paths,
        "archive",
        "conversation",
        "turn-with-stop",
        Content::ForgetTurn,
    );
    expire_now(&store, &dispatcher);
    assert!(memories(&dispatcher, scope).is_empty());
}

#[test]
fn forgotten_turn_without_stop_expires_after_one_hour_and_suppresses_late_stop() {
    let (_home, paths) = home();
    let (dispatcher, scope, store) = archive_store(&paths);
    let user = queue_capture(
        &store,
        &paths,
        "archive",
        "session",
        "turn",
        user("request"),
    );
    deliver_capture(&dispatcher, &store, &user, true).unwrap();
    let before = chrono::Utc::now().timestamp_millis();
    let admit = |body| admit_capture(&store, &paths, "archive", "session", "turn", body);
    admit(Content::ForgetTurn);
    let after = chrono::Utc::now().timestamp_millis();
    assert!(!store.has_pending().unwrap());
    let reopened = Store::for_home(&paths.home).unwrap();
    let expire = |now| {
        capture_queue::expire_forgotten_turns(
            &dispatcher.work,
            &reopened,
            dispatcher.core().unwrap(),
            dispatcher.environment_id().unwrap(),
            &Cancel::new(),
            now,
        )
        .unwrap()
    };
    let hour = 60 * 60 * 1000;
    assert!(expire(before + hour - 1));
    assert!(memories(&dispatcher, scope).is_empty());
    assert!(!expire(after + hour + 1));
    assert!(memories(&dispatcher, scope).is_empty());
    assert_eq!(fs::read_dir(capture_receipts(&paths)).unwrap().count(), 0);
    for _ in 0..2 {
        let result = admit(Content::Assistant {
            content: "late answer".into(),
        });
        assert!(result.get("captureId").is_none());
        assert_eq!(result["forgotten"], true);
        assert!(!store.has_pending().unwrap());
    }
    assert!(!expire(after + hour + 2));
    store.cleanup_old_turns(after + 25 * hour).unwrap();
    assert_eq!(
        fs::read_dir(paths.root.join("capture/forget"))
            .unwrap()
            .count(),
        0
    );
}

#[test]
fn stopped_forgotten_turn_suppresses_repeated_stops_until_retention() {
    let (_home, paths) = home();
    let (dispatcher, scope, store) = archive_store(&paths);
    let request = queue_capture(
        &store,
        &paths,
        "archive",
        "session",
        "turn",
        user("request"),
    );
    deliver_capture(&dispatcher, &store, &request, true).unwrap();
    assert_eq!(memories(&dispatcher, scope).len(), 1);

    let admit = |body| admit_capture(&store, &paths, "archive", "session", "turn", body);
    admit(Content::ForgetTurn);
    for _ in 0..3 {
        let stop = admit(Content::Assistant {
            content: "late answer".into(),
        });
        assert!(stop.get("captureId").is_none());
        assert_eq!(stop["forgotten"], true);
        assert!(!store.has_pending().unwrap());
        assert!(!expire_now(&store, &dispatcher));
        assert!(memories(&dispatcher, scope).is_empty());
    }

    let late_user = admit(user("late request"));
    assert!(late_user.get("captureId").is_none());
    assert_eq!(late_user["forgotten"], true);
    assert!(!store.has_pending().unwrap());
    assert!(!expire_now(&store, &dispatcher));

    let now = chrono::Utc::now().timestamp_millis();
    let forget_dir = paths.root.join("capture/forget");
    store.cleanup_old_turns(now).unwrap();
    assert_eq!(fs::read_dir(&forget_dir).unwrap().count(), 1);

    let next_stop = admit(Content::Assistant {
        content: "another late answer".into(),
    });
    assert!(next_stop.get("captureId").is_none());
    assert_eq!(next_stop["forgotten"], true);
    assert!(!store.has_pending().unwrap());
    assert!(!expire_now(&store, &dispatcher));

    store.cleanup_old_turns(now + 25 * 60 * 60 * 1000).unwrap();
    assert_eq!(fs::read_dir(&forget_dir).unwrap().count(), 0);
}

#[test]
fn empty_stop_keeps_its_speaker_and_clears_the_turn_receipt() {
    let (_home, paths) = home();
    let (dispatcher, _, store) = archive_store(&paths);
    let stop = queue_capture(
        &store,
        &paths,
        "archive",
        "conversation",
        "empty-stop",
        Content::Assistant {
            content: String::new(),
        },
    );
    assert_eq!(stop.prepared.body.speaker, "assistant");
    assert!(stop.prepared.body.chunks.is_empty());

    deliver_capture(&dispatcher, &store, &stop, true).unwrap();
    assert_eq!(fs::read_dir(capture_receipts(&paths)).unwrap().count(), 0);
    assert!(!store.has_pending().unwrap());
}

#[test]
fn local_save_keeps_distinct_events_turns_and_scopes() {
    let (_home, paths) = home();
    let (mut dispatcher, archive, store) = archive_store(&paths);
    let other = create_log(&mut dispatcher, "other");
    let answer = |text: &str| Content::Assistant {
        content: text.into(),
    };
    for (scope, turn, body) in [
        ("archive", "one", user("echo")),
        ("archive", "one", answer("echo")),
        ("archive", "one", answer("continued")),
        ("archive", "two", answer("echo")),
        ("other", "one", answer("echo")),
    ] {
        let entry = queue_capture(&store, &paths, scope, "conversation", turn, body);
        deliver_capture(&dispatcher, &store, &entry, true).unwrap();
    }
    let mut bodies: Vec<_> = memories(&dispatcher, archive)
        .into_iter()
        .map(|m| m.body)
        .collect();
    bodies.sort();
    assert_eq!(bodies, ["continued", "echo", "echo", "echo"]);
    let saved = memories(&dispatcher, other);
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].body, "echo");
}

#[test]
fn local_save_forget_marker_does_not_inherit_completed_entries() {
    let (_home, paths) = home();
    let (dispatcher, scope, store) = archive_store(&paths);
    let enqueue = |turn, body| admit_capture(&store, &paths, "archive", "session", turn, body);
    let deliver = || {
        let entry = store.next(&mut None).unwrap().unwrap();
        deliver_capture(&dispatcher, &store, &entry, true).unwrap();
    };
    enqueue("one", user("question"));
    deliver();
    // Keep the duplicate behind another turn during recovery of the marked turn.
    enqueue("two", user("keep"));
    enqueue("one", user("question"));
    enqueue("one", Content::ForgetTurn);
    expire_now(&store, &dispatcher);
    assert!(memories(&dispatcher, scope).is_empty());
    deliver();
    let kept = memories(&dispatcher, scope);
    assert_eq!(kept[0].body, "keep");
    deliver();
    assert_eq!(memories(&dispatcher, scope).len(), 1);
    assert!(!store.has_pending().unwrap());
    expire_now(&store, &dispatcher);
    assert_eq!(memories(&dispatcher, scope), kept);
}

#[test]
fn forgotten_stop_clears_the_turns_inputs_in_each_original_scope() {
    let (_home, paths) = home();
    let mut dispatcher = open(&paths);
    let archive = create_log(&mut dispatcher, "archive");
    let work = create_log(&mut dispatcher, "work");
    let store = Store::for_home(&paths.home).unwrap();
    for (name, id) in [("work", work), ("archive", archive)] {
        let entry = queue_capture(&store, &paths, name, "conversation", "turn", user(name));
        deliver_capture(&dispatcher, &store, &entry, true).unwrap();
        assert_eq!(memories(&dispatcher, id).len(), 1);
    }
    admit_capture(
        &store,
        &paths,
        "archive",
        "conversation",
        "turn",
        Content::ForgetTurn,
    );
    assert_eq!(memories(&dispatcher, work).len(), 1);
    assert_eq!(memories(&dispatcher, archive).len(), 1);
    admit_capture(
        &store,
        &paths,
        "work",
        "conversation",
        "turn",
        Content::Assistant {
            content: "answer".into(),
        },
    );
    assert!(!store.has_pending().unwrap());
    expire_now(&store, &dispatcher);
    assert!(memories(&dispatcher, work).is_empty());
    assert!(memories(&dispatcher, archive).is_empty());
}

#[test]
fn forget_recovers_an_input_saved_before_its_receipt_was_written() {
    check_interrupted_save(true);
}

#[test]
fn marked_retry_recovers_the_saved_input_before_the_first_sweep() {
    check_interrupted_save(false);
}

fn check_interrupted_save(sweep_first: bool) {
    use crate::host::Host;

    for host in [Host::Codex, Host::ClaudeCode, Host::Agy] {
        let (_home, paths) = home();
        let (dispatcher, scope, store) = archive_store(&paths);
        let store = store.with_lock_timeout(Duration::from_millis(50));
        let grant = MemoryAccess {
            read_scopes: vec!["archive".into()],
            capture_scope: Some("archive".into()),
            ..MemoryAccess::default()
        };
        DirectoryStore::for_home(&paths.home)
            .unwrap()
            .upsert(None, &paths.home, true, &grant)
            .unwrap();
        config::select_persona(&paths, Some("mira"));
        let admit = |body| {
            store
                .enqueue(
                    host.permission_source(),
                    &json!({"memoryAccess":grant}),
                    &Record {
                        source: host.source().into(),
                        directory: paths.home.to_str().unwrap().into(),
                        session: "conversation".into(),
                        turn: "turn".into(),
                        body,
                    },
                )
                .unwrap()
        };
        let queued = admit(user("request"));
        let entry = store.next(&mut None).unwrap().unwrap();
        assert_eq!(queued["captureId"], entry.id.to_string());
        // A bound turn needs no producer lock before saving. Holding it blocks
        // the receipt write after the DB write has succeeded.
        assert!(store.turn_receipt(&entry.prepared).unwrap().persona_bound);
        let lock = store.lock().unwrap();
        assert_eq!(
            deliver_capture(&dispatcher, &store, &entry, true)
                .unwrap_err()
                .to_string(),
            "CAPTURE_QUEUE_BUSY"
        );
        drop(lock);
        let saved = memories(&dispatcher, scope);
        assert_eq!(saved.len(), 1);
        assert!(
            store
                .turn_receipt(&entry.prepared)
                .unwrap()
                .inputs
                .is_empty()
        );
        // Forget and Stop arrive before retry recovers the deduplicated ID.
        admit(Content::ForgetTurn);
        admit(Content::Assistant {
            content: "private answer".into(),
        });
        let sweep = || expire_now(&store, &dispatcher);
        if sweep_first {
            sweep();
        }
        let retry = store.next(&mut None).unwrap().unwrap();
        assert_eq!(retry.id, entry.id);
        deliver_capture(&dispatcher, &store, &retry, true).unwrap();
        assert_eq!(memories(&dispatcher, scope), saved);
        assert!(!store.has_pending().unwrap());
        sweep();
        assert!(memories(&dispatcher, scope).is_empty());
        assert_eq!(fs::read_dir(capture_receipts(&paths)).unwrap().count(), 0);
    }
}

fn history_scan(dispatcher: &mut CoreDispatcher<'_>, admin: &mut Session, input: Value) -> Value {
    call(dispatcher, admin, "admin.history.scan", input)
}

fn history_import(dispatcher: &mut CoreDispatcher<'_>, admin: &mut Session, input: Value) -> Value {
    call(dispatcher, admin, "admin.history.import", input)
}

#[test]
fn codex_history_scans_and_imports_with_redaction_and_deduplication() {
    let (_home, paths) = home();
    let root = paths.home.join("history");
    fs::create_dir(&root).unwrap();
    let observed = "2000-01-01t01:00:00.123456789+01:00";
    let secret = "sk-synthetic-credential-only-fixture";
    let rows = [
        json!({"type":"session_meta","payload":{"id":"fixture","cwd":"/synthetic/work","timestamp":observed,"source":"cli","originator":"codex-tui"}}),
        json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"turn"}}),
        json!({"type":"event_msg","timestamp":observed,"payload":{"type":"user_message","message":format!("first\0 {secret}")}}),
        json!({"type":"turn_context","payload":{"cwd":"/synthetic/other"}}),
        json!({"type":"event_msg","timestamp":observed,"payload":{"type":"agent_message","phase":"final_answer","message":"second"}}),
        json!({"type":"event_msg","timestamp":observed,"payload":{"type":"task_complete","turn_id":"turn"}}),
    ];
    let mut file = fs::File::create(root.join("fixture.jsonl")).unwrap();
    for row in rows {
        writeln!(file, "{row}").unwrap();
    }
    let mut dispatcher = open_with_global(&paths);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let scope = create_log(&mut dispatcher, "archive");
    let scan = history_scan(
        &mut dispatcher,
        &mut admin,
        json!({"version":3,"sources":["codex"],"roots":{"codex":root}}),
    );
    let groups = scan["rows"][0]["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 1, "{scan}");
    assert_eq!(groups[0]["sessions"], 1);
    assert!(memories(&dispatcher, scope).is_empty());
    let key = groups[0]["key"].as_str().unwrap();
    let mut params = json!({"version":3,"sources":["codex"],"roots":{"codex":root},"expectedConfigRevision":scan["configRevision"],"mappings":{(key):scope.to_string()}});
    let mut knowledge = params.clone();
    knowledge["mappings"][key] = json!(global(&dispatcher).to_string());
    let rejected = send(
        &mut dispatcher,
        &mut admin,
        "admin.history.import",
        knowledge,
    );
    assert_error("INVALID_ARGUMENT", &rejected);
    assert_eq!(rejected["error"]["data"]["reason"], "SCOPE_ROLE_MISMATCH");
    let stale = params.clone();
    call(
        &mut dispatcher,
        &mut admin,
        "admin.scope.update",
        json!({"scopeId":scope.to_string(),"allowEmbedding":true}),
    );
    assert_error(
        "CONFLICT",
        &send(&mut dispatcher, &mut admin, "admin.history.import", stale),
    );
    let fresh = history_scan(
        &mut dispatcher,
        &mut admin,
        json!({"version":3,"sources":["codex"],"roots":{"codex":root}}),
    );
    params["expectedConfigRevision"] = fresh["configRevision"].clone();
    let mut invalid = params.clone();
    invalid["mappings"][key] = json!(Uuid::new_v4());
    assert_error(
        "NOT_FOUND",
        &send(&mut dispatcher, &mut admin, "admin.history.import", invalid),
    );
    assert!(memories(&dispatcher, scope).is_empty());
    assert_eq!(
        history_import(&mut dispatcher, &mut admin, params.clone())["scopes"][0],
        json!({"scopeId":scope.to_string(),"saved":2,"duplicates":0,"invalid":0,"conflicts":0})
    );
    assert_eq!(
        history_import(&mut dispatcher, &mut admin, params)["scopes"][0]["duplicates"],
        2
    );
    let saved = memories(&dispatcher, scope);
    assert_eq!(saved.len(), 2);
    assert!(saved[0].body.contains("first� "));
    assert_eq!(saved[0].attributes.occurred_at, Some(946_684_800_123));
    assert!(saved[0].body.contains("[REDACTED:"));
    assert!(!saved[0].body.contains(secret));
    assert!(saved[0].attributes.conversation_id.is_some());
    assert_eq!(
        saved[0].attributes.conversation_id,
        saved[1].attributes.conversation_id
    );
}

fn history_file(root: &Path, id: &str, cwd: &Path, times: &[&str]) {
    let mut file = fs::File::create(root.join(format!("{id}.jsonl"))).unwrap();
    let timestamp = times.first().copied().unwrap_or("2000-01-01T00:00:00Z");
    let meta = json!({"type":"session_meta","payload":{"id":id,"cwd":cwd,"timestamp":timestamp,"source":"cli","originator":"codex-tui"}});
    writeln!(file, "{meta}").unwrap();
    for (index, time) in times.iter().enumerate() {
        let turn = index.to_string();
        for row in [
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":turn}}),
            json!({"type":"event_msg","timestamp":time,"payload":{"type":"user_message","message":format!("message {index}")}}),
            json!({"type":"event_msg","timestamp":time,"payload":{"type":"task_complete","turn_id":turn}}),
        ] {
            writeln!(file, "{row}").unwrap();
        }
    }
}

#[test]
fn history_at_ten_is_excluded_only_for_the_child_that_inherited_capture_at_nine() {
    use crate::platform::{
        capture_since::{CaptureAgent, CaptureUpdate},
        directories::{CodexDirectoryStore, match_key},
    };
    let (_home, paths) = home();
    let root = paths.home.join("history");
    let parent = paths.home.join("work");
    let inherited = parent.join("inherited");
    let disabled = parent.join("disabled");
    fs::create_dir(&root).unwrap();
    fs::create_dir_all(&inherited).unwrap();
    fs::create_dir_all(&disabled).unwrap();
    let inventory = CodexDirectoryStore::for_home(&paths.home).unwrap();
    inventory.record(&disabled).unwrap();
    for (directory, at) in [(&parent, "09"), (&inherited, "11"), (&disabled, "11")] {
        let update = CaptureUpdate::prepare(
            &paths.home,
            &[CaptureAgent::Codex],
            &match_key(directory).unwrap(),
        )
        .unwrap();
        inventory.record(directory).unwrap();
        update
            .record(Some(format!("2000-01-01T{at}:00:00Z").parse().unwrap()))
            .unwrap();
    }
    history_file(&root, "a", &inherited, &["2000-01-01T10:00:00Z"]);
    history_file(&root, "b", &disabled, &["2000-01-01T10:00:00Z"]);
    let mut dispatcher = open(&paths);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let scope = create_log(&mut dispatcher, "archive");
    let scan = history_scan(
        &mut dispatcher,
        &mut admin,
        json!({"version":3,"sources":["codex"],"roots":{"codex":root}}),
    );
    assert_eq!(
        scan["sources"][0]["issues"],
        json!({"AFTER_CAPTURE_START":1})
    );
    let rows = scan["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["directory"], match_key(&disabled).unwrap());
    let group = &rows[0]["groups"][0];
    assert_eq!(group["sessions"], 1);
    let key = group["key"].as_str().unwrap();
    let result = history_import(
        &mut dispatcher,
        &mut admin,
        json!({"version":3,"sources":["codex"],"roots":{"codex":root},"expectedConfigRevision":scan["configRevision"],"mappings":{(key):scope.to_string()}}),
    );
    assert_eq!(result["sources"][0]["issues"], json!({}));
    assert_eq!(result["scopes"][0]["saved"], 1);
    assert_eq!(memories(&dispatcher, scope).len(), 1);
}

#[test]
fn history_directory_limits_rows_and_saves_after_deletion() {
    use crate::platform::directories::directory_key;
    let (_home, paths) = home();
    let root = paths.home.join("history");
    let parent = paths.home.join("work");
    let child = parent.join("configured");
    let inherited = parent.join("inherited");
    fs::create_dir(&root).unwrap();
    fs::create_dir_all(&child).unwrap();
    let inventory = CodexDirectoryStore::for_home(&paths.home).unwrap();
    inventory.record(&parent).unwrap();
    inventory.record(&child).unwrap();
    fs::remove_dir_all(&parent).unwrap();
    for (id, cwd) in [
        ("parent", parent.clone()),
        ("inherits", parent.join("gone/../inherited")),
        ("child", child.clone()),
        ("descendant", child.join("nested")),
        ("outside", paths.home.join("work-other")),
    ] {
        history_file(&root, id, &cwd, &["2000-01-01T00:00:00Z"]);
    }
    let mut dispatcher = open(&paths);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let scope = create_log(&mut dispatcher, "archive");
    let mut input = json!({"version":3,"sources":["codex"],"roots":{"codex":root}});
    let all = history_scan(&mut dispatcher, &mut admin, input.clone());
    let all_rows = all["rows"].as_array().unwrap();
    assert_eq!(all_rows.len(), 5);
    input["directory"] = json!(paths.home.join("deleted/../work"));
    let scan = history_scan(&mut dispatcher, &mut admin, input.clone());
    let directories: Vec<_> = scan["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["directory"].as_str().unwrap())
        .collect();
    assert_eq!(
        directories,
        [
            directory_key(&parent).unwrap(),
            directory_key(&inherited).unwrap()
        ]
    );

    let mut mappings = serde_json::Map::new();
    for row in all_rows {
        if row["directory"] != directory_key(&child).unwrap() {
            mappings.insert(
                row["groups"][0]["key"].as_str().unwrap().to_owned(),
                json!(scope.to_string()),
            );
        }
    }
    input["mappings"] = json!(mappings);
    input["expectedConfigRevision"] = scan["configRevision"].clone();
    let result = history_import(&mut dispatcher, &mut admin, input);
    assert_eq!(result["scopes"][0]["saved"], 2);
    assert_eq!(memories(&dispatcher, scope).len(), 2);
}

#[test]
fn corrupt_capture_snapshot_fails_the_source_before_scan_or_import() {
    let (_home, paths) = home();
    let root = paths.home.join("history");
    fs::create_dir(&root).unwrap();
    history_file(&root, "session", &paths.home, &["2000-01-01T10:00:00Z"]);
    let mut dispatcher = open(&paths);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let scope = create_log(&mut dispatcher, "archive");
    let input = json!({"version":3,"sources":["codex"],"roots":{"codex":root}});
    let good = history_scan(&mut dispatcher, &mut admin, input.clone());
    let key = good["rows"][0]["groups"][0]["key"].as_str().unwrap();
    let path = paths.root.join("capture-since.v1.json");
    crate::platform::open_private_file(&path, true)
        .unwrap()
        .write_all(b"{")
        .unwrap();
    let scan = history_scan(&mut dispatcher, &mut admin, input);
    let failed = json!([{"source":"codex","found":false,"issues":{"SETTINGS_UNAVAILABLE":1}}]);
    assert_eq!(scan["sources"], failed);
    assert_eq!(scan["rows"], json!([]));
    let imported = history_import(
        &mut dispatcher,
        &mut admin,
        json!({"version":3,"sources":["codex"],"roots":{"codex":root},"expectedConfigRevision":good["configRevision"],"mappings":{(key):scope.to_string()}}),
    );
    assert_eq!(imported["sources"], failed);
    assert_eq!(imported["scopes"], json!([]));
    assert!(memories(&dispatcher, scope).is_empty());
}

#[test]
fn history_lists_session_headers_and_reads_only_mapped_groups() {
    let (_home, paths) = home();
    let root = paths.home.join("history");
    fs::create_dir(&root).unwrap();
    let lost = paths.home.join("deleted/../old");
    let second = paths.home.join("second");
    fs::create_dir(&second).unwrap();
    let first = "2000-01-01T00:00:00Z";
    let last = "2000-01-01T01:00:01+01:00";
    history_file(&root, "one", &lost, &[last, first]);
    history_file(&root, "two", &second, &[first]);
    history_file(&root, "unselected", &paths.home.join("unselected"), &[]);
    let header = fs::read(root.join("unselected.jsonl")).unwrap();
    // A bad block in the same frame distinguishes a header read from decoder read-ahead.
    let mut archive = vec![0x28, 0xb5, 0x2f, 0xfd, 0, 0];
    for block in [&header[..8], &header[8..]] {
        archive.extend_from_slice(&((block.len() as u32) << 3).to_le_bytes()[..3]);
        archive.extend_from_slice(block);
    }
    archive.extend_from_slice(&[7, 0, 0]);
    fs::write(root.join("unselected.jsonl.zst"), archive).unwrap();
    fs::remove_file(root.join("unselected.jsonl")).unwrap();
    let mut dispatcher = open(&paths);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let global = create_log(&mut dispatcher, "archive").to_string();
    let project = create_log(&mut dispatcher, "project").to_string();
    let request = json!({"version":3,"sources":["codex"],"roots":{"codex":root}});
    let scan = |d: &mut CoreDispatcher<'_>, a: &mut Session| history_scan(d, a, request.clone());
    call(
        &mut dispatcher,
        &mut admin,
        "admin.scope.update",
        json!({"scopeId":project,"allowEmbedding":true}),
    );
    let initial = scan(&mut dispatcher, &mut admin);
    assert_eq!(initial["rows"].as_array().unwrap().len(), 3);
    assert_eq!(initial["rows"][2]["groups"][0]["sessions"], 1);
    assert_eq!(
        initial["sources"],
        json!([{"source":"codex","found":true,"issues":{}}])
    );
    assert!(initial["scopes"].as_array().unwrap().contains(&json!({
        "scopeId":project,"generation":false,"embedding":true
    })));
    let old = &initial["rows"][0];
    assert_eq!(
        old["directory"],
        Path::new(&crate::platform::directories::match_key(&paths.home).unwrap())
            .join("old")
            .to_str()
            .unwrap()
    );
    assert_eq!(old["suggestion"], json!({"reason":"none","scopeId":null}));
    let group = &old["groups"][0];
    assert_eq!(group["sessions"], 1);
    assert_eq!(group["firstAt"], last);
    assert_eq!(group["lastAt"], last);
    let key = group["key"].as_str().unwrap();
    let other = initial["rows"][1]["groups"][0]["key"].as_str().unwrap();
    let mut import = request.clone();
    import["expectedConfigRevision"] = initial["configRevision"].clone();
    import["mappings"] = json!({(key):global,(other):null,("a".repeat(64)):global});
    let result = history_import(&mut dispatcher, &mut admin, import.clone());
    assert_eq!(result["sources"][0]["issues"], json!({}));
    assert_eq!(result["scopes"].as_array().unwrap().len(), 1);
    assert_eq!(result["scopes"][0]["saved"], 2);

    history_file(&root, "three", &paths.home.join("old"), &[first]);
    let partial = scan(&mut dispatcher, &mut admin);
    let range = &partial["rows"][0]["groups"][0];
    assert_eq!(range["sessions"], 2);
    assert_eq!(range["firstAt"], first);
    assert_eq!(range["lastAt"], last);

    history_file(&root, "one", &lost, &[last, first, last]);
    history_file(&root, "unmapped", &paths.home.join("unmapped"), &[first]);
    import["mappings"][other] = json!(project);
    let result = history_import(&mut dispatcher, &mut admin, import);
    assert_eq!(result["sources"][0]["issues"], json!({}));
    let results = result["scopes"].as_array().unwrap();
    for (id, saved, duplicates) in [(&global, 2, 2), (&project, 1, 0)] {
        assert!(results.contains(
            &json!({"scopeId":id,"saved":saved,"duplicates":duplicates,"conflicts":0,"invalid":0})
        ));
    }
    let missing = history_scan(
        &mut dispatcher,
        &mut admin,
        json!({"version":3,"sources":["codex"],"roots":{"codex":root.join("missing")}}),
    );
    assert_eq!(
        missing["sources"],
        json!([{"source":"codex","found":false,"issues":{"SOURCE_MISSING":1}}])
    );
    assert_eq!(missing["rows"], json!([]));
}

#[test]
fn history_import_reports_one_commit_after_purge_or_cancellation_between_files() {
    for cancel in [false, true] {
        let (_home, paths) = home();
        let mut dispatcher = open(&paths);
        let root = paths.home.join("history");
        fs::create_dir(&root).unwrap();
        for id in ["first", "second"] {
            history_file(&root, id, &paths.home, &["2000-01-01T00:00:00Z"]);
        }
        let scope = create_log(&mut dispatcher, "logs");
        let mut admin = cli(&mut dispatcher, "global-admin");
        let mut input = json!({"version":3,"sources":["codex"],"roots":{"codex":root}});
        let scan = history_scan(&mut dispatcher, &mut admin, input.clone());
        let key = scan["rows"][0]["groups"][0]["key"].as_str().unwrap();
        input["mappings"] = json!({(key):scope.to_string()});
        input["expectedConfigRevision"] = scan["configRevision"].clone();
        let plan = dispatcher
            .prepare_history("admin.history.import", &input)
            .unwrap();
        let mut first = true;
        let error = plan
            .run(|request| {
                request.execute(&dispatcher);
                if first {
                    first = false;
                    assert_eq!(memories(&dispatcher, scope).len(), 1);
                    if cancel {
                        dispatcher.cancel.cancel();
                        return Ok(());
                    }
                    dispatcher.call(
                        &mut admin,
                        "admin.data.purge",
                        json!({"scopeId":scope.to_string(),"confirmedScopeId":scope.to_string()}),
                    );
                }
                Ok(())
            })
            .unwrap_err();
        assert_eq!(error.code, if cancel { "CANCELLED" } else { "CONFLICT" });
        assert_eq!(
            *error.values.unwrap(),
            json!({"confirmedRows":1,"confirmedSaved":1})
        );
        assert_eq!(memories(&dispatcher, scope).len(), usize::from(cancel));
    }
}

#[test]
fn history_scan_and_committed_import_survive_a_later_revision_change() {
    let (_home, paths) = home();
    let mut dispatcher = open(&paths);
    let root = paths.home.join("history");
    fs::create_dir(&root).unwrap();
    history_file(&root, "session", &paths.home, &["2000-01-01T00:00:00Z"]);
    let scope = create_log(&mut dispatcher, "logs");
    let mut admin = cli(&mut dispatcher, "global-admin");
    let mut input = json!({"version":3,"sources":["codex"],"roots":{"codex":root}});
    let scan = history_scan(&mut dispatcher, &mut admin, input.clone());
    let pending_scan = dispatcher
        .prepare_history("admin.history.scan", &input)
        .unwrap();
    let key = scan["rows"][0]["groups"][0]["key"].as_str().unwrap();
    input["mappings"] = json!({(key):scope.to_string()});
    input["expectedConfigRevision"] = scan["configRevision"].clone();
    let plan = dispatcher
        .prepare_history("admin.history.import", &input)
        .unwrap();
    let result = plan
        .run(|request| {
            request.execute(&dispatcher);
            let mut config = dispatcher.config()?;
            dispatcher.prepare_config(&mut config)?.commit().unwrap();
            Ok(())
        })
        .unwrap();
    assert_eq!(result["scopes"][0]["saved"], 1);
    assert_eq!(memories(&dispatcher, scope).len(), 1);
    let reviewed = pending_scan
        .run(|request| {
            request.execute(&dispatcher);
            Ok(())
        })
        .unwrap();
    assert_eq!(reviewed["configRevision"], scan["configRevision"]);
    assert_eq!(reviewed["rows"][0]["groups"][0]["sessions"], 1);
}

fn history_runtime(paths: &PlatformPaths) -> (crate::worker::WorkerClient, thread::JoinHandle<()>) {
    start_history_runtime(paths, None, None)
}

fn start_history_runtime(
    paths: &PlatformPaths,
    idle: Option<Duration>,
    database_queue: Option<std::sync::mpsc::Sender<crate::worker::Command>>,
) -> (crate::worker::WorkerClient, thread::JoinHandle<()>) {
    use crate::worker::{WorkerClient, runtime};
    let (sender, receiver) = std::sync::mpsc::channel();
    let client = WorkerClient::new(sender);
    let mut run = client.clone();
    if let Some(sender) = database_queue {
        // Background reads submit DB commands through this clone. Keep normal
        // requests and shutdown on the dispatcher's real command queue.
        run.sender = sender;
    }
    let worker_paths = paths.clone();
    let dispatcher = thread::spawn(move || {
        let mut dispatcher = open(&worker_paths);
        dispatcher.set_client(run.clone());
        runtime::dispatch(&mut dispatcher, &run, &receiver, idle);
    });
    (client, dispatcher)
}

async fn pending_history_database(
    receiver: std::sync::mpsc::Receiver<crate::worker::Command>,
) -> crate::worker::dispatcher::history::DbRequest {
    let request =
        tokio::task::spawn_blocking(move || receiver.recv_timeout(Duration::from_secs(10)))
            .await
            .unwrap()
            .expect("background reader did not submit a DB request");
    let crate::worker::Command::HistoryDatabase(request) = request else {
        panic!("unexpected background command");
    };
    request
}

async fn stop_history_runtime(
    client: &crate::worker::WorkerClient,
    worker: thread::JoinHandle<()>,
) {
    client.stop();
    tokio::task::spawn_blocking(|| worker.join().unwrap())
        .await
        .unwrap();
}

async fn runtime_request(
    connection: &mut crate::worker::WorkerConnection,
    method: &str,
    params: Value,
) -> Value {
    let request_id = Uuid::now_v7();
    let mut frame = request(method, params, request_id);
    frame["id"] = json!(42);
    let response = tokio::time::timeout(Duration::from_secs(10), connection.request(frame))
        .await
        .expect("Worker did not reply")
        .unwrap();
    assert!(!response.closed, "{method}: {response:?}");
    assert_eq!(response.value["jsonrpc"], "2.0");
    assert_eq!(response.value["id"], 42);
    let envelope = &response.value;
    if let Some(error) = envelope.get("error") {
        assert_eq!(error["data"]["requestId"], request_id.to_string());
    } else if method != "system.hello" {
        let result = if method == "dashboard.admin.execute.v1" {
            &envelope["result"]["result"]
        } else {
            &envelope["result"]
        };
        assert_eq!(result["requestId"], request_id.to_string(), "{envelope}");
    }
    response.value
}

async fn history_connection(
    client: &crate::worker::WorkerClient,
    kind: &str,
    client_kind: &str,
) -> crate::worker::WorkerConnection {
    let mut connection = client.connect().await.unwrap();
    let response = runtime_request(
        &mut connection,
        "system.hello",
        json!({"protocolVersion":1,"connectionKind":kind,"client":{"kind":client_kind}}),
    )
    .await;
    assert_eq!(response["result"]["connectionKind"], kind, "{response}");
    connection
}

#[tokio::test]
async fn runtime_history_preserves_cli_and_dashboard_response_envelopes() {
    const ENVELOPE: &str = "dashboard.admin.execute.v1";
    const SCAN: &str = "admin.history.scan";
    const IMPORT: &str = "admin.history.import";
    let (_home, paths) = home();
    let root = paths.home.join(".gemini/antigravity-cli");
    let uri = url::Url::from_file_path(&paths.home).unwrap();
    let log = crate::history::agy_conversation(&root, "conversation", &json!([uri.as_str()]), "");
    crate::history::write_steps(
        &log,
        &[
            crate::history::agy_step(0, "USER_INPUT", "imported turn"),
            crate::history::agy_step(1, "USER_INPUT", "pending turn"),
        ],
    );
    let (client, worker) = history_runtime(&paths);
    let mut cli = history_connection(&client, "global-admin", "cli").await;
    let mut dashboard = history_connection(&client, "global-admin", "dashboard").await;
    let main = runtime_request(&mut cli, "admin.scope.create", json!({"name":"main"})).await;
    let created = runtime_request(
        &mut cli,
        "admin.scope.create",
        json!({"logOf":main["result"]["value"]["scopeId"]}),
    )
    .await;
    let scope = &returned("admin.scope.create", &created)["scopeId"];
    let scan_input = json!({"version":3,"sources":["agy"]});
    let cli_scan = runtime_request(&mut cli, SCAN, scan_input.clone()).await;
    let scan = returned(SCAN, &cli_scan);
    let nested_output = |operation: &str, response: &Value| {
        let envelope = &response["result"];
        assert!(Contract::AdminResponse.valid(envelope), "{response}");
        assert_eq!(envelope["operation"], operation);
        returned(operation, envelope)
    };
    let wrapped_scan = json!({"schemaVersion":1,"operation":SCAN,"input":scan_input});
    let dashboard_scan = runtime_request(&mut dashboard, ENVELOPE, wrapped_scan).await;
    assert_eq!(nested_output(SCAN, &dashboard_scan), scan);
    let key = scan["rows"][0]["groups"][0]["key"].as_str().unwrap();
    let revision = &scan["configRevision"];
    let import = json!({"version":3,"sources":["agy"],"expectedConfigRevision":revision,"mappings":{(key):scope}});
    let wrapped_import = json!({"schemaVersion":1,"operation":IMPORT,"input":import,"expectedConfigRevision":revision});
    let dashboard_import = runtime_request(&mut dashboard, ENVELOPE, wrapped_import).await;
    assert_eq!(
        nested_output(IMPORT, &dashboard_import)["scopes"][0]["saved"],
        1
    );
    let cli_import = runtime_request(&mut cli, IMPORT, import).await;
    assert_eq!(returned(IMPORT, &cli_import)["scopes"][0]["duplicates"], 1);
    stop_history_runtime(&client, worker).await;
}

#[tokio::test]
async fn runtime_history_enforces_session_grants_and_dashboard_envelope_checks() {
    const ENVELOPE: &str = "dashboard.admin.execute.v1";
    let (_home, paths) = home();
    let (client, worker) = history_runtime(&paths);
    let mut cli = history_connection(&client, "global-admin", "cli").await;
    let mut read_cli = history_connection(&client, "system-read", "cli").await;
    let mut dashboard = history_connection(&client, "global-admin", "dashboard").await;
    for operation in ["admin.history.scan", "admin.history.import"] {
        let mut input = json!({"version":3,"sources":["agy"]});
        let mut envelope = json!({"schemaVersion":1,"operation":operation});
        if operation == "admin.history.import" {
            input["mappings"] = json!({});
            input["expectedConfigRevision"] = json!(0);
            envelope["expectedConfigRevision"] = json!(0);
        }
        envelope["input"] = input.clone();
        assert_error(
            "SCOPE_DENIED",
            &runtime_request(&mut dashboard, operation, input.clone()).await,
        );
        assert_error(
            "SCOPE_DENIED",
            &runtime_request(&mut read_cli, operation, input).await,
        );
        assert_error(
            "SCOPE_DENIED",
            &runtime_request(&mut cli, ENVELOPE, envelope).await,
        );
    }
    stop_history_runtime(&client, worker).await;
}

#[tokio::test]
async fn queued_history_can_cancel_while_an_import_holds_the_reader() {
    let (_home, paths) = home();
    let (submitted, queue) = std::sync::mpsc::channel();
    let (client, worker) = start_history_runtime(&paths, None, Some(submitted));
    let mut importer = history_connection(&client, "global-admin", "cli").await;
    let mut scanner = history_connection(&client, "global-admin", "cli").await;
    let mut other = history_connection(&client, "global-admin", "cli").await;
    let import = tokio::spawn(async move {
        runtime_request(
            &mut importer,
            "admin.history.import",
            json!({"version":3,"sources":["agy"],"expectedConfigRevision":0,"mappings":{}}),
        )
        .await
    });
    let database = pending_history_database(queue).await;
    // An empty scan needs no database reply and would finish immediately if allowed to read.
    let scan = request(
        "admin.history.scan",
        json!({"version":3,"sources":["agy"]}),
        Uuid::now_v7(),
    );
    let cancel = Cancel::new();
    let mut queued = Box::pin(scanner.request_with_cancel(scan, cancel.clone()));
    assert!(
        tokio::time::timeout(Duration::from_millis(150), &mut queued)
            .await
            .is_err()
    );
    let integrations = runtime_request(&mut other, "admin.integration.list", json!({})).await;
    assert_eq!(integrations["result"]["ok"], true, "{integrations}");
    cancel.cancel();
    let cancelled = tokio::time::timeout(Duration::from_secs(2), queued)
        .await
        .expect("cancelled scan waited for the active import")
        .unwrap();
    assert_error("CANCELLED", &cancelled.value);
    assert!(!import.is_finished());
    client
        .send(crate::worker::Command::HistoryDatabase(database))
        .unwrap();
    assert_eq!(import.await.unwrap()["result"]["ok"], true);
    let scan = runtime_request(
        &mut scanner,
        "admin.history.scan",
        json!({"version":3,"sources":["agy"]}),
    )
    .await;
    assert_eq!(scan["result"]["ok"], true);
    stop_history_runtime(&client, worker).await;
}

#[tokio::test]
async fn history_runtime_shutdown_joins_a_reader_waiting_for_a_database_reply() {
    use crate::worker::Command;
    for idle in [None, Some(Duration::from_secs(1))] {
        let (_home, paths) = home();
        let (submitted, queue) = std::sync::mpsc::channel();
        let (client, worker) = start_history_runtime(&paths, idle, Some(submitted));
        let owner = history_connection(&client, "global-admin", "cli").await;
        let cancel = Cancel::new();
        let id = Uuid::now_v7();
        let (reply, result) = tokio::sync::oneshot::channel();
        // Retain the reply when the last session closes, independently of the
        // transport's cancellation guard. The shutdown path must stop the reader.
        client
            .send(Command::Request {
                key: owner.key,
                value: request(
                    "admin.history.import",
                    json!({"version":3,"sources":["codex"],"mappings":{},"expectedConfigRevision":0}),
                    id,
                ),
                cancel: cancel.clone(),
                host: None,
                context: Box::default(),
                reply,
                _permit: client.permit().await.unwrap(),
            })
            .unwrap();
        let database = pending_history_database(queue).await;
        assert!(!cancel.is_cancelled());
        drop(owner);
        if idle.is_none() {
            client.stop();
        }
        let stopped = tokio::time::timeout(Duration::from_secs(5), result).await;
        let cancelled = cancel.is_cancelled();
        // Keep the DB sender alive through the timeout. Dropping it earlier would
        // unblock the reader even if the runtime forgot to cancel background work.
        drop(database);
        stop_history_runtime(&client, worker).await;
        let response = stopped
            .expect("reader still waited for DB during shutdown")
            .unwrap()
            .unwrap();
        assert!(cancelled);
        assert_error("CANCELLED", &response.value);
        assert_eq!(response.value["error"]["data"]["requestId"], id.to_string());
    }
}

#[tokio::test]
async fn dashboard_history_delivers_a_database_error_after_preflight() {
    use crate::worker::Command;
    let (_home, paths) = home();
    let (submitted, queue) = std::sync::mpsc::channel();
    let (client, worker) = start_history_runtime(&paths, None, Some(submitted));
    let mut dashboard = history_connection(&client, "global-admin", "dashboard").await;
    let mut admin = history_connection(&client, "global-admin", "cli").await;
    let id = Uuid::now_v7();
    let mut envelope = request(
        "dashboard.admin.execute.v1",
        json!({
            "schemaVersion":1,"operation":"admin.history.import","expectedConfigRevision":0,
            "input":{"version":3,"sources":["agy"],"mappings":{},"expectedConfigRevision":0}
        }),
        id,
    );
    envelope["id"] = json!(917);
    let mut pending = Box::pin(dashboard.request(envelope));
    let database = tokio::select! {
        reply = &mut pending => panic!("import replied before its save: {reply:?}"),
        request = pending_history_database(queue) => request,
    };
    let main = runtime_request(&mut admin, "admin.scope.create", json!({"name":"main"})).await;
    let created = runtime_request(
        &mut admin,
        "admin.scope.create",
        json!({"logOf":main["result"]["value"]["scopeId"]}),
    )
    .await;
    assert_eq!(created["result"]["ok"], true);
    client.send(Command::HistoryDatabase(database)).unwrap();
    let response = tokio::time::timeout(Duration::from_secs(5), pending).await;
    stop_history_runtime(&client, worker).await;
    let response = response.expect("deferred error was not delivered").unwrap();
    assert!(!response.closed);
    assert_error("CONFLICT", &response.value);
    assert_eq!(response.value["id"], 917);
    assert_eq!(response.value["error"]["data"]["requestId"], id.to_string());
}

#[tokio::test]
async fn a_pending_history_read_allows_another_connection_to_get_config() {
    use crate::platform::capture_since::{CaptureAgent, CaptureUpdate};

    let (_home, paths) = home();
    let (client, dispatcher) = history_runtime(&paths);
    let mut owner = history_connection(&client, "global-admin", "cli").await;
    let mut other = history_connection(&client, "global-admin", "cli").await;

    // Hold the snapshot lock so the reader cannot finish before the second
    // request arrives. Polling once enqueues the scan before the config read.
    let snapshot = CaptureUpdate::prepare(
        &paths.home,
        &[CaptureAgent::Codex],
        &crate::platform::directories::match_key(&paths.home).unwrap(),
    )
    .unwrap();
    let scan = request(
        "admin.history.scan",
        json!({"version":3,"sources":["codex"],"roots":{"codex":paths.home.join("sessions")}}),
        Uuid::now_v7(),
    );
    let mut pending = Box::pin(owner.request(scan));
    tokio::select! {
        biased;
        reply = &mut pending => panic!("scan completed before snapshot was available: {reply:?}"),
        () = std::future::ready(()) => {}
    }
    let config = request(
        "admin.config.get",
        json!({"key":"revision"}),
        Uuid::now_v7(),
    );
    let response = tokio::time::timeout(Duration::from_secs(2), other.request(config)).await;
    drop(pending);
    drop(snapshot);
    stop_history_runtime(&client, dispatcher).await;
    let value = response
        .expect("history reader blocked the dispatcher")
        .unwrap()
        .value;
    assert_eq!(value["result"]["ok"], true, "{value}");
}

#[test]
fn history_scan_propagates_request_cancellation_during_the_read() {
    let (_home, paths) = home();
    let root = paths.home.join("history");
    let directory = paths.home.join("project");
    fs::create_dir(&root).unwrap();
    fs::create_dir_all(directory.join(".codex")).unwrap();
    fs::write(directory.join(".codex/config.toml"), "").unwrap();
    history_file(&root, "session", &directory, &["2000-01-01T00:00:00Z"]);
    let mut dispatcher = open(&paths);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let request_cancel = Cancel::new();
    dispatcher.begin_request(request_cancel.clone(), None);
    let response = send_with_settings(
        &mut dispatcher,
        &mut admin,
        "admin.history.scan",
        json!({"version":3,"sources":["codex"],"roots":{"codex":root}}),
        Some(Box::new(move |_, _| {
            // The transport raises this same request flag when its peer disconnects.
            request_cancel.cancel();
            Ok(crate::directory_settings::EffectiveSettings::Missing)
        })),
    );
    assert_error("CANCELLED", &response);
}

#[test]
fn history_ignores_user_config_and_ancestors_above_the_selected_home() {
    let host = tempfile::tempdir().unwrap();
    let home = host.path().join("isolated");
    let project = home.join("project");
    let root = home.join("history");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir(&root).unwrap();
    let paths = PlatformPaths::for_home(&home).unwrap();
    MemoryKeyStore::for_home(&home)
        .unwrap()
        .ensure_base_keys()
        .unwrap();
    let mut dispatcher = open(&paths);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let user = home.join("profile");
    let custom = home.join("custom");
    dispatcher.test_environment = Some(vec![
        ("HOME".into(), user.clone().into_os_string()),
        ("USERPROFILE".into(), user.clone().into_os_string()),
        ("CODEX_HOME".into(), custom.join(".codex").into_os_string()),
    ]);
    history_file(&root, "one", &project, &["2000-01-01T00:00:00Z"]);
    for (id, dir) in [("profile", &user), ("custom", &custom)] {
        fs::create_dir_all(dir.join(".codex")).unwrap();
        fs::write(dir.join(".codex").join("config.toml"), "").unwrap();
        history_file(&root, id, dir, &["2000-01-01T00:00:00Z"]);
    }
    for dir in [host.path(), &home] {
        fs::create_dir(dir.join(".codex")).unwrap();
        fs::write(dir.join(".codex").join("config.toml"), "").unwrap();
        let response = send_with_settings(
            &mut dispatcher,
            &mut admin,
            "admin.history.scan",
            json!({"version":3,"sources":["codex"],"roots":{"codex":root}}),
            Some(Box::new(|_, _| Err(std::io::ErrorKind::TimedOut.into()))),
        );
        let scan = returned("admin.history.scan", &response);
        assert_eq!(scan["rows"].as_array().unwrap().len(), 3);
        assert_eq!(scan["sources"][0]["issues"], json!({}));
    }
}

#[test]
fn history_scan_respects_codex_init_and_uninit_at_home() {
    use crate::platform::directories::CodexDirectoryStore;
    let (_home, paths) = home();
    let root = paths.home.join("history");
    fs::create_dir(&root).unwrap();
    fs::create_dir(paths.home.join(".codex")).unwrap();
    history_file(&root, "home", &paths.home, &["2000-01-01T00:00:00Z"]);
    let mut dispatcher = open(&paths);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let log = named_log(&mut dispatcher, &mut admin, "archive", &[&paths.home]);
    let store = CodexDirectoryStore::for_home(&paths.home).unwrap();
    let method = "admin.history.scan";
    for (enabled, expected) in [
        (true, json!({"reason":"init","scopeId":log["scopeId"]})),
        (false, json!({"reason":"disabled","scopeId":null})),
    ] {
        store.record(&paths.home).unwrap();
        fs::write(
            paths.home.join(".codex/config.toml"),
            format!(
                r#"[mcp_servers.memnive]
command = "memnive"
enabled = {enabled}
args = ["serve", "--read-scopes", "archive", "--capture-scope", "archive"]
"#
            ),
        )
        .unwrap();
        let response = send_with_settings(
            &mut dispatcher,
            &mut admin,
            method,
            json!({"version":3,"sources":["codex"],"roots":{"codex":root}}),
            Some(Box::new(|path, _| {
                crate::directory_settings::read_project(path)
            })),
        );
        let scan = returned(method, &response);
        assert_eq!(scan["rows"][0]["suggestion"], expected, "{scan}");
    }
}

#[test]
fn history_suggestions_use_effective_codex_settings_then_unique_project_ancestors() {
    let (_home, paths) = home();
    let root = paths.home.join("history");
    let parent = paths.home.join("work");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(parent.join(".codex")).unwrap();
    fs::write(parent.join(".codex/config.toml"), "").unwrap();
    let mut dispatcher = open(&paths);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let global = create_log(&mut dispatcher, "archive").to_string();
    let scoped = named_log(&mut dispatcher, &mut admin, "work", &[&parent]);
    let mut expected = std::collections::BTreeMap::new();
    for (name, scope, reason) in [
        ("init", Some(global.as_str()), "init"),
        ("disabled", None, "disabled"),
        ("project", scoped["scopeId"].as_str(), "projectPath"),
        ("missing", scoped["scopeId"].as_str(), "projectPath"),
        ("unavailable", None, "none"),
        ("ambiguous", None, "none"),
        ("no-default", None, "none"),
    ] {
        let path = parent.join(name);
        if name != "missing" {
            fs::create_dir(&path).unwrap();
        }
        history_file(&root, name, &path, &["2000-01-01T00:00:00Z"]);
        if name == "ambiguous" {
            named_log(&mut dispatcher, &mut admin, "ambiguous", &[&path]);
        }
        expected.insert(name, json!({"scopeId":scope,"reason":reason}));
    }
    history_file(
        &root,
        "again",
        &parent.join("unavailable"),
        &["2000-01-01T00:00:00Z"],
    );
    let (record, calls) = std::sync::mpsc::channel();
    let dispatch_thread = thread::current().id();
    let read_settings = move |path: &Path, timeout: Duration| {
        assert_ne!(thread::current().id(), dispatch_thread);
        assert!(timeout <= Duration::from_millis(1800));
        let name = path.file_name().unwrap().to_str().unwrap();
        record.send(name.to_owned()).unwrap();
        let config = match name {
            "unavailable" => return Err(io::ErrorKind::TimedOut.into()),
            "init" => json!({"mcp_servers":{"memnive":{"command":"memnive",
                "args":["serve","--read-scopes","archive","--capture-scope","archive"]}}}),
            "no-default" => {
                json!({"mcp_servers":{"memnive":{"command":"memnive","args":["serve"]}}})
            }
            "disabled" => json!({"mcp_servers":{"memnive":{"enabled":false}}}),
            "project" | "ambiguous" => json!({}),
            _ => panic!("unexpected settings lookup {name}"),
        };
        crate::directory_settings::parse_effective(&json!({"config":config}), &Default::default())
    };
    let method = "admin.history.scan";
    let response = send_with_settings(
        &mut dispatcher,
        &mut admin,
        method,
        json!({"version":3,"sources":["codex"],"roots":{"codex":root}}),
        Some(Box::new(read_settings)),
    );
    let scan = returned(method, &response);
    let mut calls: Vec<_> = calls.into_iter().collect();
    calls.sort();
    assert_eq!(
        calls,
        [
            "ambiguous",
            "disabled",
            "init",
            "no-default",
            "project",
            "unavailable"
        ]
    );
    assert_eq!(
        scan["sources"][0]["issues"],
        json!({"SETTINGS_UNAVAILABLE":1})
    );
    for row in scan["rows"].as_array().unwrap() {
        let name = Path::new(row["directory"].as_str().unwrap())
            .file_name()
            .unwrap()
            .to_str()
            .unwrap();
        assert_eq!(
            Some(&row["suggestion"]),
            expected.remove(name).as_ref(),
            "{name}"
        );
    }
    assert!(expected.is_empty());
}

fn saved_input(environment_id: EnvironmentId, scope_id: ScopeId, body: String) -> SaveInput {
    SaveInput {
        environment_id,
        time_zone: None,
        scope_id,
        body,
        speaker: None,
        source_tag: None,
        occurred_at: None,
        conversation_id: None,
        dedupe_key: None,
    }
}

#[test]
fn jsonl_round_trip_checks_hash_redacts_and_preserves_conversation() {
    let (_home, paths) = home();
    let mut dispatcher = open_with_global(&paths);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let source = global(&dispatcher);
    let target = project(&mut dispatcher, &mut admin, "target");
    let target: ScopeId = target.parse().unwrap();
    let conversation = Uuid::now_v7();
    let secret = "sk-synthetic-credential-only-fixture";
    let save = |body, source_tag: &str| SaveInput {
        source_tag: Some(source_tag.to_owned()),
        speaker: Some("user".into()),
        occurred_at: Some(946_684_800_123),
        conversation_id: Some(memnive_core::ConversationId::from_bytes(
            *conversation.as_bytes(),
        )),
        ..saved_input(dispatcher.environment_id().unwrap(), source, body)
    };
    let core = dispatcher.core().unwrap();
    core.save(
        &save("plain Memory 🧪".into(), "conversation source"),
        &Cancel::new(),
    )
    .unwrap();
    core.save(
        &save(format!("sensitive body {secret}"), secret),
        &Cancel::new(),
    )
    .unwrap();
    let destination = paths.home.join("export.jsonl");
    let output = call(
        &mut dispatcher,
        &mut admin,
        "admin.data.export",
        json!({"scopeId":source.to_string(),"destination":destination}),
    );
    assert_eq!(output["recordCount"], 2);
    assert_eq!(output["bytes"], fs::metadata(&destination).unwrap().len());
    let corrupt = paths.home.join("corrupt.jsonl");
    let text = fs::read_to_string(&destination).unwrap();
    fs::write(&corrupt, text.replace("plain Memory", "changed Memory")).unwrap();
    let params = |file: &Path, dry_run| json!({"source":file,"scopeMappings":{(source.to_string()):target.to_string()},"dryRun":dry_run});
    assert_error(
        "INVALID_ARGUMENT",
        &send(
            &mut dispatcher,
            &mut admin,
            "admin.data.import",
            params(&corrupt, false),
        ),
    );
    let dry = call(
        &mut dispatcher,
        &mut admin,
        "admin.data.import",
        params(&destination, true),
    );
    assert_eq!(dry["status"], "planned");
    assert_eq!(dry["saved"], 0);
    assert!(memories(&dispatcher, target).is_empty());
    assert_eq!(
        call(
            &mut dispatcher,
            &mut admin,
            "admin.data.import",
            params(&destination, false)
        )["saved"],
        2
    );
    assert_eq!(
        call(
            &mut dispatcher,
            &mut admin,
            "admin.data.import",
            params(&destination, false)
        )["duplicates"],
        2
    );
    let before = memories(&dispatcher, source);
    let after = memories(&dispatcher, target);
    assert_eq!(after[0].body, before[0].body);
    assert_eq!(
        after[0].attributes.source_tag,
        before[0].attributes.source_tag
    );
    assert_eq!(after[0].attributes.speaker, before[0].attributes.speaker);
    assert_eq!(
        after[0].attributes.occurred_at,
        before[0].attributes.occurred_at
    );
    assert_eq!(
        after[0].attributes.conversation_id,
        before[0].attributes.conversation_id
    );
    assert_eq!(
        after[1].attributes.conversation_id,
        before[1].attributes.conversation_id
    );
    let mut rows = text
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    rows[2]["body"] = json!("different content under the same original ID");
    rows[3]["body"] = json!("");
    let mut bytes = Vec::new();
    for row in &rows[..4] {
        writeln!(bytes, "{row}").unwrap();
    }
    rows[4]["sha256"] = json!(crate::encoding::sha256_hex(&bytes));
    writeln!(bytes, "{}", rows[4]).unwrap();
    fs::write(&corrupt, bytes).unwrap();
    let outcomes = call(
        &mut dispatcher,
        &mut admin,
        "admin.data.import",
        params(&corrupt, false),
    );
    assert_eq!(
        outcomes,
        json!({"status":"imported","saved":0,"duplicates":0,"conflicts":1,"invalid":1})
    );
    assert!(after[1].body.contains("[REDACTED:"));
    assert!(
        after[1]
            .attributes
            .source_tag
            .as_deref()
            .unwrap()
            .starts_with("[REDACTED:")
    );
}

#[test]
fn jsonl_import_reports_only_the_line_and_known_field() {
    let (_home, paths) = home();
    let mut dispatcher = open_with_global(&paths);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let source = paths.home.join("private-file-name");
    let header = json!({"kind":"header","format":"memnive-memory-jsonl","version":2});
    let scope = global(&dispatcher).to_string();
    let row = json!({"scopeId":scope,"body":"private-body","attributes":{
        "inputId":scope,"environmentId":scope, "savedAt":"2026-01-01T00:00:00Z","savedTimeZone":"UTC"}});
    let mut nested = row.clone();
    nested["attributes"]["private-key"] = json!("private-value");
    let mut missing = row.clone();
    missing["attributes"]
        .as_object_mut()
        .unwrap()
        .remove("inputId");
    let mut invalid_field = row.clone();
    invalid_field["attributes"]["savedAt"] = json!("private-value");
    let mut unknown = row.clone();
    unknown["private-key"] = json!("private-value");
    let footer = json!({"kind":"footer","recordCount":0,"sha256":"private-value"});
    let environment = json!({"kind":"environment","environmentId":dispatcher.environment_id().unwrap().to_string(),
        "name":"Laptop","os":"Linux","osVersion":"6"});
    let mut missing_name = environment.clone();
    missing_name.as_object_mut().unwrap().remove("name");
    let mut check = |data: Option<String>, code, location: Option<(usize, &str)>| {
        if let Some(data) = data {
            fs::write(&source, data).unwrap();
        }
        let reply = send(
            &mut dispatcher,
            &mut admin,
            "admin.data.import",
            json!({"source":source,"scopeMappings":{},"dryRun":true}),
        );
        assert_error("INVALID_ARGUMENT", &reply);
        let error = &reply["error"]["data"];
        assert_eq!(error["reason"], code, "{reply}");
        assert_eq!(
            error.get("values").cloned(),
            location.map(|(line, pointer)| json!({"line":line,"pointer":pointer}))
        );
        assert!(!reply.to_string().contains("private-"), "{reply}");
    };
    check(None, "JSONL_FILE_UNREADABLE", None);
    check(
        Some(format!("{header}\n{environment}\n{environment}\n")),
        "JSONL_MEMORY_ROW_INVALID",
        Some((3, "/environmentId")),
    );
    check(
        Some(format!("{header}\n{missing_name}\n")),
        "JSONL_MEMORY_ROW_INVALID",
        Some((2, "/name")),
    );
    let mut unknown_version = header.clone();
    unknown_version["version"] = json!(999);
    check(
        Some(format!("{unknown_version}\n")),
        "JSONL_HEADER_INVALID",
        Some((1, "/version")),
    );
    check(
        Some(format!(
            "{}\n",
            json!({"kind":"header","format":"private-format","version":1})
        )),
        "JSONL_HEADER_INVALID",
        Some((1, "/format")),
    );
    check(
        Some(format!("{header}\n{footer}\n")),
        "JSONL_FOOTER_MISMATCH",
        Some((2, "/sha256")),
    );
    check(
        Some(format!("{header}\n")),
        "JSONL_FOOTER_MISMATCH",
        Some((2, "")),
    );
    for (invalid, pointer) in [
        (nested, "/attributes"),
        (missing, "/attributes/inputId"),
        (invalid_field, "/attributes/savedAt"),
        (unknown, ""),
    ] {
        check(
            Some(format!("{header}\n{invalid}\n")),
            "JSONL_MEMORY_ROW_INVALID",
            Some((2, pointer)),
        );
    }
    check(
        Some(format!("{header}\n{row}\n")),
        "JSONL_SCOPE_MAPPING_MISSING",
        Some((2, "/scopeId")),
    );
    check(
        Some(format!("{header}\nprivate-value")),
        "JSONL_LINE_INVALID",
        Some((2, "")),
    );
    check(
        Some(format!("{header}\n{}\n", "x".repeat(8 * 1024 * 1024))),
        "JSONL_LINE_INVALID",
        Some((2, "")),
    );
    check(
        Some(format!("{header}\nprivate-value\n")),
        "JSONL_MALFORMED",
        Some((2, "")),
    );
}

#[test]
fn dashboard_exports_more_than_eight_mib_with_verified_stage_metadata() {
    let (_home, paths) = home();
    ensure_private_directory(&paths.root.join("run")).unwrap();
    let mut dispatcher = open_with_global(&paths);
    let scope_id = global(&dispatcher);
    let scope = scope_id.to_string();
    // JSON escapes each tab as two bytes. Four valid Memories cross the old stage limit.
    let input = saved_input(
        dispatcher.environment_id().unwrap(),
        scope_id,
        "\t".repeat(1024 * 1024),
    );
    for _ in 0..4 {
        dispatcher
            .core()
            .unwrap()
            .save(&input, &Cancel::new())
            .unwrap();
    }
    let (mut dashboard, _) = hello(
        &mut dispatcher,
        json!({
            "protocolVersion":1,"connectionKind":"scoped","client":{"kind":"dashboard"},"scopeId":scope,
        }),
    );
    let envelope = |operation, input, transfer| {
        json!({
            "schemaVersion":1,"operation":operation,"input":input,"transfer":transfer,"expectedConfigRevision":0,
        })
    };
    let method = "dashboard.admin.execute.v1";
    let export = send(
        &mut dispatcher,
        &mut dashboard,
        method,
        envelope(
            "admin.data.export",
            json!({"scopeId":scope}),
            json!({"kind":"export"}),
        ),
    );
    let result = &export["result"];
    assert!(Contract::AdminResponse.valid(result), "{export}");
    let download = &result["transfer"];
    assert_eq!(download["kind"], "download");
    let stage_id = download["stageId"].as_str().unwrap();
    let path = dispatcher.stages.path(stage_id).unwrap();
    let bytes = fs::read(path).unwrap();
    assert!(bytes.len() > 8 * 1024 * 1024);
    assert_eq!(download["sizeBytes"], bytes.len());
    assert_eq!(download["sha256"], crate::encoding::sha256_hex(bytes));
}

fn backup(dispatcher: &mut CoreDispatcher<'_>, admin: &mut Session) -> Value {
    call(
        dispatcher,
        admin,
        "admin.backup.create",
        json!({"kind":"manual","format":"database"}),
    )
}

fn restore(backup: &Value) -> Value {
    json!({"backupId": backup["backupId"],"confirmedBackupId":backup["backupId"]})
}

fn forget(dispatcher: &mut CoreDispatcher<'_>, writer: &mut Session, id: &Value) -> Value {
    let preview = call(
        dispatcher,
        writer,
        "memory.forget",
        json!({"mode":"preview","targets":[{"kind":"memory","id":id}]}),
    );
    json!({"mode":"execute","scope":preview["scope"],"ids":[id],"confirmation":preview["confirmation"]})
}

#[test]
fn admin_error_reason_when_abandoning_without_a_pending_restore() {
    let (_home, paths) = home();
    let mut dispatcher = open(&paths);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let rejected = send_restore(&mut dispatcher, &mut admin, json!({"abandon":true}));
    assert_error("CONFLICT", &rejected);
    assert_eq!(rejected["error"]["data"]["reason"], "RESTORE_NOT_PENDING");
}

fn send_restore(dispatcher: &mut CoreDispatcher<'_>, admin: &mut Session, input: Value) -> Value {
    send(dispatcher, admin, "admin.backup.restore", input)
}

#[test]
fn backup_restores_forgotten_memories_and_expires_confirmation() {
    let (_home, paths) = home();
    let mut dispatcher = open_with_global(&paths);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let grant = access(&["global"], &["global"], Some("global"));
    let mut writer = scoped(&mut dispatcher, grant.clone());
    let store = |dispatcher: &mut CoreDispatcher<'_>, writer: &mut Session, body: &str| {
        call(dispatcher, writer, "memory.remember", json!({"body":body}))["id"].clone()
    };
    let original = store(&mut dispatcher, &mut writer, "before backup");
    let backup = backup(&mut dispatcher, &mut admin);
    let id = &backup["backupId"];
    assert_eq!(
        call(
            &mut dispatcher,
            &mut admin,
            "admin.backup.show",
            json!({"backupId":id})
        ),
        backup
    );
    let later = store(&mut dispatcher, &mut writer, "after backup");
    let mut continuation = json!({"words":"backup","limit":1});
    let page = call(
        &mut dispatcher,
        &mut writer,
        "memory.find",
        continuation.clone(),
    );
    assert!(page["nextCursor"].is_string(), "{page}");
    continuation["cursor"] = page["nextCursor"].clone();
    let old_ticket = forget(&mut dispatcher, &mut writer, &original);
    call(
        &mut dispatcher,
        &mut writer,
        "memory.forget",
        old_ticket.clone(),
    );
    let planned = call(
        &mut dispatcher,
        &mut admin,
        "admin.backup.restore",
        json!({"backupId":id,"dryRun":true}),
    );
    assert_eq!(planned["notices"][0]["code"], "FORGOTTEN_MEMORIES_RETURN");
    let scope = global(&dispatcher);
    let before = memories(&dispatcher, scope);
    assert_eq!(before.len(), 1);
    assert_eq!(
        before[0].attributes.input_id,
        connection::id::<InputId>(&later)
    );

    let jobs = dispatcher.jobs.clone();
    let (started, running) = std::sync::mpsc::channel();
    let job = thread::spawn(move || {
        jobs.run(|_, cancel| {
            started.send(()).unwrap();
            let deadline = Instant::now() + Duration::from_secs(3);
            while cancel.check().is_ok() {
                assert!(Instant::now() < deadline, "restore did not cancel the job");
                thread::sleep(Duration::from_millis(5));
            }
        });
    });
    running.recv_timeout(Duration::from_secs(3)).unwrap();
    let restored = call(
        &mut dispatcher,
        &mut admin,
        "admin.backup.restore",
        restore(&backup),
    );
    job.join().unwrap();
    assert!(dispatcher.take_reopened());
    assert_eq!(restored["status"], "restored");
    let after = memories(&dispatcher, scope);
    assert_eq!(after.len(), 1);
    assert_eq!(
        after[0].attributes.input_id,
        connection::id::<InputId>(&original)
    );
    let mut writer = scoped(&mut dispatcher, grant);
    let stale_cursor = send(&mut dispatcher, &mut writer, "memory.find", continuation);
    assert_error("INVALID_ARGUMENT", &stale_cursor);
    assert_eq!(stale_cursor["error"]["data"]["reason"], "CURSOR_EXPIRED");
    let stale = send(&mut dispatcher, &mut writer, "memory.forget", old_ticket);
    assert_error("CONFLICT", &stale);
    assert_eq!(stale["error"]["data"]["reason"], "CONFIRMATION_REQUIRED");

    let list = call(
        &mut dispatcher,
        &mut admin,
        "admin.backup.list",
        json!({"limit":1}),
    );
    assert_eq!(list["items"][0]["kind"], "pre-restore");
    assert_eq!(list["items"][0]["backupId"], restored["preRestoreBackupId"]);
    assert_eq!(
        call(
            &mut dispatcher,
            &mut admin,
            "admin.backup.list",
            json!({"cursor":list["nextCursor"]})
        )["items"][0],
        backup
    );
    assert_eq!(
        call(
            &mut dispatcher,
            &mut admin,
            "admin.backup.delete",
            json!({"backupId":id})
        )["status"],
        "removed"
    );
    let deleted = paths.root.join("backups").join(id.as_str().unwrap());
    assert!(!deleted.exists());
}

#[test]
fn unreadable_backups_are_listed_and_deletable_while_healthy_backups_remain() {
    let (_home, paths) = home();
    let mut dispatcher = open(&paths);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let healthy = backup(&mut dispatcher, &mut admin);
    let root = paths.root.join("backups");
    let malformed = backup(&mut dispatcher, &mut admin);
    let missing = backup(&mut dispatcher, &mut admin);
    let invalid = backup(&mut dispatcher, &mut admin);
    let directory = |item: &Value| root.join(item["backupId"].as_str().unwrap());
    fs::write(directory(&malformed).join("backup.json"), "{").unwrap();
    fs::remove_file(directory(&missing).join("memory.sqlite3")).unwrap();
    let inventory = directory(&invalid).join("backup.json");
    let mut metadata: Value = serde_json::from_slice(&fs::read(&inventory).unwrap()).unwrap();
    metadata["createdAt"] = json!("invalid");
    fs::write(inventory, metadata.to_string()).unwrap();
    let broken = vec![malformed, missing, invalid];
    #[cfg(unix)]
    let broken = {
        use std::os::unix::fs::PermissionsExt;
        let mut broken = broken;
        let permissions = backup(&mut dispatcher, &mut admin);
        fs::set_permissions(
            directory(&permissions).join("backup.json"),
            fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        broken.push(permissions);
        broken
    };
    let listed = call(&mut dispatcher, &mut admin, "admin.backup.list", json!({}));
    let items = listed["items"].as_array().unwrap();
    assert_eq!(items.len(), broken.len() + 1);
    assert!(items.contains(&healthy));
    let pending = paths.database.with_file_name("restore-pending.json");
    let pending_id = &broken[0]["backupId"];
    let journal = json!({"aside":"aside-1","backupId":pending_id,"phase":"restoring"});
    crate::platform::config::write_secure(&pending, journal.to_string().as_bytes()).unwrap();
    let blocked = send(
        &mut dispatcher,
        &mut admin,
        "admin.backup.delete",
        json!({"backupId":pending_id}),
    );
    assert_eq!(blocked["error"]["data"]["reason"], "RESTORE_PENDING");
    fs::remove_file(pending).unwrap();
    for backup in broken {
        let input = json!({"backupId":backup["backupId"]});
        assert!(items.contains(&json!({"backupId":backup["backupId"],"status":"corrupt"})));
        assert!(
            send(
                &mut dispatcher,
                &mut admin,
                "admin.backup.show",
                input.clone()
            )
            .get("error")
            .is_some()
        );
        let planned = json!({"backupId":backup["backupId"],"dryRun":true});
        assert!(
            send_restore(&mut dispatcher, &mut admin, planned)
                .get("error")
                .is_some()
        );
        assert_eq!(
            call(&mut dispatcher, &mut admin, "admin.backup.delete", input)["status"],
            "removed"
        );
    }
    assert_eq!(
        call(&mut dispatcher, &mut admin, "admin.backup.list", json!({}))["items"],
        json!([healthy])
    );
}

#[test]
fn restore_refuses_to_replace_a_database_from_a_newer_build() {
    let (_home, paths) = home();
    let mut dispatcher = open(&paths);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let made = backup(&mut dispatcher, &mut admin);
    drop(dispatcher);
    rusqlite::Connection::open(&paths.database)
        .unwrap()
        .pragma_update(None, "user_version", i32::MAX)
        .unwrap();
    let newer = fs::read(&paths.database).unwrap();
    let mut dispatcher = open(&paths);
    let mut admin = cli(&mut dispatcher, "global-admin");

    for input in [
        json!({"backupId":made["backupId"],"dryRun":true}),
        restore(&made),
    ] {
        let refused = send_restore(&mut dispatcher, &mut admin, input);
        assert_error("STORAGE_UNAVAILABLE", &refused);
        assert_eq!(refused["error"]["data"]["values"]["kind"], "NewerDatabase");
    }
    assert_eq!(fs::read(&paths.database).unwrap(), newer);
    assert!(!paths.root.join("data/restore-pending.json").exists());
}

#[test]
fn damaged_database_restore_pending_survives_restart_and_can_be_abandoned() {
    let (_home, paths) = home();
    let data = paths.root.join("data");
    let marker = data.join("restore-pending.json");
    let mut dispatcher = open_with_global(&paths);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let good = backup(&mut dispatcher, &mut admin);
    let bad = backup(&mut dispatcher, &mut admin);
    let bad_dir = paths
        .root
        .join("backups")
        .join(bad["backupId"].as_str().unwrap());
    let corrupt = b"not a SQLite database";
    fs::write(bad_dir.join("memory.sqlite3"), corrupt).unwrap();
    let inventory = bad_dir.join("backup.json");
    let mut manifest: Value = serde_json::from_slice(&fs::read(&inventory).unwrap()).unwrap();
    manifest["bytes"] = json!(corrupt.len());
    manifest["sha256"] = json!(crate::encoding::sha256_hex(corrupt));
    fs::write(&inventory, manifest.to_string()).unwrap();
    let healthy_scope = global(&dispatcher);
    let failed_while_healthy = send_restore(&mut dispatcher, &mut admin, restore(&bad));
    assert_error("STORAGE_UNAVAILABLE", &failed_while_healthy);
    assert_eq!(global(&dispatcher), healthy_scope);
    assert!(!marker.exists());
    drop(dispatcher);
    fs::write(&paths.database, corrupt).unwrap();
    let mut dispatcher = open(&paths);
    assert!(matches!(
        dispatcher.storage,
        Storage::Unavailable {
            kind: "NotCoreDatabase"
        }
    ));
    let mut admin = cli(&mut dispatcher, "global-admin");
    for suffix in ["-wal", "-shm", "-journal"] {
        fs::write(data.join(format!("memory.sqlite3{suffix}")), suffix).unwrap();
    }
    let dry = send_restore(
        &mut dispatcher,
        &mut admin,
        json!({"backupId":bad["backupId"],"dryRun":true}),
    );
    assert_error("STORAGE_UNAVAILABLE", &dry);
    assert!(!marker.exists());
    assert_eq!(fs::read(&paths.database).unwrap(), corrupt);
    let failed = send_restore(&mut dispatcher, &mut admin, restore(&bad));
    assert_error("STORAGE_UNAVAILABLE", &failed);
    assert_eq!(failed["error"]["data"]["values"]["kind"], "NotCoreDatabase");
    assert!(!paths.database.exists());
    let pending: Value = serde_json::from_slice(&fs::read(&marker).unwrap()).unwrap();
    let aside = data.join(pending["aside"].as_str().unwrap());
    assert_eq!(fs::read(aside.join("memory.sqlite3")).unwrap(), corrupt);
    for suffix in ["-wal", "-shm", "-journal"] {
        assert_eq!(
            fs::read_to_string(aside.join(format!("memory.sqlite3{suffix}"))).unwrap(),
            suffix
        );
    }

    drop(dispatcher);
    let mut dispatcher = open(&paths);
    let mut admin = cli(&mut dispatcher, "global-admin");
    assert_eq!(
        call(
            &mut dispatcher,
            &mut admin,
            "admin.database.status",
            json!({})
        )["storage"]["reason"],
        "RESTORE_PENDING"
    );
    assert!(!paths.database.exists());
    let personas = paths.root.join("personas");
    fs::write(&personas, b"unreadable directory").unwrap();
    for request in [
        restore(&good),
        json!({"backupId":good["backupId"],"dryRun":true}),
    ] {
        assert_error(
            "CONFLICT",
            &send_restore(&mut dispatcher, &mut admin, request),
        );
    }
    assert_eq!(
        call(
            &mut dispatcher,
            &mut admin,
            "admin.backup.restore",
            json!({"abandon":true})
        )["status"],
        "abandoned"
    );
    assert!(!marker.exists());
    assert!(!aside.exists());
    assert_eq!(fs::read(&paths.database).unwrap(), corrupt);
    fs::remove_file(personas).unwrap();
    let failed_again = send_restore(&mut dispatcher, &mut admin, restore(&bad));
    assert_error("STORAGE_UNAVAILABLE", &failed_again);
    assert!(marker.exists());
    let restored = call(
        &mut dispatcher,
        &mut admin,
        "admin.backup.restore",
        restore(&good),
    );
    assert_eq!(restored["status"], "restored");
    assert!(restored.get("preRestoreBackupId").is_none());
    assert!(!marker.exists());
    assert!(dispatcher.core().is_ok());
}

#[test]
fn backup_restore_moves_damaged_database_without_existing_lock_file() {
    let (_home, paths) = home();
    let mut dispatcher = open_with_global(&paths);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let good = backup(&mut dispatcher, &mut admin);
    let original_scope = global(&dispatcher);
    drop(dispatcher);

    let corrupt = b"not a SQLite database";
    fs::write(&paths.database, corrupt).unwrap();
    let mut dispatcher = open(&paths);
    assert_eq!(
        dispatcher.storage.unavailable_reason(),
        Some("NOT_CORE_DATABASE")
    );
    let lock = paths.database.with_extension("sqlite3.lock");
    fs::remove_file(&lock).unwrap();
    assert!(!lock.exists());
    let mut admin = cli(&mut dispatcher, "global-admin");
    let restored = call(
        &mut dispatcher,
        &mut admin,
        "admin.backup.restore",
        restore(&good),
    );

    assert_eq!(restored["status"], "restored");
    assert_eq!(global(&dispatcher), original_scope);
    let data = paths.database.parent().unwrap();
    let aside = fs::read_dir(data)
        .unwrap()
        .map(Result::unwrap)
        .find(|entry| entry.file_name().to_string_lossy().starts_with("aside-"))
        .unwrap();
    assert_eq!(
        fs::read(aside.path().join("memory.sqlite3")).unwrap(),
        corrupt
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(lock).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}

#[test]
fn backup_abandon_restores_database_without_existing_lock_file() {
    let (_home, paths) = home();
    let dispatcher = open_with_global(&paths);
    let original_scope = global(&dispatcher);
    drop(dispatcher);

    let data = paths.database.parent().unwrap();
    let aside = data.join("aside-123");
    ensure_private_directory(&aside).unwrap();
    fs::rename(&paths.database, aside.join("memory.sqlite3")).unwrap();
    let marker = data.join("restore-pending.json");
    serde_json::to_writer(
        open_private_file(&marker, true).unwrap(),
        &json!({"aside":"aside-123","backupId":Uuid::now_v7(),"phase":"restoring"}),
    )
    .unwrap();
    let lock = paths.database.with_extension("sqlite3.lock");
    fs::remove_file(&lock).unwrap();
    let mut dispatcher = open(&paths);
    assert_eq!(
        dispatcher.storage.unavailable_reason(),
        Some("RESTORE_PENDING")
    );
    assert!(!lock.exists());
    let mut admin = cli(&mut dispatcher, "global-admin");

    let abandoned = call(
        &mut dispatcher,
        &mut admin,
        "admin.backup.restore",
        json!({"abandon":true}),
    );
    assert_eq!(abandoned["status"], "abandoned");
    assert!(!marker.exists());
    assert!(!aside.exists());
    assert_eq!(global(&dispatcher), original_scope);
}

#[test]
fn in_use_restore_preserves_database_and_does_not_start_recovery() {
    let (_home, paths) = home();
    let mut dispatcher = open_with_global(&paths);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let backup = backup(&mut dispatcher, &mut admin);
    let holding_database = dispatcher;
    let mut dispatcher = open(&paths);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let refused = send_restore(&mut dispatcher, &mut admin, restore(&backup));
    assert_error("STORAGE_UNAVAILABLE", &refused);
    assert_eq!(refused["error"]["data"]["values"]["kind"], "InUse");
    assert!(paths.database.exists());
    let data = paths.root.join("data");
    assert!(!data.join("restore-pending.json").exists());
    assert!(!fs::read_dir(data).unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("aside-")
    }));
    assert_eq!(holding_database.current_scopes().unwrap().len(), 1);
}

#[test]
fn history_combines_agents_and_imports_only_the_selected_group() {
    let (_home, paths) = home();
    let cwd = paths.home.join("project");
    let codex = paths.home.join("synthetic-codex");
    let claude = paths.home.join("synthetic-claude");
    fs::create_dir(&cwd).unwrap();
    fs::create_dir(&codex).unwrap();
    let key = crate::platform::directories::match_key(&cwd).unwrap();
    let folder = claude.join(
        key.chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect::<String>(),
    );
    fs::create_dir_all(&folder).unwrap();
    let time = "2000-01-01T00:00:00Z";
    history_file(&codex, "codex-session", &cwd, &[time]);
    let session = folder.join("copied.jsonl");
    let mut log = fs::File::create(&session).unwrap();
    for row in [
        json!({"type":"user","cwd":key,"promptId":"prompt","sessionId":"original","timestamp":time,"message":{"content":"Claude question"}}),
        json!({"type":"system","subtype":"stop_hook_summary","timestamp":time}),
    ] {
        writeln!(log, "{row}").unwrap();
    }
    let agy = paths.home.join(".gemini/antigravity-cli");
    let uris = json!([url::Url::from_file_path(&cwd).unwrap().as_str()]);
    let log = crate::history::agy_conversation(&agy, "conversation", &uris, "");
    crate::history::write_steps(
        &log,
        &[
            crate::history::agy_step(0, "USER_INPUT", "Agy question"),
            crate::history::agy_step(1, "USER_INPUT", "Pending"),
        ],
    );
    let oversized = crate::history::agy_conversation(&agy, "oversized", &uris, "");
    fs::File::create(oversized)
        .unwrap()
        .set_len(16 * 1024 * 1024 + 1)
        .unwrap();
    let mut dispatcher = open(&paths);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let scope = create_log(&mut dispatcher, "archive");
    let request = json!({"version":3,"roots":{"codex":codex,"claude-code":claude}});
    let project_scope = named_log(&mut dispatcher, &mut admin, "project", &[&cwd]);
    let scan = history_scan(&mut dispatcher, &mut admin, request.clone());
    assert_eq!(
        scan["rows"][0]["suggestion"],
        json!({"scopeId":project_scope["scopeId"],"reason":"projectPath"})
    );
    let shared = DirectoryStore::for_home(&paths.home).unwrap();
    let revision = shared
        .upsert(None, &cwd, true, &MemoryAccess::default())
        .unwrap();
    let no_default = history_scan(&mut dispatcher, &mut admin, request.clone());
    assert_eq!(
        no_default["rows"][0]["suggestion"],
        json!({"scopeId":null,"reason":"mixed"})
    );
    let revision = shared
        .upsert(
            Some(&revision),
            &cwd,
            true,
            &MemoryAccess {
                read_scopes: vec!["global".into(), "archive".into()],
                write_scopes: vec!["global".into()],
                write_scope: Some("global".into()),
                capture_scope: Some("archive".into()),
            },
        )
        .unwrap();
    let scan = history_scan(&mut dispatcher, &mut admin, request.clone());
    assert_eq!(
        scan["sources"],
        json!([{"source":"codex","found":true,"issues":{}},{"source":"claude-code","found":true,"issues":{}},{"source":"agy","found":true,"issues":{"TURN_INCOMPLETE":1,"CONVERSATION_TOO_LARGE":1}}])
    );
    let rows = scan["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["directory"], key);
    assert_eq!(
        rows[0]["suggestion"],
        json!({"scopeId":null,"reason":"mixed"})
    );
    let groups = rows[0]["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 3);
    assert_eq!(groups[2]["source"], "agy");
    assert_eq!(groups[0]["source"], "codex");
    assert_eq!(groups[1]["source"], "claude-code");
    assert_ne!(groups[0]["key"], groups[1]["key"]);

    let mut partial = request.clone();
    partial["roots"]["codex"] = json!(codex.join("missing"));
    let partial = history_scan(&mut dispatcher, &mut admin, partial);
    assert_eq!(partial["sources"][0]["issues"], json!({"SOURCE_MISSING":1}));
    assert_eq!(partial["rows"][0]["groups"], json!([groups[1], groups[2]]));
    assert_eq!(
        partial["rows"][0]["suggestion"],
        json!({"scopeId":scope.to_string(),"reason":"init"})
    );

    let mut agy_only = request.clone();
    agy_only["sources"] = json!(["agy"]);
    let only = history_scan(&mut dispatcher, &mut admin, agy_only.clone());
    assert_eq!(only["rows"][0]["groups"], json!([groups[2]]));
    assert_eq!(
        only["rows"][0]["suggestion"],
        json!({"scopeId":scope.to_string(),"reason":"init"})
    );

    let mut single = request.clone();
    single["sources"] = json!(["claude-code"]);
    let mut import = single.clone();
    import["mappings"] = json!({(groups[1]["key"].as_str().unwrap()):scope.to_string()});
    import["expectedConfigRevision"] = scan["configRevision"].clone();
    let result = history_import(&mut dispatcher, &mut admin, import);
    assert_eq!(
        result["sources"],
        json!([{"source":"claude-code","found":true,"issues":{}}])
    );
    assert_eq!(result["scopes"][0]["saved"], 1);
    let saved = memories(&dispatcher, scope);
    assert_eq!(saved.len(), 1);
    assert_eq!(
        saved[0].attributes.source_tag.as_deref(),
        Some("claude-code")
    );
    assert!(saved[0].attributes.conversation_id.is_some());
    fs::rename(session, folder.join("resumed.jsonl")).unwrap();
    let scan = history_scan(&mut dispatcher, &mut admin, single.clone());
    let group = &scan["rows"][0]["groups"][0];
    assert_eq!(scan["sources"].as_array().unwrap().len(), 1);
    assert_eq!(group["sessions"], 1);

    let mut inherited =
        json!({"version":3,"roots":{"codex":codex,"claude-code":claude},"directory":paths.home});
    let scan = history_scan(&mut dispatcher, &mut admin, inherited.clone());
    assert_eq!(scan["rows"][0]["groups"], json!([groups[0]]));
    inherited["directory"] = json!(key);
    let scan = history_scan(&mut dispatcher, &mut admin, inherited);
    assert_eq!(scan["rows"][0]["groups"].as_array().unwrap().len(), 3);
    DirectoryStore::for_home(&paths.home)
        .unwrap()
        .upsert(Some(&revision), &cwd, false, &MemoryAccess::default())
        .unwrap();
    let scan = history_scan(&mut dispatcher, &mut admin, single);
    assert_eq!(
        scan["rows"][0]["suggestion"],
        json!({"scopeId":null,"reason":"disabled"})
    );
    let only = history_scan(&mut dispatcher, &mut admin, agy_only);
    assert_eq!(only["rows"][0]["suggestion"]["reason"], "disabled");
}

#[test]
fn agy_import_reports_committed_events_when_a_later_event_fails() {
    use crate::history::{agy_conversation, agy_step, write_steps};
    let (_home, paths) = home();
    let root = paths.home.join("synthetic-agy");
    let log = agy_conversation(
        &root,
        "conversation",
        &json!([url::Url::from_file_path(&paths.home).unwrap().as_str()]),
        "",
    );
    write_steps(
        &log,
        &[
            agy_step(0, "USER_INPUT", "question"),
            agy_step(1, "PLANNER_RESPONSE", "reply"),
            agy_step(2, "USER_INPUT", "pending"),
        ],
    );
    let mut dispatcher = open(&paths);
    let scope = create_log(&mut dispatcher, "archive");
    let mut admin = cli(&mut dispatcher, "global-admin");
    let mut input = json!({"version":3,"sources":["agy"],"roots":{"agy":root}});
    let scan = history_scan(&mut dispatcher, &mut admin, input.clone());
    let key = scan["rows"][0]["groups"][0]["key"].as_str().unwrap();
    input["mappings"] = json!({(key):scope.to_string()});
    input["expectedConfigRevision"] = scan["configRevision"].clone();
    rusqlite::Connection::open(&paths.database)
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER fail_second BEFORE INSERT ON memory_input
         WHEN EXISTS (SELECT 1 FROM memory_input)
         BEGIN SELECT RAISE(ABORT, 'interrupted'); END;",
        )
        .unwrap();
    let reply = dispatcher.send(&mut admin, "admin.history.import", input);
    let values = &reply["error"]["data"]["values"];
    assert_eq!(values["confirmedRows"], 1, "{reply}");
    assert_eq!(values["confirmedSaved"], 1);
    assert_eq!(memories(&dispatcher, scope).len(), 1);
}

#[test]
fn agy_import_preserves_the_entire_first_version_until_every_chunk_is_forgotten() {
    use crate::history::{agy_conversation, agy_step, write_steps};

    let (_home, paths) = home();
    let root = paths.home.join("synthetic-agy");
    let log = agy_conversation(
        &root,
        "conversation",
        &json!([url::Url::from_file_path(&paths.home).unwrap().as_str()]),
        "",
    );
    let write = |answer: &str| {
        write_steps(
            &log,
            &[
                agy_step(0, "USER_INPUT", "question"),
                agy_step(1, "PLANNER_RESPONSE", answer),
                agy_step(2, "USER_INPUT", "pending"),
            ],
        );
    };
    let prefix = "x".repeat(crate::history::chunks::MAX_CHUNK_UTF16_UNITS);
    let original = format!("{prefix}one");
    write(&original);
    let mut dispatcher = open(&paths);
    let scope = create_log(&mut dispatcher, "archive");
    let mut admin = cli(&mut dispatcher, "global-admin");
    let request = json!({"version":3,"sources":["agy"],"roots":{"agy":root}});
    let scan = |d: &mut CoreDispatcher<'_>, a: &mut Session| history_scan(d, a, request.clone());
    let first = scan(&mut dispatcher, &mut admin);
    let mut import = request.clone();
    import["mappings"] =
        json!({(first["rows"][0]["groups"][0]["key"].as_str().unwrap()):scope.to_string()});
    import["expectedConfigRevision"] = first["configRevision"].clone();
    let apply = |d: &mut CoreDispatcher<'_>, a: &mut Session| {
        history_import(d, a, import.clone())["scopes"][0].clone()
    };
    assert_eq!(apply(&mut dispatcher, &mut admin)["saved"], 3);
    let saved = memories(&dispatcher, scope);
    assert_eq!(
        saved.iter().map(|m| m.body.as_str()).collect::<Vec<_>>(),
        ["question", &prefix, "one"]
    );
    assert!(
        saved
            .iter()
            .all(|m| m.attributes.source_tag.as_deref() == Some("agy")
                && m.attributes.conversation_id == saved[0].attributes.conversation_id)
    );
    assert!(saved[0].attributes.conversation_id.is_some());
    for (answer, chunks) in [
        ("short".into(), 1),
        (format!("{prefix}{prefix}three"), 3),
        (format!("{prefix}two"), 2),
    ] {
        write(&answer);
        let counts = apply(&mut dispatcher, &mut admin);
        assert_eq!(counts["conflicts"], chunks);
        assert_eq!(counts["duplicates"], 1);
        assert_eq!(counts["saved"], 0);
        assert_eq!(memories(&dispatcher, scope), saved);
    }
    write(&original);
    assert_eq!(apply(&mut dispatcher, &mut admin)["duplicates"], 3);
    dispatcher
        .core()
        .unwrap()
        .forget(scope, &[saved[1].attributes.input_id], &Cancel::new())
        .unwrap();
    assert_eq!(apply(&mut dispatcher, &mut admin)["conflicts"], 2);
    assert_eq!(memories(&dispatcher, scope).len(), 2);
    dispatcher
        .core()
        .unwrap()
        .forget(scope, &[saved[2].attributes.input_id], &Cancel::new())
        .unwrap();
    let restored = apply(&mut dispatcher, &mut admin);
    assert_eq!(restored["saved"], 2);
    assert_eq!(restored["duplicates"], 1);
    write_steps(
        &log,
        &[
            agy_step(0, "USER_INPUT", "question"),
            agy_step(1, "PLANNER_RESPONSE", "short"),
            agy_step(2, "USER_INPUT", "new question"),
            agy_step(3, "USER_INPUT", "pending"),
        ],
    );
    let counts = apply(&mut dispatcher, &mut admin);
    assert_eq!(counts["conflicts"], 1);
    assert_eq!(counts["saved"], 1);
}

fn set_laptop_path(dispatcher: &CoreDispatcher<'_>, scope: ScopeId, path: &str) {
    use memnive_core::{EnvironmentId, EnvironmentInfo, ScopePathsUpdate, ScopeUpdate};
    let other = EnvironmentId::from_bytes([5; 16]);
    let core = dispatcher.core().unwrap();
    core.register_environment(
        other,
        &EnvironmentInfo {
            name: "Laptop".into(),
            os: "Linux".into(),
            os_version: "6".into(),
        },
        &Cancel::new(),
    )
    .unwrap();
    core.update_scope(
        scope,
        &ScopeUpdate {
            paths: Some(ScopePathsUpdate {
                environment_id: other,
                paths: vec![path.into()],
            }),
            ..Default::default()
        },
        &Cancel::new(),
    )
    .unwrap();
}

#[test]
fn scope_paths_replace_only_the_connected_devices_paths() {
    let (_home, paths) = home();
    let mut dispatcher = open(&paths);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let local_path = paths.home.canonicalize().unwrap();
    let created = call(
        &mut dispatcher,
        &mut admin,
        "admin.scope.create",
        json!({"name":"paths","paths":[local_path.join(".")]}),
    );
    let shown = call(
        &mut dispatcher,
        &mut admin,
        "admin.scope.show",
        created.clone(),
    );
    assert_eq!(shown["paths"], json!([{"path":local_path}]));
    set_laptop_path(
        &dispatcher,
        created["scopeId"].as_str().unwrap().parse().unwrap(),
        "/remote",
    );
    // The Worker only learns of other devices through its own imports.
    dispatcher.forget_environment_labels();
    let expected = json!([{"path":"/remote","environment":{"name":"Laptop","os":"Linux"}}]);
    let updated = call(
        &mut dispatcher,
        &mut admin,
        "admin.scope.update",
        json!({"scopeId":created["scopeId"],"paths":[]}),
    );
    assert_eq!(updated["paths"], expected);
    let page = call(&mut dispatcher, &mut admin, "admin.scope.list", json!({}));
    let scope = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["scopeId"] == created["scopeId"])
        .unwrap();
    assert_eq!(scope["paths"], expected);
}

#[test]
fn scope_paths_on_another_device_do_not_resolve_a_connection_scope() {
    let (_home, paths) = home();
    let mut dispatcher = open(&paths);
    let scope = create_log(&mut dispatcher, "work-log");
    let path = paths.home.canonicalize().unwrap();
    let path = path.to_str().unwrap();
    set_laptop_path(&dispatcher, scope, path);
    dispatcher.forget_environment_labels();
    dispatcher.begin_request(
        Cancel::new(),
        Some(Ok(Metadata {
            path: Some(path.to_owned()),
            remote: None,
        })),
    );
    let (_, greeted) = hello(
        &mut dispatcher,
        json!({"protocolVersion":1,"connectionKind":"scoped","client":{"kind":"mcp","adapterId":"codex"},
            "memoryAccess":access(&["work-log"], &[], None)}),
    );
    assert!(greeted.get("scopeId").is_none(), "{greeted}");
}

#[test]
fn jsonl_preserves_devices_and_time_zones_and_reads_use_the_latest_device_name() {
    use memnive_core::{EnvironmentId, EnvironmentInfo};
    let (_home, paths) = home();
    let mut source = open_with_global(&paths);
    let mut admin = cli(&mut source, "global-admin");
    let scope = global(&source);
    let remote = EnvironmentId::from_bytes([7; 16]);
    let info = EnvironmentInfo {
        name: "Desktop".into(),
        os: "Linux".into(),
        os_version: "6".into(),
    };
    let core = source.core().unwrap();
    core.register_environment(remote, &info, &Cancel::new())
        .unwrap();
    let local = source.environment_id().unwrap();
    for (environment_id, body) in [(local, "local"), (remote, "remote")] {
        core.save(
            &SaveInput {
                time_zone: Some("Asia/Tokyo".into()),
                ..saved_input(environment_id, scope, body.into())
            },
            &Cancel::new(),
        )
        .unwrap();
    }
    let destination = paths.home.join("devices.jsonl");
    call(
        &mut source,
        &mut admin,
        "admin.data.export",
        json!({"scopeId":scope.to_string(),"destination":destination}),
    );
    let rows: Vec<Value> = fs::read_to_string(&destination)
        .unwrap()
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(rows[0]["version"], 2);
    assert!(rows[1..3].iter().all(|row| row["kind"] == "environment"));
    assert!(
        rows[1..3]
            .iter()
            .any(|row| row["environmentId"] == remote.to_string() && row["osVersion"] == "6")
    );
    assert_eq!(rows.last().unwrap()["recordCount"], 2);
    let mut target_paths = paths.clone();
    target_paths.database = paths.root.join("data/second.sqlite3");
    let mut target = open_with_global(&target_paths);
    let mut admin = cli(&mut target, "global-admin");
    let target_scope = global(&target);
    let import = json!({"source":destination,"scopeMappings":{(scope.to_string()):target_scope.to_string()}});
    assert_eq!(
        call(&mut target, &mut admin, "admin.data.import", import.clone())["saved"],
        2
    );
    let saved = memories(&target, target_scope);
    assert!(
        saved
            .iter()
            .all(|m| m.attributes.saved_time_zone == "Asia/Tokyo")
    );
    assert!(
        saved
            .iter()
            .any(|m| m.body == "remote" && m.attributes.environment_id == remote)
    );
    target
        .core()
        .unwrap()
        .register_environment(
            remote,
            &EnvironmentInfo {
                name: "Renamed".into(),
                ..info
            },
            &Cancel::new(),
        )
        .unwrap();
    assert_eq!(
        call(&mut target, &mut admin, "admin.data.import", import)["duplicates"],
        2
    );
    let mut session = scoped(&mut target, access(&["global"], &[], None));
    let page = call(
        &mut target,
        &mut session,
        "memory.export",
        json!({"ids":saved.iter().map(|m| m.attributes.input_id.to_string()).collect::<Vec<_>>()}),
    );
    assert_eq!(page["items"].as_array().unwrap().len(), 2);
    for row in page["items"].as_array().unwrap() {
        let label = row["attributes"].get("environment");
        if row["body"] == "local" {
            assert!(label.is_none());
        } else {
            assert_eq!(label, Some(&json!({"name":"Renamed","os":"Linux"})));
        }
    }
}

#[test]
fn switching_log_off_stops_pending_capture_even_after_switching_back_on() {
    let (_home, paths) = home();
    let (mut dispatcher, scope, store) = archive_store(&paths);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let mut switch = |dispatcher: &mut CoreDispatcher<'_>, on: bool| {
        call(
            dispatcher,
            &mut admin,
            "admin.scope.update",
            json!({"scopeId":scope.to_string(),"allowCapture":on}),
        );
    };
    let queue = |turn| queue_capture(&store, &paths, "archive", "session", turn, user(turn));
    for back_on in [false, true] {
        switch(&mut dispatcher, true);
        let entry = queue(if back_on { "revived" } else { "pending" });
        switch(&mut dispatcher, false);
        if back_on {
            switch(&mut dispatcher, true);
        }
        deliver_capture(&dispatcher, &store, &entry, true).unwrap();
        assert!(!store.has_pending().unwrap());
        assert!(memories(&dispatcher, scope).is_empty());
    }
    let entry = queue("after");
    deliver_capture(&dispatcher, &store, &entry, true).unwrap();
    assert_eq!(memories(&dispatcher, scope).len(), 1);
}
