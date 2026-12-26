use super::*;
use crate::worker::work::{Capability, Lane};
use memnive_core::{ConversationExtraction, FindInput, FindTargets, RecordKind};

const NAMES: [&str; 6] = ["Alpha", "Bravo", "Charlie", "Delta", "Echo", "Foxtrot"];

fn name_in(request: &LlmRequest) -> &'static str {
    NAMES
        .into_iter()
        .find(|name| request.input.contains(name))
        .expect("conversation in request")
}

fn extraction_reply(request: &LlmRequest) -> Reply {
    let name = name_in(request);
    let response = match request.stage {
        Stage::Plan => plan_reply(name),
        Stage::Contents => json!({
            "topics":[{"id":"d1","title":name,"category":"semantic","claimIds":["c1"]}],
            "entities":[{"id":"e1","name":name,"description":null,"claimIds":["c1"],"targetClaimIds":["c1"]}]
        })
        .to_string(),
        Stage::Entity => panic!("unexpected entity call for {name}"),
    };
    reply(&response)
}

/// A Worker whose generation threads may extract `conversations` at once.
fn extraction_worker<'a>(
    paths: &'a PlatformPaths,
    fake: Arc<dyn Generator>,
    concurrency: usize,
    conversations: &[&str],
) -> (CoreDispatcher<'a>, String) {
    let mut dispatcher = setup(paths, Some(fake), None);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let scope = project(&mut dispatcher, &mut admin, "work");
    configure(&mut dispatcher, &mut admin, true, false);
    permit(&mut dispatcher, &mut admin, &scope, true, false);
    ready_now(&dispatcher);
    let mut config = dispatcher.config().unwrap();
    config.generation_concurrency = Some(concurrency);
    config.revision += 1;
    config::save(&paths.root.join("config.json"), &config).unwrap();
    for name in conversations {
        save(&dispatcher, &scope, name);
        // Later conversations are newer, and the core leases the oldest first.
        thread::sleep(Duration::from_millis(2));
    }
    (dispatcher, scope)
}

fn all_extracted(dispatcher: &CoreDispatcher<'_>, scope: &str, count: usize) -> bool {
    let conversations = dispatcher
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
        .conversations;
    conversations.len() == count
        && conversations
            .iter()
            .all(|conversation| conversation.extraction == ConversationExtraction::Done)
}

/// The record kinds found for each conversation's word, and the calls per stage.
type Extracted = (Vec<Vec<RecordKind>>, Vec<(&'static str, u64)>);

fn extracted(dispatcher: &CoreDispatcher<'_>, scope: &str) -> Extracted {
    let core = dispatcher.core().unwrap();
    let cancel = Cancel::new();
    let records = NAMES
        .map(|name| {
            let input = FindInput {
                scope_ids: vec![scope.parse().unwrap()],
                words: Some(name.to_owned()),
                targets: FindTargets {
                    memory: true,
                    claim: true,
                    topic: true,
                    entity: true,
                },
                ..Default::default()
            };
            let page = core.find(&input, &cancel).unwrap();
            let mut kinds: Vec<_> = page.hits.iter().map(|hit| hit.record.kind()).collect();
            kinds.sort_unstable();
            kinds
        })
        .to_vec();
    let mut calls: Vec<_> = core
        .llm_usage(scope.parse().unwrap(), Period::default(), &cancel)
        .unwrap()
        .iter()
        .map(|usage| (usage.stage.as_str(), usage.calls))
        .collect();
    calls.sort_unstable();
    (records, calls)
}

/// Extracts every conversation and returns the result with the most calls
/// that ran at the same time.
fn extract_with(concurrency: usize) -> (Extracted, usize) {
    let (_home, paths) = home();
    let running = Arc::new(AtomicUsize::new(0));
    let most = Arc::new(AtomicUsize::new(0));
    let (calls, peak) = (running.clone(), most.clone());
    let fake = generator(move |request, _| {
        peak.fetch_max(calls.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
        // Each thread holds its first call until every thread has one, so
        // the threads must call at the same time to finish.
        wait_until(|| peak.load(Ordering::SeqCst) >= concurrency);
        calls.fetch_sub(1, Ordering::SeqCst);
        Ok(extraction_reply(request))
    });
    let (dispatcher, scope) = extraction_worker(&paths, fake, concurrency, &NAMES);
    let _threads = dispatcher.start_work().unwrap();
    wait_until(|| all_extracted(&dispatcher, &scope, NAMES.len()));
    (extracted(&dispatcher, &scope), most.load(Ordering::SeqCst))
}

#[test]
fn parallel_generation_builds_the_same_knowledge_as_one_thread() {
    let (serial, one) = extract_with(1);
    let (parallel, four) = extract_with(4);
    assert_eq!((one, four), (1, 4));
    let mut published = vec![
        RecordKind::Memory,
        RecordKind::Claim,
        RecordKind::Topic,
        RecordKind::Entity,
    ];
    published.sort_unstable();
    assert_eq!(serial.0, vec![published; NAMES.len()]);
    // Every conversation's plan and contents ran once, whatever the concurrency.
    assert_eq!(serial.1, [("contents", 6), ("plan", 6)]);
    assert_eq!(parallel, serial);
}

#[test]
fn rate_limit_wait_is_shared_by_every_generation_thread() {
    let (_home, paths) = home();
    // Charlie is the oldest, so after its invalid reply the core leases it
    // again and asks the Worker to admit the retry during the wait.
    let conversations = &["Charlie", "Alpha", "Bravo"];
    let waiting = Arc::new(AtomicBool::new(false));
    let held = Arc::new(AtomicUsize::new(0));
    let returned = Arc::new(AtomicUsize::new(0));
    let starts = Arc::new(Mutex::new(Vec::new()));
    let (wait_seen, calls, first_returned, call_starts) = (
        waiting.clone(),
        held.clone(),
        returned.clone(),
        starts.clone(),
    );
    let fake = generator(move |request, _| {
        let name = name_in(request);
        let first = {
            let mut starts = call_starts.lock().unwrap();
            starts.push(Instant::now());
            starts.len() <= 3
        };
        if !first {
            return Ok(extraction_reply(request));
        }
        // All three plan calls are running when the first one is rate limited.
        calls.fetch_add(1, Ordering::SeqCst);
        wait_until(|| calls.load(Ordering::SeqCst) == 3);
        if name != "Alpha" {
            wait_until(|| wait_seen.load(Ordering::SeqCst));
        }
        first_returned.fetch_add(1, Ordering::SeqCst);
        match name {
            "Alpha" | "Bravo" => Err(ApiErrorKind::HttpStatus(429).into()),
            _ => Ok(reply("{}")),
        }
    });
    let (dispatcher, scope) = extraction_worker(&paths, fake, 3, conversations);
    let config = dispatcher.config().unwrap();
    let provider = dispatcher
        .work
        .selected(Capability::Generation, &config)
        .unwrap();
    let window = || dispatcher.work.lock().retry_window(&provider);
    let _threads = dispatcher.start_work().unwrap();

    wait_until(|| window().is_some());
    let (started, until) = window().unwrap();
    assert_eq!(until - started, Duration::from_secs(1));
    waiting.store(true, Ordering::SeqCst);
    // Bravo fails and Charlie gets an invalid reply after the wait started.
    // Both calls were already running, so the wait neither grows nor ends.
    wait_until(|| {
        returned.load(Ordering::SeqCst) == 3 && dispatcher.work.lock().running.is_empty()
    });
    assert_eq!(window(), Some((started, until)));
    assert!(Instant::now() < until, "the test outlived the wait");

    wait_until(|| all_extracted(&dispatcher, &scope, conversations.len()));
    let starts = starts.lock().unwrap();
    // Each plan runs again, then each conversation publishes.
    assert_eq!(starts.len(), 3 + 3 + 3);
    assert!(
        starts[3..].iter().all(|&start| start >= until),
        "a thread called the Provider during the wait"
    );
}

#[test]
fn cancel_stops_every_generation_thread() {
    let (_home, paths) = home();
    let entered = Arc::new(AtomicUsize::new(0));
    let cancelled = Arc::new(AtomicUsize::new(0));
    let (calls, stops) = (entered.clone(), cancelled.clone());
    let fake = generator(move |_, cancel| {
        calls.fetch_add(1, Ordering::SeqCst);
        wait_until(|| cancel.is_cancelled());
        stops.fetch_add(1, Ordering::SeqCst);
        Err(ApiErrorKind::Cancelled.into())
    });
    let conversations = &NAMES[..4];
    let (dispatcher, scope) = extraction_worker(&paths, fake, 4, conversations);
    let _threads = dispatcher.start_work().unwrap();
    wait_until(|| entered.load(Ordering::SeqCst) == 4);

    let jobs = dispatcher.jobs.clone();
    let (paused, done) = mpsc::channel();
    thread::spawn(move || {
        jobs.pause();
        paused.send(()).unwrap();
    });
    // Pausing returns only after every thread has handed back its job.
    done.recv_timeout(WAIT).unwrap();
    assert_eq!(cancelled.load(Ordering::SeqCst), 4);
    thread::sleep(Duration::from_millis(450));
    assert_eq!(entered.load(Ordering::SeqCst), 4);
    assert!(dispatcher.work.lock().running.is_empty());
    let status = llm_work(&dispatcher, &[&scope], Stage::Plan);
    // Each cancelled call released its lease.
    assert_eq!((status.pending_unleased, status.active_requests), (4, 0));
}

#[test]
fn a_lane_above_a_lowered_concurrency_sends_nothing() {
    let (_home, paths) = home();
    let (sent, calls) = mpsc::channel();
    let fake = generator(move |request, _| {
        sent.send(name_in(request)).unwrap();
        Ok(extraction_reply(request))
    });
    let (dispatcher, _scope) = extraction_worker(&paths, fake, 1, &NAMES[..1]);
    let config = dispatcher.config().unwrap();
    let provider = dispatcher
        .work
        .selected(Capability::Generation, &config)
        .unwrap();
    let generate = |lane| {
        dispatcher
            .work
            .generate(
                dispatcher.core().unwrap(),
                &Cancel::new(),
                &config,
                &provider,
                lane,
                dispatcher.work.generator(&provider).unwrap().as_ref(),
            )
            .unwrap()
    };
    // The configuration lowers concurrency to 1 after lane 1 started its step.
    assert!(!generate(Lane::Generation(1)));
    assert!(calls.try_recv().is_err());
    assert!(generate(Lane::Generation(0)));
    assert_eq!(calls.try_recv().unwrap(), "Alpha");
}
