use super::*;
use crate::{
    capture::{Store as Capture, persona::Action},
    hook::{Host, capture_event},
    worker::dispatcher::persona::context,
};
use psynive_core::{ContextDelivery, TurnMessage};

const METHOD: &str = "admin.persona.embedding";
const MANUAL: &str = "Beacon manual";

fn create(d: &mut CoreDispatcher<'_>, admin: &mut Session, id: &str, backgrounds: &Value) {
    d.call(
        admin,
        "admin.persona.create",
        json!({
            "personaId":id,"dryRun":false,
            "seedJson":json!({"name":id,"profile":"profile","beliefs":[]}).to_string(),
            "backgroundsJson": backgrounds.to_string(),
        }),
    );
    let revision = d.config().unwrap().revision;
    d.call(
        admin,
        "admin.persona.select",
        json!({"personaId":id,"dryRun":false,"expectedConfigRevision":revision}),
    );
}

fn permission(d: &mut CoreDispatcher<'_>, admin: &mut Session, action: &str) -> Value {
    let revision = d.config().unwrap().revision;
    d.call(
        admin,
        METHOD,
        json!({"action":action,"personaId":"sky","dryRun":false,"expectedConfigRevision":revision}),
    )
}

fn inspect(d: &mut CoreDispatcher<'_>, admin: &mut Session, query: &str) -> Value {
    d.call(
        admin,
        "admin.persona.inspect",
        json!({"personaId":"sky","query":query}),
    )
}

fn hook(d: &mut CoreDispatcher<'_>, query: &str) -> String {
    hook_turn(d, query, false)
}

fn hook_turn(d: &mut CoreDispatcher<'_>, query: &str, save: bool) -> String {
    let input = json!({"cwd":d.paths.home,"session_id":"session","turn_id":Uuid::now_v7(),
        "hook_event_name":"UserPromptSubmit","prompt":query});
    let event = capture_event(Host::ClaudeCode, &input).unwrap().unwrap();
    let store = Capture::for_home(&d.paths.home).unwrap();
    let Action::Context(request) = store.stage_persona(&event).unwrap() else {
        panic!("missing prompt")
    };
    let (mut hook, _) = hello(
        d,
        json!({"protocolVersion":1,"connectionKind":"scoped","client":{"kind":"hook"},"projectPath":d.paths.home,"externalSessionId":"session","memoryAccess":MemoryAccess::default()}),
    );
    let response = d.call(&mut hook, "persona.context", json!({"turnKey":request.key}));
    if save {
        store.confirm_context(&request).unwrap();
        let stop = json!({"cwd":d.paths.home,"session_id":"session","turn_id":input["turn_id"],"hook_event_name":"Stop","last_assistant_message":"saved reply"});
        let event = capture_event(Host::ClaudeCode, &stop).unwrap().unwrap();
        assert!(matches!(store.stage_persona(&event).unwrap(), Action::Wake));
        d.drain_personas();
    }
    response["context"].as_str().unwrap().to_owned()
}

fn ready(d: &mut CoreDispatcher<'_>, admin: &mut Session) {
    wait_until(|| permission(d, admin, "status")["pendingEmbeddings"] == 0);
}

#[test]
fn work_boundary_refreshes_active_sessions_and_matches_both_inspection_modes() {
    const METHOD: &str = "admin.persona.work-boundary";
    const LINE: &str = "\nIn technical work (including delegation and synthesis), this persona shapes wording only; keep scope, findings, severity, evidence, uncertainty and failures evidence-based.";
    let (_temp, paths) = home();
    let (mut d, mut admin) = admin_worker(&paths, None, None);
    create(&mut d, &mut admin, "sky", &json!([]));
    let full = "Respond as sky.\n\nprofile";
    let slim = "Respond as sky.";
    assert_eq!(hook_turn(&mut d, "hello", true), full);
    assert_eq!(hook_turn(&mut d, "continue", true), slim);
    for (action, suffix) in [("on", LINE), ("off", "")] {
        let revision = d.config().unwrap().revision;
        let mut input = json!({"personaId":"sky","action":action,"dryRun":false,"expectedConfigRevision":revision});
        let saved = d.call(&mut admin, METHOD, input.clone());
        assert_eq!(saved["configRevision"], revision + 1);
        assert_eq!(saved["enabled"], action == "on");
        d.expect_error("CONFLICT", &mut admin, METHOD, input.clone());
        input["expectedConfigRevision"] = saved["configRevision"].clone();
        assert_eq!(d.call(&mut admin, METHOD, input), saved);
        for (base, follow_up) in [(full, false), (slim, true)] {
            let expected = format!("{base}{suffix}");
            assert_eq!(hook_turn(&mut d, "continue", true), expected);
            let report = d.call(
                &mut admin,
                "admin.persona.inspect",
                json!({"personaId":"sky","followUp":follow_up}),
            );
            assert_eq!(report["workBoundary"], action == "on");
            assert_eq!(report["personaText"], expected);
            let metrics = &report["context"];
            assert_eq!(metrics["full"], !follow_up);
            assert_eq!(
                metrics["sections"]["fixed"]["units"],
                expected.encode_utf16().count()
            );
            assert_eq!(
                metrics["totalUnits"],
                report["text"].as_str().unwrap().encode_utf16().count()
            );
        }
    }
    assert!(
        d.config()
            .unwrap()
            .value()
            .get("personaWorkBoundary")
            .is_none()
    );
}

#[test]
fn work_boundary_rejects_a_tight_seed_but_manual_opt_in_keeps_the_persona() {
    const METHOD: &str = "admin.persona.work-boundary";
    let (_temp, paths) = home();
    let (mut d, mut admin) = admin_worker(&paths, None, None);
    // Leave room for the mandatory notes and framing reserve but not the extra line.
    let profile = "x".repeat(crate::hook::persona_context_limit() - 450);
    d.call(
        &mut admin,
        "admin.persona.create",
        json!({
            "personaId":"sky","dryRun":false,
            "seedJson":json!({"name":"sky","profile":profile,"beliefs":[]}).to_string()
        }),
    );
    let mut config = d.config().unwrap();
    let before = inspect(&mut d, &mut admin, "");
    for dry_run in [true, false] {
        let reply = d.send(&mut admin, METHOD, json!({
            "personaId":"sky","action":"on","dryRun":dry_run,"expectedConfigRevision":config.revision
        }));
        assert_error("INVALID_ARGUMENT", &reply);
        assert_eq!(
            reply["error"]["data"]["values"]["kind"], "SeedContextTooLong",
            "{reply}"
        );
        assert_eq!(d.config().unwrap().value(), config.value());
    }
    config.persona_work_boundary.insert("sky".into(), true);
    config::save(&paths.root.join("config.json"), &config).unwrap();
    let report = inspect(&mut d, &mut admin, "");
    assert_eq!(report["workBoundary"], true);
    assert_eq!(report["text"], format!("Respond as sky.\n\n{profile}"));
    assert_eq!(report["text"], before["text"]);
    let metrics = &report["context"];
    assert_eq!(metrics["overflowed"], false);
    assert_eq!(metrics["full"], true);
    assert_eq!(
        metrics["skipReasons"],
        json!(["emptyQuery", "workBoundaryOmitted"])
    );
    assert_eq!(metrics["sections"], before["context"]["sections"]);
    assert_eq!(metrics["totalUnits"], metrics["sections"]["fixed"]["units"]);
    let follow_up = d.call(
        &mut admin,
        "admin.persona.inspect",
        json!({"personaId":"sky","followUp":true}),
    );
    assert!(
        follow_up["personaText"]
            .as_str()
            .unwrap()
            .contains("\nIn technical work")
    );
    assert_eq!(follow_up["context"]["skipReasons"], json!(["emptyQuery"]));
}

#[test]
fn dashboard_persona_embedding_requires_confirmation_with_revision() {
    let (_temp, paths) = home();
    let (mut d, mut admin) = admin_worker(&paths, None, None);
    create(&mut d, &mut admin, "sky", &json!([{"text":MANUAL}]));
    let mut dashboard = dashboard_session(&mut d, "global-admin", None);
    let request = |action: &str, dry_run: bool| {
        json!({"schemaVersion":1,"operation":METHOD,
        "input":{"personaId":"sky","action":action,"dryRun":dry_run}})
    };
    d.expect_error(
        "SCOPE_DENIED",
        &mut dashboard,
        DASHBOARD_ADMIN,
        request("status", true),
    );
    for action in ["on", "off"] {
        let preview = returned(
            METHOD,
            &d.send(&mut dashboard, DASHBOARD_ADMIN, request(action, true))["result"],
        );
        assert_eq!(preview["enabled"], action == "off");
        let mut change = request(action, false);
        d.expect_error("CONFLICT", &mut dashboard, DASHBOARD_ADMIN, change.clone());
        change["expectedConfigRevision"] = preview["configRevision"].clone();
        change["input"]["expectedConfigRevision"] = preview["configRevision"].clone();
        let saved = returned(
            METHOD,
            &d.send(&mut dashboard, DASHBOARD_ADMIN, change.clone())["result"],
        );
        assert_eq!(saved["enabled"], action == "on");
        d.expect_error("CONFLICT", &mut dashboard, DASHBOARD_ADMIN, change);
    }
}

#[test]
fn revocation_requires_a_valid_id_but_no_database() {
    let (_temp, paths) = home();
    let (mut d, mut admin) = admin_worker(&paths, None, None);
    let revision = d.config().unwrap().revision;
    for method in [
        METHOD,
        "admin.persona.learning",
        "admin.persona.work-boundary",
    ] {
        let off = |id: &str| json!({"personaId":id,"action":"off","dryRun":false,"expectedConfigRevision":revision});
        for id in ["", "../evil"] {
            d.expect_error("INVALID_ARGUMENT", &mut admin, method, off(id));
        }
        assert_eq!(d.call(&mut admin, method, off("missing"))["enabled"], false);
    }
}

#[test]
fn local_query_abort_does_not_delay_the_next_query() {
    use crate::worker::work::Capability;
    let (_temp, paths) = home();
    let fake = embedder(|_, _| panic!("draining must prevent the call"));
    let (mut d, mut admin) = admin_worker(&paths, None, Some(fake));
    configure(&mut d, &mut admin, false, true);
    create(&mut d, &mut admin, "sky", &json!([{"text":MANUAL}]));
    permission(&mut d, &mut admin, "on");
    let config = d.config().unwrap();
    let provider = d.work.selected(Capability::Vector, &config).unwrap();
    let query = d.work.persona_query("sky", &config, &provider).unwrap();
    let cancel = Cancel::new();
    d.set_draining(true);
    let error = query.embedder.embed(&["Beacon"], &cancel).unwrap_err();
    assert!(
        query
            .record(
                &d.work,
                memnive_core::SemanticSearch::Failed(error),
                &cancel
            )
            .is_err()
    );
    d.set_draining(false);
    assert!(d.work.persona_query("sky", &config, &provider).is_some());
}

#[test]
fn only_granted_backgrounds_and_queries_reach_the_provider() {
    let (_temp, paths) = home();
    let (tx, rx) = mpsc::channel();
    let fake = embedder(move |texts, _| {
        for text in texts {
            tx.send(text.to_string()).unwrap();
        }
        Ok(vec![vec![1., 0.]; texts.len()])
    });
    let (mut d, mut admin) = admin_worker(&paths, None, Some(fake.clone()));
    let lease = serve(&mut d);
    create(
        &mut d,
        &mut admin,
        "other",
        &json!([{"text":"secret source"}]),
    );
    assert!(hook(&mut d, "secret").contains("secret source"));
    create(
        &mut d,
        &mut admin,
        "sky",
        &json!([{"text":MANUAL},{"text":"Orion chart","partner_id":"memnive-user"}]),
    );
    assert_eq!(permission(&mut d, &mut admin, "status")["enabled"], false);
    assert_eq!(permission(&mut d, &mut admin, "on")["enabled"], true);
    assert!(!d.config().unwrap().learns("sky"));
    assert!(hook_turn(&mut d, "Beacon", true).contains(MANUAL));
    assert!(!hook(&mut d, "lighthouse").contains(MANUAL));
    configure(&mut d, &mut admin, false, true);
    let status = permission(&mut d, &mut admin, "status");
    assert_eq!(status["pendingEmbeddings"], 2);
    assert_eq!(status["endpoint"], "http://127.0.0.1:40321/v1");
    assert_eq!(status["model"], "unit5");
    assert_eq!(
        inspect(&mut d, &mut admin, "Beacon")["backgroundSemantic"],
        "notRequested"
    );
    assert!(!hook(&mut d, "Beacon").contains(MANUAL));
    assert!(!hook(&mut d, "lighthouse").contains(MANUAL));
    assert!(rx.try_recv().is_err());
    d.with_directory_persona(&paths.home, |p, _| {
        p.record_note("memnive-user", "private note", 1, &Cancel::new())?;
        p.commit_turn(
            "memnive-user",
            "past",
            TurnMessage {
                text: "private speech",
                occurred_at: 2,
                dedupe_key: Some("question"),
            },
            TurnMessage {
                text: "private answer",
                occurred_at: 3,
                dedupe_key: Some("reply"),
            },
            ContextDelivery::Supplied,
            &Cancel::new(),
        )?;
        Ok(())
    })
    .unwrap()
    .unwrap();
    drop(d);
    drop(lease);
    let (mut d, mut admin) = admin_worker(&paths, None, Some(fake));
    let _lease = serve(&mut d);
    let threads = d.start_work().unwrap();
    ready(&mut d, &mut admin);
    let mut sent: Vec<_> = rx.try_iter().collect();
    sent.sort();
    assert_eq!(sent, [MANUAL, "Orion chart"]);
    assert!(hook_turn(&mut d, "lighthouse", true).contains(MANUAL));
    let result = inspect(&mut d, &mut admin, "lighthouse");
    assert_eq!(result["backgroundSemantic"], "used");
    assert_eq!(result["matches"].as_array().unwrap().len(), 2);
    assert_eq!(result["matches"][0]["included"], true);
    assert_eq!(rx.recv_timeout(WAIT).unwrap(), "lighthouse");
    assert!(rx.try_recv().is_err());
    let secret = "ghp_synthetic12345678901234567890";
    let masked = d.redactor().unwrap()(secret);
    assert_ne!(masked, secret);
    let mut dashboard = dashboard_session(&mut d, "global-admin", None);
    let request = json!({"schemaVersion":1,"operation":"admin.persona.inspect",
        "input":{"personaId":"sky","query":secret}});
    let response = d.send(&mut dashboard, DASHBOARD_ADMIN, request);
    assert_eq!(
        returned("admin.persona.inspect", &response["result"])["backgroundSemantic"],
        "used"
    );
    assert_eq!(rx.recv_timeout(WAIT).unwrap(), masked);
    d.call(
        &mut admin,
        "admin.config.init",
        json!({"configPatch":{"queryVectorCache":false}}),
    );
    for _ in 0..2 {
        assert!(!hook(&mut d, "lighthouse").contains(MANUAL));
        assert_eq!(rx.recv_timeout(WAIT).unwrap(), "lighthouse");
    }
    let inventory = d.call(&mut admin, "admin.persona.inventory", json!({}));
    assert_eq!(inventory["personas"][1]["embeddingEnabled"], true);
    let provider = d
        .work
        .selected(
            crate::worker::work::Capability::Vector,
            &d.config().unwrap(),
        )
        .unwrap();
    let staged = d
        .work
        .persona_query("sky", &d.config().unwrap(), &provider)
        .unwrap();
    let remote = terminal_settings();
    crate::WorkerSettings::replace(&paths, Some(&remote)).unwrap();
    assert!(
        staged
            .embedder
            .embed(&["remote request"], &Cancel::new())
            .is_err()
    );
    crate::WorkerSettings::replace(&paths, None).unwrap();
    assert_eq!(permission(&mut d, &mut admin, "off")["enabled"], false);
    assert!(
        staged
            .embedder
            .embed(&["after revocation"], &Cancel::new())
            .is_err()
    );
    assert_eq!(
        permission(&mut d, &mut admin, "status")["pendingEmbeddings"],
        0
    );
    assert!(!hook(&mut d, "lighthouse").contains(MANUAL));
    assert!(!hook(&mut d, "Beacon").contains(MANUAL));
    assert_eq!(
        inspect(&mut d, &mut admin, "new words")["backgroundSemantic"],
        "notRequested"
    );
    drop(threads);
    assert!(rx.try_recv().is_err());
}

#[test]
fn query_failure_and_timeout_keep_lexical_matches_and_previous_speech() {
    for slow in [false, true] {
        let (_temp, paths) = home();
        let fake = embedder(move |texts, cancel| {
            if texts == [MANUAL] {
                return Ok(vec![vec![1., 0.]]);
            }
            if slow {
                wait_until(|| cancel.is_cancelled());
                return Err(ApiErrorKind::Cancelled.into());
            }
            Err(ApiErrorKind::Connection.into())
        });
        let (mut d, mut admin) = admin_worker(&paths, None, Some(fake));
        configure(&mut d, &mut admin, false, true);
        create(&mut d, &mut admin, "sky", &json!([{"text":MANUAL}]));
        d.with_directory_persona(&paths.home, |p, _| {
            p.commit_turn(
                "memnive-user",
                "past",
                TurnMessage {
                    text: "Beacon conversation",
                    occurred_at: 2,
                    dedupe_key: Some("question"),
                },
                TurnMessage {
                    text: "old answer",
                    occurred_at: 3,
                    dedupe_key: Some("reply"),
                },
                ContextDelivery::Supplied,
                &Cancel::new(),
            )?;
            Ok(())
        })
        .unwrap()
        .unwrap();
        permission(&mut d, &mut admin, "on");
        let _threads = d.start_work().unwrap();
        ready(&mut d, &mut admin);
        let start = Instant::now();
        let text = hook(&mut d, "Beacon");
        let elapsed = start.elapsed();
        assert!(
            elapsed < context::SEARCH_TIME + Duration::from_millis(250),
            "{elapsed:?}"
        );
        assert!(
            text.contains(MANUAL) && text.contains("Beacon conversation"),
            "{text}"
        );
        if slow {
            let _lease = serve(&mut d);
            let (_signal, peer) = terminal_peer();
            let request = memnive_protocol::relay::CaptureRequest::PersonaContext {
                persona_id: None,
                turn: "a".repeat(64),
                identity: "b".repeat(64),
                generation: d.persona_generation("sky").unwrap().to_string(),
                query: "Beacon".into(),
                budget_ms: 600,
            };
            let start = Instant::now();
            let reply = d.relay_capture(&peer, request, None, start).unwrap();
            let memnive_protocol::relay::CaptureReply::PersonaContext { context, .. } = reply
            else {
                panic!("timed out before returning lexical matches")
            };
            assert!(start.elapsed() >= Duration::from_millis(300));
            assert!(context.contains(MANUAL), "{context}");
            // A search cancellation uses the full shared budget and leaves
            // the provider eligible for the very next query.
            assert!(elapsed >= context::SEARCH_TIME, "{elapsed:?}");
        } else {
            assert_eq!(
                inspect(&mut d, &mut admin, "Beacon")["backgroundSemantic"],
                "notRequested"
            );
            d.work.lock().clear_health(EMBEDDING);
        }
        let start = Instant::now();
        let result = inspect(&mut d, &mut admin, "Beacon");
        let elapsed = start.elapsed();
        assert!(
            elapsed < context::SEARCH_TIME + Duration::from_millis(250),
            "{elapsed:?}"
        );
        if slow {
            assert!(elapsed >= context::SEARCH_TIME, "{elapsed:?}");
        }
        assert_eq!(result["backgroundSemantic"], "failed");
        assert_eq!(result["matches"][0]["excerpt"], MANUAL);
        assert_eq!(result["matches"][0]["included"], true);
    }
}

#[test]
fn enabled_persona_recovers_background_bindings_missed_at_startup() {
    for action in ["on", "status"] {
        let (_temp, paths) = home();
        let (tx, rx) = mpsc::channel();
        let fake = embedder(move |texts, _| {
            assert_eq!(texts, [MANUAL]);
            tx.send(()).unwrap();
            Ok(vec![vec![1., 0.]])
        });
        let (mut d, mut admin) = admin_worker(&paths, None, Some(fake.clone()));
        configure(&mut d, &mut admin, false, true);
        create(&mut d, &mut admin, "sky", &json!([{"text": MANUAL}]));
        let revision = permission(&mut d, &mut admin, "on")["configRevision"].clone();
        drop(d);
        let dir = paths.root.join("personas/sky");
        let moved = paths.root.join("unavailable");
        fs::rename(&dir, &moved).unwrap();
        let (mut d, mut admin) = admin_worker(&paths, None, Some(fake));
        assert!(d.work.lock().background_scopes.is_empty());
        fs::rename(&moved, &dir).unwrap();
        let _threads = d.start_work().unwrap();
        assert_eq!(
            permission(&mut d, &mut admin, action)["configRevision"],
            revision
        );
        rx.recv_timeout(WAIT).unwrap();
        ready(&mut d, &mut admin);
        assert!(rx.try_recv().is_err());
    }
}

#[test]
fn a_missing_persona_cannot_pass_its_settings_to_a_new_creation() {
    for (kind, method) in [
        ("ExistingEmbeddingPermission", METHOD),
        ("ExistingWorkBoundary", "admin.persona.work-boundary"),
        ("ExistingLearningPermission", "admin.persona.learning"),
        ("ExistingPersonaSelection", "admin.persona.select"),
        ("ExistingPersonaDirectorySelection", "admin.persona.select"),
    ] {
        let (_temp, paths) = home();
        let (mut d, mut admin) = admin_worker(&paths, None, None);
        create(&mut d, &mut admin, "sky", &json!([{"text":MANUAL}]));
        let mut off = if kind == "ExistingPersonaDirectorySelection" {
            config::select_persona(&paths, None);
            let directory = crate::platform::directories::match_key(&paths.home).unwrap();
            let revision = d.config().unwrap().revision;
            d.call(
                &mut admin,
                method,
                json!({"personaId":"sky","directory":directory,"dryRun":false,"expectedConfigRevision":revision}),
            );
            // Omitting the ID removes the selection. Null would turn the persona off there.
            json!({"directory":directory})
        } else if method == "admin.persona.select" {
            json!({"personaId":null})
        } else {
            config::select_persona(&paths, None);
            let revision = d.config().unwrap().revision;
            d.call(
                &mut admin,
                method,
                json!({"action":"on","personaId":"sky","dryRun":false,"expectedConfigRevision":revision}),
            );
            json!({"action":"off","personaId":"sky"})
        };
        let dir = paths.root.join("personas/sky");
        fs::remove_dir_all(&dir).unwrap();
        let scopes = d.current_scopes().unwrap().len();
        let mut input = json!({"personaId":"sky","seedJson":json!({
            "name":"new","profile":"new","beliefs":[]}).to_string(),
            "backgroundsJson":json!([{"text":"new document"}]).to_string()});
        let config = fs::read(paths.root.join("config.json")).unwrap();
        for dry_run in [true, false] {
            input["dryRun"] = json!(dry_run);
            let reply = d.send(&mut admin, "admin.persona.create", input.clone());
            assert_error("CONFLICT", &reply);
            assert_eq!(
                reply["error"]["data"]["values"],
                json!({"kind":kind,"personaId":"sky"})
            );
            assert!(!dir.exists());
            assert_eq!(fs::read(paths.root.join("config.json")).unwrap(), config);
            assert_eq!(d.current_scopes().unwrap().len(), scopes);
        }
        off["dryRun"] = json!(true);
        let preview = d.call(&mut admin, method, off.clone());
        off["dryRun"] = json!(false);
        off["expectedConfigRevision"] = preview["configRevision"].clone();
        d.call(&mut admin, method, off);
        assert!(!dir.exists());
        d.call(&mut admin, "admin.persona.create", input);
        let config = d.config().unwrap();
        assert!(!config.embeds("sky"));
        assert!(!config.learns("sky"));
        assert!(config.persona_id.is_none());
        assert!(config.persona_directories.is_empty());
    }
}

#[test]
fn failed_backgrounds_are_counted_and_do_not_trigger_queries() {
    let (_temp, paths) = home();
    let fake = embedder(|texts, _| {
        assert_eq!(texts, [MANUAL]);
        Ok(vec![vec![0., 0.]])
    });
    let (mut d, mut admin) = admin_worker(&paths, None, Some(fake));
    configure(&mut d, &mut admin, false, true);
    create(&mut d, &mut admin, "sky", &json!([{"text":MANUAL}]));
    let preview = d.call(
        &mut admin,
        METHOD,
        json!({"action":"on","personaId":"sky","dryRun":true}),
    );
    assert!(!d.config().unwrap().embeds("sky"));
    assert_eq!(preview["backgroundCount"], 1);
    let _threads = d.start_work().unwrap();
    permission(&mut d, &mut admin, "on");
    ready(&mut d, &mut admin);
    assert_eq!(
        permission(&mut d, &mut admin, "status")["failedEmbeddings"],
        1
    );
    let result = inspect(&mut d, &mut admin, "Beacon");
    assert_eq!(result["failedEmbeddings"], 1);
    assert_eq!(result["backgroundSemantic"], "notRequested");
    assert_eq!(result["matches"][0]["included"], true);
}

#[test]
fn revocation_stops_the_next_background_batch() {
    let (_temp, paths) = home();
    let (tx, rx) = mpsc::channel();
    let (release, waiting) = mpsc::channel();
    let waiting = Mutex::new(waiting);
    let fake = embedder(move |texts, _| {
        tx.send(texts.len()).unwrap();
        waiting.lock().unwrap().recv_timeout(WAIT).unwrap();
        Ok(vec![vec![1., 0.]; texts.len()])
    });
    let (mut d, mut admin) = admin_worker(&paths, None, Some(fake));
    let mut provider = embedding(EMBEDDING, 40321);
    provider["textsPerCall"] = json!(1);
    d.call(&mut admin, "admin.provider.add", provider);
    choose(&mut d, &mut admin, None, Some(EMBEDDING));
    create(
        &mut d,
        &mut admin,
        "sky",
        &json!([{"text":MANUAL},{"text":"atlas"}]),
    );
    permission(&mut d, &mut admin, "on");
    let threads = d.start_work().unwrap();
    assert_eq!(rx.recv_timeout(WAIT).unwrap(), 1);
    permission(&mut d, &mut admin, "off");
    release.send(()).unwrap();
    wait_until(|| permission(&mut d, &mut admin, "status")["pendingEmbeddings"] == 1);
    drop(threads);
    assert!(rx.try_recv().is_err());
}

#[test]
fn hook_backgrounds_require_lexical_relevance_or_provider_similarity() {
    const QUERY: &str = "コアライブラリも触っていい。ただ実装の後は検証してね。";
    const WEAK: &str = "作戦の後、仲間と合流した。";
    const RELATED: &str = "Run the integration suite.";
    let (_temp, paths) = home();
    let fake = embedder(|texts, _| {
        Ok(texts
            .iter()
            .map(|&text| match text {
                QUERY => vec![1., 0.],
                // No lexical overlap. Cosine 0.60 reaches the provider floor exactly.
                RELATED => vec![3., 4.],
                // Core maps cosine 0.58 to similarity 0.79, between its default
                // floor (0.78) and the configured provider floor (0.80).
                WEAK => vec![0.58, (1.0 - 0.58_f32.powi(2)).sqrt()],
                other => panic!("unexpected embedding input {other}"),
            })
            .collect())
    });
    let (mut d, mut admin) = admin_worker(&paths, None, Some(fake));
    configure(&mut d, &mut admin, false, true);
    create(
        &mut d,
        &mut admin,
        "sky",
        &json!([{"text": WEAK}, {"text": RELATED}]),
    );
    let lexical = inspect(&mut d, &mut admin, QUERY);
    assert_eq!(lexical["matches"].as_array().unwrap().len(), 1);
    assert_eq!(lexical["matches"][0]["excerpt"], WEAK);
    let simulated = d.call(
        &mut admin,
        "admin.persona.inspect",
        json!({"personaId":"sky","mode":"hook","query":QUERY}),
    );
    assert_eq!(simulated["matches"], json!([]));
    assert_eq!(
        simulated["context"]["skipReasons"],
        json!(["noRelevantSearchHits"])
    );
    let lexical_hook = hook(&mut d, QUERY);
    assert!(!lexical_hook.contains(WEAK) && !lexical_hook.contains(RELATED));

    permission(&mut d, &mut admin, "on");
    let _threads = d.start_work().unwrap();
    ready(&mut d, &mut admin);
    let text = hook(&mut d, QUERY);
    assert!(!text.contains(WEAK), "{text}");
    assert!(text.contains(RELATED), "{text}");
    let explicit = inspect(&mut d, &mut admin, QUERY);
    assert_eq!(explicit["backgroundSemantic"], "used");
    assert_eq!(explicit["matches"].as_array().unwrap().len(), 2);
    assert!(explicit["text"].as_str().unwrap().contains("profile"));
}

#[test]
fn semantic_candidates_cannot_push_lexical_hits_out_of_the_quote_budget() {
    let (_temp, paths) = home();
    let fake = embedder(|texts, _| {
        Ok(texts
            .iter()
            .map(|text| {
                if *text == "Orion" || text.starts_with("Beacon") {
                    vec![0., 1.]
                } else {
                    vec![1., 0.]
                }
            })
            .collect())
    });
    let (mut d, mut admin) = admin_worker(&paths, None, Some(fake));
    configure(&mut d, &mut admin, false, true);
    let mut backgrounds: Vec<_> = (0..5)
        .map(|i| json!({"text":format!("Beacon {i} {}", "a".repeat(300))}))
        .collect();
    backgrounds.extend((0..3).map(|i| json!({"text":format!("Orion {i} {}", "b".repeat(280))})));
    create(&mut d, &mut admin, "sky", &json!(backgrounds));
    let lexical = inspect(&mut d, &mut admin, "Orion");
    assert_eq!(lexical["matches"].as_array().unwrap().len(), 3);
    permission(&mut d, &mut admin, "on");
    let _threads = d.start_work().unwrap();
    ready(&mut d, &mut admin);
    let combined = inspect(&mut d, &mut admin, "Orion");
    assert_eq!(combined["backgroundSemantic"], "used");
    let matches = combined["matches"].as_array().unwrap();
    assert!(matches.len() > 3);
    assert_eq!(&matches[..3], lexical["matches"].as_array().unwrap());
    let rendered = hook(&mut d, "Orion");
    for hit in matches {
        assert_eq!(
            rendered.contains(hit["excerpt"].as_str().unwrap()),
            hit["included"]
        );
    }
}

fn deferred_inspection(paths: &PlatformPaths) -> (CoreDispatcher<'_>, Session) {
    let fake = embedder(|texts, cancel| {
        if texts == ["stall"] {
            wait_until(|| cancel.is_cancelled());
            return Err(ApiErrorKind::Cancelled.into());
        }
        if texts.contains(&"connection failure") {
            return Err(ApiErrorKind::Connection.into());
        }
        Ok(vec![vec![1., 0.]; texts.len()])
    });
    let (mut d, mut admin) = admin_worker(paths, None, Some(fake));
    configure(&mut d, &mut admin, false, true);
    create(&mut d, &mut admin, "sky", &json!([{"text":MANUAL}]));
    permission(&mut d, &mut admin, "on");
    let threads = d.start_work().unwrap();
    ready(&mut d, &mut admin);
    drop(threads);
    d.set_client(WorkerClient::new(mpsc::channel().0));
    (d, admin)
}

async fn embed_inspection(
    d: &mut CoreDispatcher<'_>,
    admin: &mut Session,
    query: &str,
) -> (search::Operation, search::Search) {
    embed_inspection_input(d, admin, json!({"personaId":"sky","query":query})).await
}

async fn embed_inspection_input(
    d: &mut CoreDispatcher<'_>,
    admin: &mut Session,
    input: Value,
) -> (search::Operation, search::Search) {
    let request = request("admin.persona.inspect", input, Uuid::now_v7());
    let (response, deferred) = runtime::receive(admin, d, &request).unwrap();
    let Some(BackgroundRequest::PersonaEmbedding(job, operation)) = deferred else {
        panic!("expected a cache miss: {response:?}");
    };
    let slots = Arc::clone(&d.client.as_ref().unwrap().persona_embeddings);
    (*operation, job.run(&d.cancel, slots).await)
}

#[tokio::test]
async fn persona_embedding_allows_handover_and_returns_cancelled_on_worker_exit() {
    let (_home, paths) = home();
    let (mut d, mut admin) = deferred_inspection(&paths);
    let request = request(
        "admin.persona.inspect",
        json!({"personaId":"sky","query":"lighthouse"}),
        Uuid::now_v7(),
    );
    let (response, deferred) = runtime::receive(&mut admin, &mut d, &request).unwrap();
    let reply =
        runtime::tests::run_disconnected_embedding(deferred.unwrap(), response, &request).await;
    assert_error("CANCELLED", &reply);
    assert_eq!(reply["id"], request["id"]);
}

#[tokio::test]
async fn delayed_persona_inspection_uses_a_fresh_render_budget_and_records_provider_failures() {
    let (_home, paths) = home();
    let (mut d, mut admin) = deferred_inspection(&paths);
    for query in ["lighthouse", "connection failure"] {
        let (operation, mut search) = embed_inspection(&mut d, &mut admin, query).await;
        // Simulate the worker dequeuing the completed job after the hook deadline.
        search.deadline = Instant::now();
        let result = d
            .finish_persona(operation, search, &json!(Uuid::now_v7()))
            .unwrap();
        let value = &result["value"];
        assert_eq!(value["context"]["searchTimedOut"], false, "{value}");
        if query == "lighthouse" {
            assert_eq!(value["backgroundSemantic"], "used");
            assert_eq!(value["matches"][0]["excerpt"], MANUAL);
        } else {
            assert_eq!(value["backgroundSemantic"], "failed");
            assert_eq!(
                inspect(&mut d, &mut admin, "next query")["backgroundSemantic"],
                "notRequested"
            );
        }
    }
}

#[tokio::test]
async fn persona_resume_rechecks_cache_deletions_revision_storage_and_connection() {
    let (_home, paths) = home();
    let (mut d, mut admin) = deferred_inspection(&paths);
    for change in ["clear", "delete", "revision", "storage", "revoke"] {
        let (operation, search) = embed_inspection(&mut d, &mut admin, "lighthouse").await;
        match change {
            "clear" => {
                d.call(&mut admin, "admin.search.cache.clear", json!({}));
            }
            "delete" => drop(d.work.record_deletion()),
            "revision" => {
                let mut settings = d.config().unwrap();
                settings.revision += 1;
                config::save(&paths.root.join("config.json"), &settings).unwrap();
            }
            "storage" => {
                let Storage::Available { generation, .. } = &mut d.storage else {
                    panic!()
                };
                generation[0] ^= 1;
            }
            "revoke" => {
                let (signal, revoked) = tokio::sync::watch::channel(());
                d.connections
                    .get_mut(&operation.connection)
                    .unwrap()
                    .revoked = Some(revoked);
                drop(signal);
            }
            _ => unreachable!(),
        }
        let result = d.finish_persona(operation, search, &json!(Uuid::now_v7()));
        match change {
            "storage" => assert_eq!(result.unwrap_err().code, "CONFLICT"),
            "revoke" => assert_eq!(result.unwrap_err().code, "SCOPE_DENIED"),
            _ => {
                let value = &result.unwrap()["value"];
                assert_eq!(value["backgroundSemantic"], "notRequested", "{change}");
                assert_eq!(value["matches"], json!([]), "{change}");
            }
        }
    }
}

#[tokio::test]
async fn blocked_persona_embeddings_leave_the_worker_responsive() {
    use memnive_protocol::relay::{CaptureReply, CaptureRequest};
    let (_home, paths) = home();
    let (entered, mut calls) = tokio::sync::mpsc::unbounded_channel();
    let fake = embedder(move |texts, cancel| {
        if texts == ["Beacon timeout"] {
            wait_until(|| cancel.is_cancelled());
            return Err(ApiErrorKind::Cancelled.into());
        }
        if texts == ["Beacon failure"] {
            return Err(ApiErrorKind::Connection.into());
        }
        if texts != [MANUAL] {
            let (release, wait) = mpsc::channel();
            entered.send((texts[0].to_owned(), release)).unwrap();
            wait.recv_timeout(WAIT).map_err(|_| ApiErrorKind::Timeout)?;
        }
        Ok(vec![vec![1., 0.]])
    });
    let (mut d, mut admin) = admin_worker(&paths, None, Some(fake.clone()));
    configure(&mut d, &mut admin, false, true);
    create(&mut d, &mut admin, "sky", &json!([{"text":MANUAL}]));
    let revision = permission(&mut d, &mut admin, "on")["configRevision"].clone();
    let threads = d.start_work().unwrap();
    ready(&mut d, &mut admin);
    drop(threads);
    let generation = d.persona_generation("sky").unwrap().to_string();
    drop(d);

    let input = json!({"cwd":paths.home,"session_id":"session","turn_id":"one",
        "hook_event_name":"UserPromptSubmit","prompt":"lighthouse"});
    let event = capture_event(Host::ClaudeCode, &input).unwrap().unwrap();
    let Action::Context(turn) = Capture::for_home(&paths.home)
        .unwrap()
        .stage_persona(&event)
        .unwrap()
    else {
        panic!("missing prompt");
    };
    let (send, commands) = mpsc::channel();
    let client = WorkerClient::new(send);
    let worker = client.clone();
    let home = paths.home.clone();
    let handle = thread::spawn(move || {
        let mut dispatcher = setup(&paths, None, Some(fake));
        let _lease = serve(&mut dispatcher);
        dispatcher.set_client(worker.clone());
        runtime::dispatch(&mut dispatcher, &worker, &commands, None);
    });
    let mut status = client.connect().await.unwrap();
    let admin =
        json!({"protocolVersion":1,"connectionKind":"global-admin","client":{"kind":"cli"}});
    request_connection(&mut status, "system.hello", admin.clone()).await;
    let scoped = |kind| {
        json!({"protocolVersion":1,"connectionKind":"scoped","client":{"kind":kind},
        "projectPath":home,"externalSessionId":"session","memoryAccess":MemoryAccess::default(),
        "personaSelection":PersonaSelection::Explicit("sky".into())})
    };
    let mut check = async |query: &str| {
        let (text, release) = tokio::time::timeout(WAIT, calls.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(text, query);
        let reply = tokio::time::timeout(
            Duration::from_millis(500),
            request_connection(&mut status, "admin.worker.status", json!({})),
        )
        .await;
        release.send(()).unwrap();
        let value = returned(
            "admin.worker.status",
            &reply.expect("dispatcher blocked by embedding"),
        );
        assert_eq!(value["state"], "ready");
    };
    for (hello, method, input, query) in [
        (
            scoped("hook"),
            "persona.context",
            json!({"turnKey":turn.key}),
            "lighthouse",
        ),
        (
            scoped("mcp"),
            "persona.http-context",
            json!({"session":"a".repeat(64),"turn":"b".repeat(64),"query":"tower","contextMode":"incremental"}),
            "tower",
        ),
        (
            admin.clone(),
            "admin.persona.inspect",
            json!({"personaId":"sky","query":"harbor"}),
            "harbor",
        ),
    ] {
        let mut connection = client.connect().await.unwrap();
        let opened = request_connection(&mut connection, "system.hello", hello).await;
        assert!(valid_hello_output(&opened["result"]), "{opened}");
        let (response, ()) = tokio::join!(
            request_connection(&mut connection, method, input.clone()),
            check(query)
        );
        let result = returned(method, &response);
        if method == "admin.persona.inspect" {
            assert_eq!(result["backgroundSemantic"], "used");
            assert_eq!(result["matches"][0]["excerpt"], MANUAL);
            let cached = request_connection(&mut connection, method, input).await;
            assert_eq!(returned(method, &cached)["backgroundSemantic"], "used");
        } else {
            assert!(
                result["context"].as_str().unwrap().contains("profile"),
                "{result}"
            );
            assert!(
                result["context"].as_str().unwrap().contains(MANUAL),
                "{result}"
            );
            if method == "persona.http-context" {
                let mut next = input;
                next["turn"] = json!("c".repeat(64));
                let reply = request_connection(&mut connection, method, next).await;
                let slim = returned(method, &reply);
                let text = slim["context"].as_str().unwrap();
                assert!(
                    !text.contains("profile") && !text.contains(MANUAL),
                    "{slim}"
                );
            }
        }
    }
    let (_signal, peer) = terminal_peer();
    let (reply, receive) = tokio::sync::oneshot::channel();
    client
        .send(Command::Capture {
            received: Instant::now(),
            _permit: client.permit().await.unwrap(),
            peer: Box::new(peer),
            request: Box::new(CaptureRequest::PersonaContext {
                persona_id: None,
                turn: "c".repeat(64),
                identity: "d".repeat(64),
                generation,
                query: "seaside".into(),
                budget_ms: 1250,
            }),
            answer: None,
            reply,
        })
        .unwrap();
    let (result, ()) = tokio::join!(receive, check("seaside"));
    let CaptureReply::PersonaContext { context, .. } = result.unwrap().unwrap() else {
        panic!("missing relay context");
    };
    assert!(context.contains(MANUAL));
    assert!(calls.try_recv().is_err());

    let mut inspect = client.connect().await.unwrap();
    request_connection(&mut inspect, "system.hello", admin).await;
    let method = "admin.persona.inspect";
    let mut lookup = async |query: &str| {
        let request = json!({"personaId":"sky","query":query});
        returned(
            method,
            &request_connection(&mut inspect, method, request).await,
        )
    };
    let timeout = tokio::time::timeout(WAIT, lookup("Beacon timeout"))
        .await
        .unwrap();
    assert_eq!(timeout["backgroundSemantic"], "failed", "{timeout}");
    assert_eq!(timeout["context"]["searchTimedOut"], true);
    assert_eq!(timeout["matches"][0]["excerpt"], MANUAL);
    // A timed-out search must leave the next provider call eligible. Revoking
    // its grant before it returns must discard the vector.
    let (revoked, revision) = tokio::join!(lookup("ocean"), async {
        let (text, release) = tokio::time::timeout(WAIT, calls.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(text, "ocean");
        let input = json!({"action":"off","personaId":"sky","dryRun":false,"expectedConfigRevision":revision});
        let off = returned(
            METHOD,
            &request_connection(&mut status, METHOD, input).await,
        );
        assert_eq!(off["enabled"], false);
        release.send(()).unwrap();
        off["configRevision"].clone()
    });
    assert_eq!(revoked["backgroundSemantic"], "notRequested");
    assert_eq!(revoked["matches"], json!([]));
    let input =
        json!({"action":"on","personaId":"sky","dryRun":false,"expectedConfigRevision":revision});
    let on = returned(
        METHOD,
        &request_connection(&mut status, METHOD, input).await,
    );
    assert_eq!(on["enabled"], true);
    let failure = lookup("Beacon failure").await;
    assert_eq!(failure["backgroundSemantic"], "failed");
    assert_eq!(failure["matches"][0]["excerpt"], MANUAL);
    assert_eq!(
        lookup("Beacon retry").await["backgroundSemantic"],
        "notRequested"
    );
    client.stop();
    handle.join().unwrap();
}

#[test]
fn relay_context_is_scoped_to_registration_and_requires_a_ticket() {
    use memnive_protocol::relay::{CaptureReply, CaptureRequest};
    let (_home, paths) = home();
    let (mut d, mut admin) = admin_worker(&paths, None, None);
    let _lease = serve(&mut d);
    create(&mut d, &mut admin, "sky", &json!([{"text":MANUAL}]));
    let (_first, a) = terminal_peer();
    let (_second, b) = terminal_peer();
    let generation = d.persona_generation("sky").unwrap().to_string();
    let send = |d: &mut CoreDispatcher<'_>, peer: &relay::WorkerPeer, session: &str, turn: &str| {
        let request = CaptureRequest::PersonaContext {
            persona_id: None,
            turn: turn.repeat(64),
            identity: session.repeat(64),
            generation: generation.clone(),
            query: "Beacon".into(),
            budget_ms: 1250,
        };
        match d
            .relay_capture(peer, request, None, Instant::now())
            .unwrap()
        {
            CaptureReply::PersonaContext { context, ticket } => Some((context, ticket)),
            CaptureReply::NoContext => None,
            _ => panic!("expected persona context or a ticket failure"),
        }
    };
    let (full, ticket) = send(&mut d, &a, "a", "1").unwrap();
    assert!(full.contains(MANUAL) && full.contains("profile"));
    assert_eq!(send(&mut d, &a, "a", "1").unwrap().0, full);
    let pair = CaptureRequest::PersonaPrompt {
        turn: "1".repeat(64),
        ticket,
        text: "Beacon".into(),
        occurred_at: 1,
    };
    let reply = crate::capture::persona::Message {
        text: "saved reply".into(),
        occurred_at: 2,
    };
    assert!(matches!(
        d.relay_capture(&a, pair, Some(reply), Instant::now())
            .unwrap(),
        CaptureReply::PersonaStored
    ));
    assert_eq!(send(&mut d, &a, "a", "2").unwrap().0, "Respond as sky.");
    let other = send(&mut d, &b, "a", "2").unwrap().0;
    assert!(other.contains(MANUAL) && other.contains("profile"));
    // Reusing a turn key in another session fails at ticket publication.
    assert!(send(&mut d, &a, "b", "2").is_none());
    assert_eq!(send(&mut d, &a, "b", "3").unwrap().0, other);
}

#[test]
fn http_full_context_replaces_the_incremental_quote_history() {
    let (_home, paths) = home();
    let (mut d, mut admin) = admin_worker(&paths, None, None);
    create(&mut d, &mut admin, "sky", &json!([{"text":MANUAL}]));
    let (mut client, _) = hello(
        &mut d,
        json!({"protocolVersion":1,"connectionKind":"scoped","client":{"kind":"mcp"},
            "projectPath":paths.home,"memoryAccess":MemoryAccess::default(),
            "personaSelection":PersonaSelection::Explicit("sky".into())}),
    );
    let mut render = |turn: &str, query: &str, mode: Option<&str>| {
        let mut input = json!({"session":"a".repeat(64),"turn":turn.repeat(64),"query":query});
        if let Some(mode) = mode {
            input["contextMode"] = json!(mode);
        }
        let result = d.call(&mut client, "persona.http-context", input);
        assert!(result["contextTicket"].is_string());
        result["context"].as_str().unwrap().to_owned()
    };
    let incremental = Some("incremental");
    let first = render("1", "Beacon", incremental);
    assert!(
        first.contains("profile") && first.contains(MANUAL),
        "{first}"
    );
    let full = render("2", "Orion", Some("full"));
    assert!(full.contains("profile") && !full.contains(MANUAL), "{full}");
    let next = render("3", "Beacon", incremental);
    assert!(!next.contains("profile") && next.contains(MANUAL), "{next}");
    let default = render("4", "Orion", None);
    assert!(
        default.contains("profile") && !default.contains(MANUAL),
        "{default}"
    );
    let next = render("5", "Beacon", incremental);
    assert!(!next.contains("profile") && next.contains(MANUAL), "{next}");
}

#[test]
fn dashboard_inspection_matches_the_first_hook_context() {
    let (_home, paths) = home();
    let (mut d, mut admin) = admin_worker(&paths, None, None);
    create(&mut d, &mut admin, "sky", &json!([{"text":MANUAL}]));
    let mut dashboard = dashboard_session(&mut d, "global-admin", None);
    let mut read = |method: &str, input: Value| {
        let request = json!({"schemaVersion":1,"operation":method,"input":input});
        returned(
            method,
            &d.send(&mut dashboard, DASHBOARD_ADMIN, request)["result"],
        )
    };
    let background = read(
        "admin.persona.memories",
        json!({"personaId":"sky","kind":"background"}),
    );
    assert_eq!(background["items"][0]["scope"], "global");
    assert_eq!(background["items"][0]["text"], MANUAL);
    let result = read(
        "admin.persona.inspect",
        json!({"personaId":"sky","query":"Beacon"}),
    );
    assert!(result["text"].as_str().unwrap().contains(MANUAL));
    assert_eq!(result["text"], hook(&mut d, "Beacon"));
}

#[tokio::test]
async fn inspection_masks_before_excerpting_and_resumes_without_rereading_the_key() {
    let (_home, paths) = home();
    let (mut d, mut admin) = deferred_inspection(&paths);
    let secret = format!("ghp_{}", "x".repeat(3000));
    let masked = d.redactor().unwrap()(&secret);
    assert!(masked.starts_with("[REDACTED:"));
    let (operation, search) = embed_inspection(&mut d, &mut admin, &secret).await;
    assert_eq!(operation.input["query"], masked);
    let key = crate::encoding::sha256_hex(keys::REDACTION_KEY.as_bytes());
    fs::remove_file(paths.root.join("keys").join(format!("{key}.key"))).unwrap();
    let result = d
        .finish_persona(operation, search, &json!(Uuid::now_v7()))
        .unwrap();
    assert_eq!(result["value"]["backgroundSemantic"], "used");
    let method = "admin.persona.inspect";
    let failure = d.send(
        &mut admin,
        method,
        json!({"personaId":"sky","query":"Beacon"}),
    );
    assert_error("FAILED_PRECONDITION", &failure);
    assert_eq!(
        failure["error"]["data"]["reason"],
        "REDACTION_KEY_UNAVAILABLE"
    );
    let plain = d.call(&mut admin, method, json!({"personaId":"sky"}));
    assert!(plain.get("matches").is_none());
}

#[test]
fn inspection_replays_supplied_turns_without_publishing_sessions() {
    const METHOD: &str = "admin.persona.inspect";
    let (_home, paths) = home();
    let (mut d, mut admin) = admin_worker(&paths, None, None);
    create(&mut d, &mut admin, "sky", &json!([{"text":MANUAL}]));
    d.call(
        &mut admin,
        "admin.config.init",
        json!({"configPatch":{"personaFullContextInterval":2}}),
    );
    for invalid in [
        json!({"personaId":"sky","mode":"explicit","followUp":true}),
        json!({"personaId":"sky","mode":"explicit","priorQueries":[]}),
        json!({"personaId":"sky","mode":"explicit","directory":paths.home}),
        json!({"personaId":"sky","followUp":true,"priorQueries":[]}),
        json!({"personaId":"sky","priorQueries":vec!["query";21]}),
    ] {
        d.expect_error("INVALID_ARGUMENT", &mut admin, METHOD, invalid);
    }
    hook_turn(&mut d, "previous question", true);
    assert_eq!(d.persona_sessions.len(), 1);
    let explicit = inspect(&mut d, &mut admin, "Beacon");
    assert!(explicit.get("priorTurns").is_none());
    assert_eq!(explicit["context"]["full"], true);
    let connections = [
        paths.database.clone(),
        paths.root.join("personas/sky/persona.db"),
    ]
    .map(|path| {
        rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap()
    });
    let versions = || {
        connections.each_ref().map(|db| {
            db.query_row("PRAGMA data_version", [], |row| row.get::<_, i64>(0))
                .unwrap()
        })
    };
    let before = versions();
    let slim = d.call(
        &mut admin,
        METHOD,
        json!({"personaId":"sky","followUp":true,"query":"Beacon"}),
    );
    assert_eq!(slim["context"]["full"], false);
    assert_eq!(slim["context"]["sections"]["background"]["included"], 1);
    let replay = d.call(
        &mut admin,
        METHOD,
        json!({"personaId":"sky","priorQueries":["Beacon","Beacon"],"query":"Beacon"}),
    );
    assert_eq!(replay["priorTurns"].as_array().unwrap().len(), 2);
    let first = &replay["priorTurns"][0];
    assert_eq!(first["full"], true);
    assert_eq!(first["sections"]["earlier"]["included"], 2);
    let second = &replay["priorTurns"][1];
    assert_eq!(second["full"], false);
    assert_eq!(
        second["skipReasons"],
        json!(["followUpEarlierSuppressed", "allQuotesDeduplicated"])
    );
    assert_eq!(second["sections"]["background"]["deduped"], 1);
    assert_eq!(replay["context"]["full"], true);
    assert_eq!(replay["context"]["sections"]["earlier"]["deduped"], 2);
    assert_eq!(replay["context"]["sections"]["earlier"]["omitted"], 0);
    assert_eq!(replay["context"]["sections"]["background"]["included"], 1);
    assert_eq!(d.persona_sessions.len(), 1);
    assert_eq!(versions(), before);
    assert!(!hook(&mut d, "continue").contains("profile"));
}

#[test]
fn inspection_prefers_the_selected_directory_over_newer_turns() {
    let (_home, paths) = home();
    let (mut d, mut admin) = admin_worker(&paths, None, None);
    create(&mut d, &mut admin, "sky", &json!([]));
    hook_turn(&mut d, "nearby question", true);
    d.with_directory_persona(&paths.home, |persona, _| {
        let now = chrono::Utc::now().timestamp_millis() + 1000;
        for i in 0..2 {
            persona.commit_turn(
                "memnive-user",
                &format!("other-{i}"),
                TurnMessage {
                    text: &"a".repeat(510),
                    occurred_at: now + i * 2,
                    dedupe_key: Some(&format!("question-{i}")),
                },
                TurnMessage {
                    text: &"b".repeat(510),
                    occurred_at: now + i * 2 + 1,
                    dedupe_key: Some(&format!("answer-{i}")),
                },
                ContextDelivery::Supplied,
                &Cancel::new(),
            )?;
        }
        Ok(())
    })
    .unwrap()
    .unwrap();
    let mut preview = |directory: &std::path::Path| {
        d.call(
            &mut admin,
            "admin.persona.inspect",
            json!({"personaId":"sky","mode":"hook","directory":directory}),
        )
    };
    let other = preview(&paths.root);
    let nearby = preview(&paths.home);
    assert!(!other["text"].as_str().unwrap().contains("nearby question"));
    assert!(nearby["text"].as_str().unwrap().contains("nearby question"));
}

#[tokio::test]
async fn simulated_embedding_replays_masked_queries_without_filling_the_cache() {
    let (_home, paths) = home();
    let (mut d, mut admin) = deferred_inspection(&paths);
    let secret = format!("ghp_{}", "x".repeat(48));
    let masked = d.redactor().unwrap()(&secret);
    let input = json!({"personaId":"sky","priorQueries":[secret,"Orion"],"query":"Orion"});
    let (operation, search) = embed_inspection_input(&mut d, &mut admin, input).await;
    assert_eq!(operation.input["priorQueries"][0], masked);
    let result = d
        .finish_persona(operation, search, &json!(Uuid::now_v7()))
        .unwrap();
    let report = &result["value"];
    assert_eq!(
        report["priorTurns"][0]["sections"]["background"]["included"],
        1
    );
    assert_eq!(report["context"]["sections"]["background"]["deduped"], 1);
    assert_eq!(report["backgroundSemantic"], "used");
    assert_eq!(d.persona_sessions.len(), 0);
    // Ordinary inspection must still miss for a query only simulated above.
    let _ = embed_inspection(&mut d, &mut admin, "Orion").await;
}

#[tokio::test]
async fn replay_isolates_provider_failures_timeouts_and_log_state() {
    let (_home, paths) = home();
    let (mut d, mut admin) = deferred_inspection(&paths);
    let previous = Some(std::mem::discriminant(&psynive_core::Error::Io(
        std::io::Error::other("sentinel"),
    )));
    d.last_background_search_error.set(previous);
    let input = json!({"personaId":"sky","priorQueries":["first","connection failure","stall","  "],"query":"last"});
    let (operation, search) = embed_inspection_input(&mut d, &mut admin, input).await;
    let result = d
        .finish_persona(operation, search, &json!(Uuid::now_v7()))
        .unwrap();
    let turns = &result["value"]["priorTurns"];
    assert_eq!(turns[0]["sections"]["background"]["included"], 1);
    assert_eq!(turns[1]["skipReasons"], json!(["semanticSearchFailed"]));
    assert_eq!(
        turns[2]["skipReasons"],
        json!(["searchTimedOut", "semanticSearchFailed"])
    );
    assert_eq!(turns[3]["skipReasons"], json!(["emptyQuery"]));
    assert_eq!(result["value"]["backgroundSemantic"], "used");
    assert_eq!(result["value"]["context"]["searchTimedOut"], false);
    assert_eq!(
        result["value"]["context"]["sections"]["background"]["deduped"],
        1
    );
    assert_eq!(d.last_background_search_error.get(), previous);
}

#[tokio::test]
async fn replay_prepares_a_query_even_when_lexical_hits_would_fill_its_budget() {
    let (_home, paths) = home();
    let fake = embedder(|texts, _| {
        Ok(texts
            .iter()
            .map(|text| {
                if *text == "first" || text.starts_with("Orion ") {
                    vec![1., 0.]
                } else {
                    vec![0., 1.]
                }
            })
            .collect())
    });
    let (mut d, mut admin) = admin_worker(&paths, None, Some(fake));
    configure(&mut d, &mut admin, false, true);
    let mut backgrounds: Vec<_> = (0..2)
        .map(|i| json!({"text": format!("Orion {i} {}", "a".repeat(347))}))
        .collect();
    backgrounds.extend((0..8).map(|i| json!({"text":format!("manual {i}")})));
    create(&mut d, &mut admin, "sky", &json!(backgrounds));
    permission(&mut d, &mut admin, "on");
    let threads = d.start_work().unwrap();
    ready(&mut d, &mut admin);
    drop(threads);
    let preview = d.call(
        &mut admin,
        "admin.persona.inspect",
        json!({"personaId":"sky","mode":"hook","query":"Orion"}),
    );
    assert_eq!(preview["context"]["sections"]["background"]["included"], 2);
    assert_eq!(preview["backgroundSemantic"], "notRequested");
    d.set_client(WorkerClient::new(mpsc::channel().0));
    let input = json!({"personaId":"sky","priorQueries":["first"],"query":"Orion"});
    let (operation, search) = embed_inspection_input(&mut d, &mut admin, input).await;
    let result = d
        .finish_persona(operation, search, &json!(Uuid::now_v7()))
        .unwrap();
    let report = &result["value"];
    assert_eq!(
        report["priorTurns"][0]["sections"]["background"]["included"],
        2
    );
    assert_eq!(report["context"]["sections"]["background"]["deduped"], 2);
    assert_eq!(report["backgroundSemantic"], "used");
    assert!(report["text"].as_str().unwrap().contains("manual"));
}

#[tokio::test]
async fn expired_replay_cancels_before_resuming() {
    let (_home, paths) = home();
    let (mut d, mut admin) = deferred_inspection(&paths);
    let input = json!({"personaId":"sky","priorQueries":["first"],"query":"last"});
    let (operation, mut search) = embed_inspection_input(&mut d, &mut admin, input).await;
    search.deadline = Instant::now();
    let error = d
        .finish_persona(operation, search, &json!(Uuid::now_v7()))
        .unwrap_err();
    assert_eq!(error.code, "CANCELLED");
    assert!(!d.cancel.is_cancelled());
}

#[tokio::test]
async fn replay_handles_long_queries_and_twenty_prior_turns() {
    let (_home, paths) = home();
    let (mut d, mut admin) = deferred_inspection(&paths);
    let input = json!({"personaId":"sky","priorQueries":vec!["first";20],"query":format!("  {}  ", "topic ".repeat(500))});
    let (operation, search) = embed_inspection_input(&mut d, &mut admin, input).await;
    let result = d
        .finish_persona(operation, search, &json!(Uuid::now_v7()))
        .unwrap();
    let report = &result["value"];
    assert_eq!(report["priorTurns"].as_array().unwrap().len(), 20);
    assert!(
        report["priorTurns"]
            .as_array()
            .unwrap()
            .iter()
            .all(|turn| turn["searchTimedOut"] == false)
    );
    assert_eq!(report["backgroundSemantic"], "used");
}

async fn inspect_in_batches(prior: &[&str]) -> (Value, Vec<Vec<String>>) {
    let (_home, paths) = home();
    let (sent, batches) = mpsc::channel();
    let fake = embedder(move |texts, _| {
        sent.send(texts.iter().map(ToString::to_string).collect::<Vec<_>>())
            .unwrap();
        if texts.contains(&"bad") {
            return Err(ApiErrorKind::Connection.into());
        }
        Ok(vec![vec![1., 0.]; texts.len()])
    });
    let (mut d, mut admin) = admin_worker(&paths, None, Some(fake));
    let mut provider = embedding(EMBEDDING, 40321);
    provider["textsPerCall"] = json!(2);
    call(&mut d, &mut admin, "admin.provider.add", provider);
    choose(&mut d, &mut admin, None, Some(EMBEDDING));
    create(&mut d, &mut admin, "sky", &json!([{"text":MANUAL}]));
    permission(&mut d, &mut admin, "on");
    let threads = d.start_work().unwrap();
    ready(&mut d, &mut admin);
    drop(threads);
    assert_eq!(batches.try_recv().unwrap(), [MANUAL]);
    d.set_client(WorkerClient::new(mpsc::channel().0));
    let input = json!({"personaId":"sky","priorQueries":prior,"query":"final"});
    let (operation, search) = embed_inspection_input(&mut d, &mut admin, input).await;
    let result = d
        .finish_persona(operation, search, &json!(Uuid::now_v7()))
        .unwrap();
    (result, batches.try_iter().collect())
}

#[tokio::test]
async fn replay_batches_distinct_queries_with_final_query_first() {
    let (result, batches) =
        inspect_in_batches(&["alpha", "beta", "final", "alpha", " ", "gamma", "delta"]).await;
    assert_eq!(
        json!(batches),
        json!([["final", "alpha"], ["beta", "gamma"], ["delta"]])
    );
    assert_eq!(result["value"]["backgroundSemantic"], "used");
}

#[tokio::test]
async fn replay_retries_only_failed_batch_and_preserves_successful_siblings() {
    let (result, batches) = inspect_in_batches(&["alpha", "bad", "beta"]).await;
    assert_eq!(
        json!(batches),
        json!([["final", "alpha"], ["bad", "beta"], ["bad"], ["beta"]])
    );
    let turns = &result["value"]["priorTurns"];
    assert_eq!(turns[0]["sections"]["background"]["included"], 1);
    assert_eq!(turns[1]["skipReasons"], json!(["semanticSearchFailed"]));
    assert_eq!(turns[2]["skipReasons"], json!(["allQuotesDeduplicated"]));
    assert_eq!(result["value"]["backgroundSemantic"], "used");
}
