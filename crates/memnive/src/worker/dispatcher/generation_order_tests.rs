use super::*;
use crate::worker::work::{Capability, Lane};
use memnive_core::{ConversationExtraction, ConversationSummary, GroupId};

/// Runs one step as the generation thread `lane`.
fn generate_as(dispatcher: &CoreDispatcher<'_>, lane: usize) -> bool {
    let config = dispatcher.config().unwrap();
    let provider = dispatcher
        .work
        .selected(Capability::Generation, &config)
        .unwrap();
    dispatcher
        .work
        .generate(
            dispatcher.core().unwrap(),
            &Cancel::new(),
            &config,
            &provider,
            Lane::Generation(lane),
            dispatcher.work.generator(&provider).unwrap().as_ref(),
        )
        .unwrap()
}

fn generate_once(dispatcher: &CoreDispatcher<'_>) {
    assert!(generate_as(dispatcher, 0));
}

fn conversation(
    dispatcher: &CoreDispatcher<'_>,
    scope: &str,
    group: GroupId,
) -> ConversationSummary {
    dispatcher
        .core()
        .unwrap()
        .list_conversations(
            scope.parse().unwrap(),
            &Default::default(),
            10,
            None,
            &Cancel::new(),
        )
        .unwrap()
        .conversations
        .into_iter()
        .find(|item| item.group_id == group)
        .unwrap()
}

fn entity_reply(name: &str) -> String {
    json!({"topics": [], "entities": [{
        "id":"e1", "name":name, "description":null, "claimIds":["c1"], "targetClaimIds":["c1"]
    }]})
    .to_string()
}

#[test]
fn generation_finishes_ready_contents_before_the_next_plan() {
    let (_home, paths) = home();
    let (sent, calls) = mpsc::channel();
    let fake = generator_with_limit(25_000, move |request, _| {
        let name = ["Middle", "Last"]
            .into_iter()
            .find(|name| request.input.contains(name))
            .expect("session in request");
        sent.send((request.stage, name)).unwrap();
        let response = match request.stage {
            Stage::Plan => plan_reply(name),
            Stage::Contents => entity_reply(name),
            Stage::Entity => panic!("unexpected entity call for {name}"),
        };
        Ok(reply(&response))
    });
    let mut dispatcher = setup(&paths, Some(fake), None);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let scope = project(&mut dispatcher, &mut admin, "work");
    configure(&mut dispatcher, &mut admin, true, false);
    permit(&mut dispatcher, &mut admin, &scope, true, false);
    ready_now(&dispatcher);
    save(&dispatcher, &scope, "Middle");
    save(&dispatcher, &scope, "Last");
    let mut remaining = BTreeSet::from(["Middle", "Last"]);
    for _ in 0..2 {
        generate_once(&dispatcher);
        let (stage, name) = calls.try_recv().unwrap();
        assert_eq!(stage, Stage::Plan);
        assert!(remaining.remove(name));
        assert!(calls.try_recv().is_err());
        generate_once(&dispatcher);
        assert_eq!(
            calls.try_iter().collect::<Vec<_>>(),
            [(Stage::Contents, name)]
        );
    }
}

#[test]
fn extraction_steps_defer_ready_entity_calls_to_the_judging_thread() {
    let (_home, paths) = home();
    let (sent, calls) = mpsc::channel();
    let mut dispatcher = setup(
        &paths,
        Some(judgment_generator(sent)),
        Some(embedder(|_, _| unreachable!())),
    );
    let mut admin = cli(&mut dispatcher, "global-admin");
    let judgments = project(&mut dispatcher, &mut admin, "judgments");
    let extraction = project(&mut dispatcher, &mut admin, "extraction");
    configure(&mut dispatcher, &mut admin, true, true);
    permit(&mut dispatcher, &mut admin, &judgments, true, true);
    permit(&mut dispatcher, &mut admin, &extraction, true, false);
    ready_now(&dispatcher);
    seed_judgments(&dispatcher, &judgments);
    for subject in [VectorSubject::EntityName, VectorSubject::EntityDescription] {
        save_next_subject(&dispatcher, &judgments, subject);
    }
    save(&dispatcher, &extraction, "A separate note");
    for stage in [Stage::Plan, Stage::Contents] {
        assert_eq!(llm_pending(&dispatcher, &judgments, Stage::Entity), 1);
        generate_once(&dispatcher);
        assert_eq!(calls.try_iter().collect::<Vec<_>>(), [stage]);
    }
    assert!(!generate_as(&dispatcher, 1));
    assert!(calls.try_iter().next().is_none());
    generate_once(&dispatcher);
    assert_eq!(calls.try_iter().collect::<Vec<_>>(), [Stage::Entity]);
}

#[test]
fn rejected_plan_input_leaves_the_generator_available() {
    let (_home, paths) = home();
    let fake = generator(|request, _| {
        if request.input.contains("rejected memory") {
            return Err(ApiErrorKind::HttpStatus(413).into());
        }
        Ok(reply(r#"{"claims":[]}"#))
    });
    let mut dispatcher = setup(&paths, Some(fake), None);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let scope = project(&mut dispatcher, &mut admin, "work");
    configure(&mut dispatcher, &mut admin, true, false);
    permit(&mut dispatcher, &mut admin, &scope, true, false);
    ready_now(&dispatcher);
    save(&dispatcher, &scope, "rejected memory");
    generate_once(&dispatcher);

    let healthy = save(&dispatcher, &scope, "healthy memory");
    let mut system = cli(&mut dispatcher, "system-read");
    let work = call(
        &mut dispatcher,
        &mut system,
        "system.work",
        json!({"scopeId":scope}),
    );
    let plan = work_item(&work, "llm", "stage", "plan");
    assert_eq!(plan["blocked"]["code"], "INPUT_REJECTED");
    assert!(plan.get("nextAttemptAt").is_none(), "{plan}");
    generate_once(&dispatcher);
    assert_eq!(
        conversation(&dispatcher, &scope, healthy.into()).extraction,
        ConversationExtraction::Done
    );
}

#[test]
fn marked_sessions_allow_the_next_session_to_publish() {
    let (_home, paths) = home();
    let (sent, calls) = mpsc::channel();
    let fake = generator_with_limit(25_000, move |request, _| {
        let name = ["Invalid", "Oversized", "Healthy"]
            .into_iter()
            .find(|name| request.input.contains(name))
            .expect("session in request");
        sent.send((request.stage, name)).unwrap();
        let response = match (request.stage, name) {
            (Stage::Plan, "Invalid") => "{}".to_owned(),
            // This Claim fits a Plan reply, but exceeds the available Contents input.
            (Stage::Plan, "Oversized") => plan_reply(&"Oversized ".repeat(1500)),
            (Stage::Plan, "Healthy") => plan_reply(name),
            (Stage::Contents, "Healthy") => entity_reply(name),
            _ => panic!("unexpected {:?} for {name}", request.stage),
        };
        Ok(reply(&response))
    });
    let mut dispatcher = setup(&paths, Some(fake), None);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let scope = project(&mut dispatcher, &mut admin, "work");
    configure(&mut dispatcher, &mut admin, true, false);
    permit(&mut dispatcher, &mut admin, &scope, true, false);
    ready_now(&dispatcher);
    let [invalid, oversized, healthy] =
        ["Invalid", "Oversized", "Healthy"].map(|name| save(&dispatcher, &scope, name));
    let state = |id: InputId| conversation(&dispatcher, &scope, id.into()).extraction;
    generate_once(&dispatcher);
    assert_eq!(
        calls.try_iter().collect::<Vec<_>>(),
        [(Stage::Plan, "Invalid"); 3]
    );
    assert_eq!(state(invalid), ConversationExtraction::Failed(Stage::Plan));
    generate_once(&dispatcher);
    assert_eq!(
        calls.try_iter().collect::<Vec<_>>(),
        [(Stage::Plan, "Oversized")]
    );
    generate_once(&dispatcher);
    assert!(calls.try_iter().next().is_none());
    assert_eq!(
        state(oversized),
        ConversationExtraction::Failed(Stage::Contents)
    );
    for stage in [Stage::Plan, Stage::Contents] {
        generate_once(&dispatcher);
        assert_eq!(calls.try_iter().collect::<Vec<_>>(), [(stage, "Healthy")]);
    }
    assert_eq!(state(healthy), ConversationExtraction::Done);
    assert_eq!(state(invalid), ConversationExtraction::Failed(Stage::Plan));
    assert_eq!(
        state(oversized),
        ConversationExtraction::Failed(Stage::Contents)
    );
}
