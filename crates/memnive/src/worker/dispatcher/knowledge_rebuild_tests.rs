use super::{
    knowledge_sessions::{lease, sessions},
    *,
};
use crate::{providers::registry::Provider, worker::work::Capability};
use memnive_core::{FindInput, FindTargets, RecordKind};

const REBUILD: &str = "admin.knowledge.rebuild";
const DELETE: &str = "admin.knowledge.delete";
const REQUIRED: &str = "CONFIRMATION_REQUIRED";

struct Dashboard<'a> {
    worker: CoreDispatcher<'a>,
    admin: Session,
    scoped: Session,
    scope: String,
}

impl<'a> Dashboard<'a> {
    fn new(mut worker: CoreDispatcher<'a>) -> Self {
        let mut admin = cli(&mut worker, "global-admin");
        let scope = project(&mut worker, &mut admin, "work");
        let scoped = dashboard_session(&mut worker, "scoped", Some(&scope));
        Self {
            worker,
            admin,
            scoped,
            scope,
        }
    }

    fn envelope(&self, input: &Value) -> Value {
        json!({"schemaVersion":1,"operation":REBUILD,"scopeId":self.scope,"input":input,
            "expectedConfigRevision":self.worker.config().unwrap().revision})
    }

    fn request(&mut self, input: &Value) -> Value {
        let envelope = self.envelope(input);
        send(
            &mut self.worker,
            &mut self.scoped,
            DASHBOARD_ADMIN,
            envelope,
        )
    }

    fn preview(&mut self, selection: &Value) -> Value {
        let response =
            self.request(&json!({"scopeId":self.scope,"mode":"preview","sessions":selection}));
        result(&response)
    }

    fn execute(&mut self, selection: &Value, ticket: &Value) -> Value {
        self.request(&json!({"scopeId":self.scope,"mode":"execute","sessions":selection,"confirmation":ticket}))
    }

    /// Asks to delete the Scope's knowledge against the current configuration.
    fn delete(&mut self) -> Value {
        let envelope = json!({"schemaVersion":1,"operation":DELETE,"scopeId":self.scope,
            "input":{"scopeId":self.scope},
            "expectedConfigRevision":self.worker.config().unwrap().revision});
        send(
            &mut self.worker,
            &mut self.scoped,
            DASHBOARD_ADMIN,
            envelope,
        )
    }

    fn allowed(&self) -> (bool, bool) {
        let permission = self
            .worker
            .config()
            .unwrap()
            .scope_permission(self.scope.parse().unwrap());
        (permission.allow_generation, permission.allow_embedding)
    }

    fn permit(&mut self, generation: bool, vector: bool) {
        permit(
            &mut self.worker,
            &mut self.admin,
            &self.scope,
            generation,
            vector,
        );
    }

    fn enable(&mut self) {
        configure(&mut self.worker, &mut self.admin, true, false);
        self.permit(true, false);
    }

    fn generation_provider(&self) -> Provider {
        self.worker
            .work
            .selected(Capability::Generation, &self.worker.config().unwrap())
            .unwrap()
    }

    fn publish(&self, name: &str) {
        let core = self.worker.core().unwrap();
        let contents = json!({
            "topics":[{"id":"d1","title":name,"category":"semantic","claimIds":["c1"]}],
            "entities":[{"id":"e1","name":name,"description":null,"claimIds":["c1"],"targetClaimIds":["c1"]}]
        });
        for (stage, response, expected) in [
            (Stage::Plan, plan_reply(name), CompleteLlmOutcome::Saved),
            (
                Stage::Contents,
                contents.to_string(),
                CompleteLlmOutcome::Published,
            ),
        ] {
            let request = lease(&self.worker, &self.scope, stage);
            assert_eq!(
                core.complete_llm_request(request, &response, None, &Cancel::new())
                    .unwrap(),
                expected
            );
        }
    }

    fn seed(&self, name: &str) -> String {
        let id = save(&self.worker, &self.scope, name);
        self.publish(name);
        self.assert_records(name, PUBLISHED);
        id.to_string()
    }

    fn assert_records(&self, name: &str, expected: &[RecordKind]) {
        let input = FindInput {
            scope_ids: vec![self.scope.parse().unwrap()],
            words: Some(name.to_owned()),
            targets: FindTargets {
                memory: true,
                claim: true,
                topic: true,
                entity: true,
            },
            ..Default::default()
        };
        let page = self
            .worker
            .core()
            .unwrap()
            .find(&input, &Cancel::new())
            .unwrap();
        let mut kinds: Vec<_> = page.hits.iter().map(|hit| hit.record.kind()).collect();
        kinds.sort_unstable();
        assert_eq!(kinds, expected, "{name}");
    }

    fn extraction(&mut self, id: &str) -> Value {
        let page = sessions(
            &mut self.worker,
            &mut self.scoped,
            &json!({"scopeId":self.scope}),
        );
        page["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["id"] == id)
            .unwrap()["extraction"]
            .clone()
    }
}

const PUBLISHED: &[RecordKind] = &[
    RecordKind::Memory,
    RecordKind::Claim,
    RecordKind::Topic,
    RecordKind::Entity,
];

#[test]
fn topic_rebuild_preserves_topic_after_recorded_provider_failure() {
    let (_home, paths) = home();
    let mut d = Dashboard::new(setup(&paths, None, None));
    d.enable();
    d.seed("Alpha");
    let mut session = scoped(&mut d.worker, access(&["work"], &["work"], Some("work")));
    let page = call(&mut d.worker, &mut session, "topic.list", json!({}));
    let input = json!({"id":page["items"][0]["ref"]["id"]});
    d.permit(false, false);
    let blocked = send(&mut d.worker, &mut session, "topic.rebuild", input.clone());
    refused(&blocked, "FAILED_PRECONDITION", "SCOPE_PERMISSION_REQUIRED");
    d.assert_records("Alpha", PUBLISHED);
    d.permit(true, false);
    d.worker
        .work
        .observe(&d.generation_provider(), Err("TIMEOUT"));

    let response = send(&mut d.worker, &mut session, "topic.rebuild", input.clone());
    refused(&response, "FAILED_PRECONDITION", "PROVIDER_CHECK_FAILED");
    assert_eq!(
        response["error"]["data"]["values"],
        json!({"failureCode":"TIMEOUT"})
    );
    assert_eq!(
        call(&mut d.worker, &mut session, "topic.list", json!({})),
        page
    );
    d.worker.work.observe(&d.generation_provider(), Ok(()));
    let rebuilt = call(&mut d.worker, &mut session, "topic.rebuild", input);
    assert_eq!(rebuilt["deletedTopics"], 1);
}

fn result(response: &Value) -> Value {
    assert!(response.get("error").is_none(), "{response}");
    returned(REBUILD, &response["result"])
}

fn refused(response: &Value, code: &str, reason: &str) {
    assert_error(code, response);
    assert_eq!(response["error"]["data"]["reason"], reason, "{response}");
}

#[test]
fn cli_admin_rebuild_uses_a_ticket_for_the_selected_sessions() {
    let (_home, paths) = home();
    let mut d = Dashboard::new(setup(&paths, None, None));
    d.enable();
    let a = d.seed("Alpha");
    d.seed("Bravo");
    let mut input = json!({"scopeId":d.scope,"sessions":{"ids":[a]},"mode":"preview"});
    let preview = d.worker.call(&mut d.admin, REBUILD, input.clone());
    assert_eq!(preview["sessions"], 1);
    d.assert_records("Alpha", PUBLISHED);
    input["mode"] = json!("execute");
    input["confirmation"] = preview["confirmation"].clone();
    let result = d.worker.call(&mut d.admin, REBUILD, input.clone());
    assert_eq!(result["sessions"], 1);
    d.assert_records("Alpha", &[RecordKind::Memory]);
    d.assert_records("Bravo", PUBLISHED);
    d.worker
        .expect_error("CONFLICT", &mut d.admin, REBUILD, input);
}

#[test]
fn selected_sessions_reset_once_and_replay_preserves_republished_knowledge() {
    let (_home, paths) = home();
    let mut d = Dashboard::new(setup(&paths, None, None));
    d.enable();
    let a = d.seed("Alpha");
    let b = d.seed("Bravo");
    let unknown = "00000000-0000-0000-0000-000000000008";
    let preview = d.preview(&json!({"ids":[a,unknown,a]}));
    assert_eq!(preview["sessions"], 2);
    let selection = json!({"ids":[unknown,a]});
    let ticket = &preview["confirmation"];
    assert_eq!(
        result(&d.execute(&selection, ticket)),
        json!({"scopeId":d.scope,"mode":"execute","sessions":1,"topics":1})
    );
    refused(&d.execute(&selection, ticket), "CONFLICT", REQUIRED);
    assert_eq!(
        d.worker.provider_health()[0]["observation"],
        json!({"state":"unknown"})
    );
    d.assert_records("Alpha", &[RecordKind::Memory]);
    d.assert_records("Bravo", PUBLISHED);
    assert_eq!(d.extraction(&a), json!({"state":"pending"}));
    assert_eq!(d.extraction(&b), json!({"state":"done"}));
    d.publish("Alpha");
    refused(&d.execute(&selection, ticket), "CONFLICT", REQUIRED);
    d.assert_records("Alpha", PUBLISHED);
    d.assert_records("Bravo", PUBLISHED);
}

#[test]
fn a_stage_keeps_its_failure_reason_while_another_session_is_still_failed() {
    let (_home, paths) = home();
    let mut d = Dashboard::new(setup(&paths, None, None));
    d.enable();
    let alpha = d.seed("Alpha");
    let charlie = save(&d.worker, &d.scope, "Charlie").to_string();
    let request = lease(&d.worker, &d.scope, Stage::Plan);
    d.worker
        .core()
        .unwrap()
        .fail_llm_request(request, Some(1), &Cancel::new())
        .unwrap();
    assert_eq!(
        d.extraction(&charlie),
        json!({"state":"failed","stage":"plan"})
    );
    let mut system = cli(&mut d.worker, "system-read");
    for (id, reason) in [(alpha, Some("INVALID_RESPONSE")), (charlie, None)] {
        let selection = json!({"ids":[id]});
        let ticket = d.preview(&selection)["confirmation"].clone();
        assert_eq!(result(&d.execute(&selection, &ticket))["sessions"], 1);
        let work = call(
            &mut d.worker,
            &mut system,
            "system.work",
            json!({"scopeId":d.scope}),
        );
        let plan = work_item(&work, "llm", "stage", "plan");
        assert_eq!(plan["blocked"]["code"].as_str(), reason);
    }
}

#[test]
fn permission_changes_invalidate_confirmation_at_current_revision() {
    let (_home, paths) = home();
    let mut d = Dashboard::new(setup(&paths, None, None));
    d.enable();
    let selection = json!({"ids":[d.seed("Alpha")]});
    let preview = d.preview(&selection);
    d.permit(false, false);
    refused(
        &d.execute(&selection, &preview["confirmation"]),
        "CONFLICT",
        REQUIRED,
    );
    d.assert_records("Alpha", PUBLISHED);
}

#[test]
fn provider_gates_preserve_knowledge_and_recorded_success_allows_retry() {
    let (_home, paths) = home();
    let mut d = Dashboard::new(setup(&paths, None, None));
    let selection = json!({"ids":[d.seed("Alpha")]});
    for reason in [
        "GENERATION_NOT_SELECTED",
        "SCOPE_PERMISSION_REQUIRED",
        "CREDENTIAL_MISSING",
    ] {
        if reason == "SCOPE_PERMISSION_REQUIRED" {
            call(
                &mut d.worker,
                &mut d.admin,
                "admin.provider.add",
                json!({"providerId":"alternate","kind":"generation","model":"claude-haiku-5-5"}),
            );
            choose(&mut d.worker, &mut d.admin, Some("alternate"), None);
        } else if reason == "CREDENTIAL_MISSING" {
            d.permit(true, false);
        }
        let preview = d.preview(&selection);
        refused(
            &d.execute(&selection, &preview["confirmation"]),
            "FAILED_PRECONDITION",
            reason,
        );
        d.assert_records("Alpha", PUBLISHED);
    }
    configure(&mut d.worker, &mut d.admin, true, false);
    let ticket = d.preview(&selection)["confirmation"].clone();
    let provider = d.generation_provider();
    d.worker
        .work
        .observe(&provider, Err("AUTHENTICATION_FAILED"));
    let failed_health = d.worker.provider_health();
    let response = d.execute(&selection, &ticket);
    refused(&response, "FAILED_PRECONDITION", "PROVIDER_CHECK_FAILED");
    assert_eq!(
        response["error"]["data"]["values"],
        json!({"failureCode":"AUTHENTICATION_FAILED"})
    );
    assert_eq!(d.worker.provider_health(), failed_health);
    d.assert_records("Alpha", PUBLISHED);
    d.worker.work.observe(&provider, Ok(()));
    let healthy = d.worker.provider_health();
    assert_eq!(result(&d.execute(&selection, &ticket))["topics"], 1);
    assert_eq!(d.worker.provider_health(), healthy);
}

#[test]
fn closed_and_reopened_storage_reject_the_old_confirmation() {
    let (_home, paths) = home();
    let mut d = Dashboard::new(setup(&paths, None, None));
    d.enable();
    let selection = json!({"ids":[d.seed("Alpha")]});
    let ticket = d.preview(&selection)["confirmation"].clone();
    d.worker.close_core();
    assert_error("STORAGE_UNAVAILABLE", &d.execute(&selection, &ticket));
    d.worker.reopen_core();
    d.assert_records("Alpha", PUBLISHED);
    refused(&d.execute(&selection, &ticket), "CONFLICT", REQUIRED);
    d.assert_records("Alpha", PUBLISHED);
}

#[test]
fn all_pages_and_selection_kind_are_bound_to_confirmation() {
    let (_home, paths) = home();
    let mut d = Dashboard::new(setup(&paths, None, None));
    d.enable();
    let a = d.seed("Alpha");
    let all = json!({"all":true});
    let preview = d.preview(&all);
    refused(
        &d.execute(&json!({"ids":[a]}), &preview["confirmation"]),
        "CONFLICT",
        REQUIRED,
    );
    d.assert_records("Alpha", PUBLISHED);
    d.seed("Bravo");
    refused(
        &d.execute(&all, &preview["confirmation"]),
        "CONFLICT",
        REQUIRED,
    );
    d.assert_records("Alpha", PUBLISHED);
    d.assert_records("Bravo", PUBLISHED);
    for _ in 0..99 {
        save(&d.worker, &d.scope, "pending");
    }
    let preview = d.preview(&all);
    assert_eq!(preview["sessions"], 101);
    assert_eq!(
        result(&d.execute(&all, &preview["confirmation"])),
        json!({"scopeId":d.scope, "mode":"execute", "sessions":101, "topics":2})
    );
}

#[test]
fn failed_extraction_and_untouched_session_survive_worker_restart() {
    let (_home, paths) = home();
    let mut d = Dashboard::new(setup(&paths, None, None));
    d.enable();
    let a = d.seed("Alpha");
    let b = d.seed("Bravo");
    let selection = json!({"ids":[a]});
    let ticket = d.preview(&selection)["confirmation"].clone();
    assert_eq!(result(&d.execute(&selection, &ticket))["topics"], 1);
    let request = lease(&d.worker, &d.scope, Stage::Plan);
    d.worker
        .core()
        .unwrap()
        .fail_llm_request(request, Some(1), &Cancel::new())
        .unwrap();
    let scope = d.scope.clone();
    drop(d);
    let mut worker = setup(&paths, None, None);
    let scoped = dashboard_session(&mut worker, "scoped", Some(&scope));
    let admin = cli(&mut worker, "global-admin");
    let mut d = Dashboard {
        worker,
        scoped,
        admin,
        scope,
    };
    d.assert_records("Alpha", &[RecordKind::Memory]);
    d.assert_records("Bravo", PUBLISHED);
    assert_eq!(d.extraction(&a), json!({"state":"failed","stage":"plan"}));
    assert_eq!(d.extraction(&b), json!({"state":"done"}));
}

#[test]
fn another_rebuilt_session_finishes_after_a_plan_failure() {
    let (_home, paths) = home();
    let mut d = Dashboard::new(setup(&paths, None, None));
    d.enable();
    let a = d.seed("Alpha");
    let b = d.seed("Bravo");
    let selection = json!({"ids":[a,b]});
    let ticket = d.preview(&selection)["confirmation"].clone();
    assert_eq!(result(&d.execute(&selection, &ticket))["topics"], 2);
    let request = lease(&d.worker, &d.scope, Stage::Plan);
    d.worker
        .core()
        .unwrap()
        .fail_llm_request(request, Some(1), &Cancel::new())
        .unwrap();
    d.publish("Bravo");
    assert_eq!(d.extraction(&a), json!({"state":"failed","stage":"plan"}));
    assert_eq!(d.extraction(&b), json!({"state":"done"}));
    d.assert_records("Alpha", &[RecordKind::Memory]);
    d.assert_records("Bravo", PUBLISHED);
}

#[test]
fn preview_validates_ids_revision_and_embedding_notice() {
    let (_home, paths) = home();
    let mut d = Dashboard::new(setup(&paths, None, None));
    let selection = json!({"all":true});
    let preview = json!({"scopeId":d.scope,"sessions":selection,"mode":"preview"});
    let mut envelope = d.envelope(&preview);
    envelope
        .as_object_mut()
        .unwrap()
        .remove("expectedConfigRevision");
    assert_error(
        "CONFLICT",
        &send(&mut d.worker, &mut d.scoped, DASHBOARD_ADMIN, envelope),
    );
    let notice = json!([{"code":"EMBEDDING_REQUIRED","values":{}}]);
    d.permit(false, true);
    assert_eq!(d.preview(&selection)["notices"], notice);
    d.permit(false, false);
    configure(&mut d.worker, &mut d.admin, false, true);
    assert_eq!(d.preview(&selection)["notices"], notice);
    d.permit(false, true);
    assert_eq!(d.preview(&selection)["notices"], json!([]));
}

#[test]
fn snapshot_invalidated_by_revocation_and_knowledge_deletion_with_generation_off() {
    let (_home, paths) = home();
    let mut d = Dashboard::new(setup(&paths, None, None));
    d.enable();
    d.seed("Alpha");
    let fence = |d: &Dashboard<'_>| d.worker.snapshot(None, &Cancel::new()).unwrap().0;
    let before = fence(&d);
    d.permit(false, false);
    let revoked = fence(&d);
    let deletions = d.worker.work.deletions();
    assert_eq!(returned(DELETE, &d.delete()["result"])["topics"], 1);
    assert_eq!(d.worker.work.deletions(), deletions);
    assert!(before != revoked);
    assert!(revoked != fence(&d));
}

#[test]
fn deleting_knowledge_keeps_memories_and_turns_generation_off() {
    let (_home, paths) = home();
    let mut d = Dashboard::new(setup(&paths, None, None));
    d.enable();
    d.permit(true, true);
    let alpha = d.seed("Alpha");
    let charlie = save(&d.worker, &d.scope, "Charlie").to_string();
    let request = lease(&d.worker, &d.scope, Stage::Plan);
    d.worker
        .core()
        .unwrap()
        .fail_llm_request(request, Some(1), &Cancel::new())
        .unwrap();
    let response = d.delete();
    assert!(response.get("error").is_none(), "{response}");
    assert_eq!(
        returned(DELETE, &response["result"]),
        json!({"scopeId":d.scope,"topics":1})
    );
    d.assert_records("Alpha", &[RecordKind::Memory]);
    assert_eq!(d.allowed(), (false, true));
    // Both wait for generation to be allowed again, the failed one included.
    for id in [&alpha, &charlie] {
        assert_eq!(d.extraction(id), json!({"state":"pending"}));
    }

    // With generation already off, deleting again changes nothing.
    let revision = d.worker.config().unwrap().revision;
    let response = d.delete();
    assert_eq!(returned(DELETE, &response["result"])["topics"], 0);
    assert_eq!(d.worker.config().unwrap().revision, revision);

    d.permit(true, true);
    d.publish("Alpha");
    d.assert_records("Alpha", PUBLISHED);
}

#[test]
fn only_the_cli_admin_and_the_scoped_dashboard_can_delete_knowledge() {
    let (_home, paths) = home();
    let mut d = Dashboard::new(setup(&paths, None, None));
    d.enable();
    d.seed("Alpha");
    let input = json!({"scopeId":d.scope});
    for kind in ["scoped", "system-read"] {
        let mut session = cli(&mut d.worker, kind);
        assert_error(
            "SCOPE_DENIED",
            &send(&mut d.worker, &mut session, DELETE, input.clone()),
        );
    }
    let mut global = dashboard_session(&mut d.worker, "global-admin", None);
    let envelope = json!({"schemaVersion":1,"operation":DELETE,"input":input,
        "expectedConfigRevision":d.worker.config().unwrap().revision});
    assert_error(
        "SCOPE_DENIED",
        &send(&mut d.worker, &mut global, DASHBOARD_ADMIN, envelope),
    );
    d.assert_records("Alpha", PUBLISHED);
    assert_eq!(d.allowed(), (true, false));

    let mut admin = cli(&mut d.worker, "global-admin");
    assert_error(
        "NOT_FOUND",
        &send(
            &mut d.worker,
            &mut admin,
            DELETE,
            json!({"scopeId":"01900000-0000-4000-8000-0000000000ff"}),
        ),
    );
    assert_eq!(
        call(&mut d.worker, &mut admin, DELETE, input.clone()),
        json!({"scopeId":d.scope,"topics":1})
    );
    d.assert_records("Alpha", &[RecordKind::Memory]);
    assert_eq!(d.allowed(), (false, false));
}

#[test]
fn rebuild_rejects_unscoped_dashboard_and_non_admin_cli() {
    let (_home, paths) = home();
    let mut d = Dashboard::new(setup(&paths, None, None));
    d.enable();
    let a = d.seed("Alpha");
    let selection = json!({"ids":[a]});
    let ticket = d.preview(&selection)["confirmation"].clone();
    let input =
        json!({"scopeId":d.scope,"sessions":selection,"mode":"execute","confirmation":ticket});
    let envelope = d.envelope(&input);
    let other = project(&mut d.worker, &mut d.admin, "other");
    for (kind, scope) in [
        ("scoped", Some(other.as_str())),
        ("system-read", None),
        ("global-admin", None),
    ] {
        let mut session = dashboard_session(&mut d.worker, kind, scope);
        assert_error(
            "SCOPE_DENIED",
            &send(
                &mut d.worker,
                &mut session,
                DASHBOARD_ADMIN,
                envelope.clone(),
            ),
        );
    }
    for kind in ["scoped", "system-read"] {
        let mut session = cli(&mut d.worker, kind);
        assert_error(
            "SCOPE_DENIED",
            &send(&mut d.worker, &mut session, REBUILD, input.clone()),
        );
    }
    let mut mcp = scoped(&mut d.worker, access(&["work"], &["work"], Some("work")));
    assert_error(
        "SCOPE_DENIED",
        &send(&mut d.worker, &mut mcp, REBUILD, input.clone()),
    );
    assert_error(
        "SCOPE_DENIED",
        &send(&mut d.worker, &mut d.scoped, REBUILD, input.clone()),
    );
    let envelope = d.envelope(&input);
    d.assert_records("Alpha", PUBLISHED);
    assert_eq!(
        result(&send(
            &mut d.worker,
            &mut d.scoped,
            DASHBOARD_ADMIN,
            envelope
        ))["topics"],
        1
    );
}

#[test]
fn execute_returns_while_generation_and_vector_calls_are_in_flight() {
    let (started, calls) = mpsc::channel();
    let (invoke, requested) = mpsc::channel();
    let (finished, response) = mpsc::channel();
    let release = Arc::new(AtomicBool::new(false));
    let gate = Arc::clone(&release);
    let worker = thread::spawn(move || {
        let (_home, paths) = home();
        let generation_started = started.clone();
        let generation_gate = gate.clone();
        let fake = generator(move |_, _| {
            generation_started.send("generation").unwrap();
            wait_until(|| generation_gate.load(Ordering::Acquire));
            Ok(reply(r#"{"claims":[]}"#))
        });
        let vector = embedder(move |texts, _| {
            started.send("vector").unwrap();
            wait_until(|| gate.load(Ordering::Acquire));
            Ok(vec![vec![1.0, 0.0]; texts.len()])
        });
        let mut d = Dashboard::new(setup(&paths, Some(fake), Some(vector)));
        configure(&mut d.worker, &mut d.admin, true, true);
        d.permit(true, true);
        ready_now(&d.worker);
        let selection = json!({"ids":[d.seed("Alpha")]});
        save(&d.worker, &d.scope, "Background");
        let ticket = d.preview(&selection)["confirmation"].clone();
        let _threads = d.worker.start_work().unwrap();
        requested.recv_timeout(WAIT).unwrap();
        finished.send(d.execute(&selection, &ticket)).unwrap();
    });
    let mut active = [
        calls.recv_timeout(WAIT).unwrap(),
        calls.recv_timeout(WAIT).unwrap(),
    ];
    active.sort_unstable();
    assert_eq!(active, ["generation", "vector"]);
    invoke.send(()).unwrap();
    let executed = response.recv_timeout(WAIT);
    release.store(true, Ordering::Release);
    assert_eq!(
        result(&executed.expect("rebuild must finish with both calls in flight"))["topics"],
        1
    );
    worker.join().unwrap();
}

/// Measures the one write that deletes every session of a Scope, and the
/// reads around it. Each session holds one Memory, Claim, Topic and Entity,
/// with no Vectors. Run it by hand in release:
/// `MEMNIVE_REBUILD_SESSIONS=3000 cargo test --release -p memnive --lib --all-features
/// rebuild_all_timing -- --ignored --nocapture`
#[test]
#[ignore = "a measurement to run by hand in release"]
fn rebuild_all_timing() {
    let (_home, paths) = home();
    let mut d = Dashboard::new(setup(&paths, None, None));
    d.enable();
    let sessions = std::env::var("MEMNIVE_REBUILD_SESSIONS")
        .ok()
        .and_then(|count| count.parse().ok())
        .unwrap_or(2000_usize);
    let started = std::time::Instant::now();
    for index in 0..sessions {
        let name = format!("Session{index}");
        save(&d.worker, &d.scope, &name);
        d.publish(&name);
    }
    let seeded = started.elapsed();
    let selection = json!({"all":true});
    let started = std::time::Instant::now();
    let ticket = d.preview(&selection)["confirmation"].clone();
    let previewed = started.elapsed();
    let started = std::time::Instant::now();
    let rebuilt = result(&d.execute(&selection, &ticket));
    let executed = started.elapsed();
    eprintln!(
        "sessions={sessions} seed={seeded:?} preview={previewed:?} execute={executed:?} \
         result={rebuilt}"
    );
    assert_eq!(rebuilt["sessions"], sessions);
}
