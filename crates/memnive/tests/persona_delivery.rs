const PERSONA_HOSTS: [Host; 3] = [Host::ClaudeCode, Host::Codex, Host::Agy];

fn host_stop(home: &Path, host: Host, turn: usize) -> Value {
    if host == Host::Agy {
        use std::io::Write;
        let mut transcript = std::fs::OpenOptions::new()
            .append(true)
            .open(home.join("transcript_full.jsonl"))
            .unwrap();
        writeln!(transcript, "{}", json!({"step_index":turn+1,"type":"PLANNER_RESPONSE","source":"USER_EXPLICIT","content":"answer"})).unwrap();
        return agy_input(home, "Stop");
    }
    let mut stop = stop_event(home);
    stop["turn_id"] = json!(format!("turn-{turn}"));
    stop["prompt_id"] = stop["turn_id"].clone();
    stop
}

#[tokio::test]
async fn persona_delivery_requires_the_first_response_to_flush() {
    for host in PERSONA_HOSTS {
        check_persona_delivery(host).await;
    }
}

struct FailedFlush;
impl io::Write for FailedFlush {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Err(io::ErrorKind::BrokenPipe.into())
    }
}

async fn check_persona_delivery(host: Host) {
    let (temp, worker, mut admin, _) = capture_home().await;
    let home = temp.path();
    let seed = json!({"name":"mira","profile":"Evening star","beliefs":[]});
    admin_call(
        &mut admin,
        "admin.persona.create",
        json!({"personaId":"mira","seedJson":seed.to_string(),"dryRun":false}),
    )
    .await;
    select_mira(&mut admin).await;

    for (turn, case) in ["flush", "supplied", "timeout", "empty", "failed"]
        .into_iter()
        .enumerate()
    {
        let prompt = host_prompt(home, host, turn);
        for retry in [false, true] {
            let response = capture_hook(
                home,
                host,
                home.to_str(),
                &prompt,
                async |_, _, _| Ok(None),
                unexpected_connect,
                async |_, hello, key| match (case, retry) {
                    ("timeout", false) => std::future::pending().await,
                    ("empty", false) => Some(json!({"context":" "})),
                    ("failed", false) | ("supplied", true) => None,
                    _ => {
                        let mut peer = worker.connect().await.unwrap();
                        admin_call(&mut peer, "system.hello", hello).await;
                        Some(admin_call(&mut peer, "persona.context", key).await)
                    }
                },
            )
            .await
            .unwrap();
            if case == "flush" && !retry {
                assert_eq!(
                    response.write_to(home, FailedFlush).unwrap_err().kind(),
                    io::ErrorKind::BrokenPipe
                );
            } else {
                let mut bytes = Vec::new();
                response.write_to(home, &mut bytes).unwrap();
                let json: Value = serde_json::from_slice(&bytes).unwrap();
                let text = if host == Host::Agy {
                    &json["injectSteps"][0]["systemMessage"]["systemMessage"]
                } else {
                    &json["hookSpecificOutput"]["additionalContext"]
                };
                let text = text.as_str().unwrap_or_default();
                let injected = (case == "supplied") != retry;
                assert_eq!(text.contains("Respond as mira."), injected);
                // The initial flush failed. A successful retry cannot confirm
                // the original attempt, so the next turn still needs the profile.
                assert_eq!(text.contains("Evening star"), injected && turn <= 1);
            }
        }
        let stop = host_stop(home, host, turn);
        capture_json(
            home,
            host,
            home.to_str(),
            &stop,
            async |_, _, _| Ok(None),
            async |_, hello| {
                let mut peer = worker.connect().await.unwrap();
                admin_call(&mut peer, "system.hello", hello).await;
                true
            },
        )
        .await
        .unwrap();
    }
    if host == Host::Agy {
        seal_agy_reply(home, &worker).await;
    }
    worker.shutdown().await.unwrap();
    let db = rusqlite::Connection::open(home.join(".memnive/personas/mira/persona.db")).unwrap();
    let delivered: Vec<bool> = db
        .prepare("SELECT context_supplied FROM shared_turn ORDER BY turn_id")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(delivered, [false, true, false, false, false]);
    let index =
        rusqlite::Connection::open(home.join(".memnive/capture/persona-links.v1.sqlite")).unwrap();
    let inputs: i64 = index
        .query_row("SELECT count(*) FROM originals", [], |row| row.get(0))
        .unwrap();
    assert_eq!(inputs, 0);
}

async fn seal_agy_reply(home: &Path, worker: &memnive::Worker) {
    let host = Host::Agy;
    // The next prompt seals the final staged Stop and wakes delivery
    // before the Worker handles the context request.
    capture_hook(
        home,
        host,
        home.to_str(),
        &host_prompt(home, host, 5),
        async |_, _, _| Ok(None),
        unexpected_connect,
        async |_, hello, key| {
            assert_eq!(
                hello["client"]["adapterId"],
                memnive::capture::persona::WAKE_ADAPTER
            );
            let mut peer = worker.connect().await.unwrap();
            admin_call(&mut peer, "system.hello", hello).await;
            Some(admin_call(&mut peer, "persona.context", key).await)
        },
    )
    .await
    .unwrap();
    // Close the extra prompt without adding a second reply.
    let stop = agy_input(home, "Stop");
    let event = hook::capture_event(host, &stop).unwrap().unwrap();
    Store::for_home(home).unwrap().stage_persona(&event).unwrap();
}

#[tokio::test]
async fn codex_persona_requires_a_direct_transcript_at_prompt_and_stop() {
    let (temp, worker, _admin) = persona_home().await;
    let home = temp.path();
    let transcript = home.join("transcript.jsonl");
    let direct = std::fs::read(&transcript).unwrap();
    let delegated =
        br#"{"type":"session_meta","payload":{"source":"cli","originator":"Claude Code"}}"#;
    let pending = home.join(".memnive/capture/persona/pending");
    let hook = async |event: Value| {
        capture_hook(
            home,
            Host::Codex,
            None,
            &event,
            async |_, _, _| Ok(None),
            unexpected_connect,
            async |_, _, _| Some(json!({"context":"context"})),
        )
        .await
        .unwrap()
        .output
    };
    for bytes in [&b"unknown"[..], delegated] {
        std::fs::write(&transcript, bytes).unwrap();
        assert_eq!(hook(user_prompt(home, 3)).await, json!({}));
        assert_eq!(hook(stop_event(home)).await, json!({}));
        assert!(!pending.exists());
    }
    std::fs::write(&transcript, direct).unwrap();
    assert_eq!(
        hook(user_prompt(home, 3)).await["hookSpecificOutput"]["additionalContext"],
        "context"
    );
    for bytes in [&b"unknown"[..], delegated] {
        std::fs::write(&transcript, bytes).unwrap();
        assert_eq!(hook(stop_event(home)).await, json!({}));
    }
    let path = std::fs::read_dir(&pending)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let signed: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert!(signed["payload"]["reply"].is_null());
    worker.shutdown().await.unwrap();
}

#[cfg(unix)]
#[test]
fn closed_stdout_cannot_confirm_persona_delivery() {
    const CHILD: &str = "MEMNIVE_TEST_CLOSED_HOOK_STDOUT";
    if std::env::var_os(CHILD).is_some() {
        // SAFETY: only this isolated test process owns its stdout descriptor.
        assert_eq!(unsafe { libc::close(libc::STDOUT_FILENO) }, 0);
        assert!(hook_stdout().is_none());
        return;
    }
    let result = std::process::Command::new(std::env::current_exe().unwrap())
        .arg("closed_stdout_cannot_confirm_persona_delivery")
        .env(CHILD, "1")
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
}

#[test]
fn null_stdout_cannot_confirm_persona_delivery() {
    const CHILD: &str = "MEMNIVE_TEST_NULL_HOOK_STDOUT";
    if std::env::var_os(CHILD).is_some() {
        assert!(hook_stdout().is_none());
        return;
    }
    let result = std::process::Command::new(std::env::current_exe().unwrap())
        .arg("null_stdout_cannot_confirm_persona_delivery")
        .env(CHILD, "1")
        .stdout(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
}

#[cfg(unix)]
include!("common/remote_policy.rs");

#[cfg(unix)]
#[test]
fn missing_stdout_closes_the_remote_attempt_immediately() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    cached_persona_policy(home, true);
    let store = Store::for_home(home).unwrap();
    let input = host_prompt(home, Host::ClaudeCode, 0);
    let event = hook::capture_event(Host::ClaudeCode, &input).unwrap().unwrap();
    let request = store.begin_remote_prompt(&event).unwrap().unwrap();
    let paths = memnive::platform::PlatformPaths::for_home(home).unwrap();
    let settings = memnive::WorkerSettings::read(&paths).unwrap().unwrap();
    let registration = settings.registration().unwrap();
    let pending = paths.root.join(format!("capture-{registration}/persona/pending/{}.json", request.key));
    assert!(pending.exists());
    let response = HookResponse {
        confirmation: Some(Confirmation::Remote(request, Uuid::new_v4())),
        ..Default::default()
    };
    finish_hook(home, response, None);
    assert!(!pending.exists());
}

#[cfg(unix)]
#[tokio::test]
async fn remote_hook_only_queues_flushed_context_without_a_second_hello() {
    let temp = tempfile::Builder::new()
        .prefix("mn-hooks-")
        .tempdir_in("/tmp")
        .unwrap();
    let home = temp.path();
    cached_persona_policy(home, true);
    let store = Store::for_home(home).unwrap();
    std::fs::write(
        home.join("transcript.jsonl"),
        r#"{"type":"session_meta","payload":{"source":"cli","originator":"codex-tui"}}"#,
    )
    .unwrap();

    for host in [Host::ClaudeCode, Host::Codex, Host::Agy, Host::Gemini] {
        for (turn, case) in [
            "empty",
            "flush",
            "failed",
            "missing-ticket",
            "timeout",
            "ok",
        ]
        .into_iter()
        .enumerate()
        {
            let before = store.pending().unwrap().captures;
            let event = |stop| {
                if host == Host::Gemini {
                    json!({"session_id":"gemini","cwd":home,"prompt":"hello","prompt_response":"answer",
                "hook_event_name":if stop {"AfterAgent"} else {"BeforeAgent"}})
                } else if stop {
                    host_stop(home, host, turn)
                } else {
                    host_prompt(home, host, turn)
                }
            };
            let mut queried = false;
            let response = capture_hook(home,host,home.to_str(),&event(false),
                async |_,_,_| Ok(None),unexpected_connect,
                async |_,_,input| {
                    queried = true;
                    assert_eq!(input["remote"]["query"], "hello");
                    match case {
                        "timeout" => std::future::pending().await,
                        "failed" => None,
                        "missing-ticket" => Some(json!({"context":"server"})),
                        _ => Some(json!({"context":if case=="empty" {" "} else {"server"},"ticket":Uuid::new_v4()}))
                    }
                }).await.unwrap();
            assert!(queried, "{host:?} {case}");
            assert_eq!(
                response.output.to_string().contains("server"),
                matches!(case, "ok" | "flush")
            );
            if case == "flush" {
                assert!(response.write_to(home, FailedFlush).is_err());
            } else {
                response.write_to(home, io::sink()).unwrap();
            }
            capture_hook(
                home,
                host,
                home.to_str(),
                &event(true),
                async |_, _, _| Ok(None),
                async |_, _| true,
                async |_, _, _| panic!("Stop queried context"),
            )
            .await
            .unwrap();
            assert_eq!(
                store.pending().unwrap().captures,
                before + u64::from(case == "ok"),
                "{host:?} {case}"
            );
        }
    }
}
