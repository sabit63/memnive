use super::*;
use memnive_core::{ConversationId, SaveInput};

fn conversation() -> ConversationId {
    ConversationId::from_bytes(*Uuid::now_v7().as_bytes())
}

fn save(
    dispatcher: &CoreDispatcher<'_>,
    scope: ScopeId,
    group: Option<ConversationId>,
    body: &str,
    at: i64,
) -> Value {
    let id = dispatcher
        .core()
        .unwrap()
        .save(
            &SaveInput {
                environment_id: dispatcher.environment_id().unwrap(),
                time_zone: None,
                scope_id: scope,
                body: body.into(),
                occurred_at: Some(at),
                conversation_id: group,
                speaker: None,
                source_tag: None,
                dedupe_key: None,
            },
            &Cancel::new(),
        )
        .unwrap();
    json!({"kind":"memory","id":id.to_string()})
}

fn log_scope(dispatcher: &mut CoreDispatcher<'_>, admin: &mut Session, name: &str) -> ScopeId {
    named_log(dispatcher, admin, name, &[])["scopeId"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap()
}

#[test]
fn context_reads_visible_neighbours_in_conversation_order() {
    let (_home, paths) = home();
    let mut dispatcher = open(&paths);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let scope = log_scope(&mut dispatcher, &mut admin, "log");
    let group = Some(conversation());
    let anchor = save(&dispatcher, scope, group, &"🧩".repeat(2001), 30);
    save(&dispatcher, scope, group, "tail", 50);
    let after = save(&dispatcher, scope, group, "answer", 40);
    save(
        &dispatcher,
        scope,
        Some(conversation()),
        "different conversation",
        35,
    );
    save(&dispatcher, scope, group, "opening", 10);
    let before = save(&dispatcher, scope, group, "question", 20);
    let solo = save(&dispatcher, scope, None, "ungrouped", 60);
    let mut reader = scoped(&mut dispatcher, access(&["log"], &[], None));
    let input = json!({"target":{"ref":anchor},"before":1,"after":1});
    let page = call(
        &mut dispatcher,
        &mut reader,
        "memory.context",
        input.clone(),
    );
    let context = &page["context"];
    assert_eq!(context["scopeId"], scope.to_string());
    assert_eq!(context["anchor"], 1);
    assert_eq!(context["moreBefore"], true);
    assert_eq!(context["moreAfter"], true);
    let items = context["items"].as_array().unwrap();
    assert_eq!(
        items.iter().map(|i| &i["ref"]).collect::<Vec<_>>(),
        [&before, &anchor, &after]
    );
    assert_eq!(items[1]["text"], "🧩".repeat(2000));
    assert_eq!(items[1]["truncated"], true);
    assert_eq!(items[2]["truncated"], false);
    let single = call(
        &mut dispatcher,
        &mut reader,
        "memory.context",
        json!({"target":solo}),
    );
    assert!(single["context"].get("conversationId").is_none());
    assert_eq!(single["context"]["items"][0]["ref"], solo);
    let early = call(
        &mut dispatcher,
        &mut reader,
        "memory.context",
        json!({"target":anchor,"knownAt":records::date(1)}),
    );
    assert_eq!(early, json!({"context":null,"knownAt":records::date(1)}));
    let mut denied = scoped(&mut dispatcher, access(&["global"], &[], None));
    let missing = call(&mut dispatcher, &mut denied, "memory.context", input);
    assert!(missing["context"].is_null());
    assert_eq!(missing["knownAt"], page["knownAt"]);
}

#[test]
fn recent_selects_visible_log_conversations_before_search() {
    let (_home, paths) = home();
    let mut dispatcher = open(&paths);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let log = log_scope(&mut dispatcher, &mut admin, "log");
    let other_log = log_scope(&mut dispatcher, &mut admin, "archive");
    let notes = project(&mut dispatcher, &mut admin, "notes")
        .parse()
        .unwrap();
    let old = conversation();
    let new = conversation();
    let first = save(&dispatcher, log, Some(new), "nebula question", 30);
    let earlier = save(&dispatcher, other_log, Some(old), "nebula earlier", 20);
    save(
        &dispatcher,
        other_log,
        Some(new),
        "nebula archived copy",
        10,
    );
    let last = save(&dispatcher, log, Some(new), "nebula answer", 40);
    save(&dispatcher, notes, Some(new), "nebula private note", 99);
    let mut reader = scoped(
        &mut dispatcher,
        access(&["log", "archive", "notes"], &[], None),
    );
    let initial = call(&mut dispatcher, &mut reader, "memory.recent", json!({}));
    let cutoff = &initial["knownAt"];
    save(&dispatcher, log, Some(new), "nebula late delivery", 50);
    save(
        &dispatcher,
        log,
        Some(conversation()),
        "nebula just started",
        60,
    );
    let visible = call(
        &mut dispatcher,
        &mut reader,
        "memory.recent",
        json!({"knownAt":cutoff}),
    );
    assert_eq!(initial, visible);
    let conversations = visible["conversations"].as_array().unwrap();
    assert_eq!(conversations.len(), 3);
    assert_eq!(conversations[0]["conversationId"], new.to_string());
    assert_eq!(conversations[0]["memories"], 2);
    assert_eq!(conversations[0]["first"]["ref"], first);
    assert_eq!(conversations[0]["last"]["ref"], last);
    assert_eq!(conversations[0]["last"]["at"], records::date(40));
    assert_eq!(conversations[1]["conversationId"], old.to_string());
    let hits = call(
        &mut dispatcher,
        &mut reader,
        "memory.recent",
        json!({"knownAt":cutoff,"query":"nebula","conversations":1}),
    );
    let ids: BTreeSet<_> = hits["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["ref"]["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        BTreeSet::from([first["id"].as_str().unwrap(), last["id"].as_str().unwrap()])
    );
    assert_eq!(hits["knownAt"], *cutoff);
    // Both Scopes and both IDs are selected, but (archive, new) is outside the newest two,
    // so its copy is not even a candidate.
    let two = call(
        &mut dispatcher,
        &mut reader,
        "memory.recent",
        json!({"knownAt":cutoff, "query":"nebula", "conversations":2}),
    );
    let ids: BTreeSet<_> = two["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["ref"]["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        BTreeSet::from([&first, &last, &earlier].map(|r| r["id"].as_str().unwrap()))
    );
    assert_eq!(two["candidates"], 3);
    let mut notes_only = scoped(&mut dispatcher, access(&["notes"], &[], None));
    assert_eq!(
        call(&mut dispatcher, &mut notes_only, "memory.recent", json!({}))["conversations"],
        json!([])
    );
    assert_eq!(
        call(
            &mut dispatcher,
            &mut notes_only,
            "memory.recent",
            json!({"query":"nebula"})
        )["hits"],
        json!([])
    );
}

#[test]
fn remembered_pages_readable_knowledge_memories_newest_first() {
    let (_home, paths) = home();
    let mut dispatcher = open(&paths);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let scope = project(&mut dispatcher, &mut admin, "notes")
        .parse()
        .unwrap();
    let shared = project(&mut dispatcher, &mut admin, "shared")
        .parse()
        .unwrap();
    let log = log_scope(&mut dispatcher, &mut admin, "log");
    let second = save(&dispatcher, shared, None, "handbook printing", 20);
    let first = save(&dispatcher, scope, None, "handbook publishing", 30);
    let third = save(&dispatcher, scope, None, "unrelated", 10);
    save(
        &dispatcher,
        log,
        Some(conversation()),
        "handbook conversation",
        40,
    );
    let mut reader = scoped(
        &mut dispatcher,
        access(&["notes", "shared", "log"], &[], None),
    );
    let page = call(
        &mut dispatcher,
        &mut reader,
        "memory.remembered",
        json!({"limit":2}),
    );
    let hits = page["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0]["ref"], first);
    assert_eq!(hits[1]["ref"], second);
    let rest = call(
        &mut dispatcher,
        &mut reader,
        "memory.remembered",
        json!({"limit":2,"cursor":page["nextCursor"]}),
    );
    assert_eq!(rest["hits"].as_array().unwrap().len(), 1);
    assert_eq!(rest["hits"][0]["ref"], third);
    assert_eq!(rest["knownAt"], page["knownAt"]);
    assert!(rest.get("nextCursor").is_none());
    let filtered = call(
        &mut dispatcher,
        &mut reader,
        "memory.remembered",
        json!({"words":"printing"}),
    );
    assert_eq!(filtered["hits"].as_array().unwrap().len(), 1);
    assert_eq!(filtered["hits"][0]["ref"], second);
}

#[test]
fn dashboard_pages_knowledge_and_log_by_last_utterance_at_one_snapshot() {
    let (_home, paths) = home();
    let mut dispatcher = open(&paths);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let log = log_scope(&mut dispatcher, &mut admin, "log");
    let notes = project(&mut dispatcher, &mut admin, "notes")
        .parse()
        .unwrap();
    let shared = conversation();
    let first = save(&dispatcher, log, Some(shared), "opening", 10);
    let last = save(&dispatcher, log, Some(shared), "reply", 40);
    let note = save(&dispatcher, notes, Some(shared), "remember", 30);
    let older = save(&dispatcher, log, Some(conversation()), "older", 20);
    save(&dispatcher, notes, None, "ungrouped", 50);

    let mut all = dashboard_session(&mut dispatcher, "system-read", None);
    let method = "memory.conversations";
    let page = dispatcher.call(&mut all, method, json!({"limit":1}));
    let known_at = &page["knownAt"];
    let row = &page["items"][0];
    assert_eq!(page["items"].as_array().unwrap().len(), 1);
    assert_eq!(row["scopeId"], log.to_string());
    assert_eq!(row["conversationId"], shared.to_string());
    assert_eq!(row["memories"], 2);
    assert_eq!(row["first"]["ref"], first);
    assert_eq!(row["last"]["ref"], last);

    save(&dispatcher, notes, Some(conversation()), "late arrival", 35);
    let mut cursor = page["nextCursor"].clone();
    for expected in [note, older] {
        let next = dispatcher.call(
            &mut all,
            method,
            json!({"knownAt":known_at,"cursor":cursor,"limit":1}),
        );
        assert_eq!(next["knownAt"], *known_at);
        assert_eq!(next["items"].as_array().unwrap().len(), 1);
        assert_eq!(next["items"][0]["last"]["ref"], expected);
        cursor = next["nextCursor"].clone();
    }
    assert!(cursor.is_null());
}

#[test]
fn dashboard_conversations_defaults_to_contract_limit() {
    let (_home, paths) = home();
    let mut dispatcher = open(&paths);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let log = log_scope(&mut dispatcher, &mut admin, "log");
    for i in 0..21 {
        save(
            &dispatcher,
            log,
            Some(conversation()),
            &format!("utterance {i}"),
            i,
        );
    }

    let mut dashboard = dashboard_session(&mut dispatcher, "system-read", None);
    let page = dispatcher.call(&mut dashboard, "memory.conversations", json!({}));
    assert_eq!(page["items"].as_array().unwrap().len(), 20);
    assert!(page["nextCursor"].is_string());
}

#[test]
fn dashboard_conversations_and_context_respect_the_selected_scope() {
    let (_home, paths) = home();
    let mut dispatcher = open(&paths);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let log = log_scope(&mut dispatcher, &mut admin, "log");
    let notes = project(&mut dispatcher, &mut admin, "notes");
    let group = Some(conversation());
    let visible = save(&dispatcher, notes.parse().unwrap(), group, "visible", 10);
    let hidden = save(&dispatcher, log, group, "hidden", 20);
    let mut reader = dashboard_session(&mut dispatcher, "scoped", Some(&notes));
    let method = "memory.conversations";
    let page = dispatcher.call(&mut reader, method, json!({}));
    assert_eq!(page["items"].as_array().unwrap().len(), 1);
    let row = &page["items"][0];
    assert_eq!(row["scopeId"], notes);
    assert_eq!(row["last"]["ref"], visible);
    dispatcher.expect_error(
        "SCOPE_DENIED",
        &mut reader,
        method,
        json!({"scopes":[notes,log.to_string()]}),
    );
    let context = dispatcher.call(
        &mut reader,
        "memory.context",
        json!({"target":row["last"]["ref"],"knownAt":page["knownAt"],"before":50,"after":0}),
    );
    assert_eq!(context["context"]["items"][0]["ref"], visible);
    let missing = dispatcher.call(&mut reader, "memory.context", json!({"target":hidden}));
    assert!(missing["context"].is_null());
    for cursor in [
        "1_2",
        "broken",
        "1_x",
        "1_0",
        "-1_2",
        "999999999999999999999_1",
    ] {
        let response = dispatcher.send(&mut reader, method, json!({"cursor":cursor}));
        assert_error("INVALID_ARGUMENT", &response);
        assert_eq!(response["error"]["data"]["reason"], "INVALID_CURSOR");
    }
}

#[test]
fn conversations_cursor_keeps_snapshot_when_an_older_conversation_moves_ahead() {
    let (_home, paths) = home();
    let mut dispatcher = open(&paths);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let log = log_scope(&mut dispatcher, &mut admin, "log");
    let a = conversation();
    let b = conversation();
    save(&dispatcher, log, Some(a), "A", 30);
    let original = save(&dispatcher, log, Some(b), "B", 20);
    let mut reader = dashboard_session(&mut dispatcher, "system-read", None);
    let method = "memory.conversations";
    let first = dispatcher.call(&mut reader, method, json!({"limit":1}));
    assert_eq!(first["items"][0]["conversationId"], a.to_string());

    save(&dispatcher, log, Some(b), "B again", 40);
    let next = dispatcher.call(&mut reader, method, json!({"cursor":first["nextCursor"]}));
    assert_eq!(next["knownAt"], first["knownAt"]);
    assert_eq!(next["items"].as_array().unwrap().len(), 1);
    assert_eq!(next["items"][0]["conversationId"], b.to_string());
    assert_eq!(next["items"][0]["last"]["ref"], original);
    assert!(next.get("nextCursor").is_none());
}

#[test]
fn conversations_cursor_is_bound_to_known_at_and_readable_scopes() {
    let (_home, paths) = home();
    let mut dispatcher = open(&paths);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let log = log_scope(&mut dispatcher, &mut admin, "log");
    let notes = project(&mut dispatcher, &mut admin, "notes");
    save(&dispatcher, log, Some(conversation()), "A", 30);
    save(&dispatcher, log, Some(conversation()), "B", 20);
    let mut reader = dashboard_session(&mut dispatcher, "system-read", None);
    let method = "memory.conversations";
    let first = dispatcher.call(
        &mut reader,
        method,
        json!({"limit":1,"scopes":[log.to_string()]}),
    );
    let cursor = &first["nextCursor"];
    let mismatch = dispatcher.send(
        &mut reader,
        method,
        json!({"cursor":cursor,"scopes":[log.to_string()],"knownAt":records::date(1)}),
    );
    assert_error("INVALID_ARGUMENT", &mismatch);
    assert_eq!(mismatch["error"]["data"]["reason"], "KNOWN_AT_MISMATCH");

    let explicit_first = dispatcher.call(
        &mut reader,
        method,
        json!({
            "limit":1,
            "scopes":[log.to_string()],
            "knownAt":first["knownAt"],
        }),
    );
    let omitted_known_at = dispatcher.send(
        &mut reader,
        method,
        json!({"cursor":explicit_first["nextCursor"],"scopes":[log.to_string()]}),
    );
    assert_error("INVALID_ARGUMENT", &omitted_known_at);
    assert_eq!(
        omitted_known_at["error"]["data"]["reason"],
        "KNOWN_AT_MISMATCH"
    );

    let changed = json!({"cursor":cursor,"scopes":[notes]});
    let invalid = dispatcher.send(&mut reader, method, changed.clone());
    assert_error("INVALID_ARGUMENT", &invalid);
    assert_eq!(invalid["error"]["data"]["reason"], "INVALID_CURSOR");

    let implicit_first = dispatcher.call(&mut reader, method, json!({"limit":1}));
    project(&mut dispatcher, &mut admin, "added");
    let changed_implicit_scopes = dispatcher.send(
        &mut reader,
        method,
        json!({"cursor":implicit_first["nextCursor"]}),
    );
    assert_error("INVALID_ARGUMENT", &changed_implicit_scopes);
    assert_eq!(
        changed_implicit_scopes["error"]["data"]["reason"],
        "INVALID_CURSOR"
    );

    let mut restricted = dashboard_session(&mut dispatcher, "scoped", Some(&log.to_string()));
    dispatcher.expect_error("SCOPE_DENIED", &mut restricted, method, changed);
}

#[test]
fn conversations_cursor_expires_after_restore() {
    let (_home, paths) = home();
    let mut dispatcher = open(&paths);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let log = log_scope(&mut dispatcher, &mut admin, "log");
    save(&dispatcher, log, Some(conversation()), "A", 30);
    save(&dispatcher, log, Some(conversation()), "B", 20);
    let backup = call(
        &mut dispatcher,
        &mut admin,
        "admin.backup.create",
        json!({"kind":"manual","format":"database"}),
    );
    let mut reader = dashboard_session(&mut dispatcher, "system-read", None);
    let method = "memory.conversations";
    let first = dispatcher.call(&mut reader, method, json!({"limit":1}));
    let id = &backup["backupId"];
    let restored = call(
        &mut dispatcher,
        &mut admin,
        "admin.backup.restore",
        json!({"backupId":id,"confirmedBackupId":id}),
    );
    assert_eq!(restored["status"], "restored");

    let mut reader = dashboard_session(&mut dispatcher, "system-read", None);
    let stale = dispatcher.send(&mut reader, method, json!({"cursor":first["nextCursor"]}));
    assert_error("INVALID_ARGUMENT", &stale);
    assert_eq!(stale["error"]["data"]["reason"], "CURSOR_EXPIRED");
}
