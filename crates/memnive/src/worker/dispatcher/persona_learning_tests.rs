use super::*;
use crate::{
    capture::{Store as Capture, persona::Action},
    hook::Host,
    worker::work::Capability,
};
use psynive_core::{
    CallRequest, ContextDelivery, ReflectionGenerator, ReflectionReply, ReflectionRequest,
    TurnMessage,
};

const METHOD: &str = "admin.persona.learning";
const EMPTY: &str = r#"{"beliefs":[],"values":[],"archive":[],"links":[]}"#;
const USER: &str = "memnive-user";

fn command(d: &mut CoreDispatcher<'_>, id: &str, action: &str) -> Value {
    let mut admin = cli(d, "global-admin");
    let revision = d.config().unwrap().revision;
    d.call(
        &mut admin,
        METHOD,
        json!({
            "personaId":id,"action":action,"dryRun":false,"expectedConfigRevision":revision
        }),
    )
}

fn create_persona(d: &mut CoreDispatcher<'_>, admin: &mut Session, id: &str) {
    d.call(
        admin,
        "admin.persona.create",
        json!({
            "personaId":id,"dryRun":false,
            "seedJson":json!({"name":id,"profile":"profile","beliefs":[]}).to_string()
        }),
    );
}

fn create(d: &mut CoreDispatcher<'_>, id: &str) -> std::path::PathBuf {
    let mut admin = cli(d, "global-admin");
    create_persona(d, &mut admin, id);
    let path = d.paths.home.join(id);
    fs::create_dir(&path).unwrap();
    config::select_persona(d.paths, Some(id));
    assert_eq!(command(d, id, "on")["enabled"], true);
    path
}

fn pair(d: &CoreDispatcher<'_>, path: &Path, at: i64, end: i64) -> InputId {
    d.with_directory_persona(path, |persona, _| {
        Ok(persona
            .commit_turn(
                USER,
                &format!("s{at}"),
                TurnMessage {
                    text: "private utterance",
                    occurred_at: at,
                    dedupe_key: Some(&format!("u{at}")),
                },
                TurnMessage {
                    text: "private reply",
                    occurred_at: end,
                    dedupe_key: Some(&format!("r{at}")),
                },
                ContextDelivery::Supplied,
                &Cancel::new(),
            )
            .unwrap()
            .0)
    })
    .unwrap()
    .unwrap()
}

fn stage(home: &Path, directory: &Path, complete: bool) {
    stage_turn(home, directory, "interruption", complete);
}

fn stage_turn(home: &Path, directory: &Path, turn: &str, complete: bool) {
    let store = Capture::for_home(home).unwrap();
    let event = |kind| {
        let data = json!({"session_id":"other","turn_id":turn,"cwd":directory,"hook_event_name":kind,"prompt":"new question","last_assistant_message":"new answer"});
        let event = crate::hook::capture_event(Host::ClaudeCode, &data)
            .unwrap()
            .unwrap();
        store.stage_persona(&event).unwrap()
    };
    assert!(matches!(event("UserPromptSubmit"), Action::Context(_)));
    if complete {
        assert!(matches!(event("Stop"), Action::Wake));
    }
}

fn seed(paths: &PlatformPaths, immediate: bool) {
    let (mut d, mut admin) = admin_worker(paths, None, None);
    configure(&mut d, &mut admin, true, false);
    if immediate {
        ready_now(&d);
    }
    let path = create(&mut d, "mira");
    pair(&d, &path, 1, 2);
}

fn next(d: &mut CoreDispatcher<'_>, commands: &mpsc::Receiver<Command>) {
    let Command::Learning(cancel, request) = commands.recv_timeout(WAIT).unwrap() else {
        panic!()
    };
    request.execute(d, &cancel);
}

fn start(d: &mut CoreDispatcher<'_>) -> (mpsc::Receiver<Command>, Threads) {
    let (send, receive) = mpsc::channel();
    d.set_client(WorkerClient::new(send));
    (receive, d.start_work().unwrap())
}

#[test]
fn quarantined_forget_blocks_status_and_lease_until_removed() {
    let (_home, paths) = home();
    seed(&paths, true);
    let mut d = setup(&paths, None, None);
    let revision = d.config().unwrap().revision;
    let dir = paths.root.join("capture/persona/forgetting");
    let file = dir.join(format!("{}.json", Uuid::new_v4()));
    config::write_secure(&file, b"{").unwrap();

    // The first scan quarantines the malformed request. Later scans see only .invalid.
    for _ in 0..2 {
        let status = command(&mut d, "mira", "status");
        assert_eq!(status["state"], "blocked", "{status}");
        assert_eq!(status["reason"], "FORGETTING_INVALID");
        assert_eq!(status["pendingTraces"], 1);
        assert!(
            d.acquire_learning(revision, Some(100_000), &Cancel::new())
                .is_none()
        );
        assert!(!d.has_active_learning());
    }
    let invalid = fs::read_dir(dir).unwrap().next().unwrap().unwrap().path();
    assert_eq!(invalid.extension().unwrap(), "invalid");
    fs::remove_file(invalid).unwrap();
    assert_eq!(command(&mut d, "mira", "status")["state"], "pending");
    let (grant, lease) = d
        .acquire_learning(revision, Some(100_000), &Cancel::new())
        .unwrap();
    d.abort_learning(&grant, lease);
}

#[test]
fn leased_persona_release_does_not_wake_learning() {
    let (_home, paths) = home();
    seed(&paths, true);
    let mut d = setup(&paths, None, None);
    let revision = d.config().unwrap().revision;
    // A wake invalidates the cached scan, even without any running lanes.
    assert!(d.acquire_learning(revision, None, &Cancel::new()).is_none());
    let (grant, lease) = d
        .acquire_learning(revision, Some(100_000), &Cancel::new())
        .unwrap();
    assert!(d.work.lock().learning.is_some());
    d.recover_personas();
    assert!(d.work.lock().learning.is_some());
    assert!(d.persona_retry_delay().is_some());
    assert!(logged(&paths.root.join("logs"), "PERSONA_RELEASE_FAILED").is_empty());
    d.abort_learning(&grant, lease);
    d.recover_personas();
    assert!(d.work.lock().learning.is_none());
    assert!(d.persona_retry_delay().is_none());
}

#[test]
fn invalid_forget_blocks_learning_only_after_the_active_lease_clears() {
    let (_home, paths) = home();
    seed(&paths, true);
    let mut d = setup(&paths, None, None);
    let revision = d.config().unwrap().revision;
    let (grant, lease) = d
        .acquire_learning(revision, Some(100_000), &Cancel::new())
        .unwrap();
    let dir = paths.root.join("capture/persona/forgetting");
    let file = dir.join(format!("{}.invalid", Uuid::new_v4()));
    config::write_secure(&file, b"{").unwrap();
    assert_eq!(command(&mut d, "mira", "status")["state"], "running");

    d.abort_learning(&grant, lease);
    let status = command(&mut d, "mira", "status");
    assert_eq!(status["state"], "blocked");
    assert_eq!(status["reason"], "FORGETTING_INVALID");
}

#[test]
fn published_invalid_urgent_forget_blocks_learning_before_acquiring_a_lease() {
    let (_home, paths) = home();
    seed(&paths, true);
    let mut d = setup(&paths, None, None);
    let revision = d.config().unwrap().revision;
    let invalid = paths.root.join("capture/forget-urgent/unresolved.invalid");
    config::write_secure(&invalid, b"invalid forget").unwrap();

    assert!(
        d.acquire_learning(revision, Some(100_000), &Cancel::new())
            .is_none()
    );
    assert!(!d.has_active_learning());
    let status = command(&mut d, "mira", "status");
    assert_eq!(status["state"], "blocked");
    assert_eq!(status["reason"], "FORGETTING_INVALID");

    let backup = d
        .backups(
            "admin.backup.create",
            &json!({"kind":"manual","format":"local-bundle"}),
            false,
        )
        .unwrap();
    assert!(backup["backupId"].is_string());
}

#[test]
fn not_permitted_and_aborted_attempts_release_learning_without_commit_retry() {
    struct Denied;
    impl ReflectionGenerator for Denied {
        fn provider_id(&self) -> &str {
            "denied"
        }

        fn model_id(&self) -> &str {
            "denied"
        }

        fn input_limit_bytes(&self) -> u32 {
            100_000
        }

        fn permit(&self, _: &CallRequest<'_>) -> bool {
            false
        }

        fn generate(
            &self,
            _: &ReflectionRequest,
            _: &Cancel,
        ) -> Result<ReflectionReply, memnive_core::ApiError> {
            unreachable!()
        }
    }

    for not_permitted in [true, false] {
        let (_home, paths) = home();
        seed(&paths, true);
        let mut d = setup(&paths, None, None);
        let revision = d.config().unwrap().revision;
        let (grant, lease) = d
            .acquire_learning(revision, Some(100_000), &Cancel::new())
            .unwrap();
        if not_permitted {
            let output = lease.generate(&Denied, &Cancel::new());
            assert!(!output.has_api_call());
            d.commit_learning(&grant, output);
        } else {
            d.abort_learning(&grant, lease);
        }
        assert!(!d.has_active_learning());
        assert!(d.retry_learning().is_none());
        assert_eq!(learning_counts(&paths), (0, 0));
    }
}

#[test]
fn invalid_forget_destination_blocks_learning_without_discarding_the_intent() {
    let (_home, paths) = home();
    seed(&paths, true);
    let mut d = setup(&paths, None, None);
    let store = Capture::for_home(&paths.home).unwrap();
    let ticket = store
        .begin_forgetting(&crate::capture::persona_links::ForgetIntent {
            scope: Uuid::nil(),
            originals: vec![],
            saved: BTreeMap::new(),
            pending: [("a".repeat(64), Some("invalid id".into()))].into(),
        })
        .unwrap();
    assert!(!store.permits_learning("mira").unwrap());
    assert_eq!(
        command(&mut d, "mira", "status")["reason"],
        "FORGETTING_INVALID"
    );
    assert_eq!(store.unfinished_forgetting().unwrap()[0].0, ticket);
}

#[test]
fn learning_pass_groups_prompts_and_delivers_only_the_matching_pairs() {
    use crate::capture::persona::PENDING_SCANS;
    let (_home, paths) = home();
    let (mut d, mut admin) = admin_worker(&paths, None, None);
    configure(&mut d, &mut admin, true, false);
    let mira = create(&mut d, "mira");
    pair(&d, &mira, 1, 2);
    stage(&paths.home, &mira, false);
    let nova = create(&mut d, "nova");
    stage_turn(&paths.home, &nova, "second", true);
    let sky = create(&mut d, "sky");
    pair(&d, &sky, 3, 4);
    PENDING_SCANS.set(0);
    let revision = d.config().unwrap().revision;
    let (grant, lease) = d
        .acquire_learning(revision, Some(100_000), &Cancel::new())
        .unwrap();
    assert_eq!(PENDING_SCANS.get(), 1);
    assert_eq!(grant.id, "sky");
    d.abort_learning(&grant, lease);
    let store = Capture::for_home(&paths.home).unwrap();
    let keys = store
        .persona_keys()
        .unwrap()
        .collect::<io::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(keys.len(), 1);
    assert_eq!(store.persona_activity(&keys[0]).unwrap().unwrap().0, "mira");
    assert_eq!(command(&mut d, "mira", "status")["reason"], "WAIT_HOURS");
    assert_eq!(command(&mut d, "nova", "status")["pendingTraces"], 1);
}

#[test]
fn future_turns_age_from_save_time_and_do_not_hide_live_activity() {
    let (_home, paths) = home();
    let (mut d, mut admin) = admin_worker(&paths, None, None);
    configure(&mut d, &mut admin, true, false);
    let path = create(&mut d, "mira");
    let future = Utc::now().timestamp_millis() + 365 * 86_400_000;
    for i in 0..51 {
        pair(&d, &path, future + i, future + i);
    }
    let db = rusqlite::Connection::open(&paths.database).unwrap();
    let saved: i64 = db
        .query_row(
            "SELECT max(saved_at) FROM memory_input WHERE occurred_at >= ?",
            [future],
            |r| r.get(0),
        )
        .unwrap();
    let config = d.config().unwrap();
    let wait = crate::worker::work::generation::plan_wait_ms(&config);
    let ready = |now| {
        d.with_directory_persona(&path, |persona, _| {
            persona::learning::ready_at(d.core()?, &persona, &config, None, now, &Cancel::new())
        })
        .unwrap()
        .unwrap()
    };
    assert_eq!(ready(saved - 86_400_000), None);
    assert_eq!(ready(saved), Some(saved + wait));
    assert_eq!(ready(saved + wait), None);
    db.execute(
        "UPDATE memory_input SET saved_at = ? WHERE occurred_at >= ?",
        [saved - wait - 1000, future],
    )
    .unwrap();
    let live = Utc::now().timestamp_millis();
    pair(&d, &path, live - 1, live);
    assert_eq!(ready(live), Some(live + wait));
}

#[test]
fn future_pending_prompt_does_not_restart_the_quiet_period() {
    let (home, paths) = home();
    let (mut d, mut admin) = admin_worker(&paths, None, None);
    configure(&mut d, &mut admin, true, false);
    let path = create(&mut d, "mira");
    stage(home.path(), &path, false);
    let store = Capture::for_home(home.path()).unwrap();
    let key = store.persona_keys().unwrap().next().unwrap().unwrap();
    // Simulate a clock correction after both the prompt and its receipt.
    let (_, at, complete) = store.persona_activity(&key).unwrap().unwrap();
    assert!(!complete);
    let config = d.config().unwrap();
    let ready = |now| {
        d.with_directory_persona(&path, |persona, _| {
            persona::learning::ready_at(d.core()?, &persona, &config, Some(at), now, &Cancel::new())
        })
        .unwrap()
        .unwrap()
    };
    assert_eq!(ready(at - 1), None);
    assert_eq!(
        ready(at),
        Some(at + crate::worker::work::generation::plan_wait_ms(&config))
    );
}

#[test]
fn quiet_time_spans_directories_and_restarts_but_only_for_one_persona() {
    let (home, paths) = home();
    seed(&paths, false);
    let second = home.path().join("mira/child");
    fs::create_dir(&second).unwrap();
    stage(home.path(), &second, false);
    let mut d = setup(&paths, None, None);
    d.recover_personas();
    let status = command(&mut d, "mira", "status");
    assert_eq!(status["reason"], "WAIT_HOURS", "{status}");
    assert_eq!(status["pendingTraces"], 1);
    assert_eq!(command(&mut d, "mira", "retry")["state"], "waiting");
    let other = create(&mut d, "nova");
    pair(&d, &other, 3, 4);
    assert_eq!(command(&mut d, "nova", "status")["state"], "pending");
    pair(&d, &other, 5, Utc::now().timestamp_millis());
    drop(d);
    let mut d = setup(&paths, None, None);
    assert_eq!(command(&mut d, "nova", "status")["reason"], "WAIT_HOURS");
    let revision = d.config().unwrap().revision;
    assert!(
        d.acquire_learning(revision, Some(100_000), &Cancel::new())
            .is_none()
    );
    assert!(d.waiting_for_learning());
    ready_now(&d);
    assert_eq!(command(&mut d, "mira", "status")["state"], "pending");
}

#[test]
fn no_work_scope_idle_exit_waits_for_learning_and_checks_the_short_probe() {
    let (_home, paths) = home();
    seed(&paths, true);
    let (sent, received) = mpsc::channel();
    let mut runtime = TestRuntime::start(
        paths.clone(),
        generator(move |req, _| {
            assert_eq!(req.stage, Stage::Contents);
            sent.send(req.input == "psynive").unwrap();
            if req.input == "psynive" {
                Ok(reply("ok"))
            } else {
                Err(ApiErrorKind::HttpStatus(413).into())
            }
        }),
    );
    runtime.join();
    assert_eq!(received.try_iter().collect::<Vec<_>>(), [false, true]);
    let mut d = setup(&paths, None, None);
    let status = command(&mut d, "mira", "status");
    assert_eq!(status["reason"], "INPUT_REJECTED", "{status}");
    assert_eq!(status["model"], "gpt-6-luna");
    assert_eq!(command(&mut d, "mira", "retry")["state"], "pending");
    drop(d);
    let mut runtime = TestRuntime::start(paths.clone(), generator(|_, _| Ok(reply(EMPTY))));
    runtime.join();
    let mut d = setup(&paths, None, None);
    assert_eq!(command(&mut d, "mira", "status")["pendingTraces"], 0);
    assert!(
        d.current_scopes()
            .unwrap()
            .iter()
            .all(|s| s.name.starts_with("psynive-"))
    );
}

#[test]
fn forget_after_acquire_revokes_the_first_call_and_the_probe() {
    check_forget_after_acquire(forget_first_pair);
}

fn forget_first_pair(d: &mut CoreDispatcher<'_>, session: &mut Session) {
    let (user, answer) = d
        .with_directory_persona(&d.paths.home, |persona, _| {
            Ok(persona.turn_inputs(USER, "u1")?.unwrap())
        })
        .unwrap()
        .unwrap();
    let preview = d.call(
        session,
        "memory.forget",
        json!({"mode":"preview","targets":[{"kind":"memory","id":user.to_string()}]}),
    );
    d.call(
        session,
        "memory.forget",
        json!({
            "mode":"execute","scope":preview["scope"],
            "ids":[user.to_string(), answer.to_string()],
            "confirmation":preview["confirmation"]
        }),
    );
}

#[test]
fn a_deferred_attempt_keeps_usage_when_forgetting_revokes_the_next_call() {
    let (_home, paths) = home();
    seed(&paths, true);
    let mut d = setup(&paths, Some(generator(|_, _| Ok(reply(EMPTY)))), None);
    let (mut session, _) = hello(
        &mut d,
        json!({"protocolVersion":1,"connectionKind":"scoped",
            "client":{"kind":"mcp","adapterId":"claude-code"},"projectPath":paths.home,
            "memoryAccess":MemoryAccess::default()}),
    );
    let (commands, threads) = start(&mut d);
    next(&mut d, &commands);
    let Command::Learning(cancel, commit) = commands.recv_timeout(WAIT).unwrap() else {
        panic!("expected learning commit");
    };
    drop(threads);
    let hold = paths.root.join("capture/forget-urgent/unresolved.invalid");
    config::write_secure(&hold, b"hold").unwrap();
    commit.execute(&mut d, &cancel);
    assert_eq!(learning_counts(&paths), (1, 0));
    fs::remove_file(&hold).unwrap();
    forget_first_pair(&mut d, &mut session);
    assert!(d.work.lock().learning_grant.is_none());
    if let Some(delay) = d.retry_learning() {
        thread::sleep(delay);
        assert!(d.retry_learning().is_none());
    }
    assert_eq!(learning_counts(&paths), (0, 1));
}

#[test]
fn persona_hook_forget_blocks_first_call_and_probe_before_dispatcher_recovery() {
    for urgent in [false, true] {
        check_forget_after_acquire(|d, _| {
            let paths = d.paths;
            let store = Capture::for_home(&paths.home).unwrap();
            stage(&paths.home, &paths.home, true);
            let key = store.persona_keys().unwrap().next().unwrap().unwrap();
            let pair = store.persona_pair(&key, None).unwrap().unwrap();
            store
                .persona_pair(&key, Some(&pair.binding))
                .unwrap()
                .unwrap();
            if urgent {
                crate::platform::ensure_private_directory(&paths.bundle_replacement()).unwrap();
            }
            store
                .enqueue(
                    Host::ClaudeCode.permission_source(),
                    &json!({}),
                    &crate::capture::Record {
                        source: Host::ClaudeCode.source().into(),
                        session: "other".into(),
                        turn: "interruption".into(),
                        directory: paths.home.to_str().unwrap().into(),
                        body: crate::capture::Content::ForgetTurn,
                    },
                )
                .unwrap();
            if urgent {
                fs::remove_dir(paths.bundle_replacement()).unwrap();
            }
            assert_eq!(
                store.unfinished_forgetting().unwrap().len(),
                usize::from(!urgent)
            );
        });
    }
}

fn check_forget_after_acquire(forget: impl Fn(&mut CoreDispatcher<'_>, &mut Session)) {
    use crate::worker::work::learning::Request;
    for before_probe in [false, true] {
        let (_home, paths) = home();
        seed(&paths, true);
        let (sent, received) = mpsc::channel();
        let resume = Arc::new(AtomicBool::new(false));
        let paused = resume.clone();
        let mut d = setup(
            &paths,
            Some(generator(move |_, cancel| {
                sent.send(()).unwrap();
                wait_until(|| paused.load(Ordering::SeqCst) || cancel.is_cancelled());
                Err(ApiErrorKind::HttpStatus(413).into())
            })),
            None,
        );
        let (mut session, _) = hello(
            &mut d,
            json!({"protocolVersion":1,"connectionKind":"scoped",
                "client":{"kind":"mcp","adapterId":"claude-code"},"projectPath":paths.home,
                "memoryAccess":MemoryAccess::default()}),
        );
        let (commands, threads) = start(&mut d);
        // Hold either the acquire reply or the first provider response across forget.
        let held = if before_probe {
            next(&mut d, &commands);
            received.recv_timeout(WAIT).unwrap();
            None
        } else {
            let Command::Learning(
                cancel,
                Request::Acquire {
                    revision,
                    limit,
                    reply,
                },
            ) = commands.recv_timeout(WAIT).unwrap()
            else {
                panic!("expected acquire")
            };
            Some((reply, d.acquire_learning(revision, limit, &cancel).unwrap()))
        };
        forget(&mut d, &mut session);
        resume.store(true, Ordering::SeqCst);
        if let Some((reply, lease)) = held {
            assert!(reply.send(Some(lease)).is_ok());
        }
        next(&mut d, &commands);
        d.jobs.pause();
        drop(threads);
        assert!(received.try_recv().is_err());
    }
}

#[test]
fn in_flight_save_forget_and_off_do_not_wait_or_start_a_probe() {
    for (forget, reject) in [(false, false), (true, false), (false, true)] {
        let (_home, paths) = home();
        seed(&paths, true);
        let (sent, received) = mpsc::channel();
        let resume = Arc::new(AtomicBool::new(false));
        let paused = resume.clone();
        let mut d = setup(
            &paths,
            Some(generator(move |_, cancel| {
                sent.send(()).unwrap();
                wait_until(|| paused.load(Ordering::SeqCst) || cancel.is_cancelled());
                if reject {
                    Err(ApiErrorKind::HttpStatus(400).into())
                } else {
                    Ok(reply(EMPTY))
                }
            })),
            None,
        );
        let (commands, threads) = start(&mut d);
        next(&mut d, &commands);
        received.recv_timeout(WAIT).unwrap();
        let path = paths.home.join("mira");
        stage(&paths.home, &path, true);
        d.drain_personas();
        let status = command(&mut d, "mira", "status");
        assert_eq!(status["pendingTraces"], 2);
        assert_eq!(status["state"], "running");
        if forget {
            d.with_directory_persona(&path, |persona, _| {
                let cancel = Cancel::new();
                let reply = persona.turn_inputs(USER, "u1").unwrap().unwrap().1;
                let plan = persona.forget_preview(USER, &[reply], &cancel).unwrap();
                persona
                    .forget_execute_checked(USER, &[reply], &plan.check, &cancel)
                    .unwrap();
                Ok(())
            })
            .unwrap();
        }
        assert_eq!(command(&mut d, "mira", "off")["enabled"], false);
        assert!(d.waiting_for_learning());
        resume.store(true, Ordering::SeqCst);
        next(&mut d, &commands);
        drop(threads);
        assert!(!d.waiting_for_learning());
        assert!(received.try_recv().is_err());
        let status = command(&mut d, "mira", "status");
        assert_eq!(
            status["pendingTraces"],
            if forget || reject { 2 } else { 1 },
            "{status}"
        );
        assert!(logged(&paths.root.join("logs"), "PERSONA_RELEASE_FAILED").is_empty());
    }
}

#[test]
fn empty_and_refused_learning_replies_keep_usage_without_reviewing_traces() {
    for refused in [false, true] {
        let (_home, paths) = home();
        seed(&paths, true);
        let mut d = setup(
            &paths,
            Some(generator(move |_, _| {
                let mut response = reply(if refused { EMPTY } else { "" });
                response.stop_reason = refused.then(|| "refusal".into());
                Ok(response)
            })),
            None,
        );
        let (commands, threads) = start(&mut d);
        next(&mut d, &commands);
        next(&mut d, &commands);
        drop(commands);
        drop(threads);
        assert_eq!(command(&mut d, "mira", "status")["pendingTraces"], 1);
        let db = rusqlite::Connection::open(paths.root.join("personas/mira/persona.db")).unwrap();
        let usage: (String, i64, i64) = db
            .query_row(
                "SELECT failure_reason, input_tokens, output_tokens FROM llm_usage",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(usage, ("INVALID_RESPONSE".into(), 7, 2));
    }
}

#[test]
fn authentication_in_the_probe_blocks_shared_generation_even_after_retry() {
    let (_home, paths) = home();
    seed(&paths, true);
    let mut d = setup(
        &paths,
        Some(generator(|req, _| {
            Err(if req.input == "psynive" {
                ApiErrorKind::Authentication
            } else {
                ApiErrorKind::HttpStatus(422)
            }
            .into())
        })),
        None,
    );
    let (commands, threads) = start(&mut d);
    next(&mut d, &commands);
    next(&mut d, &commands);
    let config = d.config().unwrap();
    let provider = d.work.selected(Capability::Generation, &config).unwrap();
    assert_eq!(
        command(&mut d, "mira", "retry")["reason"],
        "AUTHENTICATION_FAILED"
    );
    assert_eq!(
        d.work.lock().blocked(&provider, config.revision),
        Some("AUTHENTICATION_FAILED")
    );
    assert!(!d.waiting_for_learning());
    drop(threads);
}

#[test]
fn explicit_stop_cancels_in_flight_learning() {
    let (_home, paths) = home();
    seed(&paths, true);
    let (sent, received) = mpsc::channel();
    let mut runtime = TestRuntime::start(
        paths.clone(),
        generator(move |_, cancel| pause_call(cancel, &sent, None)),
    );
    received.recv_timeout(WAIT).unwrap();
    runtime.client.stop();
    runtime.join();
    let mut d = setup(&paths, Some(generator(|_, _| Ok(reply(EMPTY)))), None);
    let status = command(&mut d, "mira", "status");
    assert_eq!(status["state"], "pending", "{status}");
    assert_eq!(status["pendingTraces"], 1);
}

#[test]
fn broken_queue_cannot_prevent_revocation_or_leave_a_failed_grant_enabled() {
    let (home, paths) = home();
    seed(&paths, true);
    stage(home.path(), &home.path().join("mira"), false);
    let pending = paths.root.join("capture/persona/pending");
    let file = fs::read_dir(pending)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    // An inaccessible record is retryable and must still block acquisition.
    fs::remove_file(&file).unwrap();
    fs::create_dir(file).unwrap();
    let (mut d, mut admin) = admin_worker(&paths, None, None);
    let revision = d.config().unwrap().revision;
    for _ in 0..2 {
        assert!(
            d.acquire_learning(revision, Some(100_000), &Cancel::new())
                .is_none()
        );
    }
    let logs = logged(&paths.root.join("logs"), "PERSONA_LEARNING_ACQUIRE_FAILED");
    assert_eq!(logs.len(), 1);
    assert!(!logs[0].to_string().contains("private"));
    let preview = d.call(
        &mut admin,
        METHOD,
        json!({"personaId":"mira","action":"off","dryRun":true}),
    );
    assert_eq!(preview["state"], "unknown");
    assert_eq!(preview["pendingTraces"], Value::Null);
    assert!(d.config().unwrap().learns("mira"));
    let off = command(&mut d, "mira", "off");
    assert_eq!(off["state"], "off");
    assert!(!d.config().unwrap().learns("mira"));
    d.expect_error("INTERNAL", &mut admin, METHOD, json!({
        "personaId":"mira","action":"on","dryRun":false,"expectedConfigRevision":off["configRevision"]
    }));
    assert!(!d.config().unwrap().learns("mira"));
    assert_eq!(d.config().unwrap().revision, revision + 1);
}

#[test]
fn inaccessible_persona_does_not_prevent_revocation_and_failures_are_logged() {
    let (_home, paths) = home();
    seed(&paths, true);
    let (mut d, mut admin) = admin_worker(&paths, Some(generator(|_, _| Ok(reply(EMPTY)))), None);
    let (commands, threads) = start(&mut d);
    next(&mut d, &commands);
    let dir = paths.root.join("personas/mira");
    fs::rename(&dir, dir.with_extension("unavailable")).unwrap();
    next(&mut d, &commands);
    let preview = d.call(
        &mut admin,
        METHOD,
        json!({"personaId":"mira","action":"off","dryRun":true}),
    );
    assert_eq!(preview["enabled"], true);
    assert_eq!(preview["state"], "unknown");
    assert_eq!(preview["pendingTraces"], Value::Null);
    let off = command(&mut d, "mira", "off");
    assert_eq!(off["enabled"], false);
    assert_eq!(off["state"], "off");
    assert_eq!(off["pendingTraces"], Value::Null);
    assert!(!d.config().unwrap().learns("mira"));
    d.close_core();
    drop(threads);
    for code in ["PERSONA_LEARNING_COMMIT_FAILED", "PERSONA_RELEASE_FAILED"] {
        let logs = logged(&paths.root.join("logs"), code);
        assert_eq!(logs.len(), 1, "{logs:?}");
        assert!(!logs[0].to_string().contains("private"));
    }
}

#[test]
fn unreadable_config_protects_unreviewed_text_and_off_releases_it() {
    let (_home, paths) = home();
    let mut d = setup(&paths, None, None);
    let path = create(&mut d, "mira");
    for at in 1..=23 {
        pair(&d, &path, at, at + 1);
    }
    d.recover_personas();
    let status = command(&mut d, "mira", "status");
    assert_eq!(status["reason"], "PROVIDER_MISSING");
    assert_eq!(status["pendingTraces"], 23);
    assert!(!d.waiting_for_learning());
    let file = paths.root.join("config.json");
    let bytes = fs::read(&file).unwrap();
    config::write_secure(&file, b"{").unwrap();
    d.recover_personas();
    fs::remove_file(&file).unwrap();
    fs::create_dir(&file).unwrap();
    d.recover_personas();
    fs::remove_dir(&file).unwrap();
    config::write_secure(&file, &bytes).unwrap();
    assert_eq!(command(&mut d, "mira", "status")["pendingTraces"], 23);
    assert_eq!(command(&mut d, "mira", "off")["pendingTraces"], 20);
}

#[test]
fn consolidation_is_work_even_when_the_last_reflection_is_done() {
    let (_home, paths) = home();
    let calls = Arc::new(AtomicUsize::new(0));
    let steps = calls.clone();
    let (mut d, mut admin) = admin_worker(
        &paths,
        Some(generator(move |_, _| {
            let day = steps.fetch_add(1, Ordering::SeqCst) + 1;
            let proposal = if day == 1 {
                json!({"beliefs":[{"statement":"Tea.","replaces":null,"evidence":[{"message":"m1","stance":"support"}]}],"links":[],"archive":[],"values":[]})
            } else {
                json!({"beliefs":[],"links":[{"belief":"b1","message":format!("m{}",day.min(4)),"stance":"support"}],"archive":[],"values":[]})
            };
            Ok(reply(&proposal.to_string()))
        })),
        None,
    );
    configure(&mut d, &mut admin, true, false);
    let path = create(&mut d, "mira");
    for day in 1..=6 {
        pair(&d, &path, day * 86_400_000, day * 86_400_000 + 1);
    }
    let (commands, threads) = start(&mut d);
    for _ in 0..6 {
        next(&mut d, &commands);
        next(&mut d, &commands);
    }
    drop(commands);
    check_abandoned_acquire(&mut d, 6);
    // Even a reservation immediately followed by an abort is a write.
    let db = rusqlite::Connection::open(paths.root.join("personas/mira/persona.db")).unwrap();
    let providers: i64 = db
        .query_row(
            "SELECT count(*) FROM llm_usage WHERE provider_id = 'openai' AND stage = 'reflection'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(providers, 6);
    db.execute_batch(
        "CREATE TRIGGER no_probe BEFORE INSERT ON learning_lease
         BEGIN SELECT RAISE(ABORT, 'unexpected reservation'); END;",
    )
    .unwrap();
    let status = command(&mut d, "mira", "status");
    stage(&paths.home, &path, false);
    assert_eq!(command(&mut d, "mira", "status")["reason"], "WAIT_HOURS");
    let revision = d.config().unwrap().revision;
    assert!(
        d.acquire_learning(revision, Some(100_000), &Cancel::new())
            .is_none()
    );
    assert!(d.waiting_for_learning());
    db.execute_batch("DROP TRIGGER no_probe").unwrap();
    drop(db);
    d.close_core();
    drop(threads);
    drop(d);
    assert_eq!(calls.load(Ordering::SeqCst), 6);
    assert_eq!(status["pendingTraces"], 0, "{status}");
    assert_eq!(status["state"], "pending", "{status}");
    let mut d = setup(&paths, Some(generator_with_limit(1, |_, _| panic!())), None);
    ready_now(&d);
    let status = command(&mut d, "mira", "status");
    assert_eq!(status["reason"], "CONSOLIDATION_INPUT_TOO_LARGE");
    let revision = d.config().unwrap().revision;
    assert!(
        d.acquire_learning(revision, Some(1), &Cancel::new())
            .is_none()
    );
    assert!(!d.waiting_for_learning());
    drop(d);
    let mut d = setup(&paths, None, None);
    assert_eq!(command(&mut d, "mira", "retry")["state"], "pending");
    drop(d);
    let (sent, received) = mpsc::channel();
    let mut runtime = TestRuntime::start(
        paths.clone(),
        generator(move |req, _| {
            sent.send(req.input.contains("Tea.")).unwrap();
            Ok(reply(r#"{"create":[]}"#))
        }),
    );
    runtime.join();
    assert_eq!(received.try_iter().collect::<Vec<_>>(), [true]);
    let mut d = setup(&paths, None, None);
    assert_eq!(command(&mut d, "mira", "status")["state"], "idle");
}

#[test]
fn a_failed_save_blocks_only_its_persona_and_does_not_keep_the_worker_alive() {
    let (_home, paths) = home();
    seed(&paths, true);
    let mut d = setup(&paths, None, None);
    let other = create(&mut d, "nova");
    pair(&d, &other, 1, 2);
    config::select_persona(&paths, Some("mira"));
    stage(&paths.home, &paths.home.join("mira"), true);
    fs::create_dir(paths.root.join("capture/persona-links.v1.sqlite")).unwrap();
    drop(d);
    let (sent, received) = mpsc::channel();
    let mut runtime = TestRuntime::start(
        paths.clone(),
        generator(move |_, _| {
            sent.send(()).unwrap();
            Ok(reply(EMPTY))
        }),
    );
    runtime.join();
    assert_eq!(received.try_iter().count(), 1);
    let mut d = setup(&paths, None, None);
    assert_eq!(command(&mut d, "mira", "status")["reason"], "SAVE_PENDING");
    assert_eq!(command(&mut d, "nova", "status")["pendingTraces"], 0);
}

#[test]
fn no_key_or_remote_configuration_never_admits_a_call() {
    let (_home, paths) = home();
    seed(&paths, true);
    let mut d = CoreDispatcher::with_providers(
        &paths,
        Storage::open(&paths),
        Providers {
            environment: Some(BTreeMap::new()),
            generator: Some(generator(|_, _| panic!())),
            ..Providers::default()
        },
    );
    let (commands, threads) = start(&mut d);
    next(&mut d, &commands);
    assert_eq!(
        command(&mut d, "mira", "status")["reason"],
        "CREDENTIAL_MISSING"
    );
    assert!(!d.waiting_for_learning());
    drop(threads);
    let mut admin = cli(&mut d, "global-admin");
    let revision = d.config().unwrap().revision;
    let settings = terminal_settings();
    crate::WorkerSettings::replace(&paths, Some(&settings)).unwrap();
    assert!(crate::WorkerSettings::read(&paths).unwrap().is_some());
    let denied = d.send(
        &mut admin,
        METHOD,
        json!({"personaId":"mira","action":"off","dryRun":false,"expectedConfigRevision":revision}),
    );
    assert_ne!(denied["result"]["ok"], true, "{denied}");
    assert!(d.config().unwrap().learns("mira"));
    assert!(
        d.acquire_learning(revision, Some(100_000), &Cancel::new())
            .is_none()
    );
    assert!(!d.waiting_for_learning());
}

#[test]
fn server_recovers_and_learns_after_peer_requests() {
    let (_home, paths) = home();
    let mut d = setup(&paths, Some(generator(|_, _| Ok(reply(EMPTY)))), None);
    let _lease = serve(&mut d);
    let mut admin = cli(&mut d, "global-admin");
    configure(&mut d, &mut admin, true, false);
    ready_now(&d);
    let dir = create(&mut d, "mira");
    stage(&paths.home, &dir, true);
    let (_signal, peer) = terminal_peer();
    d.context = relay::Context::Peer(peer.environment, peer.revoked);
    let _remote = cli(&mut d, "global-admin");
    d.recover_personas();
    assert_eq!(
        fs::read_dir(paths.root.join("capture/persona/pending"))
            .unwrap()
            .count(),
        0
    );
    assert!(d.waiting_for_learning());
    let (commands, threads) = start(&mut d);
    next(&mut d, &commands);
    d.context = relay::Context::Operation {
        time_zone: Some("UTC".into()),
        persona_enabled: false,
    };
    next(&mut d, &commands);
    // The commit can wake another acquire. Release its reply before joining the lane.
    drop(commands);
    drop(threads);
    d.context = relay::Context::Local;
    assert_eq!(command(&mut d, "mira", "status")["pendingTraces"], 0);
}

fn check_abandoned_acquire(d: &mut CoreDispatcher<'_>, calls: i64) {
    use crate::worker::work::learning::Request;
    let (reply, receiver) = mpsc::channel();
    drop(receiver);
    Request::Acquire {
        revision: d.config().unwrap().revision,
        limit: Some(100_000),
        reply,
    }
    .execute(d, &Cancel::new());
    assert!(!d.has_active_learning());
    assert!(d.work.lock().learning_grant.is_none());
    assert!(logged(&d.paths.root.join("logs"), "PERSONA_LEARNING_COMMIT_FAILED").is_empty());
    let db = rusqlite::Connection::open(d.paths.root.join("personas/mira/persona.db")).unwrap();
    let counts: (i64, i64) = db
        .query_row(
            "SELECT (SELECT count(*) FROM learning_lease), (SELECT count(*) FROM llm_usage)",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(counts, (0, calls));
}

#[test]
fn abandoned_acquire_releases_reflection_without_a_call_and_allows_retry() {
    let (_home, paths) = home();
    seed(&paths, true);
    let mut d = setup(&paths, None, None);
    check_abandoned_acquire(&mut d, 0);
    let revision = d.config().unwrap().revision;
    let (grant, lease) = d
        .acquire_learning(revision, Some(100_000), &Cancel::new())
        .unwrap();
    d.abort_learning(&grant, lease);
}

#[test]
fn expired_learning_does_not_block_bundle_snapshot_or_restore() {
    let (_home, paths) = home();
    seed(&paths, true);
    let mut d = setup(&paths, None, None);
    let revision = d.config().unwrap().revision;
    let _lease = d
        .acquire_learning(revision, Some(100_000), &Cancel::new())
        .unwrap();
    assert!(d.has_active_learning());
    d.expire_learning();
    assert!(!d.has_active_learning());
    let backup = d
        .backups(
            "admin.backup.create",
            &json!({"kind":"manual","format":"local-bundle"}),
            false,
        )
        .unwrap();
    let id = &backup["backupId"];
    let restore = "admin.backup.restore";
    let plan = d
        .backups(restore, &json!({"backupId":id,"dryRun":true}), false)
        .unwrap();
    let confirmed = json!({"backupId":id,"confirmedBackupId":id,
        "confirmedManifestDigest":plan["manifestDigest"],"expectedConfigRevision":plan["configRevision"]});
    assert_eq!(
        d.backups(restore, &confirmed, false).unwrap()["status"],
        "restored"
    );
}

#[test]
fn bundle_rejects_active_learning_before_pausing_or_staging_and_preserves_the_commit() {
    let (_home, paths) = home();
    seed(&paths, true);
    let mut d = setup(&paths, Some(generator(|_, _| Ok(reply(EMPTY)))), None);
    let backup = "admin.backup.create";
    let input = json!({"kind":"manual","format":"local-bundle"});
    let legacy = d
        .backups(backup, &json!({"kind":"manual","format":"database"}), false)
        .unwrap();
    let legacy_id = &legacy["backupId"];
    let original = d.backups(backup, &input, false).unwrap();
    let id = &original["backupId"];
    let restore = "admin.backup.restore";
    let plan = d
        .backups(restore, &json!({"backupId":id,"dryRun":true}), false)
        .unwrap();
    let (commands, threads) = start(&mut d);
    next(&mut d, &commands);
    let Command::Learning(cancel, commit) = commands.recv_timeout(WAIT).unwrap() else {
        panic!("expected learning commit")
    };
    drop(commands);
    drop(threads);
    let preview = d
        .discard_and_restore(&json!({"backupId":legacy_id,"dryRun":true}))
        .unwrap();
    let error = d
        .discard_and_restore(&json!({"backupId":legacy_id,"confirmedBackupId":legacy_id,"dryRun":false,
            "confirmedPersonaIds":preview["discardPersonas"],"expectedConfigRevision":preview["configRevision"]}))
        .unwrap_err();
    assert_eq!(error.code, "CONFLICT");
    assert!(error.message.contains("learning"));
    assert!(d.has_active_learning());
    let error = d.backups(backup, &input, false).unwrap_err();
    assert_eq!(error.code, "CONFLICT");
    assert!(!cancel.is_cancelled());
    // A damaged payload would fail staging if restore got that far.
    let payload = paths
        .root
        .join("backups")
        .join(id.as_str().unwrap())
        .join("personas/mira/persona.db");
    fs::write(payload, b"damaged").unwrap();
    let confirmed = json!({"backupId":id,"confirmedBackupId":id,
        "confirmedManifestDigest":plan["manifestDigest"],"expectedConfigRevision":plan["configRevision"]});
    let error = d.backups(restore, &confirmed, false).unwrap_err();
    assert_eq!(error.code, "CONFLICT");
    assert!(error.message.contains("learning"), "{error:?}");
    assert!(error.message.contains("restore"), "{error:?}");
    assert!(!cancel.is_cancelled());
    assert!(d.jobs.cancel_token().is_some());
    commit.execute(&mut d, &cancel);
    assert_eq!(command(&mut d, "mira", "status")["pendingTraces"], 0);
    let summary = d.backups(backup, &input, false).unwrap();
    let copy = paths
        .root
        .join("backups")
        .join(summary["backupId"].as_str().unwrap());
    let db = rusqlite::Connection::open(copy.join("personas/mira/persona.db")).unwrap();
    let leases: i64 = db
        .query_row("SELECT count(*) FROM learning_lease", [], |r| r.get(0))
        .unwrap();
    assert_eq!(leases, 0);
}

#[test]
fn queued_reply_from_before_reopen_cannot_commit() {
    let (_home, paths) = home();
    seed(&paths, true);
    let mut d = setup(&paths, Some(generator(|_, _| Ok(reply(EMPTY)))), None);
    let (commands, threads) = start(&mut d);
    next(&mut d, &commands);
    let Command::Learning(cancel, request) = commands.recv_timeout(WAIT).unwrap() else {
        panic!()
    };
    d.close_core();
    drop(threads);
    d.reopen_core();
    assert!(cancel.is_cancelled());
    // Shutdown deliberately settles cancelled requests, but only for the
    // active lease of this opening.
    let (sender, receiver) = mpsc::channel();
    assert!(sender.send(Command::Learning(cancel, request)).is_ok());
    let work = d.start_work().unwrap();
    runtime::finish_work(&mut d, &receiver, work);
    d.reopen_core();
    assert_eq!(command(&mut d, "mira", "status")["pendingTraces"], 1);
}

#[test]
fn one_generation_slot_alternates_with_extraction_and_hides_persona_work() {
    let (_home, paths) = home();
    seed(&paths, true);
    let mut d = setup(&paths, None, None);
    let mut admin = cli(&mut d, "global-admin");
    let scope = project(&mut d, &mut admin, "project");
    permit(&mut d, &mut admin, &scope, true, false);
    let mut config = d.config().unwrap();
    config.generation_concurrency = Some(1);
    config::save(&paths.root.join("config.json"), &config).unwrap();
    pair(&d, &paths.home.join("mira"), 3, 4);
    save(&d, &scope, "project one");
    save(&d, &scope, "project two");
    let mut system = cli(&mut d, "system-read");
    let work = d.call(&mut system, "system.work", json!({})).to_string();
    for private in ["mira", "psynive-", "private utterance", "private reply"] {
        assert!(!work.contains(private));
    }
    drop(d);
    let (sent, received) = mpsc::channel();
    let mut runtime = TestRuntime::start(
        paths,
        generator(move |req, _| {
            let persona = req.input.contains("private utterance");
            sent.send(persona).unwrap();
            if persona {
                assert_eq!(req.stage, Stage::Contents);
                Ok(reply(EMPTY))
            } else {
                assert_eq!(req.stage, Stage::Plan);
                Ok(reply(r#"{"claims":[]}"#))
            }
        }),
    );
    runtime.join();
    assert_eq!(
        received.try_iter().collect::<Vec<_>>(),
        [false, true, false, true]
    );
}

#[test]
fn extraction_observes_a_longer_wait_set_during_learning() {
    let (_home, paths) = home();
    seed(&paths, true);
    let (sent, calls) = mpsc::channel();
    let resume = Arc::new(AtomicBool::new(false));
    let paused = resume.clone();
    let fake = generator(move |req, cancel| {
        sent.send(req.stage).unwrap();
        if req.stage == Stage::Contents {
            wait_until(|| paused.load(Ordering::SeqCst) || cancel.is_cancelled());
            Ok(reply(EMPTY))
        } else {
            Ok(reply(r#"{"claims":[]}"#))
        }
    });
    let (mut d, mut admin) = admin_worker(&paths, Some(fake), None);
    let scope = project(&mut d, &mut admin, "project");
    permit(&mut d, &mut admin, &scope, true, false);
    d.call(
        &mut admin,
        "admin.config.init",
        json!({"configPatch":{"generationConcurrency":1}}),
    );
    let (commands, threads) = start(&mut d);
    next(&mut d, &commands);
    assert_eq!(calls.recv_timeout(WAIT).unwrap(), Stage::Contents);
    save(&d, &scope, "project during reflection");
    d.call(
        &mut admin,
        "admin.config.init",
        json!({"configPatch":{"waitHours":1}}),
    );
    resume.store(true, Ordering::SeqCst);
    next(&mut d, &commands); // Commit, then let the lane check extraction again.
    next(&mut d, &commands);
    assert_eq!(plan_pending(&d, &scope), 1);
    assert!(calls.try_recv().is_err());
    ready_now(&d);
    assert_eq!(calls.recv_timeout(WAIT).unwrap(), Stage::Plan);
    wait_until(|| plan_pending(&d, &scope) == 0);
    d.close_core();
    drop(threads);
}

#[test]
fn late_learning_authentication_failure_preserves_the_new_extraction_block() {
    let (_home, paths) = home();
    seed(&paths, true);
    let (sent, calls) = mpsc::channel();
    let resume = Arc::new(AtomicBool::new(false));
    let paused = resume.clone();
    let fake = generator(move |req, cancel| {
        sent.send(req.stage).unwrap();
        if req.stage == Stage::Contents {
            wait_until(|| paused.load(Ordering::SeqCst) || cancel.is_cancelled());
        }
        Err(ApiErrorKind::Authentication.into())
    });
    let (mut d, mut admin) = admin_worker(&paths, Some(fake), None);
    let mut system = cli(&mut d, "system-read");
    let scope = project(&mut d, &mut admin, "project");
    permit(&mut d, &mut admin, &scope, true, false);
    d.call(
        &mut admin,
        "admin.config.init",
        json!({"configPatch":{"generationConcurrency":1}}),
    );
    let (commands, threads) = start(&mut d);
    next(&mut d, &commands);
    assert_eq!(calls.recv_timeout(WAIT).unwrap(), Stage::Contents);
    save(&d, &scope, "project during reflection");
    d.call(
        &mut admin,
        "admin.config.init",
        json!({"configPatch":{"generationConcurrency":2}}),
    );
    assert_eq!(calls.recv_timeout(WAIT).unwrap(), Stage::Plan);
    wait_for_plan(&mut d, &mut system, &scope, |plan| {
        plan["blocked"]["code"] == "AUTHENTICATION_FAILED"
    });
    resume.store(true, Ordering::SeqCst);
    next(&mut d, &commands);
    assert_eq!(
        command(&mut d, "mira", "status")["reason"],
        "AUTHENTICATION_FAILED"
    );
    assert!(!d.waiting_for_learning());
    d.close_core();
    drop(threads);
}

#[test]
fn review_is_bound_to_the_model_and_retry_does_not_change_the_revision() {
    let (_home, paths) = home();
    let mut d = setup(&paths, None, None);
    create(&mut d, "mira");
    command(&mut d, "mira", "off");
    let mut admin = cli(&mut d, "global-admin");
    let preview = d.call(
        &mut admin,
        METHOD,
        json!({"personaId":"mira","action":"on","dryRun":true}),
    );
    assert_eq!(preview["enabled"], false);
    assert!(!d.config().unwrap().learns("mira"));
    configure(&mut d, &mut admin, true, false);
    d.expect_error("CONFLICT",&mut admin,METHOD,json!({
        "personaId":"mira","action":"on","dryRun":false,"expectedConfigRevision":preview["configRevision"]
    }));
    assert!(!d.config().unwrap().learns("mira"));
    let on = command(&mut d, "mira", "on");
    assert_eq!(on["model"], "gpt-6-luna");
    assert_eq!(
        on["configRevision"],
        command(&mut d, "mira", "retry")["configRevision"]
    );
}

#[test]
fn corrupt_pending_is_quarantined_before_learning_another_persona() {
    let (_home, paths) = home();
    seed(&paths, true);
    let mut d = setup(&paths, None, None);
    let other = create(&mut d, "nova");
    stage(&paths.home, &other, true);
    let pending = paths.root.join("capture/persona/pending");
    let file = fs::read_dir(&pending)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    fs::write(&file, b"private broken prompt").unwrap();
    let revision = d.config().unwrap().revision;
    let (grant, _) = d
        .acquire_learning(revision, Some(100_000), &Cancel::new())
        .unwrap();
    assert_eq!(grant.id, "mira");
    assert!(file.with_extension("invalid").exists());
    let logs = logged(&paths.root.join("logs"), "PERSONA_PENDING_INVALID");
    assert_eq!(logs.len(), 1);
    assert!(!logs[0].to_string().contains("private broken prompt"));
}

#[test]
fn remote_learning_waits_only_for_pairs_received_by_the_server() {
    use memnive_protocol::relay::{CaptureReply as Reply, CaptureRequest as Request};
    use std::time::Instant;
    let (_home, paths) = home();
    let mut d = setup(&paths, None, None);
    let _lease = serve(&mut d);
    let mut admin = cli(&mut d, "global-admin");
    configure(&mut d, &mut admin, true, false);
    let path = create(&mut d, "mira");
    pair(&d, &path, 1, 2);
    d.with_directory_persona(
        &path,
        |p, _| Ok(p.ensure_notes_scope(USER, &Cancel::new())?),
    )
    .unwrap()
    .unwrap();
    let (_signal, peer) = terminal_peer();
    let generation = d.persona_generation("mira").unwrap().to_string();
    let turn = "1".repeat(64);
    let request = Request::PersonaContext {
        persona_id: None,
        turn: turn.clone(),
        identity: "2".repeat(64),
        generation,
        query: "question".into(),
        budget_ms: 1250,
    };
    let Reply::PersonaContext { ticket, .. } = d
        .relay_capture(&peer, request, None, Instant::now())
        .unwrap()
    else {
        panic!("context")
    };
    assert_eq!(command(&mut d, "mira", "status")["state"], "pending");
    let db =
        rusqlite::Connection::open(paths.root.join("capture/persona-links.v1.sqlite")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER fail BEFORE INSERT ON committed BEGIN SELECT RAISE(FAIL,'blocked'); END;",
    )
    .unwrap();
    let occurred_at = Utc::now().timestamp_millis();
    let request = Request::PersonaPrompt {
        turn,
        ticket,
        text: "question".into(),
        occurred_at,
    };
    let answer = crate::capture::persona::Message {
        text: "answer".into(),
        occurred_at,
    };
    assert!(
        d.relay_capture(&peer, request, Some(answer), Instant::now())
            .is_err()
    );
    assert_eq!(command(&mut d, "mira", "status")["reason"], "SAVE_PENDING");
    db.execute_batch("DROP TRIGGER fail").unwrap();
    d.drain_personas();
    let status = command(&mut d, "mira", "status");
    assert_eq!(status["pendingTraces"], 2);
    assert_eq!(status["reason"], "WAIT_HOURS");
}

#[test]
fn busy_commit_reuses_the_generated_attempt_and_records_usage_once() {
    let (_home, paths) = home();
    seed(&paths, true);
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let mut d = setup(
        &paths,
        Some(generator(move |_, _| {
            count.fetch_add(1, Ordering::SeqCst);
            Ok(reply(EMPTY))
        })),
        None,
    );
    let (commands, threads) = start(&mut d);
    next(&mut d, &commands);
    let Command::Learning(cancel, commit) = commands.recv_timeout(WAIT).unwrap() else {
        panic!("expected learning commit");
    };
    drop(commands);
    drop(threads);
    let db = rusqlite::Connection::open(paths.root.join("personas/mira/persona.db")).unwrap();
    let usage = || {
        db.query_row("SELECT count(*) FROM llm_usage", [], |r| r.get::<_, i64>(0))
            .unwrap()
    };
    db.execute_batch("BEGIN IMMEDIATE").unwrap();
    commit.execute(&mut d, &cancel);
    assert!(d.has_active_learning());
    assert_eq!(usage(), 0);
    db.execute_batch("ROLLBACK").unwrap();
    if let Some(delay) = d.retry_learning() {
        thread::sleep(delay);
        assert!(d.retry_learning().is_none());
    }
    assert!(!d.has_active_learning());
    assert_eq!(command(&mut d, "mira", "status")["pendingTraces"], 0);
    assert_eq!(usage(), 1);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn constraint_failure_discards_attempt_and_releases_lease() {
    let (_home, paths) = home();
    seed(&paths, true);
    let mut d = setup(&paths, Some(generator(|_, _| Ok(reply(EMPTY)))), None);
    let (commands, threads) = start(&mut d);
    next(&mut d, &commands);
    let db = rusqlite::Connection::open(paths.root.join("personas/mira/persona.db")).unwrap();
    db.execute_batch("CREATE TRIGGER fail_call BEFORE INSERT ON llm_usage BEGIN SELECT RAISE(ABORT, 'rejected'); END;").unwrap();
    next(&mut d, &commands);
    drop(commands);
    drop(threads);
    assert!(!d.has_active_learning());
    assert!(d.retry_learning().is_none());
    assert_eq!(
        db.query_row("SELECT count(*) FROM learning_lease", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[test]
fn expired_learning_releases_the_lease_without_applying_the_reply() {
    let (_home, paths) = home();
    seed(&paths, true);
    let mut d = setup(&paths, Some(generator(|_, _| Ok(reply(EMPTY)))), None);
    let (commands, threads) = start(&mut d);
    next(&mut d, &commands);
    d.expire_learning();
    next(&mut d, &commands);
    drop(threads);
    assert!(d.work.lock().learning_grant.is_none());
    assert_eq!(learning_counts(&paths), (0, 0));
    assert_eq!(command(&mut d, "mira", "status")["pendingTraces"], 1);
}

fn learning_counts(paths: &PlatformPaths) -> (i64, i64) {
    let db = rusqlite::Connection::open(paths.root.join("personas/mira/persona.db")).unwrap();
    db.query_row(
        "SELECT (SELECT count(*) FROM learning_lease), (SELECT count(*) FROM llm_usage)",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .unwrap()
}

#[test]
fn forgetting_io_and_urgent_holds_retry_the_same_learning_attempt() {
    for urgent in [false, true] {
        let (_home, paths) = home();
        seed(&paths, true);
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let mut d = setup(
            &paths,
            Some(generator(move |_, _| {
                count.fetch_add(1, Ordering::SeqCst);
                Ok(reply(EMPTY))
            })),
            None,
        );
        let (commands, threads) = start(&mut d);
        next(&mut d, &commands);
        let Command::Learning(cancel, commit) = commands.recv_timeout(WAIT).unwrap() else {
            panic!("expected learning commit");
        };
        drop(threads);
        let obstruction = if urgent {
            paths.root.join("capture/forget-urgent/unresolved.invalid")
        } else {
            let dir = paths.root.join("capture/persona/forgetting");
            if dir.is_dir() {
                fs::remove_dir(&dir).unwrap();
            }
            dir
        };
        config::write_secure(&obstruction, b"obstruction").unwrap();
        assert_eq!(d.resume_forgetting(Some("mira")).is_err(), !urgent);
        commit.execute(&mut d, &cancel);
        assert_eq!(learning_counts(&paths), (1, 0));
        fs::remove_file(obstruction).unwrap();
        if let Some(delay) = d.retry_learning() {
            thread::sleep(delay);
            assert!(d.retry_learning().is_none());
        }
        assert_eq!(learning_counts(&paths), (0, 1));
        assert_eq!(command(&mut d, "mira", "status")["pendingTraces"], 0);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn shutdown_aborts_a_deferred_learning_lease() {
    let (_home, paths) = home();
    seed(&paths, true);
    let mut d = setup(&paths, Some(generator(|_, _| Ok(reply(EMPTY)))), None);
    let (commands, threads) = start(&mut d);
    next(&mut d, &commands);
    let Command::Learning(cancel, commit) = commands.recv_timeout(WAIT).unwrap() else {
        panic!("expected learning commit");
    };
    let hold = paths.root.join("capture/forget-urgent/unresolved.invalid");
    config::write_secure(&hold, b"hold").unwrap();
    commit.execute(&mut d, &cancel);
    assert!(d.retry_learning().is_some());
    assert_eq!(learning_counts(&paths), (1, 0));
    runtime::finish_work(&mut d, &commands, threads);
    assert_eq!(learning_counts(&paths), (0, 0));
}

#[test]
fn persona_access_keeps_notes_available_after_delivery_failure() {
    let (_home, paths) = home();
    seed(&paths, true);
    let d = setup(&paths, None, None);
    let path = paths.home.join("mira");
    stage(&paths.home, &path, true);
    fs::create_dir(paths.root.join("capture/persona-links.v1.sqlite")).unwrap();
    let mut connection = Connection::default();
    connection.persona_mcp = true;
    connection.project_path = Some(path.to_str().unwrap().into());
    let access = d.persona_access(&connection).unwrap().unwrap();
    let logs = crate::worker_logs::read(&paths.root.join("logs"), &json!({})).unwrap();
    assert!(
        logs["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["code"] == "PERSONA_DELIVERY_FAILED")
    );
    let note = |body: String| access.remember(&d, &json!({"body":body}), &connection);
    assert!(note("😀".repeat(512)).is_ok());
    assert_eq!(
        note(format!("{}a", "😀".repeat(512))).unwrap_err().code,
        "INVALID_ARGUMENT"
    );
    assert!(
        Capture::for_home(&paths.home)
            .unwrap()
            .persona_keys()
            .unwrap()
            .next()
            .is_some()
    );
}

#[test]
fn persona_settings_reject_stale_revision_before_opening_persona() {
    let (_home, paths) = home();
    let mut d = setup(&paths, None, None);
    let revision = d.config().unwrap().revision;
    let input = json!({"personaId":"missing","action":"on","dryRun":false,"expectedConfigRevision":revision+1});
    for result in [
        d.select_persona(&input),
        d.persona_learning(&input),
        d.persona_embedding(&input),
        d.persona_work_boundary(&input),
    ] {
        assert_eq!(result.unwrap_err().code, "CONFLICT");
    }
    assert_eq!(d.config().unwrap().revision, revision);
}

#[test]
fn persona_usage_intervals_rejects_pending_archival_before_listing() {
    let (_home, paths) = home();
    let (mut d, mut admin) = admin_worker(&paths, None, None);
    fs::create_dir_all(paths.discard_stage()).unwrap();
    let bounds = json!(["1970-01-01T00:00:00Z", "1970-01-01T00:00:01Z"]);
    for input in [
        json!({"bounds":bounds}),
        json!({"bounds":bounds,"personaId":"mira"}),
    ] {
        d.expect_error(
            "CONFLICT",
            &mut admin,
            "admin.persona.usage.intervals",
            input,
        );
    }
}

#[test]
fn persona_usage_intervals_propagates_an_explicit_database_error() {
    let (_home, paths) = home();
    let (mut d, mut admin) = admin_worker(&paths, None, None);
    create_persona(&mut d, &mut admin, "broken");
    fs::write(
        paths.root.join("personas/broken/persona.db"),
        b"invalid SQLite",
    )
    .unwrap();
    d.expect_error(
        "INTERNAL",
        &mut admin,
        "admin.persona.usage.intervals",
        json!({"personaId":"broken","bounds":["1970-01-01T00:00:00Z","1970-01-01T00:00:01Z"]}),
    );
}

#[test]
fn dashboard_persona_inventory_rejects_a_missing_shared_scope() {
    let (_home, paths) = home();
    let (mut d, mut admin) = admin_worker(&paths, None, None);
    create_persona(&mut d, &mut admin, "mira");
    let notes = d.initialize_persona("mira").unwrap();
    let mut dashboard = dashboard_session(&mut d, "system-read", None);
    let method = "admin.persona.inventory";
    let inventory = |d: &mut CoreDispatcher<'_>, dashboard: &mut Session| {
        let envelope = json!({"schemaVersion":1,"operation":method,"input":{}});
        returned(
            method,
            &d.send(dashboard, DASHBOARD_ADMIN, envelope)["result"],
        )
    };
    assert_eq!(
        inventory(&mut d, &mut dashboard)["personas"][0]["available"],
        true
    );
    d.core()
        .unwrap()
        .delete_scope(ScopeId::from_bytes(*notes.as_bytes()), &Cancel::new())
        .unwrap();
    let result = inventory(&mut d, &mut dashboard);
    assert_eq!(result["personas"][0]["available"], false);
    assert_eq!(result["personas"][0]["seedName"], Value::Null);
    assert_eq!(result, d.call(&mut admin, method, json!({})));
}

#[test]
fn persona_usage_reads_history_with_learning_off_and_isolates_damaged_databases() {
    let (_home, paths) = home();
    let (mut d, mut admin) = admin_worker(&paths, None, None);
    for id in ["mira", "broken", "pending"] {
        create_persona(&mut d, &mut admin, id);
    }
    let root = paths.root.join("personas");
    let db = rusqlite::Connection::open(root.join("mira/persona.db")).unwrap();
    db.execute_batch(
        "INSERT INTO llm_usage(call_id, stage, provider_id, model_id, started_at, duration_ms,
             result, outcome, input_tokens, output_tokens, cached_input_tokens, reasoning_output_tokens, batch)
         VALUES (randomblob(16),'reflection','p','m',1000,42,'completed','applied',10,5,3,2,0),
                (randomblob(16),'consolidation','p','m',2000,42,'completed','applied',10,5,3,2,1);"
    ).unwrap();
    let version = || {
        db.query_row("PRAGMA data_version", [], |row| row.get::<_, i64>(0))
            .unwrap()
    };
    let before = version();
    fs::remove_file(
        root.join("pending")
            .join(crate::platform::persona::CREATION_FILE),
    )
    .unwrap();
    fs::write(root.join("broken/persona.db"), b"invalid SQLite").unwrap();
    let bounds = json!([
        "1970-01-01T00:00:01Z",
        "1970-01-01T09:00:02+09:00",
        "1970-01-01T00:00:03Z"
    ]);
    let show = "admin.persona.usage.show";
    let intervals = "admin.persona.usage.intervals";
    let row = json!({"stage":"reflection","modelId":"m","completed":true,"calls":1,
        "durationMs":42,"inputTokens":10,"outputTokens":5,"cachedInputTokens":3,"reasoningOutputTokens":2});
    assert_eq!(
        d.call(
            &mut admin,
            show,
            json!({"personaId":"mira","period":{"from":bounds[0],"to":bounds[1]}})
        ),
        json!({"items":[row]})
    );
    let mut dashboard = dashboard_session(&mut d, "system-read", None);
    let mut read = |operation: &str, input: Value| {
        let envelope = json!({"schemaVersion":1,"operation":operation,"input":input});
        returned(
            operation,
            &d.send(&mut dashboard, DASHBOARD_ADMIN, envelope)["result"],
        )
    };
    let inventory = read("admin.persona.inventory", json!({}));
    assert_eq!(inventory["personas"][1]["seedName"], "mira");
    assert_eq!(inventory["personas"][1]["learningEnabled"], false);
    let all = read(intervals, json!({"bounds":bounds}));
    assert!(logged(&paths.root.join("logs"), "INTERNAL").iter().any(|entry|
        entry["message"] == "admin.persona.usage.intervals: Persona SDK: database"));
    let mut first = row;
    first["personaId"] = json!("mira");
    first["interval"] = json!(0);
    first["batch"] = json!(false);
    let mut second = first.clone();
    second["stage"] = json!("consolidation");
    second["interval"] = json!(1);
    second["batch"] = json!(true);
    assert_eq!(
        all,
        json!({"items":[first,second],"unavailablePersonaIds":["broken"]})
    );
    assert_eq!(
        read(intervals, json!({"bounds":bounds,"personaId":"mira"})),
        json!({"items":[first,second],"unavailablePersonaIds":[]})
    );
    assert_eq!(
        read("admin.usage.intervals", json!({"bounds":bounds})),
        json!({"items":[]})
    );
    assert_eq!(version(), before);
    for id in ["pending", "missing"] {
        d.expect_error("NOT_FOUND", &mut admin, show, json!({"personaId":id}));
        d.expect_error(
            "NOT_FOUND",
            &mut admin,
            intervals,
            json!({"personaId":id,"bounds":bounds}),
        );
    }
    assert!(!root.join("missing").exists());
    d.expect_error(
        "INVALID_ARGUMENT",
        &mut admin,
        show,
        json!({"personaId":"mira","period":{"from":bounds[1],"to":bounds[0]}}),
    );
    d.expect_error(
        "INVALID_ARGUMENT",
        &mut admin,
        intervals,
        json!({"bounds":[bounds[0],bounds[0]]}),
    );
}

#[test]
fn dashboard_persona_reads_and_inspection_propagate_forgetting_failure() {
    let (_home, paths) = home();
    let (mut d, mut admin) = admin_worker(&paths, None, None);
    create_persona(&mut d, &mut admin, "mira");
    let mut dashboard = dashboard_session(&mut d, "global-admin", None);
    let dir = paths.root.join("capture/persona/forgetting");
    if dir.is_dir() {
        fs::remove_dir(&dir).unwrap();
    }
    config::write_secure(&dir, b"obstruction").unwrap();
    let error = d.resume_forgetting(Some("mira")).unwrap_err();
    for (method, input) in [
        ("admin.persona.conversations", json!({"personaId":"mira"})),
        (
            "admin.persona.memory",
            json!({"personaId":"mira","inputId":Uuid::new_v4()}),
        ),
        ("admin.persona.inspect", json!({"personaId":"mira"})),
    ] {
        d.expect_error(
            &error.code,
            &mut dashboard,
            DASHBOARD_ADMIN,
            json!({"schemaVersion":1,"operation":method,"input":input}),
        );
    }
}

#[test]
fn dashboard_persona_reads_are_local_and_bound_to_the_requested_persona() {
    let (_home, paths) = home();
    let (mut d, mut admin) = admin_worker(
        &paths,
        Some(generator(|_, _| {
            Ok(reply(
                r#"{"beliefs":[{"statement":"Tea.","replaces":null,"evidence":[{"message":"m1","stance":"support"}]}],"links":[],"archive":[],"values":[]}"#,
            ))
        })),
        None,
    );
    configure(&mut d, &mut admin, true, false);
    let path = create(&mut d, "mira");
    let utterance = pair(&d, &path, 1, 2);
    let (commands, threads) = start(&mut d);
    next(&mut d, &commands);
    next(&mut d, &commands);
    drop(commands);
    drop(threads);
    d.with_directory_persona(&path, |p, _| {
        p.record_note(USER, "private note", 3, &Cancel::new())?;
        Ok(())
    })
    .unwrap()
    .unwrap();
    create_persona(&mut d, &mut admin, "yuki");
    let mut dashboard = dashboard_session(&mut d, "global-admin", None);
    let mut reader = dashboard_session(&mut d, "system-read", None);
    let mut mcp = scoped(&mut d, json!(MemoryAccess::default()));
    let (mut hook, _) = hello(
        &mut d,
        json!({"protocolVersion":1,"connectionKind":"scoped","client":{"kind":"hook"},
            "projectPath":path,"externalSessionId":"session","memoryAccess":MemoryAccess::default()}),
    );
    let mut requests = vec![];
    for (method, extra) in [
        ("admin.persona.seed", json!({})),
        ("admin.persona.conversations", json!({})),
        ("admin.persona.memories", json!({"kind":"notes"})),
        (
            "admin.persona.memory",
            json!({"inputId":utterance.to_string()}),
        ),
        ("admin.persona.state", json!({})),
        ("admin.persona.evidence", json!({"beliefId":1.0})),
        ("admin.persona.history", json!({})),
        ("admin.persona.inspect", json!({"query":"Tea"})),
        (
            "admin.persona.embedding",
            json!({"action":"on","dryRun":true}),
        ),
        (METHOD, json!({"action":"off","dryRun":true})),
    ] {
        for id in ["mira", "yuki"] {
            let mut input = extra.clone();
            input["personaId"] = json!(id);
            d.expect_error("SCOPE_DENIED", &mut mcp, method, input.clone());
            d.expect_error("SCOPE_DENIED", &mut hook, method, input.clone());
            let request = json!({"schemaVersion":1,"operation":method,"input":input});
            d.expect_error(
                "SCOPE_DENIED",
                &mut reader,
                DASHBOARD_ADMIN,
                request.clone(),
            );
            requests.push(request.clone());
            let result = returned(
                method,
                &d.send(&mut dashboard, DASHBOARD_ADMIN, request)["result"],
            );
            assert_eq!(result["personaId"], id);
            if id == "yuki" {
                assert!(!result.to_string().contains("private"));
                assert!(!result.to_string().contains("Tea."));
                continue;
            }
            match method {
                "admin.persona.seed" => assert_eq!(result["seed"]["name"], id),
                "admin.persona.conversations" => {
                    let reply = &result["conversations"][0]["turns"][0]["reply"];
                    assert_eq!(reply["text"], "private reply");
                    assert_eq!(reply["truncated"], false);
                    assert_eq!(reply["contextSupplied"], true);
                }
                "admin.persona.memory" => assert_eq!(result["item"]["text"], "private utterance"),
                "admin.persona.memories" => assert_eq!(result["items"][0]["text"], "private note"),
                "admin.persona.state" => assert_eq!(result["beliefs"][0]["statement"], "Tea."),
                "admin.persona.evidence" => {
                    assert_eq!(result["items"][0]["utterance"]["text"], "private utterance");
                    assert_eq!(result["items"][0]["links"][0]["stance"], "support");
                    assert_eq!(result["items"][0]["reply"]["contextSupplied"], true);
                    assert_eq!(result["nextCursor"], Value::Null);
                }
                "admin.persona.history" => {
                    assert_eq!(result["events"][0]["changes"][0]["beliefId"], 1);
                    let next = json!({"schemaVersion":1,"operation":method,"input":{"personaId":id,"cursor":1.0}});
                    let page = returned(
                        method,
                        &d.send(&mut dashboard, DASHBOARD_ADMIN, next)["result"],
                    );
                    assert_eq!(page["events"], json!([]));
                }
                "admin.persona.inspect" => {
                    assert!(result["text"].as_str().unwrap().contains("private note"));
                }
                "admin.persona.embedding" => assert_eq!(result["enabled"], false),
                METHOD => assert_eq!(result["enabled"], true),
                _ => unreachable!(),
            }
        }
    }
    let revision = d.config().unwrap().revision;
    let change = json!({"schemaVersion":1,"operation":METHOD,"expectedConfigRevision":revision,
        "input":{"personaId":"mira","action":"off","dryRun":false,"expectedConfigRevision":revision}});
    let mut retry = change.clone();
    retry["input"]["action"] = json!("retry");
    d.expect_error("SCOPE_DENIED", &mut dashboard, DASHBOARD_ADMIN, retry);
    let result = returned(
        METHOD,
        &d.send(&mut dashboard, DASHBOARD_ADMIN, change.clone())["result"],
    );
    assert_eq!(result["enabled"], false);
    d.expect_error("CONFLICT", &mut dashboard, DASHBOARD_ADMIN, change);
    crate::WorkerSettings::replace(&paths, Some(&terminal_settings())).unwrap();
    for request in requests {
        d.expect_error("SCOPE_DENIED", &mut dashboard, DASHBOARD_ADMIN, request);
    }
}

#[test]
fn dashboard_persona_pages_bound_text_and_load_one_visible_original() {
    let (_home, paths) = home();
    let first = AtomicBool::new(true);
    let (mut d, mut admin) = admin_worker(
        &paths,
        Some(generator(move |_, _| {
            let proposal = if first.swap(false, Ordering::SeqCst) {
                let evidence: Vec<_> = (1..=20)
                    .map(|n| json!({"message":format!("m{n}"),"stance":"support"}))
                    .collect();
                json!({"beliefs":[{"statement":"Tea.","replaces":null,"evidence":evidence}],"links":[],"archive":[],"values":[]})
            } else {
                json!({"beliefs":[],"links":[{"belief":"b1","message":"m1","stance":"support"}],"archive":[],"values":[]})
            };
            Ok(reply(&proposal.to_string()))
        })),
        None,
    );
    configure(&mut d, &mut admin, true, false);
    let path = create(&mut d, "mira");
    let text = format!("Log\n\n{}", "星".repeat(7000));
    let cancel = Cancel::new();
    d.with_directory_persona(&path, |p, _| {
        for n in 1..=21 {
            let body = if n == 21 { text.as_str() } else { "short" };
            p.commit_turn(
                USER,
                "session",
                TurnMessage {
                    text: body,
                    occurred_at: n * 2,
                    dedupe_key: Some(&format!("u{n}")),
                },
                TurnMessage {
                    text: body,
                    occurred_at: n * 2 + 1,
                    dedupe_key: Some(&format!("r{n}")),
                },
                ContextDelivery::NotSupplied,
                &cancel,
            )?;
        }
        p.record_note(USER, &text, 50, &cancel)?;
        p.record_background(
            &psynive_core::BeliefScope::Global,
            &text,
            None,
            None,
            &cancel,
        )?;
        Ok(())
    })
    .unwrap()
    .unwrap();
    let (commands, threads) = start(&mut d);
    for _ in 0..2 {
        next(&mut d, &commands);
        next(&mut d, &commands);
    }
    drop(commands);
    drop(threads);
    let mut dashboard = dashboard_session(&mut d, "global-admin", None);
    let mut read = |method: &str, mut input: Value| {
        input["personaId"] = json!("mira");
        let request = json!({"schemaVersion":1,"operation":method,"input":input});
        returned(
            method,
            &d.send(&mut dashboard, DASHBOARD_ADMIN, request)["result"],
        )
    };
    let conversations = read("admin.persona.conversations", json!({}));
    let turn = &conversations["conversations"][0]["turns"][0];
    assert_eq!(turn["reply"]["contextSupplied"], false);
    let notes = read("admin.persona.memories", json!({"kind":"notes"}));
    let background = read("admin.persona.memories", json!({"kind":"background"}));
    let page = read("admin.persona.evidence", json!({"beliefId":1}));
    assert_eq!(page["items"].as_array().unwrap().len(), 20);
    let cursor = page["nextCursor"].as_str().unwrap();
    let last = read(
        "admin.persona.evidence",
        json!({"beliefId":1,"cursor":cursor}),
    );
    assert_eq!(last["items"].as_array().unwrap().len(), 1);
    assert_eq!(last["nextCursor"], Value::Null);
    assert_eq!(last["items"][0]["reply"], turn["reply"]);
    assert_eq!(last["items"][0]["utterance"], turn["utterance"]);
    for preview in [
        &turn["utterance"],
        &turn["reply"],
        &notes["items"][0],
        &background["items"][0],
    ] {
        assert_eq!(preview["truncated"], true);
        let prefix = preview["text"].as_str().unwrap();
        // Keep the text after the blank line, stopping before the last partial 星.
        assert_eq!(prefix, &text[..16 * 1024 - 2]);
        let original = read(
            "admin.persona.memory",
            json!({"inputId":preview["inputId"]}),
        );
        assert_eq!(original["item"]["inputId"], preview["inputId"]);
        assert_eq!(original["item"]["text"], text);
    }
    let missing = read("admin.persona.memory", json!({"inputId":Uuid::new_v4()}));
    assert_eq!(missing, json!({"personaId":"mira","item":null}));
    let mut extra_field: Value = serde_json::from_str(cursor).unwrap();
    extra_field["unexpected"] = json!(true);
    for (belief, invalid) in [
        (2, cursor.to_owned()),
        (1, extra_field.to_string()),
        (1, format!("{cursor:1025}")),
    ] {
        d.expect_error("INVALID_ARGUMENT", &mut dashboard, DASHBOARD_ADMIN,
            json!({"schemaVersion":1,"operation":"admin.persona.evidence","input":{"personaId":"mira","beliefId":belief,"cursor":invalid}}));
    }
}

#[test]
fn persona_delete_refuses_active_learning_and_pending_forgetting() {
    let (_home, paths) = home();
    seed(&paths, true);
    let mut d = setup(&paths, None, None);
    let plan = d
        .delete_persona(&json!({"personaId":"mira","dryRun":true}))
        .unwrap();
    let request = json!({"personaId":"mira","dryRun":false,"expectedConfigRevision":plan["configRevision"],
        "expectedDeleteDigest":plan["deleteDigest"]});
    let (grant, lease) = d
        .acquire_learning(d.config().unwrap().revision, Some(100_000), &Cancel::new())
        .unwrap();
    assert_eq!(d.delete_persona(&request).unwrap_err().code, "CONFLICT");
    assert!(d.has_active_learning());
    d.abort_learning(&grant, lease);
    let invalid = paths
        .root
        .join("capture/persona/forgetting")
        .join(format!("{}.invalid", Uuid::new_v4()));
    config::write_secure(&invalid, b"private question").unwrap();
    let error = d.delete_persona(&request).unwrap_err();
    assert_eq!(error.code, "CONFLICT");
    assert!(!error.message.contains("private question"));
    assert!(paths.root.join("personas/mira/persona.db").is_file());
    assert!(!paths.incomplete_journal().exists());
}

#[path = "persona_belief_tests.rs"]
mod persona_belief;
#[path = "persona_fork_tests.rs"]
mod persona_fork;
