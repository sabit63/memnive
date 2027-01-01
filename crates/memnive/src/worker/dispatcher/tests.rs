use super::*;
use crate::{
    keys::{self, FINGERPRINT_KEY, MemoryKeyStore},
    platform::{
        config,
        directories::{CodexDirectoryStore, DirectoryStore, match_key},
        ensure_private_directory,
    },
};
use memnive_core::{ScopeId, testing::TestDb};
use memnive_protocol::{
    access::MemoryAccess,
    contract::compile,
    session::{Session, valid_hello_output},
};
use serde_json::Value;
use std::{collections::BTreeSet, fs, path::Path};

pub(super) fn home() -> (tempfile::TempDir, PlatformPaths) {
    let home = tempfile::tempdir().unwrap();
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    MemoryKeyStore::for_home(home.path())
        .unwrap()
        .ensure_base_keys()
        .unwrap();
    (home, paths)
}

fn open(paths: &PlatformPaths) -> CoreDispatcher<'_> {
    CoreDispatcher::new(paths, Storage::open(paths))
}

fn serve(d: &mut CoreDispatcher<'_>) -> Arc<crate::platform::WorkerLease> {
    let settings = crate::WorkerSettings::serve(12345).unwrap();
    crate::WorkerSettings::replace(d.paths, Some(&settings)).unwrap();
    let lease = Arc::new(crate::platform::WorkerLease::acquire(d.paths).unwrap());
    d.registry = Some(Arc::new(relay::Registry::open(&lease).unwrap()));
    lease
}

fn terminal_settings() -> crate::WorkerSettings {
    serde_json::from_value(json!({"schemaVersion":1,"upstream":{
        "registrationId":Uuid::now_v7(),"token":"a".repeat(64),"host":"localhost","port":1
    }}))
    .unwrap()
}

fn terminal_peer() -> (tokio::sync::watch::Sender<()>, relay::WorkerPeer) {
    let (signal, revoked) = tokio::sync::watch::channel(());
    let peer = relay::WorkerPeer {
        registration: Uuid::now_v7().to_string(),
        revoked,
        environment: memnive_protocol::relay::Environment {
            id: Uuid::now_v7().to_string(),
            name: "terminal".into(),
            os: "Linux".into(),
            os_version: "6".into(),
        },
    };
    (signal, peer)
}

fn request(method: &str, params: Value, request_id: Uuid) -> Value {
    let mut request =
        json!({"jsonrpc":"2.0","id":request_id,"requestId":request_id,"method":method});
    request["params"] = params;
    request
}

fn send(
    dispatcher: &mut CoreDispatcher<'_>,
    session: &mut Session,
    method: &str,
    params: Value,
) -> Value {
    send_with_settings(dispatcher, session, method, params, None)
}

fn send_with_settings(
    dispatcher: &mut CoreDispatcher<'_>,
    session: &mut Session,
    method: &str,
    params: Value,
    read_settings: Option<history::ReadSettings>,
) -> Value {
    let request = request(method, params, Uuid::now_v7());
    let (response, deferred) =
        crate::worker::runtime::receive(session, dispatcher, &request).unwrap();
    match deferred {
        Some(operation) => crate::worker::runtime::tests::run_deferred(
            dispatcher,
            operation,
            response,
            &request,
            dispatcher.cancel.clone(),
            read_settings,
        ),
        None => response.value,
    }
}

fn returned(method: &str, response: &Value) -> Value {
    let output = &response["result"]["value"];
    assert_eq!(response["result"]["ok"], true, "{method}: {response}");
    assert!(operation_output(method, output), "{method}: {output}");
    output.clone()
}

pub(super) fn call(
    dispatcher: &mut CoreDispatcher<'_>,
    session: &mut Session,
    method: &str,
    params: Value,
) -> Value {
    returned(method, &send(dispatcher, session, method, params))
}

impl CoreDispatcher<'_> {
    fn call(&mut self, session: &mut Session, method: &str, params: Value) -> Value {
        call(self, session, method, params)
    }
    fn send(&mut self, session: &mut Session, method: &str, params: Value) -> Value {
        send(self, session, method, params)
    }
    fn expect_error(&mut self, code: &str, session: &mut Session, method: &str, params: Value) {
        assert_error(code, &self.send(session, method, params));
    }
}

fn hello(dispatcher: &mut CoreDispatcher<'_>, input: Value) -> (Session, Value) {
    let mut session = Session::default();
    let response = send(dispatcher, &mut session, "system.hello", input);
    assert!(valid_hello_output(&response["result"]), "{response}");
    (session, response["result"].clone())
}

fn dashboard_session(
    dispatcher: &mut CoreDispatcher<'_>,
    kind: &str,
    scope: Option<&str>,
) -> Session {
    let mut greeting =
        json!({"protocolVersion":1,"connectionKind":kind,"client":{"kind":"dashboard"}});
    if let Some(scope) = scope {
        greeting["scopeId"] = json!(scope);
    }
    hello(dispatcher, greeting).0
}

fn access(reads: &[&str], writes: &[&str], default: Option<&str>) -> Value {
    json!(MemoryAccess {
        read_scopes: reads.iter().map(|name| (*name).to_owned()).collect(),
        write_scopes: writes.iter().map(|name| (*name).to_owned()).collect(),
        write_scope: default.map(str::to_owned),
        capture_scope: None,
    })
}

fn scoped(dispatcher: &mut CoreDispatcher<'_>, memory_access: Value) -> Session {
    let mut input = json!({
        "protocolVersion":1,"connectionKind":"scoped","client":{"kind":"mcp","adapterId":"personal:conversation"},
        "externalSessionId":"session-123",
    });
    input["memoryAccess"] = memory_access;
    hello(dispatcher, input).0
}

pub(super) fn cli(dispatcher: &mut CoreDispatcher<'_>, kind: &str) -> Session {
    hello(
        dispatcher,
        json!({"protocolVersion":1,"connectionKind":kind,"client":{"kind":"cli"}}),
    )
    .0
}

#[test]
fn permitted_operations_have_dispatch_routes_and_valid_minimum_inputs() {
    use memnive_protocol::methods::PERMISSIONS;

    let inputs: Value = serde_json::from_str(include_str!("../operation_inputs.json")).unwrap();
    assert_eq!(inputs.as_object().unwrap().len(), PERMISSIONS.len() + 1);
    let (_home, paths) = home();
    let mut dispatcher = open_with_global(&paths);
    let (_, admin) = hello(
        &mut dispatcher,
        json!({"protocolVersion":1,"connectionKind":"global-admin","client":{"kind":"cli"}}),
    );
    for &(method, ..) in PERMISSIONS {
        assert_eq!(
            handles(method),
            method != "dashboard.admin.execute.v1",
            "unexpected dispatch route for {method}"
        );
        let input = inputs
            .get(method)
            .unwrap_or_else(|| panic!("missing minimum input for {method}"));
        if method != "dashboard.admin.execute.v1" {
            assert!(operation_input(method, input), "{method}: {input}");
            // Exercise the actual match arms. A missing route falls through
            // to admin_scope, where an unknown operation is unreachable.
            let result = dispatcher.execute_operation(
                method,
                input,
                &json!(Uuid::now_v7()),
                &admin,
                &Value::Null,
            );
            if let Err(error) = result {
                assert_ne!(error.code, "INTERNAL", "{method}: {error:?}");
            }
            dispatcher.deferred.take();
        }
    }
    assert!(operation_input("system.hello", &inputs["system.hello"]));
}

#[test]
fn settings_default_validate_and_reset() {
    let (_home, paths) = home();
    let mut dispatcher = open(&paths);
    let mut admin = cli(&mut dispatcher, "global-admin");
    dispatcher.close_core();
    let error = dispatcher.send(&mut admin, "admin.search.cache.clear", json!({}));
    assert_error("STORAGE_UNAVAILABLE", &error);
    for (key, default, patches, invalid_values) in [
        (
            "personaFullContextInterval",
            json!(0),
            vec![
                (json!(1.0), json!(1)),
                (json!(u32::MAX), json!(u32::MAX)),
                (json!(0), json!(0)),
            ],
            vec![
                json!(-1),
                json!(4294967296_u64),
                json!(1.5),
                json!("2"),
                Value::Null,
            ],
        ),
        (
            "queryVectorCache",
            json!(true),
            vec![(json!(false), json!(false))],
            vec![json!(1), json!("false"), Value::Null],
        ),
        (
            "generationConcurrency",
            json!(4),
            vec![
                (json!(1), json!(1)),
                (json!(8), json!(8)),
                (json!(2.0), json!(2)),
            ],
            vec![json!(0), json!(9), json!(2.5), json!("2"), Value::Null],
        ),
    ] {
        let get = |d: &mut CoreDispatcher<'_>, a: &mut Session| {
            call(d, a, "admin.config.get", json!({"key":key}))["value"].clone()
        };
        assert_eq!(get(&mut dispatcher, &mut admin), default);
        let list = dispatcher.call(&mut admin, "admin.config.list", json!({}));
        assert!(
            list["values"]
                .as_array()
                .unwrap()
                .contains(&json!({"key":key,"value":default}))
        );
        for (value, expected) in patches {
            dispatcher.call(
                &mut admin,
                "admin.config.init",
                json!({"configPatch":{(key):value}}),
            );
            assert_eq!(get(&mut dispatcher, &mut admin), expected);
            if key == "generationConcurrency" {
                assert_eq!(
                    json!(dispatcher.config().unwrap().generation_concurrency()),
                    expected
                );
            }
        }
        for value in invalid_values {
            let invalid = json!({"schemaVersion":1,"revision":0,(key):value});
            let Err(config::Error::Invalid { issues, .. }) =
                config::parse(&paths.root.join("config.json"), &invalid)
            else {
                panic!("expected a configuration issue for {value}");
            };
            assert_eq!(issues.len(), 1);
            assert_eq!(issues[0]["code"], "INVALID_VALUE");
            assert_eq!(issues[0]["field"], key);
        }
        dispatcher.call(&mut admin, "admin.config.reset", json!({}));
        assert_eq!(get(&mut dispatcher, &mut admin), default);
    }
    for (key, value) in [
        ("personaFullContextInterval", json!(4294967296_u64)),
        ("personaFullContextInterval", Value::Null),
        ("queryVectorCache", json!(1)),
        ("queryVectorCache", Value::Null),
        ("generationConcurrency", Value::Null),
    ] {
        let rejected = dispatcher.send(
            &mut admin,
            "admin.config.init",
            json!({"configPatch":{(key):value}}),
        );
        assert_error("INVALID_ARGUMENT", &rejected);
    }
}

#[test]
fn system_status_reports_pending_capture_counts() {
    let (_home, paths) = home();
    let pending = paths.root.join("capture/pending");
    fs::create_dir_all(&pending).unwrap();
    fs::write(
        pending.join(format!(
            "{}-{:020}-01900000-0000-7000-8000-000000000001.json",
            "a".repeat(64),
            1
        )),
        b"123",
    )
    .unwrap();

    let mut dispatcher = open(&paths);
    let mut system = cli(&mut dispatcher, "system-read");
    let status = dispatcher.call(&mut system, "system.status", json!({}));
    assert_eq!(
        status["ingestion"],
        json!({"pendingCount":1,"pendingBytes":3})
    );

    #[cfg(unix)]
    {
        fs::remove_dir_all(&pending).unwrap();
        fs::write(&pending, b"not a directory").unwrap();
        dispatcher.expect_error("INTERNAL", &mut system, "system.status", json!({}));
    }
}

#[test]
fn worker_hello_outputs_match_all_v1_connection_kinds() {
    let (_home, paths) = home();
    let mut dispatcher = open(&paths);
    for kind in ["global-admin", "system-read", "scoped"] {
        let (_, result) = hello(
            &mut dispatcher,
            json!({"protocolVersion":1,"connectionKind":kind,"client":{"kind":"cli"}}),
        );
        assert_eq!(result["connectionKind"], kind);
        assert_eq!(result["protocolVersion"], 1);
    }
}

fn project(dispatcher: &mut CoreDispatcher<'_>, admin: &mut Session, name: &str) -> String {
    call(
        dispatcher,
        admin,
        "admin.scope.create",
        json!({"name":name}),
    )["scopeId"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn named_log(
    dispatcher: &mut CoreDispatcher<'_>,
    admin: &mut Session,
    name: &str,
    paths: &[&Path],
) -> Value {
    let main = project(dispatcher, admin, &format!("{name}-main"));
    let log = call(
        dispatcher,
        admin,
        "admin.scope.create",
        json!({"logOf":main,"paths":paths,"allowCapture":true}),
    );
    call(
        dispatcher,
        admin,
        "admin.scope.update",
        json!({"scopeId":log["scopeId"],"name":name}),
    );
    log
}

fn open_with_global(paths: &PlatformPaths) -> CoreDispatcher<'_> {
    let dispatcher = open(paths);
    dispatcher
        .core()
        .unwrap()
        .create_scope("global", &[], &[], &Cancel::new())
        .unwrap();
    dispatcher
}

fn assert_error(code: &str, response: &Value) {
    assert_eq!(response["error"]["data"]["code"], code, "{response}");
    assert!(
        compile(
            serde_json::from_str(include_str!(
                "../../../../../contracts/generated/ipc/error-response.schema.v1.json"
            ))
            .unwrap()
        )
        .is_valid(response),
        "{response}"
    );
}

#[test]
fn session_drops_deleted_grants_even_after_recreation_by_name() {
    let (_home, paths) = home();
    let mut d = open(&paths);
    let mut admin = cli(&mut d, "global-admin");
    let main = project(&mut d, &mut admin, "work");
    let log = named_log(&mut d, &mut admin, "archive", &[])["scopeId"].clone();
    let mut grant = access(&["work", "archive"], &["work"], Some("work"));
    grant["captureScope"] = json!("archive");
    let mut session = scoped(&mut d, grant);
    let before = d.call(&mut session, "session.get", json!({}));
    assert_eq!(before["capture"], true);
    assert!(before["writeScope"].is_object());
    let core = d.core().unwrap();
    for (id, name) in [(main.as_str(), "work"), (log.as_str().unwrap(), "archive")] {
        core.delete_scope(id.parse().unwrap(), &d.cancel).unwrap();
        core.create_scope(name, &[], &[], &d.cancel).unwrap();
    }
    let after = d.call(&mut session, "session.get", json!({}));
    assert_eq!(after["readScopes"], json!([]));
    assert_eq!(after["writeScopes"], json!([]));
    assert!(after.get("writeScope").is_none());
    assert!(after.get("captureScope").is_none());
    assert_eq!(after["capture"], false);
    assert_eq!(after["readOnly"], true);
}

#[test]
fn search_find_export_and_session_enforce_scope_grants() {
    let (_home, paths) = home();
    let mut dispatcher = open(&paths);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let work = project(&mut dispatcher, &mut admin, "work");
    let private = project(&mut dispatcher, &mut admin, "private");
    let mut all = scoped(
        &mut dispatcher,
        access(&["work", "private"], &["work", "private"], Some("work")),
    );
    let mut work_ids = BTreeSet::new();
    for n in 0..5 {
        let saved = dispatcher.call(
            &mut all,
            "memory.remember",
            json!({"body":format!("asteroid note {n}")}),
        );
        work_ids.insert(saved["id"].as_str().unwrap().to_owned());
    }
    let secret = dispatcher.call(
        &mut all,
        "memory.remember",
        json!({"scope":private,"body":"asteroid private document"}),
    )["id"]
        .clone();

    let mut reader = scoped(
        &mut dispatcher,
        access(&["work", "missing"], &["work", "missing"], Some("work")),
    );
    let session = dispatcher.call(&mut reader, "session.get", json!({}));
    assert_eq!(session["readScopes"][0]["id"], work);
    assert_eq!(session["writeScopes"][0]["id"], work);
    assert_eq!(session["writeScope"]["id"], work);
    assert_eq!(
        session["diagnostics"][0],
        json!({"code":"NOT_FOUND","values":{"scope":"missing"}})
    );
    let search = dispatcher.call(&mut reader, "memory.search", json!({"query":"asteroid"}));
    assert_eq!(search["candidates"], 5);
    assert_eq!(
        search["searchRoute"],
        json!({"lexical":true,"semantic":"disabled"})
    );
    assert!(
        search["hits"]
            .as_array()
            .unwrap()
            .iter()
            .all(|hit| hit["scopeId"] == work)
    );
    dispatcher.expect_error(
        "SCOPE_DENIED",
        &mut reader,
        "memory.search",
        json!({"query":"asteroid","scopes":[work,private]}),
    );
    dispatcher.expect_error(
        "SCOPE_DENIED",
        &mut reader,
        "memory.remember",
        json!({"scope":private,"body":"blocked"}),
    );
    assert_eq!(
        dispatcher.call(
            &mut reader,
            "memory.get",
            json!({"target":{"kind":"memory","id":secret}})
        ),
        json!({"record":null})
    );

    let mut found = BTreeSet::new();
    let mut query = json!({"words":"asteroid","limit":2,"scopes":[work]});
    loop {
        let page = dispatcher.call(&mut reader, "memory.find", query.clone());
        for hit in page["hits"].as_array().unwrap() {
            assert!(found.insert(hit["ref"]["id"].as_str().unwrap().to_owned()));
        }
        let Some(cursor) = page.get("nextCursor") else {
            break;
        };
        query["cursor"] = cursor.clone();
    }
    assert_eq!(found, work_ids);
    let first = work_ids.first().unwrap();
    let exported = dispatcher.call(&mut reader, "memory.export", json!({"ids":[secret,first]}));
    assert_eq!(exported["items"].as_array().unwrap().len(), 1);
    assert_eq!(exported["items"][0]["attributes"]["inputId"], *first);
    let mut system = cli(&mut dispatcher, "system-read");
    let search = dispatcher.call(&mut system, "memory.search", json!({"query":"asteroid"}));
    assert_eq!(search["candidates"], 6);
    dispatcher.expect_error(
        "SCOPE_DENIED",
        &mut system,
        "memory.remember",
        json!({"scope":work,"body":"blocked"}),
    );

    let mut empty = scoped(&mut dispatcher, access(&[], &[], None));
    assert_eq!(
        dispatcher.call(&mut empty, "memory.search", json!({"query":"asteroid"}))["candidates"],
        0
    );
    let response = dispatcher.send(
        &mut reader,
        "memory.find",
        json!({"words":"asteroid","cursor":"malformed"}),
    );
    assert_error("INVALID_ARGUMENT", &response);
    assert_eq!(response["error"]["data"]["reason"], "INVALID_CURSOR");
}

#[test]
fn find_and_search_filter_by_the_source_tag_used_to_remember() {
    let (_home, paths) = home();
    let mut dispatcher = open_with_global(&paths);
    let mut session = scoped(
        &mut dispatcher,
        access(&["global"], &["global"], Some("global")),
    );
    let source = "Authorization: Bearer abcdefghijklmnop";
    let selected = dispatcher.call(
        &mut session,
        "memory.remember",
        json!({"body":"asteroid","sourceTag":source}),
    );
    dispatcher.call(
        &mut session,
        "memory.remember",
        json!({"body":"asteroid diary","sourceTag":"diary"}),
    );
    for (method, input) in [
        ("memory.find", json!({"sourceTag":source})),
        (
            "memory.search",
            json!({"query":"asteroid","sourceTag":source}),
        ),
    ] {
        let page = dispatcher.call(&mut session, method, input);
        let hits = page["hits"].as_array().unwrap();
        assert_eq!(hits.len(), 1, "{method}: {page}");
        assert_eq!(hits[0]["ref"]["id"], selected["id"]);
        let stored = hits[0]["record"]["attributes"]["sourceTag"]
            .as_str()
            .unwrap();
        assert!(stored.starts_with("Authorization: Bearer [REDACTED:bearer_token:"));
    }

    fs::rename(paths.root.join("keys"), paths.root.join("keys-unavailable")).unwrap();
    for (method, input) in [
        ("memory.find", json!({"words":"asteroid"})),
        ("memory.search", json!({"query":"asteroid"})),
    ] {
        let page = dispatcher.call(&mut session, method, input);
        assert_eq!(page["hits"].as_array().unwrap().len(), 2, "{method}");
    }
}

#[test]
fn search_filters_by_record_time_and_ranks_by_recency_or_proximity() {
    let (_home, paths) = home();
    let mut dispatcher = open_with_global(&paths);
    let mut session = scoped(
        &mut dispatcher,
        access(&["global"], &["global"], Some("global")),
    );
    let older_utterance = "2020-01-01T00:00:00Z";
    let newer_utterance = "2020-02-01T00:00:00Z";
    let first = dispatcher.call(
        &mut session,
        "memory.remember",
        json!({"body":"asteroid alpha","occurredAt":newer_utterance,
               "conversationId":"00000000-0000-4000-8000-000000000001"}),
    );
    let since =
        dispatcher.call(&mut session, "memory.search", json!({"query":"asteroid"}))["knownAt"]
            .clone();
    let second = dispatcher.call(
        &mut session,
        "memory.remember",
        json!({"body":"asteroid bravo","occurredAt":older_utterance,
               "conversationId":"00000000-0000-4000-8000-000000000002"}),
    );
    let mut search = |input| dispatcher.call(&mut session, "memory.search", input);
    let hit_ids = |page: &Value| {
        page["hits"]
            .as_array()
            .unwrap()
            .iter()
            .map(|hit| hit["ref"]["id"].clone())
            .collect::<Vec<_>>()
    };
    let baseline = search(json!({"query":"asteroid"}));
    assert_eq!(
        hit_ids(&baseline),
        [first["id"].clone(), second["id"].clone()]
    );

    let at = &baseline["knownAt"];
    let filtered = search(json!({"query":"asteroid","knownSince":since,"knownAt":at}));
    assert_eq!(hit_ids(&filtered), [second["id"].clone()]);

    // Separate conversations keep both text scores tied. Each preference alone
    // puts the second Memory first.
    for ranking in [
        json!({"recency":"recorded"}),
        json!({"nearTime":older_utterance}),
    ] {
        let ranked = search(json!({"query":"asteroid","ranking":ranking}));
        assert_eq!(
            hit_ids(&ranked),
            [second["id"].clone(), first["id"].clone()]
        );
    }

    let invalid = dispatcher.send(
        &mut session,
        "memory.search",
        json!({"query":"asteroid","knownSince":at,"knownAt":since}),
    );
    assert_error("INVALID_ARGUMENT", &invalid);
}

#[test]
fn ordinary_uuid_v8_conversations_accept_distinct_memories() {
    let (_home, paths) = home();
    let mut dispatcher = open_with_global(&paths);
    let mut session = scoped(
        &mut dispatcher,
        access(&["global"], &["global"], Some("global")),
    );
    let [first, second] = ["first", "second"].map(|body| {
        dispatcher.call(
            &mut session,
            "memory.remember",
            json!({"conversationId":"4d525631-0000-8000-8000-000000000001","body":body}),
        )
    });
    assert_ne!(first["id"], second["id"]);
}

#[test]
fn remember_redacts_and_retries_and_get_preserves_utf8() {
    let (_home, paths) = home();
    let mut dispatcher = open_with_global(&paths);
    let mut session = scoped(
        &mut dispatcher,
        access(&["global"], &["global"], Some("global")),
    );
    let boundary_body = format!("{}漢🙂{}", "abc ".repeat(65_535), " xyz".repeat(65_537));
    let first = dispatcher.call(
        &mut session,
        "memory.remember",
        json!({"body":boundary_body,"sourceTag":""}),
    );
    let input = json!({"target":{"kind":"memory","id":first["id"]}});
    let mut next = input.clone();
    let mut joined = String::new();
    let mut end = 0;
    let mut pages = 0;
    loop {
        let value = dispatcher.call(&mut session, "memory.get", next);
        let record = &value["record"];
        let part = record["body"].as_str().unwrap();
        assert!(part.len() <= 256 * 1024);
        assert!(record["attributes"].get("sourceTag").is_none());
        let range = &record["bodyRange"];
        assert_eq!(range["start"], end);
        end += part.chars().count();
        assert_eq!(range["end"], end);
        assert_eq!(range["total"], boundary_body.chars().count());
        joined.push_str(part);
        pages += 1;
        let Some(cursor) = record.get("nextCursor") else {
            break;
        };
        next = input.clone();
        next["cursor"] = cursor.clone();
    }
    assert_eq!(pages, 3);
    assert_eq!(joined, boundary_body);

    let token = "ghp_synthetic12345678901234567890";
    for secret in [token, "sk-aaaaaaaaaaaaa"] {
        let reply = dispatcher.send(
            &mut session,
            "memory.remember",
            json!({"body":"text","speaker":secret}),
        );
        assert_error("INVALID_ARGUMENT", &reply);
        assert!(!reply.to_string().contains(secret));
    }
    let speaker = "Ada ".repeat(31) + "Lynn";
    let params = json!({"body":format!("token {token}"),"sourceTag":format!("source {token}"),"speaker":speaker});
    let request_id = Uuid::now_v7();
    let remember = request("memory.remember", params, request_id);
    let saved = returned(
        "memory.remember",
        &session.receive(&remember, &mut dispatcher).unwrap(),
    );
    let mut reconnected = scoped(
        &mut dispatcher,
        access(&["global"], &["global"], Some("global")),
    );
    let resent = returned(
        "memory.remember",
        &reconnected.receive(&remember, &mut dispatcher).unwrap(),
    );
    assert_eq!(resent, saved);
    let exported = dispatcher.call(
        &mut session,
        "memory.export",
        json!({"ids":[saved["id"],first["id"]]}),
    );
    let redacted = &exported["items"][0];
    assert!(redacted["body"].as_str().unwrap().contains("[REDACTED:"));
    assert!(!redacted["body"].as_str().unwrap().contains(token));
    assert!(
        !redacted["attributes"]["sourceTag"]
            .as_str()
            .unwrap()
            .contains(token)
    );
    assert_eq!(redacted["attributes"]["speaker"], speaker);
    assert_eq!(exported["items"][1]["body"], boundary_body);
}

#[test]
fn relay_jsonl_import_stops_after_purge_between_batches() {
    use memnive_protocol::relay::Transfer;
    let (_home, paths) = home();
    let mut d = open(&paths);
    let mut admin = cli(&mut d, "global-admin");
    let scope = project(&mut d, &mut admin, "work");
    let scope_id = scope.parse().unwrap();
    let row = memnive_core::SaveInput {
        scope_id,
        environment_id: d.environment_id().unwrap(),
        body: "original".into(),
        time_zone: None,
        speaker: None,
        occurred_at: Some(1),
        source_tag: None,
        conversation_id: None,
        dedupe_key: None,
    };
    let original = d.core().unwrap().save(&row, &d.cancel).unwrap();
    let (_signal, peer) = terminal_peer();
    d.context = relay::Context::Peer(peer.environment, peer.revoked);
    let (_admin, hello) = hello(
        &mut d,
        json!({"protocolVersion":1,"connectionKind":"global-admin","client":{"kind":"cli"}}),
    );
    d.context = relay::Context::Local;
    let request = request(
        "admin.data.import",
        json!({"source":"terminal","scopeMappings":{(scope.as_str()):scope}}),
        Uuid::now_v7(),
    );
    let import = |d: &CoreDispatcher<'_>, key: String| {
        d.transfer(
            &request,
            &hello,
            hello["generation"].as_str().unwrap(),
            Transfer::Import {
                rows: vec![transfer::row(&row, key)],
                destination: None,
            },
        )
    };
    let first = import(&d, Uuid::now_v7().to_string()).unwrap();
    assert_eq!(first["outcomes"], json!(["saved"]));
    let purge = d.call(
        &mut admin,
        "admin.data.purge",
        json!({"scopeId":scope,"confirmedScopeId":scope}),
    );
    assert_eq!(purge["recordCount"], 2);
    let error = import(&d, original.to_string()).unwrap_err();
    assert_eq!(error.code, "CONFLICT");
    assert_eq!(error.values.unwrap()["confirmedSaved"], 1);
    assert!(
        d.core()
            .unwrap()
            .export_memories(scope_id, 10, None, &d.cancel)
            .unwrap()
            .memories
            .is_empty()
    );
}

#[test]
fn relay_export_conflicts_only_after_forget_executes() {
    use memnive_protocol::relay::{Transfer, TransferReply};

    let (_home, paths) = home();
    let mut dispatcher = open_with_global(&paths);
    let mut writer = scoped(
        &mut dispatcher,
        access(&["global"], &["global"], Some("global")),
    );
    let saved: Vec<_> = (0..=128)
        .map(|i| {
            dispatcher.call(
                &mut writer,
                "memory.remember",
                json!({"body":format!("entry {i}")}),
            )["id"]
                .clone()
        })
        .collect();
    let ids = [&saved[0], &saved[128]];
    let (_admin, hello) = hello(
        &mut dispatcher,
        json!({"protocolVersion":1,"connectionKind":"global-admin","client":{"kind":"cli"}}),
    );
    let targets = ids.map(|id| json!({"kind":"memory","id":id}));
    let preview = dispatcher.call(
        &mut writer,
        "memory.forget",
        json!({"mode":"preview","targets":targets}),
    );
    let export = |dispatcher: &CoreDispatcher<'_>, after| {
        dispatcher.jsonl_transfer(
            "admin.data.export",
            &json!({"scopeId":preview["scope"]}),
            &dispatcher.connections[hello["connectionId"].as_str().unwrap()],
            Transfer::Export { after },
        )
    };
    let TransferReply::Export { page } = export(&dispatcher, None).unwrap() else {
        panic!("expected a page")
    };
    assert!(page.next.is_some());
    dispatcher.call(&mut writer, "memory.forget", json!({"mode":"execute","scope":preview["scope"],"ids":ids,"confirmation":preview["confirmation"]}));
    assert_eq!(
        export(&dispatcher, page.next).err().unwrap().code,
        "CONFLICT"
    );
}

#[test]
fn forget_confirmation_is_bound_to_scope_ids_generation_and_time() {
    let (_home, paths) = home();
    let mut dispatcher = open_with_global(&paths);
    let mut scoped_writer = scoped(
        &mut dispatcher,
        access(&["global"], &["global"], Some("global")),
    );
    let saved = dispatcher.call(
        &mut scoped_writer,
        "memory.remember",
        json!({"body":"to forget"}),
    )["id"]
        .clone();
    let target = json!({"kind":"memory","id":saved});
    let preview = dispatcher.call(
        &mut scoped_writer,
        "memory.forget",
        json!({"mode":"preview","targets":[target,target]}),
    );
    assert_eq!(preview["items"].as_array().unwrap().len(), 1);
    assert_eq!(preview["notices"][0]["code"], "KNOWLEDGE_REBUILT");
    let mut execute = json!({"mode":"execute","scope":preview["scope"],"ids":[saved,saved],"confirmation":preview["confirmation"]});
    let mut reader = scoped(&mut dispatcher, access(&["global"], &[], None));
    dispatcher.expect_error(
        "SCOPE_DENIED",
        &mut reader,
        "memory.forget",
        execute.clone(),
    );

    let Storage::Available { generation, .. } = &dispatcher.storage else {
        panic!("test database is available")
    };
    let scope: ScopeId = preview["scope"].as_str().unwrap().parse().unwrap();
    let ids = BTreeSet::from([saved.as_str().unwrap().parse().unwrap()]);
    let key = MemoryKeyStore::for_home(&paths.home)
        .unwrap()
        .read(FINGERPRINT_KEY)
        .unwrap()
        .unwrap();
    let expired = records::date(chrono::Utc::now().timestamp_millis() - 3_600_001);
    let message = write::confirmation_message(scope, &ids, generation, &expired).unwrap();
    let mut old = execute.clone();
    old["confirmation"] = json!({"issuedAt":expired,"hmac":crate::encoding::hex(&keys::digest(&key,FINGERPRINT_KEY,&message))});
    let mut altered_time = execute.clone();
    let issued = records::time(&execute["confirmation"]["issuedAt"])
        .unwrap()
        .unwrap();
    altered_time["confirmation"]["issuedAt"] = records::date(issued - 1);
    let mut altered_ids = execute.clone();
    altered_ids["ids"] = json!([]);
    for changed in [old, altered_time, altered_ids] {
        let response = dispatcher.send(&mut scoped_writer, "memory.forget", changed);
        assert_error("CONFLICT", &response);
        assert_eq!(response["error"]["data"]["reason"], "CONFIRMATION_REQUIRED");
    }

    drop(dispatcher);
    let mut dispatcher = open(&paths);
    let mut scoped_writer = scoped(
        &mut dispatcher,
        access(&["global"], &["global"], Some("global")),
    );
    let obsolete = dispatcher.send(&mut scoped_writer, "memory.forget", execute.clone());
    assert_error("CONFLICT", &obsolete);
    let current = dispatcher.call(
        &mut scoped_writer,
        "memory.forget",
        json!({"mode":"preview","targets":[target]}),
    );
    execute["confirmation"] = current["confirmation"].clone();
    let forgotten = dispatcher.call(&mut scoped_writer, "memory.forget", execute.clone());
    assert_eq!(forgotten["ids"], json!([saved]));
    let repeated = dispatcher.call(&mut scoped_writer, "memory.forget", execute);
    assert_eq!(repeated["ids"], json!([]));
}

#[test]
fn knowledge_get_sources_topic_list_search_and_rebuild_use_core() {
    let (_home, paths) = home();
    ensure_private_directory(&paths.root.join("data")).unwrap();
    let db = TestDb::new();
    let work = db.scope("work");
    let outside = db.scope("outside");
    let memory = db.memory(work, "星🙂 evidence");
    let other = db.memory(outside, "outside evidence");
    let claim = db.claim(work, "quasar claim", &[memory]);
    let other_claim = db.claim(outside, "quasar private", &[other]);
    let topic = db.topic(work, "quasar topic", &[claim]);
    let entity = db.entity(work, "quasar", Some("an entity"), &[(claim, true)]);
    db.backup(&paths.database, &Cancel::new()).unwrap();
    let mut dispatcher = open(&paths);
    let mut session = scoped(
        &mut dispatcher,
        access(&["work", "outside"], &["work"], Some("work")),
    );
    let listed = dispatcher.call(&mut session, "topic.list", json!({}));
    assert_eq!(listed["items"].as_array().unwrap().len(), 1);
    let topic_ref = listed["items"][0]["ref"].clone();
    assert_eq!(topic_ref["id"], topic.to_string());
    for (kind, record) in [
        ("claim", claim.to_string()),
        ("topic", topic.to_string()),
        ("entity", entity.to_string()),
    ] {
        let target = json!({"kind":kind,"id":record});
        let result = dispatcher.call(&mut session, "memory.get", json!({"target":target}));
        assert_eq!(result["record"]["id"], record);
        assert_eq!(result["record"]["kind"], kind);
        assert_eq!(result["ref"]["knownAt"], result["knownAt"]);
    }
    let via_topic = dispatcher.call(
        &mut session,
        "memory.sources",
        json!({"target":{"ref":topic_ref}}),
    );
    let via_claim = dispatcher.call(
        &mut session,
        "memory.sources",
        json!({"target":{"kind":"claim","id":claim.to_string()}}),
    );
    for source in [&via_topic, &via_claim] {
        let item = &source["items"][0];
        assert_eq!(item["text"], "星🙂 evidence");
        assert_eq!(item["endChar"], 11);
        assert_eq!(item["total"], 11);
        assert_eq!(item["inputId"], memory.to_string());
        assert_eq!(item["claimId"], claim.to_string());
    }
    let search = dispatcher.call(&mut session,
        "memory.search",
        json!({
            "query":"quasar","scopes":[work.to_string()],"scope":{"kinds":["claim","topic","entity"]},
        }),
    );
    let kinds: BTreeSet<_> = search["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|hit| hit["ref"]["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, BTreeSet::from(["claim", "topic", "entity"]));
    let preview = dispatcher.call(&mut session,
        "memory.forget",
        json!({"mode":"preview","targets":[{"ref":topic_ref},{"kind":"claim","id":claim.to_string()}]}),
    );
    assert_eq!(preview["items"][0]["id"], memory.to_string());
    let rejected = dispatcher.send(&mut session,
        "memory.forget",
        json!({
            "mode":"preview","targets":[{"ref":topic_ref},{"kind":"claim","id":other_claim.to_string()}],
        }),
    );
    assert_error("SCOPE_DENIED", &rejected);
    // The fixture builder enforces same-Scope Claim evidence. Exercise the
    // preview's independent check on the resolved Memory IDs as well.
    let ids = BTreeSet::from([memory, other]);
    let error = dispatcher
        .forget_items(dispatcher.core().unwrap(), work, &ids)
        .unwrap_err();
    assert_eq!(error.code, "SCOPE_DENIED");
    let blocked = dispatcher.send(
        &mut session,
        "topic.rebuild",
        json!({"id":topic.to_string()}),
    );
    assert_error("FAILED_PRECONDITION", &blocked);
    assert_eq!(
        blocked["error"]["data"]["reason"],
        "GENERATION_NOT_SELECTED"
    );
    let remaining = dispatcher.call(&mut session, "topic.list", json!({}));
    assert_eq!(remaining["items"][0]["ref"]["id"], topic.to_string());
}

fn hit_ids(page: &Value) -> BTreeSet<String> {
    page["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|hit| hit["ref"]["id"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn related_walks_one_step_in_the_target_scope_and_continues_pages() {
    let (_home, paths) = home();
    ensure_private_directory(&paths.root.join("data")).unwrap();
    let db = TestDb::new();
    let work = db.scope("work");
    let outside = db.scope("outside");
    let first = db.memory(work, "first evidence");
    let second = db.memory(work, "second evidence");
    let claim = db.claim(work, "first claim", &[first]);
    let shared = db.claim(work, "shared claim", &[first, second]);
    let topic = db.topic(work, "first topic", &[claim]);
    let other_topic = db.topic(work, "other topic", &[shared]);
    let entity = db.entity(work, "orion", None, &[(claim, true), (shared, false)]);
    let hidden = db.memory(outside, "hidden evidence");
    let hidden_claim = db.claim(outside, "hidden claim", &[hidden]);
    let hidden_entity = db.entity(outside, "hidden", None, &[(hidden_claim, true)]);
    db.backup(&paths.database, &Cancel::new()).unwrap();
    let mut dispatcher = open(&paths);
    let mut session = scoped(&mut dispatcher, access(&["work"], &["work"], Some("work")));

    let from_memory = dispatcher.call(
        &mut session,
        "memory.related",
        json!({"target":{"kind":"memory","id":first.to_string()}}),
    );
    assert_eq!(
        hit_ids(&from_memory),
        BTreeSet::from([claim.to_string(), shared.to_string()])
    );
    assert!(from_memory.get("nextCursor").is_none());

    let input = json!({
        "target":{"kind":"entity","id":entity.to_string()},"kinds":["topic"],"limit":1,
    });
    let page = dispatcher.call(&mut session, "memory.related", input.clone());
    assert_eq!(page["hits"].as_array().unwrap().len(), 1);
    let mut next = input.clone();
    next["cursor"] = page["nextCursor"].clone();
    let rest = dispatcher.call(&mut session, "memory.related", next.clone());
    assert!(rest.get("nextCursor").is_none());
    let mut topics = hit_ids(&page);
    topics.extend(hit_ids(&rest));
    assert_eq!(
        topics,
        BTreeSet::from([topic.to_string(), other_topic.to_string()])
    );
    assert_eq!(rest["hits"][0]["ref"]["knownAt"], page["knownAt"]);
    let mut by_ref = input.clone();
    by_ref["target"] = json!({"ref":{
        "kind":"entity","id":entity.to_string(),"knownAt":page["knownAt"],
    }});
    let first_by_ref = dispatcher.call(&mut session, "memory.related", by_ref.clone());
    assert_eq!(first_by_ref["hits"], page["hits"]);
    by_ref["cursor"] = first_by_ref["nextCursor"].clone();
    assert_eq!(
        dispatcher.call(&mut session, "memory.related", by_ref),
        rest
    );
    next["knownAt"] = json!("2000-01-01T00:00:00.000Z");
    let mismatch = dispatcher.send(&mut session, "memory.related", next);
    assert_error("INVALID_ARGUMENT", &mismatch);
    assert_eq!(mismatch["error"]["data"]["reason"], "KNOWN_AT_MISMATCH");

    // A cursor names the Scope of its first page; the grant is checked again.
    let mut foreign = input.clone();
    foreign["cursor"] = json!(page["nextCursor"].as_str().unwrap().replacen(
        &work.to_string(),
        &outside.to_string(),
        1
    ));
    dispatcher.expect_error("SCOPE_DENIED", &mut session, "memory.related", foreign);
    let mut broken = input.clone();
    broken["cursor"] = json!("not-a-cursor");
    let broken = dispatcher.send(&mut session, "memory.related", broken);
    assert_eq!(broken["error"]["data"]["reason"], "INVALID_CURSOR");

    // A record outside the readable Scopes reads as an empty page.
    let hidden = dispatcher.call(
        &mut session,
        "memory.related",
        json!({"target":{"kind":"entity","id":hidden_entity.to_string()}}),
    );
    assert!(hidden["hits"].as_array().unwrap().is_empty());

    // Core still reads the cursor after the target is forgotten: an empty
    // page at the time of the first page.
    let preview = dispatcher.call(
        &mut session,
        "memory.forget",
        json!({"mode":"preview","targets":[{"kind":"memory","id":first.to_string()}]}),
    );
    dispatcher.call(
        &mut session,
        "memory.forget",
        json!({
            "mode":"execute","scope":preview["scope"],"ids":[first.to_string()],
            "confirmation":preview["confirmation"],
        }),
    );
    let mut after = input.clone();
    after["cursor"] = page["nextCursor"].clone();
    let after = dispatcher.call(&mut session, "memory.related", after);
    assert!(after["hits"].as_array().unwrap().is_empty());
    assert_eq!(after["knownAt"], page["knownAt"]);
}

#[test]
fn related_continuation_after_its_scope_is_deleted_reads_as_empty() {
    let (_home, paths) = home();
    ensure_private_directory(&paths.root.join("data")).unwrap();
    let db = TestDb::new();
    let work = db.scope("work");
    let memory = db.memory(work, "evidence");
    let first = db.claim(work, "first claim", &[memory]);
    let second = db.claim(work, "second claim", &[memory]);
    let _ = db.topic(work, "first topic", &[first]);
    let _ = db.topic(work, "second topic", &[second]);
    let entity = db.entity(work, "orion", None, &[(first, true), (second, true)]);
    db.backup(&paths.database, &Cancel::new()).unwrap();
    let mut dispatcher = open(&paths);
    let mut session = cli(&mut dispatcher, "system-read");
    let input = json!({
        "target":{"kind":"entity","id":entity.to_string()},"kinds":["topic"],"limit":1,
    });
    let page = dispatcher.call(&mut session, "memory.related", input.clone());
    assert!(page["nextCursor"].is_string());
    dispatcher
        .core()
        .unwrap()
        .delete_scope(work, &Cancel::new())
        .unwrap();
    let mut next = input;
    next["cursor"] = page["nextCursor"].clone();
    let rest = dispatcher.call(&mut session, "memory.related", next);
    assert!(rest["hits"].as_array().unwrap().is_empty());
    assert_eq!(rest["knownAt"], page["knownAt"]);
}

fn open_scoped_db<'a>(paths: &'a PlatformPaths, db: &TestDb) -> (CoreDispatcher<'a>, Session) {
    ensure_private_directory(&paths.root.join("data")).unwrap();
    db.backup(&paths.database, &Cancel::new()).unwrap();
    let mut dispatcher = open(paths);
    let session = scoped(&mut dispatcher, access(&["work"], &["work"], Some("work")));
    (dispatcher, session)
}

#[test]
fn profile_list_preserves_membership_order_filter_and_core_cursor() {
    let (_home, paths) = home();
    let db = TestDb::new();
    let work = db.scope("work");
    let outside = db.scope("outside");
    let memory = db.memory(work, "work");
    let claim = db.claim(work, "work", &[memory]);
    let first = db.entity(work, "Orion", Some("hunter"), &[(claim, true)]);
    let second = db.entity(work, "Rigel", None, &[(claim, true)]);
    let solo = db.entity(work, "Vega", None, &[(claim, true)]);
    let solo_at = records::date(db.last_write_at());
    db.join_profile(second, first);
    let joined_at = records::date(db.last_write_at());
    let hidden = db.memory(outside, "outside");
    let hidden_claim = db.claim(outside, "outside", &[hidden]);
    let _ = db.entity(outside, "hidden", None, &[(hidden_claim, true)]);
    let (mut dispatcher, mut session) = open_scoped_db(&paths, &db);
    let page = dispatcher.call(&mut session, "profile.list", json!({}));
    let at = &page["knownAt"];
    let hit = |entity: memnive_core::EntityId, entity_name, name, count, joined| {
        json!({
            "scopeId":work.to_string(), "ref":{"kind":"entity","id":entity.to_string(),"knownAt":at},
            "environment":{"name":"default","os":"test"},"name":name, "entityName":entity_name, "entities":count, "at":joined,
        })
    };
    let merged = hit(second, "Rigel", "Orion", 2, &joined_at);
    let singleton = hit(solo, "Vega", "Vega", 1, &solo_at);
    assert_eq!(page, json!({"knownAt":at, "items":[merged,singleton]}));
    let filtered = dispatcher.call(&mut session, "profile.list", json!({"words":"hunter"}));
    assert_eq!(
        filtered,
        json!({"knownAt":at,"items":[hit(first,"Orion","Orion",2,&joined_at)]})
    );
    let limited = dispatcher.call(&mut session, "profile.list", json!({"limit":1}));
    assert_eq!(&limited["knownAt"], at);
    assert_eq!(limited["items"], json!([merged]));
    assert!(limited["nextCursor"].is_string());
    let rest = dispatcher.call(
        &mut session,
        "profile.list",
        json!({"limit":1, "cursor":limited["nextCursor"]}),
    );
    assert_eq!(rest, json!({"knownAt":at,"items":[singleton]}));
}

#[test]
fn profile_history_keeps_names_memberships_claims_and_topics_in_order() {
    let (_home, paths) = home();
    let db = TestDb::new();
    let work = db.scope("work");
    let memory = db.memory(work, "evidence");
    let old = db.claim(work, "old", &[memory]);
    let old_at = records::date(db.last_write_at());
    let new = db.claim(work, "new", &[memory]);
    let new_at = records::date(db.last_write_at());
    let topic = db.topic(work, "changes", &[old, new]);
    let topic_at = records::date(db.last_write_at());
    let orion = db.entity(work, "Orion", None, &[(old, true)]);
    let start = records::date(db.last_write_at());
    db.rename_profile(orion, "Hunter");
    let renamed = records::date(db.last_write_at());
    let rigel = db.entity(work, "Rigel", Some("bright"), &[(new, false)]);
    let published = records::date(db.last_write_at());
    let other = db.entity(work, "Star", None, &[(new, true)]);
    db.join_profile(rigel, orion);
    let joined = records::date(db.last_write_at());
    let at = joined.clone();
    let (mut dispatcher, mut session) = open_scoped_db(&paths, &db);
    let anchor = json!({"kind":"entity","id":orion.to_string(),"knownAt":at});
    let page = dispatcher.call(
        &mut session,
        "profile.history",
        json!({"entity":{"ref":anchor}}),
    );
    let claim = |id: memnive_core::ClaimId, text, published| {
        json!({
            "environment":{"name":"default","os":"test"},"id":id.to_string(), "text":text,"validFrom":{"kind":"unknown"},"validTo":{"kind":"unknown"},
            "knownFrom":published,"evidence":[{"inputId":memory.to_string(),"startChar":0,"endChar":8}],
        })
    };
    assert_eq!(
        page,
        json!({"knownAt":at,"profile":{
            "scopeId": work.to_string(), "ref":anchor,
            "names":[{"name":"Orion","period":{"knownFrom":start,"knownTo":renamed}},{"name":"Hunter","period":{"knownFrom":renamed}}],
            "entities":[
                {"entity":{"environment":{"name":"default","os":"test"},"id":rigel.to_string(),"name":"Rigel","description":"bright","knownFrom":published},"claims":[{"claimId":new.to_string(),"isTarget":false}],"present":[{"knownFrom":joined}]},
                {"entity":{"environment":{"name":"default","os":"test"},"id":orion.to_string(),"name":"Orion","knownFrom":start},"claims":[{"claimId":old.to_string(),"isTarget":true}],"present":[{"knownFrom":start}]}
            ],
            "claims":[
                {"claim":claim(old,"old",&old_at),"others":[],"present":[{"knownFrom":start}]},
                {"claim":claim(new,"new",&new_at),"others":[{"id":other.to_string(),"name":"Star","profileName":"Star"}],"present":[{"knownFrom":joined}]}
            ],
            "topics":[{"topic":{"environment":{"name":"default","os":"test"},"id":topic.to_string(),"title":"changes","category":"semantic","knownFrom":topic_at,"claims":[old.to_string(),new.to_string()]},"present":[{"knownFrom":start}]}],
        }})
    );
    let mismatch = dispatcher.send(
        &mut session,
        "profile.history",
        json!({
            "entity":{"ref":anchor}, "knownAt":start,
        }),
    );
    assert_error("INVALID_ARGUMENT", &mismatch);
    assert_eq!(mismatch["error"]["data"]["reason"], "KNOWN_AT_MISMATCH");
}

#[test]
fn profile_history_returns_null_for_unseen_entities_or_an_empty_selection() {
    let (_home, paths) = home();
    let db = TestDb::new();
    let work = db.scope("work");
    let outside = db.scope("outside");
    let memory = db.memory(outside, "outside");
    let claim = db.claim(outside, "hidden", &[memory]);
    let hidden = db.entity(outside, "hidden", None, &[(claim, true)]);
    let at = records::date(db.last_write_at());
    let (mut dispatcher, mut session) = open_scoped_db(&paths, &db);
    for input in [
        json!({"entity":{"kind":"entity","id":hidden.to_string()},"knownAt":at}),
        json!({"entity":{"kind":"entity","id":"01900000-0000-4000-8000-000000000001"},"knownAt":at}),
        json!({"scopes":[work.to_string()],"knownAt":at}),
    ] {
        assert_eq!(
            dispatcher.call(&mut session, "profile.history", input),
            json!({"profile":null,"knownAt":at})
        );
    }
}

#[test]
fn profile_history_cursor_pins_the_center_and_rechecks_scope_access() {
    let (_home, paths) = home();
    let db = TestDb::new();
    let work = db.scope("work");
    let outside = db.scope("outside");
    let memory = db.memory(work, "evidence");
    let claim = db.claim(work, "one", &[memory]);
    let first = db.entity(work, "Orion", None, &[(claim, true)]);
    let second = db.entity(work, "Rigel", None, &[(claim, true)]);
    let _singleton = db.entity(work, "Vega", None, &[(claim, true)]);
    db.join_profile(second, first);
    let (mut dispatcher, mut session) = open_scoped_db(&paths, &db);
    let entity = json!({"kind":"entity","id":first.to_string()});
    let list = dispatcher.call(&mut session, "profile.list", json!({}));
    assert_eq!(list["items"].as_array().unwrap().len(), 2);
    let mut cursor = String::new();
    for input in [
        json!({"limit":1}),
        json!({"limit":1,"entity":entity,"knownAt":"2099-01-01T00:00:00Z"}),
    ] {
        let page = dispatcher.call(&mut session, "profile.history", input.clone());
        let profile = &page["profile"];
        if input.get("entity").is_none() {
            assert_eq!(profile["ref"], list["items"][0]["ref"]);
            cursor = profile["nextCursor"].as_str().unwrap().to_owned();
        } else {
            assert_eq!(profile["ref"]["id"], first.to_string());
        }
        assert_eq!(profile["entities"].as_array().unwrap().len(), 1);
        assert_eq!(profile["entities"][0]["entity"]["id"], second.to_string());
        let mut next = input;
        next["cursor"] = profile["nextCursor"].clone();
        let rest = dispatcher.call(&mut session, "profile.history", next);
        assert_eq!(rest["knownAt"], page["knownAt"]);
        assert_eq!(rest["profile"]["ref"], profile["ref"]);
        assert_eq!(rest["profile"]["entities"].as_array().unwrap().len(), 1);
        assert_eq!(
            rest["profile"]["entities"][0]["entity"]["id"],
            first.to_string()
        );
        assert!(rest["profile"].get("nextCursor").is_none());
    }
    for invalid in [
        json!({"entity":entity,"cursor":cursor}),
        json!({"cursor":"broken"}),
        json!({"cursor":format!("{work}.bad.core")}),
        json!({"cursor":format!("{work}.{second}.bad")}),
    ] {
        let response = dispatcher.send(&mut session, "profile.history", invalid);
        assert_error("INVALID_ARGUMENT", &response);
        assert_eq!(response["error"]["data"]["reason"], "INVALID_CURSOR");
    }
    let foreign = cursor.replacen(&work.to_string(), &outside.to_string(), 1);
    dispatcher.expect_error(
        "SCOPE_DENIED",
        &mut session,
        "profile.history",
        json!({"cursor":foreign}),
    );
    let selected = json!({"scopes":[work.to_string()],"limit":1,"knownAt":list["knownAt"]});
    let page = dispatcher.call(&mut session, "profile.history", selected.clone());
    dispatcher
        .core()
        .unwrap()
        .delete_scope(work, &Cancel::new())
        .unwrap();
    let mut next = selected;
    next["cursor"] = page["profile"]["nextCursor"].clone();
    assert_eq!(
        dispatcher.call(&mut session, "profile.history", next),
        json!({"knownAt":list["knownAt"],"profile":null})
    );
}

#[test]
fn find_lists_only_entities_across_pages() {
    let (_home, paths) = home();
    let db = TestDb::new();
    let work = db.scope("work");
    let memory = db.memory(work, "evidence");
    let claim = db.claim(work, "claim", &[memory]);
    let _ = db.topic(work, "topic", &[claim]);
    let first = db.entity(work, "Orion", None, &[(claim, true)]);
    let second = db.entity(work, "Lyra", None, &[(claim, false)]);
    let (mut dispatcher, mut session) = open_scoped_db(&paths, &db);
    let mut input = json!({
        "period":{}, "targets":{"memory":false,"claim":false,"topic":false,"entity":true}, "limit":1,
        "knownAt":records::date(db.last_write_at()),
    });

    let page = dispatcher.call(&mut session, "memory.find", input.clone());
    input["cursor"] = page["nextCursor"].clone();
    let rest = dispatcher.call(&mut session, "memory.find", input);
    for (page, expected) in [(&page, second), (&rest, first)] {
        let hits = page["hits"].as_array().unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(
            hits[0]["ref"],
            json!({"kind":"entity","id":expected.to_string(),"knownAt":page["knownAt"]})
        );
    }
    assert_eq!(rest["knownAt"], page["knownAt"]);
    assert!(rest.get("nextCursor").is_none());
}

fn deletion_input(preview: &Value) -> Value {
    json!({
        "scopeId":preview["scopeId"],"confirmedName":preview["name"],
        "expectedConfigRevision":preview["configRevision"],
        "expectedLogScopeId":preview["logScope"]["scopeId"]
    })
}

#[test]
fn scope_deletion_requires_the_previewed_revision_and_log() {
    let (_home, paths) = home();
    let mut d = open(&paths);
    let mut admin = cli(&mut d, "global-admin");
    let mut other = cli(&mut d, "global-admin");
    let id = project(&mut d, &mut admin, "project");
    let main = json!({"scopeId":id});
    let before = d.call(&mut admin, "admin.scope.delete.preview", main.clone());
    let stale = deletion_input(&before);
    assert_eq!(stale["expectedLogScopeId"], Value::Null);
    let log = d.call(&mut other, "admin.scope.create", json!({"logOf":id}));
    d.expect_error("CONFLICT", &mut admin, "admin.scope.delete", stale.clone());
    let after = d.call(&mut admin, "admin.scope.delete.preview", main.clone());
    let confirmed = deletion_input(&after);
    assert_ne!(before["configRevision"], after["configRevision"]);
    assert_eq!(confirmed["expectedLogScopeId"], log["scopeId"]);
    for field in ["expectedConfigRevision", "expectedLogScopeId"] {
        let mut mismatch = confirmed.clone();
        mismatch[field] = stale[field].clone();
        d.expect_error("CONFLICT", &mut admin, "admin.scope.delete", mismatch);
    }
    for target in [&main, &log] {
        d.call(&mut admin, "admin.scope.show", target.clone());
    }
    d.call(&mut admin, "admin.scope.delete", confirmed);
    assert!(!paths.root.join(admin::PENDING_SCOPE_DELETE).exists());
    for target in [main, log] {
        d.expect_error("NOT_FOUND", &mut admin, "admin.scope.show", target);
    }
}

#[test]
fn admin_repairs_interrupted_log_deletion_before_rename_and_recreation() {
    for restart in [false, true] {
        let (_home, paths) = home();
        let mut d = open(&paths);
        let mut admin = cli(&mut d, "global-admin");
        let main = project(&mut d, &mut admin, "project");
        let log = d.call(&mut admin, "admin.scope.create", json!({"logOf":main}));
        let id = log["scopeId"].as_str().unwrap();
        let revision = d.config().unwrap().revision;
        let intent = paths.root.join(admin::PENDING_SCOPE_DELETE);
        backups::write_json(&intent, &json!([id, main])).unwrap();
        // The first deletion committed, but its prepared config never did.
        d.core()
            .unwrap()
            .delete_scope(id.parse().unwrap(), &d.cancel)
            .unwrap();
        assert!(d.config().unwrap().scope_permissions.contains_key(id));
        if restart {
            drop(d);
            d = open(&paths);
            admin = cli(&mut d, "global-admin");
            assert!(!d.config().unwrap().scope_permissions.contains_key(id));
        }
        let renamed = d.call(
            &mut admin,
            "admin.scope.update",
            json!({"scopeId":main,"name":"renamed"}),
        );
        assert_eq!(renamed["name"], "renamed");
        assert!(renamed.get("logScopeId").is_none());
        let repaired = d.config().unwrap();
        assert!(!intent.exists());
        assert!(!repaired.scope_permissions.contains_key(id));
        assert_eq!(repaired.revision, revision + 1);
        let replacement = d.call(&mut admin, "admin.scope.create", json!({"logOf":main}));
        assert_ne!(replacement, log);
    }
}

#[test]
fn admin_scope_delete_repairs_only_confirmed_missing_targets() {
    for (confirmed, missing) in [(false, 1), (true, 0), (true, 1), (true, 2)] {
        let (_home, paths) = home();
        let mut d = open(&paths);
        let mut admin = cli(&mut d, "global-admin");
        let main = d.call(
            &mut admin,
            "admin.scope.create",
            json!({"name":"project","allowGeneration":true}),
        );
        let main = main["scopeId"].as_str().unwrap();
        let log = d.call(&mut admin, "admin.scope.create", json!({"logOf":main}));
        let log = log["scopeId"].as_str().unwrap();
        let revision = d.config().unwrap().revision;
        let intent = paths.root.join(admin::PENDING_SCOPE_DELETE);
        // Without intent, a missing log represents an older database restore.
        if confirmed {
            backups::write_json(&intent, &json!([log, main])).unwrap();
        }
        for id in [log, main].into_iter().take(missing) {
            d.core()
                .unwrap()
                .delete_scope(id.parse().unwrap(), &d.cancel)
                .unwrap();
        }
        drop(d);
        let d = open(&paths);
        let config = d.config().unwrap();
        let repaired = confirmed && missing > 0;
        assert_eq!(config.scope_permissions.contains_key(main), missing != 2);
        assert_eq!(config.scope_permissions.contains_key(log), !repaired);
        assert_eq!(config.revision, revision + i64::from(repaired));
        if !repaired {
            assert_eq!(
                config.log_scope_id(main.parse().unwrap()),
                Some(log.parse().unwrap())
            );
        }
        assert!(!intent.exists());
    }
}

#[test]
fn restored_main_ignores_missing_log_until_explicit_replacement() {
    let (_home, paths) = home();
    let mut d = open(&paths);
    let mut admin = cli(&mut d, "global-admin");
    let main = project(&mut d, &mut admin, "project");
    let target = json!({"scopeId":main});
    let create = json!({"logOf":main,"allowGeneration":true});
    let log = d.call(&mut admin, "admin.scope.create", create.clone());
    let missing = log["scopeId"].as_str().unwrap();
    d.core()
        .unwrap()
        .delete_scope(missing.parse().unwrap(), &d.cancel)
        .unwrap();
    let before = d.config().unwrap();
    let shown = d.call(&mut admin, "admin.scope.show", target.clone());
    assert!(shown.get("logScopeId").is_none());
    let list = d.call(&mut admin, "admin.scope.list", json!({}));
    assert_eq!(list["items"], json!([shown]));
    let renamed = d.call(
        &mut admin,
        "admin.scope.update",
        json!({"scopeId":main,"name":"renamed"}),
    );
    assert_eq!(renamed["name"], "renamed");
    assert!(renamed.get("logScopeId").is_none());
    let preview = d.call(&mut admin, "admin.scope.delete.preview", target.clone());
    assert!(preview.get("logScope").is_none());
    assert_eq!(
        d.config().unwrap().scope_permissions,
        before.scope_permissions
    );
    assert_eq!(d.config().unwrap().revision, before.revision);

    config::FAIL_CONFIG_PERSIST.set(true);
    d.expect_error("INTERNAL", &mut admin, "admin.scope.create", create.clone());
    assert_eq!(
        d.config().unwrap().scope_permissions,
        before.scope_permissions
    );
    assert_eq!(d.work_scopes().unwrap().len(), 1);

    let replacement = d.call(&mut admin, "admin.scope.create", create);
    assert_ne!(replacement, log);
    let config = d.config().unwrap();
    assert!(config.scope_permissions[missing].allow_generation);
    assert!(!config.scope_permissions[missing].is_log());
    let preview = d.call(&mut admin, "admin.scope.delete.preview", target);
    assert_eq!(preview["logScope"]["scopeId"], replacement["scopeId"]);
    d.call(&mut admin, "admin.scope.delete", deletion_input(&preview));
    assert!(d.config().unwrap().scope_permissions.contains_key(missing));
}

#[test]
fn restored_main_deletion_does_not_confirm_a_missing_log() {
    let (_home, paths) = home();
    let mut d = open(&paths);
    let mut admin = cli(&mut d, "global-admin");
    let main = project(&mut d, &mut admin, "project");
    let log = d.call(&mut admin, "admin.scope.create", json!({"logOf":main}));
    let missing = log["scopeId"].as_str().unwrap();
    d.core()
        .unwrap()
        .delete_scope(missing.parse().unwrap(), &d.cancel)
        .unwrap();
    let preview = d.call(
        &mut admin,
        "admin.scope.delete.preview",
        json!({"scopeId":main}),
    );
    assert!(preview.get("logScope").is_none());
    let (_signal, peer) = terminal_peer();
    d.context = relay::Context::Peer(peer.environment, peer.revoked);
    let (_session, greeting) = hello(
        &mut d,
        json!({"protocolVersion":1,"connectionKind":"global-admin","client":{"kind":"cli"}}),
    );
    let remote = d
        .transfer(
            &request(
                "admin.scope.delete.preview",
                json!({"scopeId":main}),
                Uuid::now_v7(),
            ),
            &greeting,
            greeting["generation"].as_str().unwrap(),
            memnive_protocol::relay::Transfer::Inspect,
        )
        .unwrap();
    assert_eq!(remote["main"]["id"], main);
    assert_eq!(remote["revision"], preview["configRevision"]);
    assert!(remote["log"].is_null());
    d.context = relay::Context::Local;
    d.call(&mut admin, "admin.scope.delete", deletion_input(&preview));
    assert!(d.config().unwrap().scope_permissions.contains_key(missing));
}

#[test]
fn scope_pairs_validate_parents_and_follow_renames_and_deletion() {
    let (_home, paths) = home();
    let mut dispatcher = open(&paths);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let main = dispatcher.call(
        &mut admin,
        "admin.scope.create",
        json!({"name":"global","allowEmbedding":true}),
    );
    let create = json!({"logOf": main["scopeId"], "allowGeneration":true});
    let log = dispatcher.call(&mut admin, "admin.scope.create", create.clone());
    let shown = dispatcher.call(&mut admin, "admin.scope.show", log.clone());
    let suffix = shown["name"]
        .as_str()
        .unwrap()
        .strip_prefix("global-log-")
        .unwrap();
    assert_eq!(suffix.len(), 6);
    assert!(
        suffix
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
    );
    assert_eq!(shown["logOf"], main["scopeId"]);
    assert_eq!(shown["allowGeneration"], true);
    for (input, code) in [
        (create, "CONFLICT"),
        (json!({"logOf":log["scopeId"]}), "CONFLICT"),
        (json!({"logOf":Uuid::new_v4()}), "NOT_FOUND"),
    ] {
        assert_error(
            code,
            &dispatcher.send(&mut admin, "admin.scope.create", input),
        );
    }
    let rename = |name| json!({"scopeId":main["scopeId"],"name":name});
    project(&mut dispatcher, &mut admin, "taken");
    dispatcher.expect_error(
        "CONFLICT",
        &mut admin,
        "admin.scope.update",
        rename("taken"),
    );
    assert_eq!(
        dispatcher.call(&mut admin, "admin.scope.show", log.clone()),
        shown
    );
    let updated = dispatcher.call(&mut admin, "admin.scope.update", rename("work"));
    assert_eq!(updated["logScopeId"], log["scopeId"]);
    let preview = dispatcher.call(&mut admin, "admin.scope.delete.preview", main.clone());
    assert_eq!(
        preview["logScope"],
        json!({"scopeId":log["scopeId"],"name":format!("work-log-{suffix}")})
    );
    // A taken log name gets a new ID instead of blocking the rename.
    project(&mut dispatcher, &mut admin, &format!("next-log-{suffix}"));
    dispatcher.call(&mut admin, "admin.scope.update", rename("next"));
    let moved = dispatcher.call(&mut admin, "admin.scope.show", log.clone());
    let moved = moved["name"].as_str().unwrap();
    assert!(moved.starts_with("next-log-") && moved != format!("next-log-{suffix}"));
    let preview = dispatcher.call(&mut admin, "admin.scope.delete.preview", main.clone());
    dispatcher.call(&mut admin, "admin.scope.delete", deletion_input(&preview));
    for input in [log, main] {
        dispatcher.expect_error("NOT_FOUND", &mut admin, "admin.scope.show", input.clone());
        assert!(
            !dispatcher
                .config()
                .unwrap()
                .scope_permissions
                .contains_key(input["scopeId"].as_str().unwrap())
        );
    }
}

#[test]
fn a_renamed_log_can_be_deleted_and_replaced_without_losing_the_main_scope() {
    let (_home, paths) = home();
    let mut dispatcher = open(&paths);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let log = named_log(&mut dispatcher, &mut admin, "arbitrary", &[]);
    let updated = dispatcher.call(
        &mut admin,
        "admin.scope.update",
        json!({"scopeId":log["scopeId"],"allowGeneration":true}),
    );
    assert_eq!(updated["allowGeneration"], true);
    let main = &updated["logOf"];
    dispatcher.call(
        &mut admin,
        "admin.scope.update",
        json!({"scopeId":main,"name":"global"}),
    );
    let shown = dispatcher.call(&mut admin, "admin.scope.show", log.clone());
    let suffix = shown["name"]
        .as_str()
        .unwrap()
        .strip_prefix("global-log-")
        .unwrap();
    assert_eq!(suffix.len(), 6);
    let preview = dispatcher.call(&mut admin, "admin.scope.delete.preview", log.clone());
    dispatcher.call(&mut admin, "admin.scope.delete", deletion_input(&preview));
    let shown = dispatcher.call(&mut admin, "admin.scope.show", json!({"scopeId":main}));
    assert!(shown.get("logScopeId").is_none());
    assert_eq!(shown["name"], "global");
    let replacement = dispatcher.call(&mut admin, "admin.scope.create", json!({"logOf":main}));
    assert_ne!(replacement, log);
    let preview = dispatcher.call(
        &mut admin,
        "admin.scope.delete.preview",
        json!({"scopeId":main}),
    );
    dispatcher.call(&mut admin, "admin.scope.delete", deletion_input(&preview));
}

#[test]
fn scope_update_rolls_back_metadata_and_log_before_config_publication() {
    let (_home, paths) = home();
    let mut d = open(&paths);
    let mut admin = cli(&mut d, "global-admin");
    let main = d.call(
        &mut admin,
        "admin.scope.create",
        json!({
            "name":"project","paths":[paths.home],
            "aliases":[{"kind":"displayName","value":"original"}]
        }),
    );
    d.call(
        &mut admin,
        "admin.scope.create",
        json!({"logOf":main["scopeId"]}),
    );
    let before = d.work_scopes().unwrap();
    let config = d.config().unwrap();
    config::FAIL_CONFIG_PERSIST.set(true);
    d.expect_error(
        "INTERNAL",
        &mut admin,
        "admin.scope.update",
        json!({
            "scopeId":main["scopeId"], "name":"changed", "paths":[], "aliases":[],
            "allowEmbedding":true
        }),
    );
    assert!(!config::FAIL_CONFIG_PERSIST.get());
    assert_eq!(d.work_scopes().unwrap(), before);
    assert_eq!(d.config().unwrap().revision, config.revision);
    assert_eq!(
        d.config().unwrap().scope_permissions,
        config.scope_permissions
    );
}

#[test]
fn scope_update_keeps_published_changes_and_refreshes_policy_on_sync_failure() {
    let (_home, paths) = home();
    let mut d = open(&paths);
    let mut admin = cli(&mut d, "global-admin");
    let main = project(&mut d, &mut admin, "project");
    let log = d.call(
        &mut admin,
        "admin.scope.create",
        json!({"logOf":main,"allowCapture":true}),
    );
    config::FAIL_CONFIG_SYNC.set(true);
    d.expect_error(
        "INTERNAL",
        &mut admin,
        "admin.scope.update",
        json!({
            "scopeId":main,"name":"changed","allowEmbedding":true
        }),
    );
    assert!(!config::FAIL_CONFIG_SYNC.get());
    let shown = d.call(&mut admin, "admin.scope.show", json!({"scopeId":main}));
    assert_eq!(shown["name"], "changed");
    assert_eq!(shown["allowEmbedding"], true);
    let paired = d.call(&mut admin, "admin.scope.show", log);
    assert!(paired["name"].as_str().unwrap().starts_with("changed-log-"));
    let policy = crate::capture::Store::for_home(&paths.home)
        .unwrap()
        .policy()
        .unwrap();
    assert_eq!(policy.scopes[0].scope.name, paired["name"]);
}

#[test]
fn scope_create_compensates_only_before_config_publication() {
    let (_home, paths) = home();
    let mut d = open(&paths);
    let mut admin = cli(&mut d, "global-admin");
    let main = project(&mut d, &mut admin, "project");
    let create = json!({"logOf":main,"allowCapture":true});
    config::FAIL_CONFIG_PERSIST.set(true);
    d.expect_error("INTERNAL", &mut admin, "admin.scope.create", create.clone());
    assert_eq!(d.work_scopes().unwrap().len(), 1);
    assert!(d.config().unwrap().scope_permissions.is_empty());

    config::FAIL_CONFIG_SYNC.set(true);
    d.expect_error("INTERNAL", &mut admin, "admin.scope.create", create);
    let log = d
        .config()
        .unwrap()
        .log_scope_id(main.parse().unwrap())
        .unwrap();
    assert!(d.work_scopes().unwrap().iter().any(|s| s.id == log));
    let policy = crate::capture::Store::for_home(&paths.home)
        .unwrap()
        .policy()
        .unwrap();
    assert_eq!(policy.scopes[0].scope.id.as_bytes(), log.as_bytes());
    assert!(policy.scopes[0].allow_capture);
}

#[test]
fn failed_log_permission_save_removes_the_created_scope() {
    let (_home, paths) = home();
    let mut dispatcher = open(&paths);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let main = project(&mut dispatcher, &mut admin, "main");
    config::save(
        &paths.root.join("config.json"),
        &config::Config {
            revision: config::MAX_REVISION,
            ..config::Config::default()
        },
    )
    .unwrap();
    let failed = dispatcher.send(&mut admin, "admin.scope.create", json!({"logOf":main}));
    assert_error("CONFLICT", &failed);
    let scopes = dispatcher.call(&mut admin, "admin.scope.list", json!({}));
    assert_eq!(scopes["items"].as_array().unwrap().len(), 1);
    assert_eq!(scopes["items"][0]["scopeId"], main);
    project(&mut dispatcher, &mut admin, "archive");
}

#[test]
fn capture_scope_binds_forgetting_even_when_capture_is_off() {
    let (_home, paths) = home();
    let mut dispatcher = open_with_global(&paths);
    let mut admin = cli(&mut dispatcher, "global-admin");
    project(&mut dispatcher, &mut admin, "archive");
    let log = named_log(&mut dispatcher, &mut admin, "captured", &[]);
    let grant = json!({"readScopes":["global","archive","captured"],"writeScopes":["global"],"writeScope":"global","captureScope":"archive"});
    let mut session = scoped(&mut dispatcher, grant.clone());
    let status = dispatcher.call(&mut session, "session.get", json!({}));
    assert_eq!(status["capture"], false);
    assert!(status.get("captureScope").is_none());
    assert_eq!(
        status["diagnostics"],
        json!([{"code":"SCOPE_ROLE_MISMATCH","values":{"captureScope":"archive"}}])
    );
    let raw = unit5::save(
        &dispatcher,
        log["scopeId"].as_str().unwrap(),
        "conversation",
    )
    .to_string();
    let target = json!({"kind":"memory","id":raw});
    let denied = dispatcher.send(
        &mut session,
        "memory.forget",
        json!({"mode":"preview","targets":[target]}),
    );
    assert_error("SCOPE_DENIED", &denied);
    let note =
        dispatcher.call(&mut session, "memory.remember", json!({"body":"note"}))["id"].clone();
    let archive = log["scopeId"].as_str().unwrap();
    let mut capture_only = scoped(
        &mut dispatcher,
        json!({"readScopes":["captured"],"writeScopes":[],"captureScope":"captured"}),
    );
    let status = dispatcher.call(&mut capture_only, "session.get", json!({}));
    assert_eq!(status["readOnly"], false);
    let mut grant = grant;
    grant["readScopes"] = json!(["global", "captured"]);
    grant["captureScope"] = json!("captured");
    assert_eq!(status["capture"], true);
    dispatcher.call(
        &mut admin,
        "admin.scope.update",
        json!({"scopeId":archive,"allowCapture":false}),
    );
    assert_eq!(
        dispatcher.call(&mut capture_only, "session.get", json!({}))["capture"],
        false
    );
    let mut session = scoped(&mut dispatcher, grant);
    let status = dispatcher.call(&mut session, "session.get", json!({}));
    assert_eq!(status["captureScope"]["id"], archive);
    assert_eq!(status["capture"], false);
    let mixed = dispatcher.send(
        &mut session,
        "memory.forget",
        json!({"mode":"preview","targets":[target,{"kind":"memory","id":note}]}),
    );
    assert_error("INVALID_ARGUMENT", &mixed);
    assert_eq!(mixed["error"]["data"]["reason"], "FORGET_MULTIPLE_SCOPES");
    let preview = dispatcher.call(
        &mut capture_only,
        "memory.forget",
        json!({"mode":"preview","targets":[target]}),
    );
    assert_eq!(preview["scope"], archive);
    let forgotten = dispatcher.call(&mut capture_only,
        "memory.forget",
        json!({"mode":"execute","scope":archive,"ids":[raw],"confirmation":preview["confirmation"]}),
    );
    assert_eq!(forgotten["ids"], json!([raw]));
}

#[test]
fn log_scopes_remain_readable_and_reject_live_knowledge_writes() {
    let (_home, paths) = home();
    let mut dispatcher = open_with_global(&paths);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let log = named_log(&mut dispatcher, &mut admin, "archive", &[]);
    let scope = log["scopeId"].as_str().unwrap();
    let grant = access(
        &["global", "archive"],
        &["global", "archive"],
        Some("archive"),
    );
    let mut writer = scoped(
        &mut dispatcher,
        access(&["archive"], &["archive"], Some("archive")),
    );
    for (method, input) in [
        ("memory.remember", json!({"body":"after"})),
        ("memory.remember", json!({"scope":scope,"body":"after"})),
        ("topic.rebuild", json!({"id":Uuid::new_v4()})),
    ] {
        dispatcher.expect_error("SCOPE_DENIED", &mut writer, method, input);
    }
    let mut reader = scoped(&mut dispatcher, grant);
    let session = dispatcher.call(&mut reader, "session.get", json!({}));
    assert!(
        session["readScopes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["id"] == scope)
    );
    assert_eq!(session["writeScopes"].as_array().unwrap().len(), 1);
    assert_eq!(session["writeScopes"][0]["name"], "global");
    assert!(session.get("writeScope").is_none());
    assert_eq!(
        session["diagnostics"],
        json!([{"code":"SCOPE_ROLE_MISMATCH","values":{"writeScope":"archive"}}])
    );
}

#[test]
fn admin_purge_and_usage_periods_require_exact_milliseconds() {
    assert!(records::purge_period(&json!({})).is_err());
    assert!(records::purge_period(&Value::Null).unwrap().is_none());
    assert!(work::usage_period(&json!({"period":{}})).is_ok());
    assert_eq!(
        records::time(&json!("9999-12-31T23:59:59.999Z")).unwrap(),
        Some(253_402_300_799_999)
    );
    assert!(records::time(&json!("9999-12-31T23:59:59-01:00")).is_err());
    for key in ["from", "to"] {
        for fraction in ["000", "123", "123000"] {
            let period = json!({(key):format!("2026-01-01T00:00:00.{fraction}Z")});
            assert!(records::purge_period(&period).unwrap().is_some());
            assert!(work::usage_period(&json!({"period":period})).is_ok());
        }
        let period = json!({(key):"2026-01-01T00:00:00.0005Z"});
        assert!(records::purge_period(&period).is_err());
        assert!(work::usage_period(&json!({"period":period})).is_err());
    }
}

#[test]
fn admin_purge_period_previews_and_deletes_all_pages_within_the_bounds() {
    let (_home, paths) = home();
    let mut dispatcher = open(&paths);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let scope = named_log(&mut dispatcher, &mut admin, "archive", &[])["scopeId"].clone();
    let scope_id = connection::id(&scope);
    let environment_id = dispatcher.environment_id().unwrap();
    let core = dispatcher.core().unwrap();
    for at in 0..=151 {
        core.save(
            &memnive_core::SaveInput {
                scope_id,
                environment_id,
                body: format!("entry {at}"),
                occurred_at: Some(at),
                source_tag: None,
                time_zone: None,
                speaker: None,
                conversation_id: None,
                dedupe_key: None,
            },
            &dispatcher.cancel,
        )
        .unwrap();
    }
    let purge = |dry_run| {
        json!({
            "scopeId":scope,"confirmedScopeId":scope,"dryRun":dry_run,
            "period":{"from":records::date(1),"to":records::date(151)}
        })
    };
    let planned = dispatcher.call(&mut admin, "admin.data.purge", purge(true));
    assert_eq!(
        planned,
        json!({
            "scopeId":scope,"status":"planned","recordCount":150,
            "oldestAt":records::date(1),"newestAt":records::date(150)
        })
    );
    let applied = dispatcher.call(&mut admin, "admin.data.purge", purge(false));
    assert_eq!(
        applied,
        json!({"scopeId":scope,"status":"purged","recordCount":150})
    );
    let empty = dispatcher.call(&mut admin, "admin.data.purge", purge(true));
    assert_eq!(
        empty,
        json!({"scopeId":scope,"status":"planned","recordCount":0})
    );
    let remaining = dispatcher
        .core()
        .unwrap()
        .find(
            &memnive_core::FindInput {
                scope_ids: vec![scope_id],
                ..Default::default()
            },
            &dispatcher.cancel,
        )
        .unwrap();
    assert_eq!(
        remaining.hits.iter().map(|hit| hit.at).collect::<Vec<_>>(),
        [151, 0]
    );
}

#[test]
fn admin_purge_period_rejects_knowledge_scopes_and_unordered_bounds() {
    let (_home, paths) = home();
    let mut dispatcher = open(&paths);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let scope = project(&mut dispatcher, &mut admin, "archive");
    let mut writer = scoped(
        &mut dispatcher,
        access(&["archive"], &["archive"], Some("archive")),
    );
    let memory = dispatcher.call(&mut writer, "memory.remember", json!({"body":"keep"}));
    let purge = |period| json!({"scopeId":scope,"confirmedScopeId":scope,"period":period});
    let rejected = dispatcher.send(
        &mut admin,
        "admin.data.purge",
        purge(json!({"from":records::date(0)})),
    );
    assert_error("INVALID_ARGUMENT", &rejected);
    assert_eq!(rejected["error"]["data"]["reason"], "SCOPE_ROLE_MISMATCH");
    let log = dispatcher.call(&mut admin, "admin.scope.create", json!({"logOf":scope}));
    let purge = |period| json!({"scopeId":log["scopeId"],"confirmedScopeId":log["scopeId"],"period":period});
    dispatcher.expect_error(
        "INVALID_ARGUMENT",
        &mut admin,
        "admin.data.purge",
        purge(json!({})),
    );
    for end in [0, 1] {
        let input = purge(json!({"from":records::date(1),"to":records::date(end)}));
        dispatcher.expect_error("INVALID_ARGUMENT", &mut admin, "admin.data.purge", input);
    }
    let kept = dispatcher.call(
        &mut writer,
        "memory.get",
        json!({"target":{"kind":"memory","id":memory["id"]}}),
    );
    assert_eq!(kept["record"]["body"], "keep");
}

#[test]
fn rename_invalidates_purge_and_knowledge_name_confirmation() {
    let (_home, paths) = home();
    let mut dispatcher = open_with_global(&paths);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let id = project(&mut dispatcher, &mut admin, "work");
    let preview = dispatcher.call(&mut admin, "admin.scope.show", json!({"scopeId":id}));
    dispatcher.call(
        &mut admin,
        "admin.scope.update",
        json!({"scopeId":id,"name":"renamed"}),
    );
    let mut input = json!({"scopeId":id,"confirmedName":preview["name"]});
    dispatcher.expect_error(
        "CONFLICT",
        &mut admin,
        "admin.knowledge.delete",
        input.clone(),
    );
    input["confirmedScopeId"] = json!(id);
    dispatcher.expect_error("CONFLICT", &mut admin, "admin.data.purge", input);
    dispatcher.call(
        &mut admin,
        "admin.data.purge",
        json!({"scopeId":id,"confirmedScopeId":id}),
    );
}

#[test]
fn scope_management_config_revision_and_dashboard_confirmation() {
    let (_home, paths) = home();
    let mut dispatcher = open_with_global(&paths);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let work = project(&mut dispatcher, &mut admin, "work");
    let archive = project(&mut dispatcher, &mut admin, "archive");
    let first = dispatcher.call(&mut admin, "admin.scope.list", json!({"limit":1}));
    assert_eq!(first["items"][0]["name"], "archive");
    let next = dispatcher.call(
        &mut admin,
        "admin.scope.list",
        json!({"cursor":first["nextCursor"]}),
    );
    assert_eq!(next["items"][0]["name"], "global");
    assert_eq!(next["items"][1]["name"], "work");
    let show = dispatcher.call(&mut admin, "admin.scope.show", json!({"scopeId":work}));
    assert_eq!(show["allowGeneration"], false);
    assert_eq!(show["allowEmbedding"], false);
    let file = paths.root.join("config.json");
    config::save(
        &file,
        &config::Config {
            revision: 7,
            wait_hours: Some(42),
            ..config::Config::default()
        },
    )
    .unwrap();
    let list = dispatcher.call(&mut admin, "admin.config.list", json!({}));
    assert!(
        list["values"]
            .as_array()
            .unwrap()
            .contains(&json!({"key":"waitHours","value":42}))
    );
    let (mut dashboard, _) = hello(
        &mut dispatcher,
        json!({"protocolVersion":1,"connectionKind":"global-admin","client":{"kind":"dashboard"}}),
    );
    let update = |revision| {
        json!({"schemaVersion":1,"operation":"admin.scope.update","expectedConfigRevision":revision,
        "input":{"scopeId":work,"name":"renamed","allowEmbedding":true}})
    };
    dispatcher.expect_error(
        "CONFLICT",
        &mut dashboard,
        "dashboard.admin.execute.v1",
        update(0),
    );
    let applied = dispatcher.send(&mut dashboard, "dashboard.admin.execute.v1", update(7));
    let updated = returned("admin.scope.update", &applied["result"]);
    assert_eq!(updated["name"], "renamed");
    assert_eq!(updated["allowEmbedding"], true);
    dispatcher.expect_error(
        "CONFLICT",
        &mut dashboard,
        "dashboard.admin.execute.v1",
        update(7),
    );
    let conflicting = dispatcher.send(
        &mut admin,
        "admin.scope.update",
        json!({"scopeId":work,"name":"archive","allowGeneration":true}),
    );
    assert_error("CONFLICT", &conflicting);
    let revised = dispatcher.call(&mut admin, "admin.config.get", json!({"key":"revision"}));
    assert_eq!(revised["value"], 8);
    assert!(
        config::read_optional(&file)
            .unwrap()
            .unwrap()
            .scope_permissions[&work]
            .allow_embedding
    );

    let response = send(
        &mut dispatcher,
        &mut Session::default(),
        "system.hello",
        json!({"protocolVersion":1,"connectionKind":"scoped","client":{"kind":"dashboard"},"scopeId":Uuid::new_v4()}),
    );
    assert_error("NOT_FOUND", &response);
    let (mut scoped_dashboard, greeted) = hello(
        &mut dispatcher,
        json!({"protocolVersion":1,"connectionKind":"scoped","client":{"kind":"dashboard"},"scopeId":work}),
    );
    assert_eq!(greeted["scopeId"], work);
    let purge = |id: &str, dry_run| {
        json!({"schemaVersion":1,"operation":"admin.data.purge","expectedConfigRevision":8,
        "input":{"scopeId":id,"confirmedScopeId":id,"dryRun":dry_run}})
    };
    dispatcher.expect_error(
        "SCOPE_DENIED",
        &mut scoped_dashboard,
        "dashboard.admin.execute.v1",
        purge(&archive, false),
    );
    let mut writer = scoped(
        &mut dispatcher,
        access(&["renamed"], &["renamed"], Some("renamed")),
    );
    let id =
        dispatcher.call(&mut writer, "memory.remember", json!({"body":"purge me"}))["id"].clone();
    for (dry_run, status) in [(true, "planned"), (false, "purged")] {
        let result = dispatcher.send(
            &mut scoped_dashboard,
            "dashboard.admin.execute.v1",
            purge(&work, dry_run),
        );
        assert_eq!(
            returned("admin.data.purge", &result["result"])["status"],
            status
        );
    }
    assert_eq!(
        dispatcher.call(
            &mut writer,
            "memory.get",
            json!({"target":{"kind":"memory","id":id}})
        )["record"],
        Value::Null
    );

    let preview = dispatcher.call(
        &mut admin,
        "admin.scope.delete.preview",
        json!({"scopeId":work}),
    );
    assert_eq!(preview["name"], "renamed");
    let mut wrong_name = deletion_input(&preview);
    wrong_name["confirmedName"] = json!("work");
    dispatcher.expect_error("CONFLICT", &mut admin, "admin.scope.delete", wrong_name);
    let deleted = dispatcher.call(&mut admin, "admin.scope.delete", deletion_input(&preview));
    assert_eq!(deleted["status"], "completed");
    let config = config::read_optional(&file).unwrap().unwrap();
    assert_eq!(config.revision, 9);
    assert!(!config.scope_permissions.contains_key(&work));
    dispatcher.expect_error(
        "SCOPE_DENIED",
        &mut writer,
        "memory.remember",
        json!({"body":"scope was deleted"}),
    );
}

#[test]
fn adapter_scope_aliases_and_scope_delete_references() {
    let (_home, paths) = home();
    let mut dispatcher = open(&paths);
    let directory = tempfile::tempdir().unwrap();
    let directory_path = directory.path().canonicalize().unwrap();
    let mut admin = cli(&mut dispatcher, "global-admin");
    let created = dispatcher.call(
        &mut admin,
        "admin.scope.create",
        json!({
            "name":"work","paths":[directory_path],"aliases":[
                {"kind":"gitRemote","value":"https://user:password@example.com/team/repo.git"},
                {"kind":"gitRemote","value":"example.net:443/team/repo"},
            ],
        }),
    );
    let scope: ScopeId = created["scopeId"].as_str().unwrap().parse().unwrap();
    let stored = dispatcher.call(&mut admin, "admin.scope.show", created);
    let aliases = stored["aliases"].as_array().unwrap();
    assert!(aliases.contains(&json!({"kind":"gitRemote","value":"example.com/team/repo"})));
    assert!(aliases.contains(&json!({"kind":"gitRemote","value":"example.net:443/team/repo"})));
    let directory_access: MemoryAccess =
        serde_json::from_value(access(&["work"], &[], None)).unwrap();
    let configured = tempfile::tempdir().unwrap();
    let configured_path = configured.path().canonicalize().unwrap();
    DirectoryStore::for_home(&paths.home)
        .unwrap()
        .upsert(None, &configured_path, true, &directory_access)
        .unwrap();
    CodexDirectoryStore::for_home(&paths.home)
        .unwrap()
        .record(&directory_path)
        .unwrap();
    let input = json!({"protocolVersion":1,"connectionKind":"scoped","client":{"kind":"mcp","adapterId":"codex"},"memoryAccess":directory_access});
    for host in [
        Metadata {
            path: Some(directory_path.to_str().unwrap().to_owned()),
            remote: None,
        },
        Metadata {
            path: None,
            remote: crate::scope_host::normalize_git_remote(
                "https://user:secret@example.com/team/repo.git",
            ),
        },
    ] {
        dispatcher.begin_request(Cancel::new(), Some(Ok(host)));
        let (_, greeted) = hello(&mut dispatcher, input.clone());
        assert_eq!(greeted["scopeId"], scope.to_string());
    }
    let log = dispatcher.call(
        &mut admin,
        "admin.scope.create",
        json!({"logOf":scope.to_string(),"allowCapture":true}),
    );
    let log = dispatcher.call(&mut admin, "admin.scope.show", log);
    let name = log["name"].as_str().unwrap();
    let store = crate::capture::Store::for_home(&paths.home).unwrap();
    let mut capture_access = access(&[name], &[], None);
    capture_access["captureScope"] = json!(name);
    let queued = store
        .enqueue(
            crate::capture::PermissionSource::MemniveDirectories,
            &json!({"memoryAccess":capture_access}),
            &crate::capture::Record {
                source: "codex".into(),
                directory: directory_path.to_str().unwrap().to_owned(),
                session: "conversation".into(),
                turn: "turn".into(),
                body: crate::capture::Content::User {
                    content: "pending conversation".into(),
                },
            },
        )
        .unwrap();
    assert_eq!(queued["status"], "queued");
    let entry = store.next(&mut None).unwrap().unwrap();
    let preview = dispatcher.call(
        &mut admin,
        "admin.scope.delete.preview",
        json!({"scopeId":scope.to_string()}),
    );
    let directory_paths: BTreeSet<_> = preview["references"]["directoryPaths"]
        .as_array()
        .unwrap()
        .iter()
        .map(|path| path.as_str().unwrap().to_owned())
        .collect();
    // Directory grants are stored under their match key, which Windows folds
    // to lower case; the Codex list keeps the path as recorded.
    assert_eq!(
        directory_paths,
        BTreeSet::from([
            directory_path.to_str().unwrap().to_owned(),
            match_key(&configured_path).unwrap(),
        ])
    );
    assert_eq!(
        preview["references"]["pendingSessionIds"],
        json!([entry.prepared.identity])
    );
}

#[test]
fn scope_delete_preview_lists_directories_whose_grants_no_longer_validate() {
    let (_home, paths) = home();
    let mut dispatcher = open(&paths);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let scope = project(&mut dispatcher, &mut admin, "work");
    let directory = tempfile::tempdir().unwrap();
    let directory_path = directory.path().canonicalize().unwrap();
    let mut grant: MemoryAccess =
        serde_json::from_value(access(&["work", "work-log"], &["work"], Some("work"))).unwrap();
    grant.capture_scope = Some("work-log".into());
    DirectoryStore::for_home(&paths.home)
        .unwrap()
        .upsert(None, &directory_path, true, &grant)
        .unwrap();
    let file = paths.home.join(".memnive/directories.v1.json");
    let mut stored: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    stored["directories"][0]["captureScope"] = json!("unreadable");
    fs::write(&file, serde_json::to_vec(&stored).unwrap()).unwrap();
    let preview = dispatcher.call(
        &mut admin,
        "admin.scope.delete.preview",
        json!({"scopeId":scope}),
    );
    assert_eq!(
        preview["references"]["directoryPaths"],
        json!([match_key(&directory_path).unwrap()])
    );
}

#[test]
fn reports_database_states_and_passes_cancellation_to_the_dispatcher() {
    let (_home, paths) = home();
    let mut dispatcher = open(&paths);
    let mut system = cli(&mut dispatcher, "system-read");
    let mut admin = cli(&mut dispatcher, "global-admin");
    let ready = dispatcher.call(&mut system, "system.status", json!({}));
    assert_eq!(ready["storage"]["state"], "available");
    assert_eq!(ready["pendingScopeDeletions"], 0);
    let db = dispatcher.call(&mut admin, "admin.database.status", json!({}));
    assert_eq!(db["pathDisplay"], paths.database.to_str().unwrap());
    assert!(db["sizeBytes"].as_u64().unwrap() > 0);
    let diagnose = dispatcher.call(&mut system, "system.diagnose", json!({}));
    assert_eq!(diagnose["pathDisplay"], db["pathDisplay"]);
    assert_eq!(diagnose["sizeBytes"], db["sizeBytes"]);
    let cancel = Cancel::new();
    cancel.cancel();
    dispatcher.begin_request(cancel, None);
    dispatcher.expect_error(
        "CANCELLED",
        &mut system,
        "memory.search",
        json!({"query":"cancelled"}),
    );
    drop(dispatcher);

    fs::write(&paths.database, b"foreign file").unwrap();
    for (reason, kind) in [
        ("NOT_CORE_DATABASE", "NotCoreDatabase"),
        ("RESTORE_PENDING", "RestorePending"),
    ] {
        if kind == "RestorePending" {
            fs::write(paths.root.join("data/restore-pending.json"), b"{}").unwrap();
        }
        let mut dispatcher = open(&paths);
        let mut system = cli(&mut dispatcher, "system-read");
        let status = dispatcher.call(&mut system, "system.status", json!({}));
        assert_eq!(
            status["storage"],
            json!({"state":"unavailable","reason":reason})
        );
        let diagnose = dispatcher.call(&mut system, "system.diagnose", json!({}));
        assert_eq!(diagnose["storage"], status["storage"]);
        assert_eq!(diagnose["checks"][0]["state"], "error");
        let error = dispatcher.send(&mut system, "memory.search", json!({"query":"unavailable"}));
        assert_error("STORAGE_UNAVAILABLE", &error);
        assert_eq!(error["error"]["data"]["values"]["kind"], kind);
    }
}

#[path = "conversation_read_tests.rs"]
mod conversation_reads;

#[path = "../../../tests/persona_turns.rs"]
mod persona_turns;

#[path = "unit4_tests.rs"]
mod unit4;

#[path = "unit5_tests.rs"]
mod unit5;

#[test]
fn hello_reports_a_generation_digest_stable_until_core_reopens() {
    let (_home, paths) = home();
    let mut dispatcher = open(&paths);
    let hello_input =
        json!({"protocolVersion":1,"connectionKind":"system-read","client":{"kind":"cli"}});
    let (_, initial) = hello(&mut dispatcher, hello_input.clone());
    let (_, second) = hello(&mut dispatcher, hello_input.clone());
    assert_eq!(second["generation"], initial["generation"]);
    assert_ne!(second["connectionId"], initial["connectionId"]);

    drop(dispatcher);
    let (_, reopened) = hello(&mut open(&paths), hello_input.clone());
    assert_ne!(reopened["generation"], initial["generation"]);

    let mut unavailable = CoreDispatcher::new(&paths, Storage::Unavailable { kind: "fixture" });
    let (_, first) = hello(&mut unavailable, hello_input.clone());
    let (_, second) = hello(&mut unavailable, hello_input);
    assert_eq!(first["generation"], second["generation"]);
}

#[test]
fn internal_causes_reach_worker_logs_and_stay_out_of_rpc_errors() {
    let (_home, paths) = home();
    let mut dispatcher = CoreDispatcher::new(&paths, Storage::Unavailable { kind: "Io" });
    let json_error = serde_json::from_str::<Value>("{").unwrap_err();
    for (source, fragment) in [
        (
            DispatchError::from(Error::Io(io::Error::other("database read failed"))),
            "database read failed",
        ),
        (
            DispatchError::from(json_error),
            "EOF while parsing an object at line 1 column 1",
        ),
    ] {
        dispatcher.begin_request(Cancel::new(), Some(Err(source)));
        let mut session = Session::default();
        let response = dispatcher.send(
            &mut session,
            "system.hello",
            json!({"protocolVersion":1,"connectionKind":"global-admin","client":{"kind":"cli"}}),
        );
        assert_eq!(response["error"]["code"], -32603);
        assert_eq!(response["error"]["data"]["code"], "INTERNAL");
        assert_eq!(response["error"]["message"], "Internal error");
        assert!(!response.to_string().contains(fragment));
        let logs = crate::worker_logs::read(&paths.root.join("logs"), &json!({"limit":1})).unwrap();
        assert!(
            logs["items"][0]["message"]
                .as_str()
                .unwrap()
                .contains(fragment),
            "{logs}"
        );
    }
}

#[test]
fn peer_admin_worker_logs_include_only_work_scopes() {
    let (_home, paths) = home();
    let mut dispatcher = open(&paths);
    let core = dispatcher.core().unwrap();
    let persona_scope = core
        .create_scope(
            "psynive-0123456789abcdef0123456789abcdef",
            &[],
            &[],
            &Cancel::new(),
        )
        .unwrap();
    let work_scope = core.create_scope("work", &[], &[], &Cancel::new()).unwrap();
    for (code, scope) in [
        ("PERSONA_VECTOR", persona_scope),
        ("WORK_VECTOR", work_scope),
    ] {
        let work = json!({"kind":"vector","scopeId":scope.to_string(),"subject":"memory"});
        crate::worker_logs::append(
            &paths.root.join("logs"),
            "warning",
            code,
            "Vector embedding failed",
            Some(&work),
        )
        .unwrap();
    }

    let (_signal, peer) = terminal_peer();
    dispatcher.context = relay::Context::Peer(peer.environment, peer.revoked);
    let mut terminal = cli(&mut dispatcher, "global-admin");
    let peer_logs = dispatcher.call(&mut terminal, "admin.worker.logs", json!({"work":"vector"}));
    assert_eq!(peer_logs["items"].as_array().unwrap().len(), 1);
    assert_eq!(peer_logs["items"][0]["code"], "WORK_VECTOR");
    assert_eq!(
        peer_logs["items"][0]["work"]["scopeId"],
        work_scope.to_string()
    );

    dispatcher.context = relay::Context::Local;
    let mut local = cli(&mut dispatcher, "global-admin");
    let local_logs = dispatcher.call(&mut local, "admin.worker.logs", json!({"work":"vector"}));
    assert_eq!(local_logs["items"].as_array().unwrap().len(), 2);
    assert!(local_logs["items"].as_array().unwrap().iter().any(|item| {
        item["code"] == "PERSONA_VECTOR" && item["work"]["scopeId"] == persona_scope.to_string()
    }));
    assert!(local_logs["items"].as_array().unwrap().iter().any(|item| {
        item["code"] == "WORK_VECTOR" && item["work"]["scopeId"] == work_scope.to_string()
    }));
}

#[test]
fn config_io_failure_logs_the_path_without_exposing_it_to_the_client() {
    let (_home, paths) = home();
    let mut dispatcher = CoreDispatcher::new(&paths, Storage::Unavailable { kind: "Io" });
    let mut admin = cli(&mut dispatcher, "global-admin");
    let path = paths.root.join("config.json");
    fs::create_dir(&path).unwrap();
    let response = dispatcher.send(&mut admin, "admin.config.list", json!({}));
    assert_eq!(response["error"]["data"]["code"], "INTERNAL");
    assert_eq!(response["error"]["message"], "Internal error");
    assert!(!response.to_string().contains("config.json"));
    let logs = crate::worker_logs::read(&paths.root.join("logs"), &json!({"limit":1})).unwrap();
    let message = logs["items"][0]["message"].as_str().unwrap();
    assert!(message.contains("admin.config.list"), "{message}");
    assert!(message.contains(path.to_str().unwrap()), "{message}");
}

#[test]
fn capture_switch_tracks_each_hook_and_preserves_starts_on_reenable() {
    use crate::platform::capture_since::{
        CaptureAgent::{Agy, ClaudeCode, Codex},
        CaptureSnapshot,
    };
    let (_home, paths) = home();
    let mut dispatcher = open(&paths);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let main = project(&mut dispatcher, &mut admin, "notes");
    let log = dispatcher.call(&mut admin, "admin.scope.create", json!({"logOf":main}));
    let id = &log["scopeId"];
    let show = |d: &mut CoreDispatcher<'_>, a: &mut Session| {
        d.call(a, "admin.scope.show", json!({"scopeId":id}))
    };
    assert_eq!(show(&mut dispatcher, &mut admin)["allowCapture"], false);
    let before = dispatcher.call(&mut admin, "admin.scope.show", json!({"scopeId":main}));
    let rejected = dispatcher.send(
        &mut admin,
        "admin.scope.update",
        json!({"scopeId":main,"name":"changed","allowCapture":true}),
    );
    assert_eq!(rejected["error"]["data"]["reason"], "SCOPE_ROLE_MISMATCH");
    assert_eq!(
        rejected["error"]["data"]["values"]["logScope"],
        show(&mut dispatcher, &mut admin)["name"]
    );
    assert_eq!(
        dispatcher.call(&mut admin, "admin.scope.show", json!({"scopeId":main})),
        before
    );
    let records = [
        (
            "claude-code",
            "claude_code",
            "hook",
            ".claude/settings.json",
        ),
        ("codex", "codex", "hook", ".codex/config.toml"),
        ("agy", "agy", "mcp", ".gemini/config/mcp_config.json"),
    ]
    .map(|(agent, host, component, file)| {
        json!({
            "integrationId":Uuid::now_v7(), "adapterId":agent, "adapterVersion":"1",
            "adapterApiVersion":1, "host":host, "hostVersion":"1", "target":"user",
            "components":[component], "createdAt":"2026-11-12T00:00:00Z",
            "managed":{(component):{
                "locator":format!("user:{file}"), "path":paths.home.join(file),
                "fileExisted":false, "managedContentSha256":"a".repeat(64)
            }}
        })
    });
    let mut file =
        crate::platform::open_private_file(&paths.root.join("integrations.v1.json"), true).unwrap();
    serde_json::to_writer(&mut file, &json!({"schemaVersion":1,"records":records})).unwrap();
    drop(file);
    let dirs = DirectoryStore::for_home(&paths.home).unwrap();
    let codex = CodexDirectoryStore::for_home(&paths.home).unwrap();
    let mut rev = None;
    for (dir, name) in [("a", "journal"), ("b", "journal"), ("c", "other")] {
        let path = paths.home.join(dir);
        fs::create_dir_all(path.join(".codex")).unwrap();
        let grant = MemoryAccess {
            read_scopes: vec![name.into()],
            capture_scope: Some(name.into()),
            ..Default::default()
        };
        rev = Some(dirs.upsert(rev.as_deref(), &path, true, &grant).unwrap());
        codex.record(&path).unwrap();
        fs::write(path.join(".codex/config.toml"),format!("[mcp_servers.memnive]\ncommand='memnive'\nargs=['serve','--read-scopes','{name}','--capture-scope','{name}']\n")).unwrap();
    }
    let update = json!({"scopeId":id,"name":"journal","allowCapture":true});
    let since = paths.root.join("capture-since.v1.json");
    crate::platform::capture_since::CaptureUpdate::prepare(
        &paths.home,
        &[ClaudeCode],
        &match_key(&paths.home.join("a")).unwrap(),
    )
    .unwrap()
    .record(Some(chrono::Utc::now()))
    .unwrap();
    let existing = fs::read(&since).unwrap();
    config::FAIL_CONFIG_PERSIST.set(true);
    dispatcher.expect_error("INTERNAL", &mut admin, "admin.scope.update", update.clone());
    assert!(!config::FAIL_CONFIG_PERSIST.get());
    assert_eq!(fs::read(&since).unwrap(), existing);
    assert_eq!(show(&mut dispatcher, &mut admin)["allowCapture"], false);
    dispatcher.call(&mut admin, "admin.scope.update", update.clone());
    let agents = [ClaudeCode, Codex, Agy];
    let snapshot = CaptureSnapshot::read(&paths.home, &agents).unwrap();
    for agent in agents {
        for dir in ["a", "b", "c"] {
            assert_eq!(
                snapshot
                    .lookup(agent, &paths.home.join(dir))
                    .unwrap()
                    .is_some(),
                dir != "c" && agent != Agy
            );
        }
    }
    let first = fs::read(&since).unwrap();
    let off = json!({"scopeId":id,"allowCapture":false});
    dispatcher.call(&mut admin, "admin.scope.update", off.clone());
    dispatcher.call(&mut admin, "admin.scope.update", update.clone());
    assert_eq!(fs::read(&since).unwrap(), first);
    dispatcher.call(&mut admin, "admin.scope.update", off);
    fs::remove_file(&since).unwrap();
    fs::create_dir(&since).unwrap();
    assert!(
        dispatcher
            .send(&mut admin, "admin.scope.update", update)
            .get("error")
            .is_some()
    );
    assert_eq!(show(&mut dispatcher, &mut admin)["allowCapture"], false);
}

#[test]
fn persona_uses_one_nearest_entry_and_releases_the_borrowed_database() {
    let (temp, paths) = home();
    let mut dispatcher = open(&paths);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let weak = Arc::downgrade(dispatcher.shared_core().unwrap());
    dispatcher
        .environment_labels(&Connection::default())
        .unwrap();
    assert!(dispatcher.environment_labels.lock().unwrap().is_some());
    let seed = json!({"name":"mira","profile":"test","beliefs":[]});
    dispatcher.call(
        &mut admin,
        "admin.persona.create",
        json!({"personaId":"first","seedJson":seed.to_string(),"dryRun":false}),
    );
    assert!(dispatcher.environment_labels.lock().unwrap().is_none());
    let store = DirectoryStore::for_home(temp.path()).unwrap();
    let parent = temp.path().join("work");
    let child = parent.join("child");
    let nested = child.join("nested");
    fs::create_dir_all(&nested).unwrap();
    let preview = dispatcher.call(
        &mut admin,
        "admin.persona.select",
        json!({"personaId":"first","dryRun":true}),
    );
    assert!(dispatcher.config().unwrap().persona_id.is_none());
    dispatcher.call(
        &mut admin,
        "admin.persona.select",
        json!({"personaId":"first","dryRun":false,"expectedConfigRevision":preview["configRevision"]}),
    );
    let resolve = |dispatcher: &CoreDispatcher<'_>, dir: &Path| {
        dispatcher
            .with_directory_persona(dir, |_, binding| Ok(binding.persona_id.clone()))
            .unwrap()
    };
    let outside = tempfile::tempdir().unwrap();
    for dir in [parent.as_path(), &child, &nested, outside.path()] {
        assert_eq!(resolve(&dispatcher, dir).as_deref(), Some("first"));
    }
    // A directory selection replaces the home default below it only.
    dispatcher.call(
        &mut admin,
        "admin.persona.create",
        json!({"personaId":"second","seedJson":seed.to_string(),"dryRun":false}),
    );
    let parent_key = crate::platform::directories::match_key(&parent).unwrap();
    let child_key = crate::platform::directories::match_key(&child).unwrap();
    let pin = dispatcher.call(
        &mut admin,
        "admin.persona.select",
        json!({"personaId":"second","directory":parent,"dryRun":true}),
    );
    assert_eq!(pin["directory"], parent_key);
    dispatcher.expect_error(
        "INVALID_ARGUMENT",
        &mut admin,
        "admin.persona.select",
        json!({"personaId":"second","directory":"relative/path","dryRun":true}),
    );
    assert_eq!(resolve(&dispatcher, &nested).as_deref(), Some("first"));
    dispatcher.expect_error(
        "NOT_FOUND",
        &mut admin,
        "admin.persona.select",
        json!({"personaId":"missing","directory":parent,"dryRun":true}),
    );
    dispatcher.call(
        &mut admin,
        "admin.persona.select",
        json!({"personaId":"second","directory":parent,"dryRun":false,"expectedConfigRevision":pin["configRevision"]}),
    );
    assert_eq!(
        dispatcher.config().unwrap().persona_id.as_deref(),
        Some("first")
    );
    let off = dispatcher.call(
        &mut admin,
        "admin.persona.select",
        json!({"personaId":null,"directory":child,"dryRun":true}),
    );
    assert_eq!(off["directory"], child_key);
    dispatcher.call(
        &mut admin,
        "admin.persona.select",
        json!({"personaId":null,"directory":child,"dryRun":false,"expectedConfigRevision":off["configRevision"]}),
    );
    assert_eq!(resolve(&dispatcher, &nested), None);
    assert_eq!(resolve(&dispatcher, &child), None);
    assert_eq!(resolve(&dispatcher, &parent).as_deref(), Some("second"));
    let clear = dispatcher.call(
        &mut admin,
        "admin.persona.select",
        json!({"directory":child,"dryRun":true}),
    );
    assert_eq!(clear["directory"], child_key);
    dispatcher.call(
        &mut admin,
        "admin.persona.select",
        json!({"directory":child,"dryRun":false,"expectedConfigRevision":clear["configRevision"]}),
    );
    for dir in [parent.as_path(), &child, &nested] {
        assert_eq!(resolve(&dispatcher, dir).as_deref(), Some("second"));
    }
    assert_eq!(
        resolve(&dispatcher, outside.path()).as_deref(),
        Some("first")
    );
    let inventory = dispatcher.call(&mut admin, "admin.persona.inventory", json!({}));
    assert_eq!(
        inventory["personaDirectories"],
        json!({&parent_key:"second"})
    );
    // A directory that is gone can lose its selection, but not gain one.
    let gone = temp.path().join("gone");
    fs::create_dir(&gone).unwrap();
    let gone_key = crate::platform::directories::match_key(&gone).unwrap();
    let pinned = dispatcher.call(
        &mut admin,
        "admin.persona.select",
        json!({"personaId":null,"directory":gone,"dryRun":false,"expectedConfigRevision":inventory["configRevision"]}),
    );
    fs::remove_dir(&gone).unwrap();
    dispatcher.expect_error(
        "INVALID_ARGUMENT",
        &mut admin,
        "admin.persona.select",
        json!({"personaId":"second","directory":gone_key,"dryRun":true}),
    );
    let removed = dispatcher.call(
        &mut admin,
        "admin.persona.select",
        json!({"directory":gone_key,"dryRun":false,"expectedConfigRevision":pinned["configRevision"]}),
    );
    assert_eq!(removed["directory"], gone_key);
    let inventory = dispatcher.call(&mut admin, "admin.persona.inventory", json!({}));
    assert_eq!(
        inventory["personaDirectories"],
        json!({&parent_key:"second"})
    );
    let revision = store
        .upsert(None, &parent, false, &MemoryAccess::default())
        .unwrap();
    assert_eq!(resolve(&dispatcher, &child), None);
    store
        .upsert(Some(&revision), &child, true, &MemoryAccess::default())
        .unwrap();
    assert_eq!(resolve(&dispatcher, &nested).as_deref(), Some("second"));
    assert_eq!(resolve(&dispatcher, &parent), None);
    dispatcher.close_core();
    assert!(weak.upgrade().is_none());
    dispatcher.expect_error(
        "STORAGE_UNAVAILABLE",
        &mut admin,
        "admin.persona.select",
        json!({"personaId":"first","dryRun":true}),
    );
    dispatcher.reopen_core();
    assert_eq!(resolve(&dispatcher, &child).as_deref(), Some("second"));
}

#[test]
fn persona_scope_names_never_grant_work_access_or_capture() {
    let (temp, paths) = home();
    let mut dispatcher = open(&paths);
    let core = dispatcher.core().unwrap();
    let create = |name| core.create_scope(name, &[], &[], &Cancel::new()).unwrap();
    let work = create("work");
    let reserved = create("psynive-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
    let log = create("psynive-bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb");
    let mut config = config::Config::default();
    config.scope_permissions.insert(
        log.to_string(),
        config::ScopePermission {
            log_of: Some(work),
            allow_capture: true,
            allow_embedding: true,
            allow_generation: true,
            capture_epoch: None,
        },
    );
    config::save(&paths.root.join("config.json"), &config).unwrap();
    assert!(
        capture_queue::build_policy(core, &config)
            .unwrap()
            .scopes
            .is_empty()
    );
    let store = DirectoryStore::for_home(temp.path()).unwrap();
    let access = MemoryAccess {
        read_scopes: vec![
            "psynive-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
            "psynive-bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".into(),
            "work".into(),
        ],
        write_scopes: vec![
            "psynive-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
            "work".into(),
        ],
        write_scope: Some("psynive-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into()),
        capture_scope: Some("psynive-bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".into()),
    };
    store.upsert(None, temp.path(), true, &access).unwrap();
    let entry = store.lookup(temp.path()).unwrap().unwrap();
    let mut session = scoped(&mut dispatcher, json!(entry.access));
    let status = dispatcher.call(&mut session, "session.get", json!({}));
    for field in ["readScopes", "writeScopes"] {
        assert_eq!(
            status[field],
            json!([{"id":work.to_string(),"name":"work"}])
        );
    }
    assert!(status.get("writeScope").is_none());
    assert!(status.get("captureScope").is_none());
    assert_eq!(status["capture"], false);
    dispatcher.expect_error(
        "SCOPE_DENIED",
        &mut session,
        "memory.search",
        json!({"query":"secret","scopes":[reserved.to_string()]}),
    );
    dispatcher.expect_error(
        "SCOPE_DENIED",
        &mut session,
        "memory.remember",
        json!({"body":"secret","scope":reserved.to_string()}),
    );
    let mut admin = cli(&mut dispatcher, "global-admin");
    for input in [
        json!({"name":"psynive-cccccccccccccccccccccccccccccccc"}),
        json!({"logOf":reserved.to_string()}),
    ] {
        dispatcher.expect_error("INVALID_ARGUMENT", &mut admin, "admin.scope.create", input);
    }
    for (scope, name) in [
        (reserved, "normal"),
        (work, "psynive-cccccccccccccccccccccccccccccccc"),
        (work, "renamed"),
    ] {
        dispatcher.expect_error(
            "INVALID_ARGUMENT",
            &mut admin,
            "admin.scope.update",
            json!({"scopeId":scope.to_string(),"name":name}),
        );
    }
}

#[test]
fn psynive_prefix_allows_work_and_paired_logs() {
    let (_home, paths) = home();
    let mut dispatcher = open(&paths);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let id = project(&mut dispatcher, &mut admin, "psynive-core");
    let log = dispatcher.call(
        &mut admin,
        "admin.scope.create",
        json!({"logOf":id,"allowCapture":true}),
    );
    for name in ["psynive", "psynive-core"] {
        let updated = dispatcher.call(
            &mut admin,
            "admin.scope.update",
            json!({"scopeId":id,"name":name}),
        );
        assert_eq!(updated["logScopeId"], log["scopeId"]);
        let policy =
            capture_queue::build_policy(dispatcher.core().unwrap(), &dispatcher.config().unwrap())
                .unwrap();
        assert!(policy.scopes[0].allow_capture);
    }
    let mut session = scoped(
        &mut dispatcher,
        json!({"readScopes":["psynive-core"],"writeScopes":["psynive-core"],"writeScope":"psynive-core"}),
    );
    dispatcher.call(&mut session, "memory.remember", json!({"body":"visible"}));
    let result = dispatcher.call(&mut session, "memory.search", json!({"query":"visible"}));
    assert!(result.to_string().contains("visible"));
}

#[test]
fn persona_queue_discovery_logs_failures_but_not_an_absent_queue() {
    let (_home, paths) = home();
    let mut dispatcher = open(&paths);
    let log = paths.root.join("logs/worker.v1.jsonl");
    let diagnostics = || {
        let text = fs::read_to_string(&log).unwrap_or_default();
        assert!(!text.contains("private content"));
        text.matches("PERSONA_QUEUE_READ_FAILED").count()
    };
    dispatcher.drain_personas();
    assert_eq!(diagnostics(), 0);

    let pending = paths.root.join("capture/persona/pending");
    fs::create_dir_all(pending.parent().unwrap()).unwrap();
    fs::write(&pending, "private content").unwrap();
    dispatcher.drain_personas();
    assert_eq!(diagnostics(), 1);

    fs::remove_file(&pending).unwrap();
    ensure_private_directory(&pending).unwrap();
    config::write_secure(&paths.root.join("worker.v1.json"), b"private content").unwrap();
    dispatcher.drain_personas();
    assert_eq!(diagnostics(), 2);
}

#[test]
fn committed_persona_turn_never_enters_work_and_releases_core() {
    use crate::{capture::persona::Action, hook::Host, worker::work::Capability};
    let (temp, paths) = home();
    let mut dispatcher = open(&paths);
    let weak = Arc::downgrade(dispatcher.shared_core().unwrap());
    let mut admin = cli(&mut dispatcher, "global-admin");
    let seed = json!({"name":"mira","profile":"Evening star","beliefs":[]});
    dispatcher.call(
        &mut admin,
        "admin.persona.create",
        json!({"personaId":"mira","seedJson":seed.to_string(),"dryRun":false}),
    );
    config::select_persona(&paths, Some("mira"));
    let store = crate::capture::Store::for_home(temp.path()).unwrap();
    let stage = |event: &str| {
        let input = json!({"session_id":"HOST/会話","turn_id":"turn:42","cwd":temp.path(),"hook_event_name":event,"prompt":"old question","last_assistant_message":"old answer"});
        let event = crate::hook::capture_event(Host::ClaudeCode, &input)
            .unwrap()
            .unwrap();
        store.stage_persona(&event).unwrap()
    };
    let Action::Context(request) = stage("UserPromptSubmit") else {
        panic!("missing prompt")
    };
    let (mut hook, _) = hello(
        &mut dispatcher,
        json!({"protocolVersion":1,"connectionKind":"scoped","client":{"kind":"hook"},"projectPath":temp.path(),"externalSessionId":"HOST/会話","memoryAccess":MemoryAccess::default()}),
    );
    let text = dispatcher.call(&mut hook, "persona.context", json!({"turnKey":request.key}));
    assert!(text["context"].as_str().unwrap().contains("Evening star"));
    let output = crate::hook::CaptureOutput {
        nudge: true,
        context: Some(text["context"].as_str().unwrap().into()),
    }
    .json(Host::ClaudeCode);
    let combined = output["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert!(combined.contains(crate::hook::NUDGE_MESSAGE) && combined.contains("Evening star"));
    assert!(matches!(stage("Stop"), Action::Wake));
    dispatcher.drain_personas();
    let core = dispatcher.core().unwrap();
    let cancel = Cancel::new();
    let dir = paths.root.join("personas/mira");
    let conversation = psynive_core::ScopePurpose::Conversation(persona::PARTNER_ID.into());
    let (id, _) = psynive_core::SharedPersona::inspect_scope_bindings(&dir)
        .unwrap()
        .into_iter()
        .find(|(_, purpose)| *purpose == conversation)
        .expect("missing conversation scope");
    let scopes = core.list_scopes(&cancel).unwrap();
    let scope = scopes.iter().find(|s| s.id == id).unwrap();
    assert_eq!(
        core.export_memories(scope.id, 10, None, &cancel)
            .unwrap()
            .memories
            .len(),
        2
    );
    let mut config = config::Config::default();
    config.scope_permissions.insert(
        scope.id.to_string(),
        config::ScopePermission {
            log_of: Some(scope.id),
            allow_capture: true,
            allow_generation: true,
            allow_embedding: true,
            ..Default::default()
        },
    );
    assert!(
        capture_queue::build_policy(core, &config)
            .unwrap()
            .scopes
            .is_empty()
    );
    for capability in Capability::ALL {
        assert!(
            capability
                .permitted_scopes(core, &config, &cancel)
                .unwrap()
                .is_empty()
        );
    }
    for grant in [
        MemoryAccess {
            read_scopes: vec![scope.name.clone()],
            write_scopes: vec![scope.name.clone()],
            write_scope: Some(scope.name.clone()),
            capture_scope: None,
        },
        MemoryAccess {
            read_scopes: vec![scope.name.clone()],
            capture_scope: Some(scope.name.clone()),
            ..Default::default()
        },
    ] {
        let mut session = scoped(&mut dispatcher, json!(grant));
        let status = dispatcher.call(&mut session, "session.get", json!({}));
        assert_eq!(status["readScopes"], json!([]));
        assert_eq!(status["writeScopes"], json!([]));
        assert_eq!(status["capture"], false);
    }
    dispatcher.close_core();
    assert!(weak.upgrade().is_none());
}
