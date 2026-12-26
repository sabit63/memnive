use super::*;
use memnive_core::{ConversationId, RequestId};

const SESSIONS: &str = "admin.knowledge.sessions";

fn request_sessions(
    dispatcher: &mut CoreDispatcher<'_>,
    session: &mut Session,
    input: &Value,
) -> Value {
    send(
        dispatcher,
        session,
        DASHBOARD_ADMIN,
        json!({"schemaVersion":1,"operation":SESSIONS,"input":input}),
    )
}

pub(super) fn sessions(
    dispatcher: &mut CoreDispatcher<'_>,
    session: &mut Session,
    input: &Value,
) -> Value {
    let response = request_sessions(dispatcher, session, input);
    assert!(response.get("error").is_none(), "{response}");
    returned(SESSIONS, &response["result"])
}

#[test]
fn pages_follow_first_memory_time_and_include_standalone_memories() {
    let (_home, paths) = home();
    let mut dispatcher = setup(&paths, None, None);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let scope = project(&mut dispatcher, &mut admin, "work");
    let mut dashboard = dashboard_session(&mut dispatcher, "scoped", Some(&scope));
    let group = ConversationId::from_bytes([9; 16]);
    let memory = |conversation_id, occurred_at| {
        save_in(
            &dispatcher,
            &scope,
            "note",
            conversation_id,
            Some(occurred_at),
        )
    };
    memory(Some(group), 3000);
    let tied = memory(None, 1000);
    memory(Some(group), 1000);
    let early = memory(None, 0);
    let late = memory(None, 2000);
    let page = sessions(
        &mut dispatcher,
        &mut dashboard,
        &json!({"scopeId":scope,"limit":2.0}),
    );
    let row = |id: String, first, last, count| {
        json!({"id":id, "firstAt":first, "lastAt":last,
        "memories":count,"extraction":{"state":"pending"},"outdated":false})
    };
    let at = |s| format!("1970-01-01T00:00:0{s}.000Z");
    assert_eq!(
        page["items"],
        json!([
            row(early.to_string(), at(0), at(0), 1),
            row(tied.to_string(), at(1), at(1), 1)
        ])
    );
    let next = sessions(
        &mut dispatcher,
        &mut dashboard,
        &json!({"scopeId":scope,"limit":2,"cursor":page["nextCursor"]}),
    );
    assert_eq!(
        next["items"],
        json!([
            row(group.to_string(), at(1), at(3), 2),
            row(late.to_string(), at(2), at(2), 1)
        ])
    );
    assert!(next.get("nextCursor").is_none());

    for i in 0..47 {
        save(&dispatcher, &scope, &format!("standalone {i}"));
    }
    let default_page = sessions(&mut dispatcher, &mut dashboard, &json!({"scopeId":scope}));
    assert_eq!(default_page["items"].as_array().unwrap().len(), 50);
    let all = sessions(
        &mut dispatcher,
        &mut dashboard,
        &json!({"scopeId":scope,"limit":100}),
    );
    assert_eq!(all["items"].as_array().unwrap().len(), 51);
    assert!(all.get("nextCursor").is_none());
}

pub(super) fn lease(dispatcher: &CoreDispatcher<'_>, scope: &str, stage: Stage) -> RequestId {
    dispatcher
        .core()
        .unwrap()
        .lease_llm_requests(
            &LeaseLlmRequests {
                query: query(stage),
                scope_ids: &[scope.parse().unwrap()],
                batch: false,
                input_limit_bytes: 100_000,
                generator_id: reply("").generator_id,
                limit: 1,
                ttl_ms: 60_000,
                plan_ready_before: None,
                contents_kind: ContentsWorkKind::All,
            },
            &Cancel::new(),
        )
        .unwrap()
        .requests[0]
        .request_id
}

#[test]
fn extraction_reports_failed_plan_and_contents() {
    let (_home, paths) = home();
    let mut dispatcher = setup(&paths, None, None);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let scope = project(&mut dispatcher, &mut admin, "work");
    let mut dashboard = dashboard_session(&mut dispatcher, "scoped", Some(&scope));
    let cancel = Cancel::new();
    let plan = save(&dispatcher, &scope, "plan failure");
    let core = dispatcher.core().unwrap();
    core.fail_llm_request(lease(&dispatcher, &scope, Stage::Plan), Some(1), &cancel)
        .unwrap();
    let contents = save(&dispatcher, &scope, "contents failure");
    core.complete_llm_request(
        lease(&dispatcher, &scope, Stage::Plan),
        &plan_reply("contents failure"),
        None,
        &cancel,
    )
    .unwrap();
    core.fail_llm_request(
        lease(&dispatcher, &scope, Stage::Contents),
        Some(1),
        &cancel,
    )
    .unwrap();
    let page = sessions(&mut dispatcher, &mut dashboard, &json!({"scopeId":scope}));
    for (item, (id, stage)) in page["items"]
        .as_array()
        .unwrap()
        .iter()
        .zip([(plan, "plan"), (contents, "contents")])
    {
        assert_eq!(item["id"], id.to_string());
        assert_eq!(item["extraction"], json!({"state":"failed","stage":stage}));
    }
    assert_eq!(page["items"].as_array().unwrap().len(), 2);
}

#[test]
fn completed_extraction_compares_selected_model_or_prompts_only() {
    let (_home, paths) = home();
    let mut dispatcher = setup(&paths, None, None);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let scope = project(&mut dispatcher, &mut admin, "work");
    let mut dashboard = dashboard_session(&mut dispatcher, "scoped", Some(&scope));
    publish_model_a(&dispatcher, &scope);
    configure(&mut dispatcher, &mut admin, true, false);
    let mut first = |dispatcher: &mut CoreDispatcher<'_>| {
        sessions(dispatcher, &mut dashboard, &json!({"scopeId":scope}))["items"][0].clone()
    };
    let current = first(&mut dispatcher);
    assert_eq!(current["extraction"], json!({"state":"done"}));
    assert_eq!(current["outdated"], false);
    call(
        &mut dispatcher,
        &mut admin,
        "admin.provider.add",
        json!({"providerId":"model-b","kind":"generation","model":"claude-haiku-5-5"}),
    );
    choose(&mut dispatcher, &mut admin, Some("model-b"), None);
    assert_eq!(first(&mut dispatcher)["outdated"], true);
    choose(&mut dispatcher, &mut admin, None, None);
    assert_eq!(first(&mut dispatcher), current);
}

#[test]
fn sessions_report_rebuild_blockers_when_the_selected_provider_is_missing() {
    let (_home, paths) = home();
    let mut dispatcher = setup(&paths, None, None);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let scope = project(&mut dispatcher, &mut admin, "work");
    let mut dashboard = dashboard_session(&mut dispatcher, "scoped", Some(&scope));
    let mut page = |dispatcher: &mut CoreDispatcher<'_>| {
        sessions(dispatcher, &mut dashboard, &json!({"scopeId":scope}))
    };
    let blocked = |code| json!({"items":[], "rebuildBlocked":{"code":code,"values":{}}});
    assert_eq!(page(&mut dispatcher), blocked("GENERATION_NOT_SELECTED"));
    permit(&mut dispatcher, &mut admin, &scope, true, false);
    configure(&mut dispatcher, &mut admin, true, false);
    assert_eq!(page(&mut dispatcher), json!({"items":[]}));
    fs::remove_file(paths.root.join("providers.v1.json")).unwrap();
    assert_eq!(page(&mut dispatcher), blocked("GENERATION_NOT_SELECTED"));
}

#[test]
fn dashboard_scope_grants_and_invalid_page_inputs_are_enforced() {
    let (_home, paths) = home();
    let mut dispatcher = setup(&paths, None, None);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let scope = project(&mut dispatcher, &mut admin, "work");
    let other = project(&mut dispatcher, &mut admin, "other");
    let own = save(&dispatcher, &scope, "own");
    let private = save(&dispatcher, &other, "private");
    let mut dashboard = dashboard_session(&mut dispatcher, "scoped", Some(&scope));
    let input = json!({"scopeId":scope});
    assert_eq!(
        sessions(&mut dispatcher, &mut dashboard, &input)["items"][0]["id"],
        own.to_string()
    );
    let other_input = json!({"scopeId":other});
    assert_error(
        "SCOPE_DENIED",
        &request_sessions(&mut dispatcher, &mut dashboard, &other_input),
    );
    let mut system = dashboard_session(&mut dispatcher, "system-read", None);
    assert_eq!(
        sessions(&mut dispatcher, &mut system, &other_input)["items"][0]["id"],
        private.to_string()
    );
    let mut global = dashboard_session(&mut dispatcher, "global-admin", None);
    assert_error(
        "SCOPE_DENIED",
        &request_sessions(&mut dispatcher, &mut global, &input),
    );
    for kind in ["scoped", "system-read"] {
        let mut session = cli(&mut dispatcher, kind);
        assert_error(
            "SCOPE_DENIED",
            &send(&mut dispatcher, &mut session, SESSIONS, input.clone()),
        );
    }
    let mut mcp = scoped(&mut dispatcher, access(&["work"], &[], None));
    assert_error(
        "SCOPE_DENIED",
        &send(&mut dispatcher, &mut mcp, SESSIONS, input),
    );
    for cursor in ["broken", "1_x", "999999999999999999999_1", "1_0"] {
        let response = request_sessions(
            &mut dispatcher,
            &mut dashboard,
            &json!({"scopeId":scope,"cursor":cursor}),
        );
        assert_error("INVALID_ARGUMENT", &response);
        assert_eq!(response["error"]["data"]["reason"], "INVALID_CURSOR");
    }
    // Schema rejection has no cursor decoding reason.
    let response = request_sessions(
        &mut dispatcher,
        &mut dashboard,
        &json!({"scopeId":scope,"cursor":"!"}),
    );
    assert_error("INVALID_ARGUMENT", &response);
    assert!(response["error"]["data"]["reason"].is_null());
}

#[test]
fn outdated_conversations_open_the_list_and_come_again_at_their_own_time() {
    let (_home, paths) = home();
    let mut dispatcher = setup(&paths, None, None);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let scope = project(&mut dispatcher, &mut admin, "work");
    configure(&mut dispatcher, &mut admin, true, false);
    // Saved now, so the last conversation in time order.
    publish_model_a(&dispatcher, &scope);
    let memory =
        |occurred_at| save_in(&dispatcher, &scope, "note", None, Some(occurred_at)).to_string();
    let early = memory(0);
    let later = memory(1000);
    call(
        &mut dispatcher,
        &mut admin,
        "admin.provider.add",
        json!({"providerId":"model-b","kind":"generation","model":"claude-haiku-5-5"}),
    );
    choose(&mut dispatcher, &mut admin, Some("model-b"), None);
    let mut dashboard = dashboard_session(&mut dispatcher, "scoped", Some(&scope));

    let mut pages = Vec::new();
    let mut input = json!({"scopeId":scope,"limit":1});
    loop {
        let page = sessions(&mut dispatcher, &mut dashboard, &input);
        let rows: Vec<_> = page["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| {
                (
                    item["id"].as_str().unwrap().to_owned(),
                    item["outdated"] == true,
                )
            })
            .collect();
        pages.push(rows);
        let Some(cursor) = page.get("nextCursor") else {
            break;
        };
        input["cursor"] = cursor.clone();
    }
    let outdated = pages[0][0].0.clone();
    assert_eq!(
        pages,
        [
            vec![(outdated.clone(), true), (early, false)],
            vec![(later, false)],
            vec![(outdated, true)],
        ]
    );
}
