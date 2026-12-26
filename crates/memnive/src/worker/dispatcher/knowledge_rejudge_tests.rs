use super::*;
use memnive_core::{LlmPolicy, LlmStep, LlmStepOutcome};

const REJUDGE: &str = "admin.knowledge.rejudge";
const REQUIRED: &str = "CONFIRMATION_REQUIRED";
/// Joins the source Entity to the candidate's profile.
const JOIN: &str = r#"{"profileId":"p1","name":null}"#;

struct Judged<'a> {
    worker: CoreDispatcher<'a>,
    admin: Session,
    dashboard: Session,
    scope: String,
}

impl<'a> Judged<'a> {
    /// A Scope whose one Entity pair is already compared.
    fn new(mut worker: CoreDispatcher<'a>) -> Self {
        let mut admin = cli(&mut worker, "global-admin");
        let scope = project(&mut worker, &mut admin, "work");
        configure(&mut worker, &mut admin, true, false);
        let dashboard = dashboard_session(&mut worker, "scoped", Some(&scope));
        seed_judgments(&worker, &scope);
        save_next_subject(&worker, &scope, VectorSubject::EntityName);
        save_next_subject(&worker, &scope, VectorSubject::EntityDescription);
        let judged = Self {
            worker,
            admin,
            dashboard,
            scope,
        };
        assert_eq!(judged.judge(JOIN), LlmStepOutcome::Published);
        assert_eq!(judged.pending(), 0);
        judged
    }

    /// Runs one judgment of the pair with this reply.
    fn judge(&self, text: &'static str) -> LlmStepOutcome {
        let fake = generator(move |_, _| Ok(reply(text)));
        let step = self
            .worker
            .core()
            .unwrap()
            .run_llm_step(
                query(Stage::Entity),
                &[self.scope.parse().unwrap()],
                fake.as_ref(),
                &|_| true,
                &LlmPolicy {
                    max_invalid: 1,
                    plan_quiet_ms: 0,
                },
                &Cancel::new(),
            )
            .unwrap();
        let LlmStep::Ran(report) = step else {
            panic!("the pair was not judged: {step:?}")
        };
        report.outcome
    }

    fn pending(&self) -> usize {
        llm_pending(&self.worker, &self.scope, Stage::Entity)
    }

    fn request(&mut self, input: &Value) -> Value {
        let envelope = json!({"schemaVersion":1,"operation":REJUDGE,"scopeId":self.scope,
            "input":input,"expectedConfigRevision":self.worker.config().unwrap().revision});
        send(
            &mut self.worker,
            &mut self.dashboard,
            DASHBOARD_ADMIN,
            envelope,
        )
    }

    fn preview(&mut self) -> Value {
        let response = self.request(&json!({"scopeId":self.scope,"mode":"preview"}));
        result(&response)
    }

    fn execute(&mut self, ticket: &Value) -> Value {
        self.request(&json!({"scopeId":self.scope,"mode":"execute","confirmation":ticket}))
    }
}

fn result(response: &Value) -> Value {
    assert!(response.get("error").is_none(), "{response}");
    returned(REJUDGE, &response["result"])
}

fn refused(response: &Value) {
    assert_error("CONFLICT", response);
    assert_eq!(response["error"]["data"]["reason"], REQUIRED, "{response}");
}

#[test]
fn rejudging_returns_compared_and_failed_pairs_to_the_judgment_list() {
    let (_home, paths) = home();
    let mut d = Judged::new(setup(&paths, None, None));
    let preview = d.preview();
    assert_eq!(
        preview["notices"],
        json!([{"code":"EMBEDDING_REQUIRED","values":{}}])
    );
    // The pair's two Entities: the row of the Scope page reports the same number.
    assert_eq!(preview["entities"], 2);
    assert_eq!(
        outdated(&mut d.worker, &mut d.dashboard, &json!({}))["items"][0]["entities"],
        2
    );
    assert_eq!(
        result(&d.execute(&preview["confirmation"])),
        json!({"scopeId":d.scope,"mode":"execute"})
    );
    assert_eq!(d.pending(), 1);

    assert!(matches!(d.judge("not json"), LlmStepOutcome::Marked(_)));
    assert_eq!(d.pending(), 0);
    let ticket = d.preview()["confirmation"].clone();
    result(&d.execute(&ticket));
    assert_eq!(d.pending(), 1);
    assert_eq!(d.judge(JOIN), LlmStepOutcome::Published);
}

#[test]
fn rejudging_needs_an_unused_confirmation_for_the_current_settings() {
    let (_home, paths) = home();
    let mut d = Judged::new(setup(&paths, None, None));
    let ticket = d.preview()["confirmation"].clone();
    result(&d.execute(&ticket));
    assert_eq!(d.judge(JOIN), LlmStepOutcome::Published);
    refused(&d.execute(&ticket));
    assert_eq!(d.pending(), 0);

    let ticket = d.preview()["confirmation"].clone();
    let scope = d.scope.clone();
    permit(&mut d.worker, &mut d.admin, &scope, true, false);
    refused(&d.execute(&ticket));
    assert_eq!(d.pending(), 0);
}

#[test]
fn rejudging_rejects_other_scopes_and_non_admin_cli() {
    let (_home, paths) = home();
    let mut d = Judged::new(setup(&paths, None, None));
    let other = project(&mut d.worker, &mut d.admin, "other");
    let mut elsewhere = dashboard_session(&mut d.worker, "scoped", Some(&other));
    let envelope = json!({"schemaVersion":1,"operation":REJUDGE,"scopeId":other,
        "input":{"scopeId":d.scope,"mode":"preview"},
        "expectedConfigRevision":d.worker.config().unwrap().revision});
    assert_error(
        "SCOPE_DENIED",
        &send(&mut d.worker, &mut elsewhere, DASHBOARD_ADMIN, envelope),
    );
    for kind in ["scoped", "system-read"] {
        let mut session = cli(&mut d.worker, kind);
        let input = json!({"scopeId":d.scope,"mode":"preview"});
        assert_error(
            "SCOPE_DENIED",
            &send(&mut d.worker, &mut session, REJUDGE, input),
        );
    }
    assert_eq!(d.pending(), 0);
}
