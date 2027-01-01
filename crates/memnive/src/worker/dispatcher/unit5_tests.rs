use super::*;
#[cfg(unix)]
use crate::worker::work::shell_environment::ShellEnvironment;
use crate::worker::{Command, WorkerClient, WorkerConnection, runtime, work::Providers};
use chrono::Utc;
use memnive_core::{
    ApiError, ApiErrorKind, CompleteLlmOutcome, ContentsWorkKind, ConversationId, Embedder,
    FailedTargets, Generator, GeneratorId, InputId, LeaseLlmRequests, LlmRequest, LlmWorkQuery,
    LlmWorkStatus, Period, Reply, SaveInput, ScopeId, Stage, TargetId, TokenUsage, VectorMark,
    VectorPolicy, VectorStep, VectorStepOutcome, VectorStepReport, VectorSubject, VectorSubjectId,
    VectorTarget,
};
use std::{
    collections::BTreeMap,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

const WAIT: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(10);
const KEY: &str = "synthetic-unit5-key";
const GENERATION: &str = "generation-for-test";
const EMBEDDING: &str = "embedding-for-test";

#[path = "generation_order_tests.rs"]
mod generation_order;
#[path = "knowledge_rebuild_tests.rs"]
mod knowledge_rebuild;
#[path = "knowledge_rejudge_tests.rs"]
mod knowledge_rejudge;
#[path = "knowledge_sessions_tests.rs"]
mod knowledge_sessions;
#[path = "parallel_generation_tests.rs"]
mod parallel_generation;
#[path = "provider_update_tests.rs"]
mod provider_update;

struct FakeGenerator<F> {
    send: F,
    prepare_plan: Option<Box<dyn Fn() + Send + Sync>>,
    input_limit_bytes: u32,
}

impl<F> Generator for FakeGenerator<F>
where
    F: Fn(&LlmRequest, &Cancel) -> Result<Reply, ApiError> + Send + Sync,
{
    fn input_limit_bytes(&self, stage: Stage) -> u32 {
        if stage == Stage::Plan
            && let Some(prepare_plan) = &self.prepare_plan
        {
            prepare_plan();
        }
        self.input_limit_bytes
    }

    fn generator_id(&self, _: Stage) -> GeneratorId {
        GeneratorId::from_bytes([7; 32])
    }

    fn provider_id(&self) -> &str {
        "openai"
    }

    fn model_id(&self) -> &str {
        "gpt-6-luna"
    }

    fn generate(&self, request: &LlmRequest, cancel: &Cancel) -> Result<Reply, ApiError> {
        assert_eq!(request.input_limit_bytes, self.input_limit_bytes);
        (self.send)(request, cancel)
    }
}

struct FakeEmbedder<F> {
    target: VectorTarget,
    send: F,
}

impl<F> Embedder for FakeEmbedder<F>
where
    F: Fn(&[&str], &Cancel) -> Result<Vec<Vec<f32>>, ApiError> + Send + Sync,
{
    fn target(&self) -> VectorTarget {
        self.target
    }

    fn embed(&self, texts: &[&str], cancel: &Cancel) -> Result<Vec<Vec<f32>>, ApiError> {
        (self.send)(texts, cancel)
    }
}

fn generator(
    send: impl Fn(&LlmRequest, &Cancel) -> Result<Reply, ApiError> + Send + Sync + 'static,
) -> Arc<dyn Generator> {
    generator_with_limit(100_000, send)
}

fn generator_with_limit(
    input_limit_bytes: u32,
    send: impl Fn(&LlmRequest, &Cancel) -> Result<Reply, ApiError> + Send + Sync + 'static,
) -> Arc<dyn Generator> {
    Arc::new(FakeGenerator {
        send,
        prepare_plan: None,
        input_limit_bytes,
    })
}

fn embedder(
    send: impl Fn(&[&str], &Cancel) -> Result<Vec<Vec<f32>>, ApiError> + Send + Sync + 'static,
) -> Arc<dyn Embedder> {
    Arc::new(FakeEmbedder {
        target: VectorTarget {
            id: TargetId::from_bytes([2; 32]),
            dimensions: 2,
            max_chars: 40,
        },
        send,
    })
}

fn reply(text: &str) -> Reply {
    Reply {
        text: text.to_owned(),
        usage: TokenUsage {
            input_tokens: Some(7),
            output_tokens: Some(2),
            ..TokenUsage::default()
        },
        stop_reason: None,
        generator_id: GeneratorId::from_bytes([7; 32]),
    }
}

fn setup(
    paths: &PlatformPaths,
    generator: Option<Arc<dyn Generator>>,
    embedder: Option<Arc<dyn Embedder>>,
) -> CoreDispatcher<'_> {
    CoreDispatcher::with_providers(
        paths,
        Storage::open(paths),
        Providers {
            environment: Some(BTreeMap::from([(
                "OPENAI_API_KEY".to_owned(),
                KEY.to_owned(),
            )])),
            generator,
            embedder,
            #[cfg(unix)]
            shell: Default::default(),
        },
    )
}

fn admin_worker(
    paths: &PlatformPaths,
    generator: Option<Arc<dyn Generator>>,
    embedder: Option<Arc<dyn Embedder>>,
) -> (CoreDispatcher<'_>, Session) {
    let mut dispatcher = setup(paths, generator, embedder);
    let admin = cli(&mut dispatcher, "global-admin");
    (dispatcher, admin)
}

fn configure(
    dispatcher: &mut CoreDispatcher<'_>,
    admin: &mut Session,
    generation: bool,
    vector: bool,
) {
    if generation {
        call(
            dispatcher,
            admin,
            "admin.provider.add",
            json!({
                "providerId":GENERATION,"kind":"generation","model":"gpt-6-luna"
            }),
        );
    }
    if vector {
        call(
            dispatcher,
            admin,
            "admin.provider.add",
            embedding(EMBEDDING, 40321),
        );
    }
    choose(
        dispatcher,
        admin,
        generation.then_some(GENERATION),
        vector.then_some(EMBEDDING),
    );
}

fn embedding(id: &str, port: u16) -> Value {
    json!({"providerId":id,"kind":"http_embedding","endpoint":format!("http://127.0.0.1:{port}/v1"),
        "modelId":"unit5","dimensions":2,"maxChars":40,"minSimilarity":0.8})
}

#[test]
fn bundle_preview_uses_current_persona_providers_without_credentials() {
    let (_home, paths) = home();
    let (mut d, mut admin) = admin_worker(&paths, None, None);
    let bundle = d.call(
        &mut admin,
        "admin.backup.create",
        json!({"kind":"manual","format":"local-bundle"}),
    );
    let preview = json!({"backupId":bundle["backupId"],"dryRun":true});
    let plan = d.call(&mut admin, "admin.backup.restore", preview.clone());
    assert_eq!(plan["generationModel"], Value::Null);
    assert_eq!(plan["vectorProvider"], Value::Null);
    configure(&mut d, &mut admin, true, true);
    let plan = d.call(&mut admin, "admin.backup.restore", preview);
    assert_eq!(plan["generationModel"], "gpt-6-luna");
    assert_eq!(
        plan["vectorProvider"],
        json!({
            "providerId":EMBEDDING, "endpoint":"http://127.0.0.1:40321/v1", "model":"unit5"
        })
    );
}

#[test]
fn invalid_environment_disables_capture_until_worker_shutdown() {
    let (_home, paths) = home();
    let mut dispatcher = setup(&paths, None, None);
    dispatcher.test_environment = Some(vec![(
        "CODEX_HOME".into(),
        crate::process_environment::invalid_value(),
    )]);
    let (stop, capture) = dispatcher.start_capture().unwrap();
    let mut system = cli(&mut dispatcher, "system-read");
    let diagnosis = call(&mut dispatcher, &mut system, "system.diagnose", json!({}));
    assert_eq!(
        diagnosis["checks"][1],
        json!({
            "id": "capture", "state": "error", "reason": "PROCESS_ENVIRONMENT_INVALID"
        })
    );
    let logs = crate::worker_logs::read(&paths.root.join("logs"), &json!({})).unwrap();
    let warning = logs["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["code"] == "PROCESS_ENVIRONMENT_INVALID")
        .expect("invalid capture environment warning");
    let message = warning["message"].as_str().unwrap();
    assert!(message.contains("CODEX_HOME"));
    assert!(!message.contains("secret"));
    stop.send(())
        .expect("capture thread still accepts shutdown");
    capture.join().unwrap();
}

#[test]
fn capture_policy_failure_persists_until_publish_succeeds() {
    let (_home, paths) = home();
    let mut dispatcher = setup(&paths, None, None);
    let mut system = cli(&mut dispatcher, "system-read");
    let mut capture = |dispatcher: &mut CoreDispatcher<'_>| {
        let result = call(dispatcher, &mut system, "system.diagnose", json!({}));
        assert_eq!(result["checks"][0]["id"], "database");
        result["checks"][1].clone()
    };
    let policy = paths.root.join("capture/policy.json");
    fs::remove_file(&policy).unwrap();
    fs::create_dir(&policy).unwrap();
    dispatcher.resume_core();
    let unavailable = json!({"id":"capture","state":"error","reason":"CAPTURE_UNAVAILABLE"});
    dispatcher.work.lock().capture.record_failure(None);
    assert_eq!(capture(&mut dispatcher), unavailable);
    dispatcher
        .work
        .lock()
        .capture
        .retain_pending(&HashSet::new());
    assert_eq!(capture(&mut dispatcher), unavailable);

    fs::remove_dir(&policy).unwrap();
    cli(&mut dispatcher, "system-read");
    assert_eq!(
        capture(&mut dispatcher),
        json!({"id":"capture","state":"skipped"})
    );
    dispatcher.work.lock().capture.record_failure(None);
    assert_eq!(
        capture(&mut dispatcher),
        json!({"id":"capture","state":"warning","reason":"CAPTURE_DELIVERY_FAILED"})
    );
    dispatcher.log_capture_unavailable();
    dispatcher.work.lock().capture.record_success(None);
    dispatcher.resume_core();
    assert_eq!(capture(&mut dispatcher), unavailable);
}

#[test]
fn capture_is_skipped_while_no_log_saves_conversations() {
    let (_home, paths) = home();
    let (mut dispatcher, mut admin) = admin_worker(&paths, None, None);
    let mut system = cli(&mut dispatcher, "system-read");
    let mut state = |dispatcher: &mut CoreDispatcher<'_>| {
        call(dispatcher, &mut system, "system.diagnose", json!({}))["checks"][1]["state"].clone()
    };
    assert_eq!(state(&mut dispatcher), "skipped");
    let mut admin = |dispatcher: &mut CoreDispatcher<'_>, method, input| {
        call(dispatcher, &mut admin, method, input)
    };
    let main = admin(
        &mut dispatcher,
        "admin.scope.create",
        json!({"name":"notes"}),
    );
    let log = admin(
        &mut dispatcher,
        "admin.scope.create",
        json!({"logOf":main["scopeId"]}),
    );
    assert_eq!(state(&mut dispatcher), "skipped");
    for (on, expected) in [(true, "pass"), (false, "skipped")] {
        admin(
            &mut dispatcher,
            "admin.scope.update",
            json!({"scopeId":log["scopeId"],"allowCapture":on}),
        );
        assert_eq!(state(&mut dispatcher), expected);
    }
    // What a database restored from before the log was created leaves behind.
    let path = paths.root.join("config.json");
    let mut config = crate::platform::config::read_optional(&path)
        .unwrap()
        .unwrap();
    let mut orphan = config.scope_permissions[log["scopeId"].as_str().unwrap()];
    orphan.allow_capture = true;
    orphan.log_of = Some(Uuid::new_v4().to_string().parse().unwrap());
    config
        .scope_permissions
        .insert(Uuid::new_v4().to_string(), orphan);
    crate::platform::config::save(&path, &config).unwrap();
    assert_eq!(state(&mut dispatcher), "skipped");
}

#[test]
fn system_diagnose_reports_recorded_provider_health() {
    use crate::providers::registry::Registry;

    let (_home, paths) = home();
    let (mut dispatcher, mut admin) = admin_worker(&paths, None, None);
    let mut system = cli(&mut dispatcher, "system-read");
    let mut diagnose = |dispatcher: &mut CoreDispatcher<'_>| {
        call(dispatcher, &mut system, "system.diagnose", json!({}))["checks"].clone()
    };
    let skipped = diagnose(&mut dispatcher);
    configure(&mut dispatcher, &mut admin, true, true);
    let unknown = diagnose(&mut dispatcher);

    let path = paths.root.join("providers.v1.json");
    let document = Registry::new(&path).read().unwrap();
    let generation = Registry::lookup(&document, GENERATION).unwrap();
    let vector = Registry::lookup(&document, EMBEDDING).unwrap();
    dispatcher.work.observe(&generation, Ok(()));
    dispatcher.work.observe(&vector, Err("UNKNOWN"));
    let observed = diagnose(&mut dispatcher);

    fs::remove_file(path).unwrap();
    let disabled = diagnose(&mut dispatcher);

    let database = json!({"id":"database","state":"pass"});
    let capture = json!({"id":"capture","state":"skipped"});
    assert_eq!(
        [skipped, unknown, observed, disabled],
        [
            json!([database, capture, {"id":"generation","state":"skipped"}, {"id":"vector","state":"skipped"}]),
            json!([database, capture, {"id":"generation","state":"info"}, {"id":"vector","state":"info"}]),
            json!([database, capture, {"id":"generation","state":"pass"},
                {"id":"vector","state":"warning","reason":"PROVIDER_UNAVAILABLE"}]),
            json!([database, capture, {"id":"generation","state":"error","reason":"PROVIDER_UNAVAILABLE"},
                {"id":"vector","state":"error","reason":"PROVIDER_UNAVAILABLE"}]),
        ],
    );
}

#[test]
fn system_diagnose_reports_providers_when_database_is_unavailable() {
    let (_home, paths) = home();
    let (mut dispatcher, mut admin) = admin_worker(&paths, None, None);
    configure(&mut dispatcher, &mut admin, true, false);
    dispatcher.close_core();
    dispatcher.storage = Storage::Unavailable { kind: "Corrupt" };
    let mut system = cli(&mut dispatcher, "system-read");

    dispatcher.work.lock().capture.record_failure(None);
    let result = call(&mut dispatcher, &mut system, "system.diagnose", json!({}));
    assert_eq!(
        call(
            &mut dispatcher,
            &mut system,
            "system.diagnose",
            json!({"full":true,"network":true}),
        ),
        result,
    );
    assert_eq!(
        result,
        json!({
            "pathDisplay": paths.database.to_string_lossy(),
            "sizeBytes": std::fs::metadata(&paths.database).unwrap().len(),
            "storage":{"state":"unavailable","reason":"CORRUPT"},
            "checks":[
                {"id":"database","state":"error","reason":"DATABASE_USAGE_UNAVAILABLE"},
                {"id":"capture","state":"skipped"},
                {"id":"generation","state":"info"},
                {"id":"vector","state":"skipped"},
            ],
        }),
    );
    dispatcher.log_capture_unavailable();
    assert_eq!(
        call(&mut dispatcher, &mut system, "system.diagnose", json!({}))["checks"][1],
        json!({"id":"capture","state":"error","reason":"CAPTURE_UNAVAILABLE"})
    );
}

#[test]
fn system_diagnose_reports_an_unreadable_configuration_as_provider_errors() {
    let (_home, paths) = home();
    let mut dispatcher = setup(&paths, None, None);
    let mut system = cli(&mut dispatcher, "system-read");
    std::fs::write(paths.root.join("config.json"), b"{").unwrap();
    assert!(dispatcher.config().is_err());

    let result = call(&mut dispatcher, &mut system, "system.diagnose", json!({}));
    assert_eq!(
        result["checks"],
        json!([
            {"id":"database","state":"pass"},
            {"id":"capture","state":"pass"},
            {"id":"generation","state":"error","reason":"PROVIDER_UNAVAILABLE"},
            {"id":"vector","state":"error","reason":"PROVIDER_UNAVAILABLE"},
        ]),
    );
}

fn choose(
    dispatcher: &mut CoreDispatcher<'_>,
    admin: &mut Session,
    generation: Option<&str>,
    vector: Option<&str>,
) -> Value {
    let revision = dispatcher.config().unwrap().revision;
    let mut input = json!({"mode":"preview","generation":generation,"vector":vector,"expectedConfigRevision":revision});
    let preview = call(dispatcher, admin, "admin.provider.select", input.clone());
    input["mode"] = json!("apply");
    input["confirmedPlanHash"] = preview["previewPlanHash"].clone();
    call(dispatcher, admin, "admin.provider.select", input)
}

fn permit(
    dispatcher: &mut CoreDispatcher<'_>,
    admin: &mut Session,
    scope: &str,
    generation: bool,
    vector: bool,
) {
    let result = call(
        dispatcher,
        admin,
        "admin.scope.update",
        json!({
            "scopeId":scope,"allowGeneration":generation,"allowEmbedding":vector,
        }),
    );
    assert_eq!(result["allowGeneration"], generation);
    assert_eq!(result["allowEmbedding"], vector);
}

fn configured_project(
    dispatcher: &mut CoreDispatcher<'_>,
    admin: &mut Session,
    name: &str,
    generation: bool,
    vector: bool,
) -> String {
    let scope = project(dispatcher, admin, name);
    configure(dispatcher, admin, generation, vector);
    permit(dispatcher, admin, &scope, generation, vector);
    scope
}

fn missing_memory(core: &Core, target: &VectorTarget, scope: &str, limit: u32) -> u32 {
    core.count_missing_vectors(
        target,
        VectorSubject::Memory,
        &[scope.parse().unwrap()],
        limit,
        &Cancel::new(),
    )
    .unwrap()
}

fn logged(path: &std::path::Path, code: &str) -> Vec<Value> {
    crate::worker_logs::read(path, &json!({})).unwrap()["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry["code"] == code)
        .cloned()
        .collect()
}

fn ready_now(dispatcher: &CoreDispatcher<'_>) {
    let mut config = dispatcher.config().unwrap();
    config.wait_hours = Some(0);
    config.revision += 1;
    config::save(&dispatcher.paths.root.join("config.json"), &config).unwrap();
    dispatcher.work.wake_lanes();
}

pub(super) fn save(dispatcher: &CoreDispatcher<'_>, scope: &str, body: &str) -> InputId {
    save_in(dispatcher, scope, body, None, None)
}

fn save_in(
    dispatcher: &CoreDispatcher<'_>,
    scope: &str,
    body: &str,
    conversation_id: Option<ConversationId>,
    occurred_at: Option<i64>,
) -> InputId {
    dispatcher
        .core()
        .unwrap()
        .save(
            &SaveInput {
                environment_id: dispatcher.environment_id().unwrap(),
                time_zone: None,
                scope_id: scope.parse().unwrap(),
                speaker: None,
                body: body.to_owned(),
                occurred_at,
                source_tag: None,
                conversation_id,
                dedupe_key: None,
            },
            &Cancel::new(),
        )
        .unwrap()
}

fn wait_until(mut check: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !check() {
        assert!(
            Instant::now() < deadline,
            "condition did not become true before the deadline"
        );
        thread::sleep(POLL);
    }
}

fn plan_pending(dispatcher: &CoreDispatcher<'_>, scope: &str) -> usize {
    llm_pending(dispatcher, scope, Stage::Plan)
}

fn wait_for_calls(dispatcher: &CoreDispatcher<'_>, scope: &str, calls: u64) {
    wait_until(|| {
        dispatcher
            .core()
            .unwrap()
            .llm_usage(scope.parse().unwrap(), Period::default(), &Cancel::new())
            .unwrap()
            .iter()
            .map(|item| item.calls)
            .sum::<u64>()
            == calls
    });
}

fn scope_work(dispatcher: &mut CoreDispatcher<'_>, system: &mut Session, scope: &str) -> Value {
    call(dispatcher, system, "system.work", json!({"scopeId":scope}))
}

/// Polls system.work until the plan item satisfies `done`. The Worker records a
/// call's outcome after core counts the call, so status can lag the count.
fn wait_for_plan(
    dispatcher: &mut CoreDispatcher<'_>,
    system: &mut Session,
    scope: &str,
    done: impl Fn(&Value) -> bool,
) -> Value {
    let mut plan = Value::Null;
    wait_until(|| {
        let work = scope_work(dispatcher, system, scope);
        plan = work_item(&work, "llm", "stage", "plan");
        done(&plan)
    });
    plan
}

fn work_item(work: &Value, kind: &str, field: &str, value: &str) -> Value {
    work["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["kind"] == kind && item[field] == value)
        .expect("work status for the requested Scope and stage")
        .clone()
}

#[test]
fn only_work_details_count_pending_work_without_permission() {
    let (_home, paths) = home();
    let (mut dispatcher, mut admin) = admin_worker(&paths, None, None);
    configure(&mut dispatcher, &mut admin, false, true);
    let scope = project(&mut dispatcher, &mut admin, "denied");
    permit(&mut dispatcher, &mut admin, &scope, false, false);
    save(&dispatcher, &scope, "waiting for permission");
    let mut system = cli(&mut dispatcher, "system-read");
    let mut reader = scoped(&mut dispatcher, access(&["denied"], &[], None));
    let check_counts = |rows: &Value, count| {
        for item in [
            work_item(rows, "llm", "stage", "plan"),
            work_item(rows, "vector", "subject", "memory"),
        ] {
            assert_eq!(item["blocked"]["code"], "SCOPE_PERMISSION_REQUIRED");
            assert_eq!(item["pending"]["count"], count, "{item}");
        }
    };
    for client in [&mut system, &mut reader] {
        check_counts(&scope_work(&mut dispatcher, client, &scope), 1);
    }

    // The protocol restricts system.work to scoped and system-read sessions.
    let (global, _) = dispatcher
        .connect(&json!({"connectionKind":"global-admin"}), None)
        .unwrap();
    let details = dispatcher
        .work_operation("system.work", &json!({"scopeId":scope}), &global)
        .unwrap();
    check_counts(&details, 1);

    let status = call(&mut dispatcher, &mut system, "system.status", json!({}));
    assert_eq!(
        status["work"],
        json!({"pending":false,"running":false,"blocked":false})
    );

    let background = dispatcher
        .work
        .background_summary(dispatcher.core().unwrap(), &dispatcher.cancel)
        .unwrap();
    let rows: Vec<_> = background
        .iter()
        .filter(|row| row["scopeId"] == scope)
        .collect();
    check_counts(&json!({"items":rows}), 0);
}

#[test]
fn work_summary_dates_changes_in_blocked_reason() {
    let (_home, paths) = home();
    let (mut dispatcher, mut admin) = admin_worker(&paths, None, None);
    let mut system = cli(&mut dispatcher, "system-read");
    let scope = project(&mut dispatcher, &mut admin, "summary");
    permit(&mut dispatcher, &mut admin, &scope, false, false);
    let mut summary =
        |dispatcher: &mut CoreDispatcher<'_>| scope_work(dispatcher, &mut system, &scope);
    let before = summary(&mut dispatcher);
    thread::sleep(POLL);
    assert_eq!(summary(&mut dispatcher), before);

    permit(&mut dispatcher, &mut admin, &scope, true, false);
    let after = summary(&mut dispatcher);
    let denied = work_item(&before, "llm", "stage", "entity");
    let needs_vectors = work_item(&after, "llm", "stage", "entity");
    assert_eq!(denied["blocked"]["code"], "SCOPE_PERMISSION_REQUIRED");
    assert_eq!(needs_vectors["blocked"]["code"], "EMBEDDING_REQUIRED");
    assert_eq!(needs_vectors["pending"], json!({"count":0,"more":false}));
    let date = |row: &Value| {
        row["stateSince"]
            .as_str()
            .unwrap()
            .parse::<chrono::DateTime<Utc>>()
            .unwrap()
    };
    assert!(date(&needs_vectors) > date(&denied));
    assert_eq!(
        work_item(&before, "vector", "subject", "memory"),
        work_item(&after, "vector", "subject", "memory"),
    );
}

#[test]
fn work_summary_keeps_the_date_between_running_and_pending() {
    let (_home, paths) = home();
    let (mut dispatcher, mut admin) = admin_worker(&paths, None, None);
    let mut system = cli(&mut dispatcher, "system-read");
    let scope = configured_project(&mut dispatcher, &mut admin, "summary", true, false);
    let key = (
        scope.parse().unwrap(),
        crate::worker::work::Kind::Llm(Stage::Plan),
    );
    let mut plan = |dispatcher: &mut CoreDispatcher<'_>| {
        let work = scope_work(dispatcher, &mut system, &scope);
        work_item(&work, "llm", "stage", "plan")
    };
    let idle = plan(&mut dispatcher);
    thread::sleep(POLL);
    dispatcher.work.lock().running.insert(key, 1);
    let running = plan(&mut dispatcher);
    assert_eq!(running["running"], true);
    assert_eq!(running["pending"]["count"], 0);
    assert!(running.get("blocked").is_none());
    assert_ne!(idle["stateSince"], running["stateSince"]);

    thread::sleep(POLL);
    save(&dispatcher, &scope, "waiting for generation");
    dispatcher.work.lock().running.remove(&key);
    let pending = plan(&mut dispatcher);
    assert_eq!(pending["running"], false);
    assert_eq!(pending["pending"]["count"], 1);
    assert!(pending.get("blocked").is_none());
    assert_eq!(running["stateSince"], pending["stateSince"]);
}

#[test]
fn work_summary_reads_persisted_failures_after_restart_and_retry() {
    let (_home, paths) = home();
    let (mut dispatcher, mut admin) = admin_worker(&paths, None, None);
    let scope = configured_project(&mut dispatcher, &mut admin, "summary", true, false);
    for body in ["first", "second"] {
        save(&dispatcher, &scope, body);
        let request = knowledge_sessions::lease(&dispatcher, &scope, Stage::Plan);
        dispatcher
            .core()
            .unwrap()
            .fail_llm_request(request, Some(1), &Cancel::new())
            .unwrap();
    }
    drop(dispatcher);

    let (mut dispatcher, mut admin) = admin_worker(&paths, None, None);
    let mut system = cli(&mut dispatcher, "system-read");
    let mut plan = |dispatcher: &mut CoreDispatcher<'_>| {
        let work = scope_work(dispatcher, &mut system, &scope);
        work_item(&work, "llm", "stage", "plan")
    };
    assert_eq!(
        plan(&mut dispatcher)["blocked"],
        json!({"code":"INVALID_RESPONSE","values":{"count":2}})
    );
    let retry = call(
        &mut dispatcher,
        &mut admin,
        "admin.work.retry",
        json!({"scopeId":scope,"kind":"llm","stage":"plan"}),
    );
    assert_eq!(retry["cleared"], 2);
    let again = plan(&mut dispatcher);
    assert!(again.get("blocked").is_none(), "{again}");
    assert_eq!(again["pending"]["count"], 2);
}

#[test]
fn work_summary_thread_dates_rows_before_the_first_read() {
    let (_home, paths) = home();
    let (mut dispatcher, mut admin) = admin_worker(&paths, None, None);
    let mut system = cli(&mut dispatcher, "system-read");
    let scope = project(&mut dispatcher, &mut admin, "summary");
    let key = (
        scope.parse().unwrap(),
        crate::worker::work::Kind::Llm(Stage::Plan),
    );
    assert!(dispatcher.work.lock().since.is_empty());
    let _threads = dispatcher.start_work().unwrap();
    wait_until(|| dispatcher.work.lock().since.contains_key(&key));
    let observed = dispatcher.work.lock().since[&key].1;
    thread::sleep(POLL);
    let read_at = Utc::now().timestamp_millis();
    let work = scope_work(&mut dispatcher, &mut system, &scope);
    let plan = work_item(&work, "llm", "stage", "plan");
    assert_eq!(
        plan["stateSince"],
        observed.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
    );
    assert!(observed.timestamp_millis() < read_at);
}

fn plan_reply(text: &str) -> String {
    json!({"claims":[{
        "id":"c1", "text":text, "position":null,
        "validTime":{"from":{"kind":"unknown"},"to":{"kind":"unknown"}},
        "occurredTime":null, "memoryIds":["m1"],
    }]})
    .to_string()
}

fn judgment_generator(started: mpsc::Sender<Stage>) -> Arc<dyn Generator> {
    generator(move |request, _| {
        started.send(request.stage).unwrap();
        let response = match request.stage {
            Stage::Plan => return Ok(reply(&plan_reply("A separate note"))),
            Stage::Contents => r#"{"topics":[],"entities":[]}"#,
            Stage::Entity => r#"{"profileId":"p1","name":null}"#,
        };
        Ok(reply(response))
    })
}

fn query(stage: Stage) -> LlmWorkQuery {
    let target = embedder(|_, _| unreachable!()).target();
    match stage {
        Stage::Plan => LlmWorkQuery::Plan,
        Stage::Contents => LlmWorkQuery::Contents,
        Stage::Entity => LlmWorkQuery::Entity(target),
    }
}

fn llm_work(dispatcher: &CoreDispatcher<'_>, scopes: &[&str], stage: Stage) -> LlmWorkStatus {
    let scopes: Vec<ScopeId> = scopes.iter().map(|scope| scope.parse().unwrap()).collect();
    dispatcher
        .core()
        .unwrap()
        .llm_work_status(query(stage), &scopes, 100, &Cancel::new())
        .unwrap()
}

/// Unfinished work for the test Vector target, including leased work that is
/// not saved yet; judgment work waiting for Vectors is not counted.
fn llm_pending(dispatcher: &CoreDispatcher<'_>, scope: &str, stage: Stage) -> usize {
    let status = llm_work(dispatcher, &[scope], stage);
    (status.pending_unleased + status.active_requests) as usize
}

/// Work in the Scope, counting judgment work held back for Vectors as one.
fn llm_listed(dispatcher: &CoreDispatcher<'_>, scope: &str, stage: Stage) -> usize {
    llm_pending(dispatcher, scope, stage)
        + llm_work(dispatcher, &[scope], stage)
            .waiting_for_vectors
            .len()
}

fn seed_vector_step(
    core: &Core,
    scope: ScopeId,
    embedder: &dyn Embedder,
    limit: u32,
) -> VectorStepReport {
    let policy = VectorPolicy {
        texts_per_call: limit,
        ..VectorPolicy::default()
    };
    let VectorStep::Ran(report) = core
        .run_vector_step(&[scope], embedder, &|_, _| true, &policy, &Cancel::new())
        .unwrap()
    else {
        panic!("expected pending Vectors")
    };
    report
}

fn save_next_subject(dispatcher: &CoreDispatcher<'_>, scope: &str, subject: VectorSubject) {
    let fake = embedder(|texts, _| Ok(vec![vec![1.0, 0.0]; texts.len()]));
    let report = seed_vector_step(
        dispatcher.core().unwrap(),
        scope.parse().unwrap(),
        fake.as_ref(),
        8,
    );
    assert_eq!(report.subject, subject);
    assert_eq!(
        report.outcome,
        VectorStepOutcome::Saved {
            saved: 2,
            marked: vec![]
        }
    );
}

fn publish_claims(dispatcher: &CoreDispatcher<'_>, scope: &str) {
    publish_contents(
        dispatcher,
        scope,
        r#"{"topics":[],"entities":[{"id":"e1","name":"Beacon",
            "description":"A service","claimIds":["c1"],"targetClaimIds":["c1"]}]}"#,
    );
}

fn publish_claims_without_entities(dispatcher: &CoreDispatcher<'_>, scope: &str) {
    publish_contents(dispatcher, scope, r#"{"topics":[],"entities":[]}"#);
}

fn publish_contents(dispatcher: &CoreDispatcher<'_>, scope: &str, contents: &str) {
    for text in ["Beacon is a service", "Beacon handles requests"] {
        publish_conversation(dispatcher, scope, text, contents, |_| {
            (100_000, reply("").generator_id)
        });
    }
}

fn single_lease(
    scope: &ScopeId,
    query: LlmWorkQuery,
    input_limit_bytes: u32,
    generator_id: GeneratorId,
) -> LeaseLlmRequests<'_> {
    LeaseLlmRequests {
        query,
        scope_ids: std::slice::from_ref(scope),
        batch: false,
        input_limit_bytes,
        generator_id,
        limit: 1,
        ttl_ms: 60_000,
        plan_ready_before: None,
        contents_kind: ContentsWorkKind::All,
    }
}

fn publish_conversation(
    dispatcher: &CoreDispatcher<'_>,
    scope: &str,
    text: &str,
    contents: &str,
    lease_settings: impl Fn(Stage) -> (u32, GeneratorId),
) {
    let core = dispatcher.core().unwrap();
    let cancel = Cancel::new();
    let scope_id = scope.parse().unwrap();
    save(dispatcher, scope, text);
    for (stage, response, outcome) in [
        (Stage::Plan, plan_reply(text), CompleteLlmOutcome::Saved),
        (
            Stage::Contents,
            contents.to_owned(),
            CompleteLlmOutcome::Published,
        ),
    ] {
        let (input_limit_bytes, generator_id) = lease_settings(stage);
        let leased = core
            .lease_llm_requests(
                &single_lease(&scope_id, query(stage), input_limit_bytes, generator_id),
                &cancel,
            )
            .unwrap();
        assert_eq!(
            core.complete_llm_request(leased.requests[0].request_id, &response, None, &cancel)
                .unwrap(),
            outcome,
        );
    }
}

fn seed_judgments(dispatcher: &CoreDispatcher<'_>, scope: &str) {
    publish_claims(dispatcher, scope);
    // The Vector step saves Memory and Claim Vectors before Entity Vectors.
    save_next_subject(dispatcher, scope, VectorSubject::Memory);
    save_next_subject(dispatcher, scope, VectorSubject::Claim);
    assert_eq!(llm_listed(dispatcher, scope, Stage::Entity), 1);
}

#[test]
fn handover_compares_the_selected_vector_target_without_provider_names() {
    use crate::worker::relay::snapshot::target;
    let (_home, paths) = home();
    let (mut dispatcher, mut admin) = admin_worker(&paths, None, None);
    assert!(target(&paths).unwrap().is_none());
    configure(&mut dispatcher, &mut admin, false, true);
    let expected = target(&paths).unwrap().unwrap();
    for (key, value) in [
        ("modelId", json!("unit5")),
        ("endpoint", json!("http://127.0.0.1:40000/v1")),
        ("modelId", json!("other")),
        ("dimensions", json!(3)),
        ("maxChars", json!(41)),
    ] {
        let id = format!("provider-{}", Uuid::new_v4());
        let mut input = embedding(&id, 40321);
        let same = input[key] == value;
        input[key] = value;
        call(&mut dispatcher, &mut admin, "admin.provider.add", input);
        choose(&mut dispatcher, &mut admin, None, Some(&id));
        assert_eq!(target(&paths).unwrap().unwrap() == expected, same, "{key}");
    }
}

#[test]
fn handover_filters_only_the_copy_and_keeps_knowledge() {
    use crate::worker::relay::snapshot::archive;
    let (_home, paths) = home();
    let fake = embedder(|_, _| panic!("no external calls"));
    let target = fake.target();
    let (mut dispatcher, mut admin) = admin_worker(&paths, None, Some(fake));
    let scope = configured_project(&mut dispatcher, &mut admin, "notes", true, true);
    ready_now(&dispatcher);
    publish_claims(&dispatcher, &scope);
    save_next_subject(&dispatcher, &scope, VectorSubject::Memory);
    save_next_subject(&dispatcher, &scope, VectorSubject::Claim);
    let core = dispatcher.core().unwrap();
    let cancel = Cancel::new();
    let missing = |core: &Core, kind| {
        core.count_missing_vectors(&target, kind, &[scope.parse().unwrap()], 5, &cancel)
            .unwrap()
    };
    for keep in [Some(target.id), None] {
        let mut previous = None;
        for _ in 0..2 {
            let stage = crate::platform::private_stage(&paths.root).unwrap();
            let archive = archive::WorkCopy::new(core, stage.path(), &cancel)
                .unwrap()
                .pack_upload(stage.path(), keep, b"{}", &cancel)
                .unwrap();
            if let Some(ref digest) = previous {
                assert_eq!(digest, &archive.sha256, "unchanged copies must resume");
            }
            previous = Some(archive.sha256.clone());
            let path = stage.path().join("unpacked");
            archive::unpack(stage.path(), &path, &archive, &cancel).unwrap();
            let copy = Core::open(path).unwrap();
            for kind in [VectorSubject::Memory, VectorSubject::Claim] {
                assert_eq!(missing(&copy, kind), if keep.is_none() { 2 } else { 0 });
                assert_eq!(missing(core, kind), 0);
            }
        }
    }
}

#[test]
fn judgments_require_embedding_without_delaying_extraction() {
    let (_home, paths) = home();
    let (started, calls) = mpsc::channel();
    let fake = embedder(|_, _| panic!("no Embedding Provider is selected"));
    let mut dispatcher = setup(
        &paths,
        Some(judgment_generator(started)),
        Some(fake.clone()),
    );
    let mut admin = cli(&mut dispatcher, "global-admin");
    let scope = project(&mut dispatcher, &mut admin, "judgments");
    configure(&mut dispatcher, &mut admin, true, false);
    permit(&mut dispatcher, &mut admin, &scope, true, true);
    ready_now(&dispatcher);
    seed_judgments(&dispatcher, &scope);
    save(&dispatcher, &scope, "Another note");

    let _threads = dispatcher.start_work().unwrap();
    for stage in [Stage::Plan, Stage::Contents] {
        assert_eq!(calls.recv_timeout(WAIT).unwrap(), stage);
    }
    wait_until(|| llm_pending(&dispatcher, &scope, Stage::Contents) == 0);
    assert!(matches!(
        calls.recv_timeout(Duration::from_millis(450)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
    assert_eq!(llm_listed(&dispatcher, &scope, Stage::Entity), 1);
}

#[test]
fn judgments_wait_for_missing_vectors_through_a_transient_embedding_failure() {
    let (_home, paths) = home();
    let (started, calls) = mpsc::channel();
    let (failed, failures) = mpsc::channel();
    let available = Arc::new(AtomicBool::new(false));
    let can_embed = available.clone();
    let fake = embedder(move |texts, _| {
        if !can_embed.load(Ordering::SeqCst) {
            failed.send(texts[0].to_owned()).unwrap();
            return Err(ApiErrorKind::Connection.into());
        }
        Ok(vec![vec![1.0, 0.0]; texts.len()])
    });
    let mut dispatcher = setup(
        &paths,
        Some(judgment_generator(started)),
        Some(fake.clone()),
    );
    let mut admin = cli(&mut dispatcher, "global-admin");
    let mut system = cli(&mut dispatcher, "system-read");
    let scope = configured_project(&mut dispatcher, &mut admin, "judgments", true, true);
    let target = fake.target();
    seed_judgments(&dispatcher, &scope);
    save_next_subject(&dispatcher, &scope, VectorSubject::EntityName);

    let core = dispatcher.core().unwrap();
    let cancel = Cancel::new();
    let scope_id = scope.parse().unwrap();
    let rejected = embedder(|texts, _| Ok(vec![vec![0.0, 0.0]; texts.len()]));
    let report = seed_vector_step(core, scope_id, rejected.as_ref(), 1);
    assert_eq!(report.subject, VectorSubject::EntityDescription);
    assert!(
        matches!(report.outcome, VectorStepOutcome::Saved { saved: 0, marked } if matches!(marked.as_slice(), [(VectorSubjectId::EntityDescription(_), VectorMark::NotComparable)]))
    );

    let _threads = dispatcher.start_work().unwrap();
    assert_eq!(failures.recv_timeout(WAIT).unwrap(), "A service");
    assert!(matches!(
        calls.recv_timeout(Duration::from_millis(450)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
    let work = scope_work(&mut dispatcher, &mut system, &scope);
    let item = work_item(&work, "llm", "stage", "entity");
    assert_eq!(item["pending"], json!({"count":0,"more":false}));
    assert_eq!(item["blocked"]["code"], "VECTORS_PENDING", "{item}");
    let descriptions = work_item(&work, "vector", "subject", "entityDescription");
    assert_eq!(descriptions["pending"], json!({"count":1,"more":false}));

    available.store(true, Ordering::SeqCst);
    assert_eq!(calls.recv_timeout(WAIT).unwrap(), Stage::Entity);
    wait_until(|| llm_pending(&dispatcher, &scope, Stage::Entity) == 0);
    assert_eq!(
        dispatcher
            .core()
            .unwrap()
            .count_missing_vectors(
                &target,
                VectorSubject::EntityDescription,
                &[scope_id],
                1,
                &cancel,
            )
            .unwrap(),
        0
    );
}

#[test]
fn judgments_report_embedding_required_after_generation_permission() {
    let (_home, paths) = home();
    let fake = embedder(|_, _| panic!("system.work does not call Embedding"));
    let (mut dispatcher, mut admin) = admin_worker(&paths, None, Some(fake.clone()));
    let mut system = cli(&mut dispatcher, "system-read");
    let scope = project(&mut dispatcher, &mut admin, "judgments");
    configure(&mut dispatcher, &mut admin, true, false);
    permit(&mut dispatcher, &mut admin, &scope, true, true);
    seed_judgments(&dispatcher, &scope);
    let mut status = |dispatcher: &mut CoreDispatcher<'_>, scope: &str| {
        scope_work(dispatcher, &mut system, scope)
    };
    let no_provider = status(&mut dispatcher, &scope);
    call(
        &mut dispatcher,
        &mut admin,
        "admin.provider.add",
        embedding(EMBEDDING, 40321),
    );
    choose(
        &mut dispatcher,
        &mut admin,
        Some(GENERATION),
        Some(EMBEDDING),
    );
    permit(&mut dispatcher, &mut admin, &scope, true, false);
    let embedding_denied = status(&mut dispatcher, &scope);
    permit(&mut dispatcher, &mut admin, &scope, false, false);
    let generation_denied = status(&mut dispatcher, &scope);
    for work in [&no_provider, &embedding_denied] {
        // Without a usable Vector target the core cannot list judgment work.
        let item = work_item(work, "llm", "stage", "entity");
        assert_eq!(item["pending"], json!({"count":0,"more":false}));
        assert_eq!(
            item["blocked"],
            json!({"code":"EMBEDDING_REQUIRED","values":{}})
        );
    }
    let item = work_item(&generation_denied, "llm", "stage", "entity");
    assert_eq!(item["blocked"]["code"], "SCOPE_PERMISSION_REQUIRED");
}

#[test]
fn judgments_process_a_ready_scope_when_an_earlier_scope_is_missing_vectors() {
    let (_home, paths) = home();
    let (started, calls) = mpsc::channel();
    let fake = embedder(|_, _| Err(ApiErrorKind::Connection.into()));
    let mut dispatcher = setup(
        &paths,
        Some(judgment_generator(started)),
        Some(fake.clone()),
    );
    let mut admin = cli(&mut dispatcher, "global-admin");
    let scope_one = project(&mut dispatcher, &mut admin, "scope-one");
    let scope_two = project(&mut dispatcher, &mut admin, "scope-two");
    configure(&mut dispatcher, &mut admin, true, true);
    permit(&mut dispatcher, &mut admin, &scope_one, true, true);
    permit(&mut dispatcher, &mut admin, &scope_two, true, true);
    ready_now(&dispatcher);
    seed_judgments(&dispatcher, &scope_one);
    seed_judgments(&dispatcher, &scope_two);

    // The core lists Scopes in ID order, so the first one is listed before the ready one.
    let waiting =
        llm_work(&dispatcher, &[&scope_one, &scope_two], Stage::Entity).waiting_for_vectors;
    assert_eq!(waiting.len(), 2);
    let blocked_scope = waiting[0].to_string();
    let ready_scope = waiting[1].to_string();
    for subject in [VectorSubject::EntityName, VectorSubject::EntityDescription] {
        save_next_subject(&dispatcher, &ready_scope, subject);
    }

    let _threads = dispatcher.start_work().unwrap();
    assert_eq!(calls.recv_timeout(WAIT).unwrap(), Stage::Entity);
    wait_until(|| llm_pending(&dispatcher, &ready_scope, Stage::Entity) == 0);
    assert!(matches!(
        calls.recv_timeout(Duration::from_millis(450)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
    assert_eq!(
        llm_work(&dispatcher, &[&blocked_scope], Stage::Entity).waiting_for_vectors,
        [blocked_scope.parse::<ScopeId>().unwrap()],
    );
}

#[test]
fn judgments_log_embedding_required_once_per_blockage() {
    let (_home, paths) = home();
    let (started, calls) = mpsc::channel();
    let fake = embedder(|texts, _| Ok(vec![vec![1.0, 0.0]; texts.len()]));
    let mut dispatcher = setup(
        &paths,
        Some(judgment_generator(started)),
        Some(fake.clone()),
    );
    let mut admin = cli(&mut dispatcher, "global-admin");
    let scope = project(&mut dispatcher, &mut admin, "judgments");
    let empty = project(&mut dispatcher, &mut admin, "empty");
    configure(&mut dispatcher, &mut admin, true, false);
    permit(&mut dispatcher, &mut admin, &scope, true, true);
    permit(&mut dispatcher, &mut admin, &empty, true, true);
    seed_judgments(&dispatcher, &scope);

    let logs = |dispatcher: &CoreDispatcher<'_>| {
        let _guard = dispatcher.work.lock_logs();
        logged(&paths.root.join("logs"), "EMBEDDING_REQUIRED")
    };
    let check_logs = |dispatcher: &CoreDispatcher<'_>, scope_count, empty_count| {
        let entries = logs(dispatcher);
        assert_eq!(entries.len(), scope_count + empty_count, "{entries:?}");
        for (scope, count) in [(&scope, scope_count), (&empty, empty_count)] {
            let work = json!({"kind":"llm","scopeId":scope,"stage":"entity"});
            assert_eq!(
                entries.iter().filter(|entry| entry["work"] == work).count(),
                count
            );
        }
    };

    let _threads = dispatcher.start_work().unwrap();
    wait_until(|| logs(&dispatcher).len() >= 2);
    thread::sleep(Duration::from_millis(450));
    check_logs(&dispatcher, 1, 1);

    call(
        &mut dispatcher,
        &mut admin,
        "admin.provider.add",
        embedding(EMBEDDING, 40321),
    );
    choose(
        &mut dispatcher,
        &mut admin,
        Some(GENERATION),
        Some(EMBEDDING),
    );
    assert_eq!(calls.recv_timeout(WAIT).unwrap(), Stage::Entity);
    wait_until(|| llm_pending(&dispatcher, &scope, Stage::Entity) == 0);

    permit(&mut dispatcher, &mut admin, &scope, true, false);
    dispatcher
        .core()
        .unwrap()
        .reopen_entity_judgments(scope.parse().unwrap(), FailedTargets::Keep, &Cancel::new())
        .unwrap();
    wait_until(|| logs(&dispatcher).len() >= 3);
    thread::sleep(Duration::from_millis(450));
    check_logs(&dispatcher, 2, 1);
    assert!(calls.try_recv().is_err());
    assert_eq!(llm_pending(&dispatcher, &scope, Stage::Entity), 1);
}

#[test]
fn offline_registration_keeps_local_extraction_and_vectors_enabled() {
    let (_home, paths) = home();
    let settings=serde_json::from_value(json!({"schemaVersion":1,"offline":true,
        "upstream":{"host":"localhost","port":1,"registrationId":Uuid::now_v7(),"token":"a".repeat(64)}})).unwrap();
    crate::WorkerSettings::replace(&paths, Some(&settings)).unwrap();
    let (started, calls) = mpsc::channel();
    let fake = embedder(|texts, _| Ok(vec![vec![1.0, 0.0]; texts.len()]));
    let (mut dispatcher, mut admin) = admin_worker(
        &paths,
        Some(judgment_generator(started)),
        Some(fake.clone()),
    );
    let scope = configured_project(&mut dispatcher, &mut admin, "notes", true, true);
    ready_now(&dispatcher);
    save(&dispatcher, &scope, "Offline note");
    let _threads = dispatcher.start_work().unwrap();
    for stage in [Stage::Plan, Stage::Contents] {
        assert_eq!(calls.recv_timeout(WAIT).unwrap(), stage);
    }
    wait_until(|| missing_memory(dispatcher.core().unwrap(), &fake.target(), &scope, 1) == 0);
    let mut system = cli(&mut dispatcher, "system-read");
    let result = call(
        &mut dispatcher,
        &mut system,
        "memory.search",
        json!({"query":"semantic","scopes":[scope]}),
    );
    assert_eq!(result["hits"][0]["similarity"], 1.0);
}

#[test]
fn remember_wakes_an_idle_generation_lane() {
    let (_home, paths) = home();
    let (started, calls) = mpsc::channel();
    let mut dispatcher = setup(
        &paths,
        Some(generator(move |request, _| {
            started.send(request.input.clone()).unwrap();
            Ok(reply(r#"{"claims":[]}"#))
        })),
        None,
    );
    let mut admin = cli(&mut dispatcher, "global-admin");
    configured_project(&mut dispatcher, &mut admin, "notes", true, false);
    ready_now(&dispatcher);
    let mut session = scoped(
        &mut dispatcher,
        access(&["notes"], &["notes"], Some("notes")),
    );
    let _threads = dispatcher.start_work().unwrap();
    // Only the generation lane can publish this diagnostic; it visited the
    // empty Scope before the write. No other lane has work to wake it.
    wait_until(|| {
        let _logs = dispatcher.work.lock_logs();
        !logged(&paths.root.join("logs"), "EMBEDDING_REQUIRED").is_empty()
    });
    call(
        &mut dispatcher,
        &mut session,
        "memory.remember",
        json!({"body":"wake sleeping lane"}),
    );
    assert!(
        calls
            .recv_timeout(WAIT)
            .unwrap()
            .contains("wake sleeping lane")
    );
}

#[test]
fn llm_waits_and_processes_only_permitted_scopes_and_reports_usage() {
    let (_home, paths) = home();
    let (started, calls) = mpsc::channel();
    let mut dispatcher = setup(
        &paths,
        Some(generator(move |request, _| {
            started.send(request.input.clone()).unwrap();
            Ok(reply(r#"{"claims":[]}"#))
        })),
        None,
    );
    let mut admin = cli(&mut dispatcher, "global-admin");
    let mut system = cli(&mut dispatcher, "system-read");
    let allowed = project(&mut dispatcher, &mut admin, "allowed");
    let denied = project(&mut dispatcher, &mut admin, "denied");
    configure(&mut dispatcher, &mut admin, true, false);
    permit(&mut dispatcher, &mut admin, &allowed, true, false);
    let input = save(&dispatcher, &allowed, "visible memory only");
    let memory = dispatcher
        .core()
        .unwrap()
        .get(allowed.parse().unwrap(), input, &Cancel::new())
        .unwrap()
        .unwrap();
    save(&dispatcher, &denied, "private memory");
    let _threads = dispatcher.start_work().unwrap();

    let work = scope_work(&mut dispatcher, &mut system, &allowed);
    let plan = work_item(&work, "llm", "stage", "plan");
    assert_eq!(plan["pending"], json!({"count":1,"more":false}));
    let ready =
        chrono::DateTime::parse_from_rfc3339(plan["nextAttemptAt"].as_str().unwrap()).unwrap();
    assert_eq!(
        ready.timestamp_millis(),
        memory.attributes.saved_at + 3_600_000
    );
    assert!(matches!(
        calls.recv_timeout(Duration::from_millis(300)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
    call(
        &mut dispatcher,
        &mut admin,
        "admin.config.init",
        json!({"configPatch":{"waitHours":0}}),
    );
    let prompt = calls.recv_timeout(WAIT).unwrap();
    assert!(prompt.contains("visible memory only") && !prompt.contains("private memory"));
    wait_until(|| plan_pending(&dispatcher, &allowed) == 0);
    assert_eq!(plan_pending(&dispatcher, &denied), 1);
    assert!(calls.try_recv().is_err());

    let usage = call(
        &mut dispatcher,
        &mut admin,
        "admin.usage.show",
        json!({"scopeId":allowed}),
    );
    assert_eq!(usage["items"][0]["completed"], true);
    assert_eq!(usage["items"][0]["calls"], 1);
    assert_eq!(usage["items"][0]["inputTokens"], 7);
    assert_eq!(usage["items"][0]["outputTokens"], 2);
    assert_eq!(
        call(
            &mut dispatcher,
            &mut admin,
            "admin.usage.show",
            json!({"scopeId":denied})
        )["items"],
        json!([])
    );
    let status = call(
        &mut dispatcher,
        &mut system,
        "system.status",
        json!({"scopeId":allowed}),
    );
    assert_eq!(status["providerHealth"][0]["observation"]["state"], "ok");
    assert_eq!(status["work"]["pending"], false);
}

const OUTDATED: &str = "admin.knowledge.outdated";
const DASHBOARD_ADMIN: &str = "dashboard.admin.execute.v1";

const UPDATE: &str = "admin.provider.update";

fn update_request(revision: i64, input: &Value) -> Value {
    json!({"schemaVersion":1,"operation":UPDATE,"expectedConfigRevision":revision,"input":input})
}

fn update_provider(
    dispatcher: &mut CoreDispatcher<'_>,
    dashboard: &mut Session,
    input: &Value,
) -> Value {
    let request = update_request(dispatcher.config().unwrap().revision, input);
    returned(
        UPDATE,
        &send(dispatcher, dashboard, DASHBOARD_ADMIN, request)["result"],
    )
}

fn outdated(dispatcher: &mut CoreDispatcher<'_>, dashboard: &mut Session, input: &Value) -> Value {
    let response = send(
        dispatcher,
        dashboard,
        DASHBOARD_ADMIN,
        json!({"schemaVersion":1,"operation":OUTDATED,"input":input}),
    );
    returned(OUTDATED, &response["result"])
}

fn publish_model_a(dispatcher: &CoreDispatcher<'_>, scope: &str) {
    use memnive_core::{ApiKey, GenerationModel, HttpGenerator};

    let model = HttpGenerator::new(GenerationModel::Gpt6Luna, ApiKey::new(KEY).unwrap());
    publish_conversation(
        dispatcher,
        scope,
        "Beacon handles requests",
        r#"{"topics":[{"id":"d1","title":"Beacon","category":"semantic","claimIds":["c1"]}],"entities":[]}"#,
        |stage| (model.input_limit_bytes(stage), model.generator_id(stage)),
    );
}

#[test]
fn outdated_knowledge_compares_the_selected_model_in_readable_scopes() {
    let (_home, paths) = home();
    let (mut dispatcher, mut admin) = admin_worker(&paths, None, None);
    let scope = project(&mut dispatcher, &mut admin, "work");
    let other = project(&mut dispatcher, &mut admin, "other");
    configure(&mut dispatcher, &mut admin, true, false);
    publish_model_a(&dispatcher, &scope);
    publish_model_a(&dispatcher, &other);
    let mut system = dashboard_session(&mut dispatcher, "system-read", None);
    let mut scoped = dashboard_session(&mut dispatcher, "scoped", Some(&scope));
    let empty = json!({"items":[]});
    assert_eq!(outdated(&mut dispatcher, &mut system, &json!({})), empty);
    call(
        &mut dispatcher,
        &mut admin,
        "admin.provider.add",
        json!({"providerId":"model-b","kind":"generation","model":"claude-haiku-5-5"}),
    );
    choose(&mut dispatcher, &mut admin, Some("model-b"), None);

    let row =
        |id: &str| json!({"scopeId":id,"conversations":{"count":1,"more":false},"entities":0});
    let mut scopes = [scope.as_str(), other.as_str()];
    scopes.sort_unstable();
    assert_eq!(
        outdated(&mut dispatcher, &mut system, &json!({})),
        json!({"items":scopes.map(row)})
    );
    assert_eq!(
        outdated(&mut dispatcher, &mut system, &json!({"scopeId":other})),
        json!({"items":[row(&other)]})
    );
    assert_eq!(
        outdated(&mut dispatcher, &mut scoped, &json!({})),
        json!({"items":[row(&scope)]})
    );
    choose(&mut dispatcher, &mut admin, None, None);
    assert_eq!(outdated(&mut dispatcher, &mut system, &json!({})), empty);
}

#[test]
fn outdated_knowledge_caps_counts_at_100_including_conversations_without_topics() {
    let (_home, paths) = home();
    let (mut dispatcher, mut admin) = admin_worker(&paths, None, None);
    let scope = project(&mut dispatcher, &mut admin, "work");
    configure(&mut dispatcher, &mut admin, true, false);
    for i in 0..101 {
        publish_conversation(
            &dispatcher,
            &scope,
            &format!("Beacon note {i}"),
            r#"{"topics":[],"entities":[]}"#,
            |_| (100_000, reply("").generator_id),
        );
    }
    let mut scoped = dashboard_session(&mut dispatcher, "scoped", Some(&scope));
    assert_eq!(
        outdated(&mut dispatcher, &mut scoped, &json!({})),
        json!({"items":[{"scopeId":scope,"conversations":{"count":100,"more":true},"entities":0}]})
    );
}

#[test]
fn outdated_knowledge_checks_dashboard_scope_and_rejects_non_admin_cli() {
    let (_home, paths) = home();
    let (mut dispatcher, mut admin) = admin_worker(&paths, None, None);
    let scope = project(&mut dispatcher, &mut admin, "work");
    let other = project(&mut dispatcher, &mut admin, "other");
    let mut scoped = dashboard_session(&mut dispatcher, "scoped", Some(&scope));
    let envelope = json!({"schemaVersion":1,"operation":OUTDATED,"input":{"scopeId":other}});
    assert_error(
        "SCOPE_DENIED",
        &send(&mut dispatcher, &mut scoped, DASHBOARD_ADMIN, envelope),
    );

    let mut global = dashboard_session(&mut dispatcher, "global-admin", None);
    let envelope = json!({"schemaVersion":1,"operation":OUTDATED,"input":{}});
    assert_error(
        "SCOPE_DENIED",
        &send(&mut dispatcher, &mut global, DASHBOARD_ADMIN, envelope),
    );
    for kind in ["scoped", "system-read"] {
        let mut session = cli(&mut dispatcher, kind);
        assert_error(
            "SCOPE_DENIED",
            &send(&mut dispatcher, &mut session, OUTDATED, json!({})),
        );
    }
}

#[test]
fn usage_intervals_rejects_unordered_bounds_even_when_storage_is_unavailable() {
    let (_home, paths) = home();
    let mut dispatcher = CoreDispatcher::new(&paths, Storage::Unavailable { kind: "Corrupt" });
    let mut dashboard = dashboard_session(&mut dispatcher, "system-read", None);
    let response = send(
        &mut dispatcher,
        &mut dashboard,
        "dashboard.admin.execute.v1",
        json!({
            "schemaVersion":1,
            "operation":"admin.usage.intervals",
            "input":{"bounds":["2026-11-01T00:00:00Z","2026-11-01T01:00:00+01:00"]}
        }),
    );
    assert_error("INVALID_ARGUMENT", &response);
    assert_eq!(response["error"]["code"], -32602);
}

#[test]
fn usage_reports_readable_scopes_in_half_open_intervals() {
    use memnive_core::{CallId, LlmCallResult, LlmUsageRecord, TargetKey};

    let (_home, paths) = home();
    let (mut dispatcher, mut admin) = admin_worker(&paths, None, None);
    let second = project(&mut dispatcher, &mut admin, "second");
    let first = project(&mut dispatcher, &mut admin, "first");
    for (scope, started_at, batch) in [
        (&first, 1000, false),
        (&first, 2000, false),
        (&first, 2000, true),
        (&second, 2000, false),
    ] {
        dispatcher
            .core()
            .unwrap()
            .record_llm_usage(
                &LlmUsageRecord {
                    batch,
                    call_id: CallId::from_bytes(*Uuid::new_v4().as_bytes()),
                    stage: Stage::Plan,
                    scope_id: scope.parse().unwrap(),
                    target_key: TargetKey::from_bytes([1; 32]),
                    provider_id: "provider".into(),
                    model_id: "model".into(),
                    started_at,
                    duration_ms: 4,
                    result: LlmCallResult::Completed,
                    input_tokens: Some(7),
                    output_tokens: Some(2),
                    cached_input_tokens: None,
                    reasoning_output_tokens: None,
                },
                &Cancel::new(),
            )
            .unwrap();
    }

    let bounds = json!([
        "1970-01-01T00:00:01Z",
        "1970-01-01T00:00:01.500000Z",
        "1970-01-01T09:00:02+09:00",
        "1970-01-01T00:00:03Z"
    ]);
    let row = |scope: &str, interval: usize, batch: bool| {
        json!({
            "scopeId":scope, "interval":interval, "batch":batch,
            "stage":"plan", "modelId":"model", "completed":true,
            "calls":1, "durationMs":4, "inputTokens":7, "outputTokens":2,
            "cachedInputTokens":0, "reasoningOutputTokens":0
        })
    };
    let method = "admin.usage.intervals";
    let envelope = |input| json!({"schemaVersion":1,"operation":method,"input":input});
    for (kind, scope, expected) in [
        (
            "system-read",
            None,
            json!([
                row(&first, 0, false),
                row(&first, 2, false),
                row(&first, 2, true),
                row(&second, 2, false)
            ]),
        ),
        ("scoped", Some(&second), json!([row(&second, 2, false)])),
    ] {
        let mut dashboard = dashboard_session(&mut dispatcher, kind, scope.map(String::as_str));
        for (input, items) in [
            (json!({"bounds":bounds}), expected),
            (
                json!({"bounds":bounds,"scopeId":second}),
                json!([row(&second, 2, false)]),
            ),
        ] {
            let response = send(
                &mut dispatcher,
                &mut dashboard,
                "dashboard.admin.execute.v1",
                envelope(input),
            );
            assert_eq!(
                returned(method, &response["result"]),
                json!({"items":items}),
                "{response}"
            );
        }
        if scope.is_some() {
            let denied = send(
                &mut dispatcher,
                &mut dashboard,
                "dashboard.admin.execute.v1",
                envelope(json!({"scopeId":first, "bounds":bounds})),
            );
            assert_error("SCOPE_DENIED", &denied);
        }
    }
}

#[test]
fn llm_retries_log_rejections_for_both_marked_and_saved_plans() {
    for (saved, invalid_replies) in [(false, 3), (true, 1)] {
        let (_home, paths) = home();
        let attempts = AtomicUsize::new(0);
        let generator = if saved {
            generator(move |request, _| match request.stage {
                Stage::Plan if attempts.fetch_add(1, Ordering::SeqCst) == 0 => Ok(reply("{}")),
                Stage::Plan => Ok(reply(&plan_reply("A saved after retry"))),
                Stage::Contents => Ok(reply(r#"{"topics":[],"entities":[]}"#)),
                Stage::Entity => unreachable!("Entity work needs an Embedding Provider"),
            })
        } else {
            generator(move |_, _| {
                if attempts.fetch_add(1, Ordering::SeqCst) == 0 {
                    return Err(ApiErrorKind::Connection.into());
                }
                Ok(reply("{}"))
            })
        };
        let vectors = !saved;
        let fake = vectors.then(|| embedder(|texts, _| Ok(vec![vec![1.0, 0.0]; texts.len()])));
        let (mut dispatcher, mut admin) = admin_worker(&paths, Some(generator), fake);
        let mut system = cli(&mut dispatcher, "system-read");
        let scope = configured_project(&mut dispatcher, &mut admin, "target", true, vectors);
        ready_now(&dispatcher);
        save(&dispatcher, &scope, "invalid response test");
        let threads = dispatcher.start_work().unwrap();
        if !saved {
            wait_for_calls(&dispatcher, &scope, 1);
            assert_eq!(plan_pending(&dispatcher, &scope), 1);
            let plan = wait_for_plan(&mut dispatcher, &mut system, &scope, |plan| {
                plan["nextAttemptAt"].is_string()
            });
            assert!(plan.get("blocked").is_none(), "{plan}");
        }
        wait_until(|| plan_pending(&dispatcher, &scope) == 0);
        drop(threads);
        let work = scope_work(&mut dispatcher, &mut system, &scope);
        let plan = work_item(&work, "llm", "stage", "plan");
        if saved {
            assert_eq!(plan["pending"]["count"], 0);
            assert!(plan.get("blocked").is_none(), "{plan}");
        } else {
            let usage = call(
                &mut dispatcher,
                &mut admin,
                "admin.usage.show",
                json!({"scopeId":scope}),
            );
            let items = usage["items"].as_array().unwrap();
            assert!(
                items
                    .iter()
                    .any(|item| item["completed"] == false && item["calls"] == 1)
            );
            assert!(
                items
                    .iter()
                    .any(|item| item["completed"] == true && item["calls"] == 3)
            );
            assert_eq!(plan["blocked"]["code"], "INVALID_RESPONSE");
        }
        let log = call(
            &mut dispatcher,
            &mut admin,
            "admin.worker.logs",
            json!({"level":"warning"}),
        );
        let items = log["items"].as_array().unwrap();
        // Another generation lane can take the work after any rejected reply,
        // so the rejections of one work item may be logged in several entries.
        let mut codes = Vec::new();
        for rejection in items
            .iter()
            .filter(|item| item["code"] == "RESPONSE_REJECTED")
        {
            assert_eq!(
                rejection["work"],
                json!({"kind":"llm","scopeId":scope,"stage":"plan"})
            );
            let message = rejection["message"].as_str().unwrap();
            let listed = message
                .strip_prefix("AI responses could not be saved: ")
                .expect("rejection codes");
            codes.extend(listed.split(", "));
        }
        assert_eq!(codes, vec!["JSON_INVALID"; invalid_replies]);
        if saved {
            assert!(!items.iter().any(|item| item["code"] == "INVALID_RESPONSE"));
        } else {
            let marked = log["items"]
                .as_array()
                .unwrap()
                .iter()
                .find(|item| item["code"] == "INVALID_RESPONSE")
                .expect("the final invalid response is marked");
            assert_eq!(
                marked["work"],
                json!({"kind":"llm","scopeId":scope,"stage":"plan"})
            );

            let result = call(
                &mut dispatcher,
                &mut admin,
                "admin.work.retry",
                json!({"scopeId":scope,"kind":"llm","stage":"plan"}),
            );
            assert_eq!(result["cleared"], 1);
            assert_eq!(plan_pending(&dispatcher, &scope), 1);
        }
    }
}

#[test]
fn llm_permission_revoked_after_work_is_taken_prevents_send() {
    let (_home, paths) = home();
    let (prepared, observed) = mpsc::channel();
    let (proceed, resumes) = mpsc::channel();
    let resumes = Mutex::new(resumes);
    let sends = Arc::new(AtomicUsize::new(0));
    let send_count = sends.clone();
    let generator = Arc::new(FakeGenerator {
        input_limit_bytes: 100_000,
        prepare_plan: Some(Box::new(move || {
            prepared.send(()).unwrap();
            resumes.lock().unwrap().recv_timeout(WAIT).unwrap();
        })),
        send: move |_: &LlmRequest, _: &Cancel| {
            send_count.fetch_add(1, Ordering::SeqCst);
            Ok(reply(r#"{"claims":[]}"#))
        },
    });
    let (mut dispatcher, mut admin) = admin_worker(&paths, Some(generator), None);
    let scope = configured_project(&mut dispatcher, &mut admin, "target", true, false);
    ready_now(&dispatcher);
    save(&dispatcher, &scope, "taken before grant revocation");
    let threads = dispatcher.start_work().unwrap();
    observed.recv_timeout(WAIT).unwrap();
    permit(&mut dispatcher, &mut admin, &scope, false, false);
    proceed.send(()).unwrap();
    drop(threads);
    assert_eq!(sends.load(Ordering::SeqCst), 0);
    assert_eq!(plan_pending(&dispatcher, &scope), 1);
}

#[test]
fn empty_knowledge_diagnostic_requires_a_knowledge_only_selection() {
    let (_home, paths) = home();
    let mut dispatcher = open(&paths);
    let mut session = scoped(&mut dispatcher, access(&["global"], &[], None));
    let claim_only = json!([{"code":"KNOWLEDGE_EMPTY","values":{"kinds":["claim"]}}]);
    let mixed_targets = json!({"memory":true,"claim":true,"topic":false,"entity":false});
    let claim_target = json!({"memory":false,"claim":true,"topic":false,"entity":false});
    for (method, input, diagnostics) in [
        ("memory.search", json!({"query":"Beacon"}), json!([])),
        (
            "memory.search",
            json!({"query":"Beacon","scope":{"kinds":["claim","memory"]}}),
            json!([]),
        ),
        (
            "memory.search",
            json!({"query":"Beacon","scope":{"kinds":["claim"]}}),
            claim_only.clone(),
        ),
        ("memory.find", json!({"words":"Beacon"}), json!([])),
        (
            "memory.find",
            json!({"words":"Beacon","targets":mixed_targets}),
            json!([]),
        ),
        (
            "memory.find",
            json!({"words":"Beacon","targets":claim_target}),
            claim_only,
        ),
    ] {
        let page = call(&mut dispatcher, &mut session, method, input);
        assert_eq!(page["hits"], json!([]), "{method}: {page}");
        assert_eq!(page["diagnostics"], diagnostics, "{method}: {page}");
    }
}

#[test]
fn empty_knowledge_diagnostic_uses_readable_scopes_and_the_result_snapshot() {
    let (_home, paths) = home();
    let mut dispatcher = open(&paths);
    let mut admin = cli(&mut dispatcher, "global-admin");
    let work = project(&mut dispatcher, &mut admin, "work");
    let outside = project(&mut dispatcher, &mut admin, "outside");
    let mut session = scoped(&mut dispatcher, access(&["work"], &[], None));
    publish_claims_without_entities(&dispatcher, &outside);
    let before = call(
        &mut dispatcher,
        &mut session,
        "memory.find",
        json!({"words":"Beacon"}),
    );
    publish_claims_without_entities(&dispatcher, &work);

    for (method, word_field, mut input) in [
        (
            "memory.search",
            "query",
            json!({"scope":{"kinds":["claim"]}}),
        ),
        (
            "memory.find",
            "words",
            json!({"targets":{"memory":false,"claim":true,"topic":false,"entity":false}}),
        ),
    ] {
        input[word_field] = json!("Beacon");
        let mut historical = input.clone();
        historical["knownAt"] = before["knownAt"].clone();
        let page = call(&mut dispatcher, &mut session, method, historical);
        assert_eq!(page["hits"], json!([]), "{method}: {page}");
        assert_eq!(
            page["diagnostics"],
            json!([{"code":"KNOWLEDGE_EMPTY","values":{"kinds":["claim"]}}]),
            "{method}: {page}"
        );

        let matched = call(&mut dispatcher, &mut session, method, input.clone());
        assert_eq!(
            matched["hits"][0]["ref"]["kind"], "claim",
            "{method}: {matched}"
        );
        assert_eq!(matched["diagnostics"], json!([]), "{method}: {matched}");

        input[word_field] = json!("unrelated");
        let missed = call(&mut dispatcher, &mut session, method, input);
        assert_eq!(missed["hits"], json!([]), "{method}: {missed}");
        assert_eq!(missed["diagnostics"], json!([]), "{method}: {missed}");
    }

    for (method, input) in [
        (
            "memory.search",
            json!({"query":"Beacon","scope":{"kinds":["topic","entity"]}}),
        ),
        (
            "memory.find",
            json!({"words":"Beacon","targets":{"memory":false,"claim":false,"topic":true,"entity":true}}),
        ),
    ] {
        let page = call(&mut dispatcher, &mut session, method, input);
        assert_eq!(page["hits"], json!([]), "{method}: {page}");
        assert_eq!(
            page["diagnostics"],
            json!([{"code":"KNOWLEDGE_EMPTY","values":{"kinds":["topic","entity"]}}]),
            "{method}: {page}"
        );
    }
}

#[test]
fn vectors_and_query_use_scope_permissions_and_search_falls_back() {
    let (_home, paths) = home();
    let sent = Arc::new(Mutex::new(Vec::new()));
    let requests = sent.clone();
    let fake = embedder(move |texts, _| {
        requests
            .lock()
            .unwrap()
            .extend(texts.iter().map(|text| (*text).to_owned()));
        if texts == ["lexical"] {
            return Err(ApiErrorKind::Timeout.into());
        }
        Ok(vec![vec![1.0, 0.0]; texts.len()])
    });
    let (mut dispatcher, mut admin) = admin_worker(&paths, None, Some(fake.clone()));
    let mut system = cli(&mut dispatcher, "system-read");
    let allowed = project(&mut dispatcher, &mut admin, "allowed");
    let denied = project(&mut dispatcher, &mut admin, "denied");
    configure(&mut dispatcher, &mut admin, false, true);
    permit(&mut dispatcher, &mut admin, &allowed, false, true);
    save(&dispatcher, &allowed, "lexical test record");
    save(&dispatcher, &denied, "private");
    let threads = dispatcher.start_work().unwrap();
    let pending =
        |scope: &str| missing_memory(dispatcher.core().unwrap(), &fake.target(), scope, 100);
    wait_until(|| pending(&allowed) == 0);
    assert_eq!(pending(&denied), 1);
    drop(threads);
    assert_eq!(*sent.lock().unwrap(), ["lexical test record"]);
    let semantic = call(
        &mut dispatcher,
        &mut system,
        "memory.search",
        json!({"query":"unrelated","scopes":[allowed,denied]}),
    );
    assert_eq!(semantic["searchRoute"]["semantic"], "available");
    assert_eq!(semantic["hits"][0]["scopeId"], allowed);
    assert_eq!(semantic["hits"][0]["similarity"], 1.0);
    let disabled = call(
        &mut dispatcher,
        &mut system,
        "memory.search",
        json!({"query":"private","scopes":[denied]}),
    );
    assert_eq!(disabled["searchRoute"]["semantic"], "disabled");
    assert_eq!(disabled["hits"][0]["scopeId"], denied);
    assert!(!sent.lock().unwrap().iter().any(|text| text == "private"));

    let fallback = call(
        &mut dispatcher,
        &mut system,
        "memory.search",
        json!({"query":"lexical","scopes":[allowed]}),
    );
    assert_eq!(fallback["searchRoute"]["semantic"], "unavailable");
    assert_eq!(fallback["diagnostics"][0]["code"], "TIMEOUT");
    assert_eq!(fallback["hits"][0]["scopeId"], allowed);
    assert!(fallback["hits"][0].get("similarity").is_none());
}

#[test]
fn searches_reuse_query_vectors_until_cleared_or_disabled() {
    let (_home, paths) = home();
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let fake = embedder(move |texts, _| {
        count.fetch_add(1, Ordering::SeqCst);
        Ok(vec![vec![1.0, 0.0]; texts.len()])
    });
    let (mut dispatcher, mut admin) = admin_worker(&paths, None, Some(fake.clone()));
    let mut system = cli(&mut dispatcher, "system-read");
    let scope = configured_project(&mut dispatcher, &mut admin, "cache", false, true);
    save(&dispatcher, &scope, "record");
    seed_vector_step(
        dispatcher.core().unwrap(),
        scope.parse().unwrap(),
        fake.as_ref(),
        1,
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let mut search = |dispatcher: &mut CoreDispatcher<'_>, expected_calls| {
        let result = call(
            dispatcher,
            &mut system,
            "memory.search",
            json!({"query":"query","scopes":[scope]}),
        );
        assert_eq!(result["searchRoute"]["semantic"], "available");
        assert_eq!(result["hits"][0]["similarity"], 1.0);
        assert_eq!(calls.load(Ordering::SeqCst), expected_calls);
    };
    search(&mut dispatcher, 2);
    search(&mut dispatcher, 2);
    assert_eq!(
        call(
            &mut dispatcher,
            &mut admin,
            "admin.search.cache.clear",
            json!({})
        ),
        json!({"cleared":true})
    );
    search(&mut dispatcher, 3);

    let disable = json!({"configPatch":{"queryVectorCache":false}});
    let mut preview = disable.clone();
    preview["dryRun"] = json!(true);
    call(&mut dispatcher, &mut admin, "admin.config.init", preview);
    search(&mut dispatcher, 3);
    let enable = json!({"configPatch":{"queryVectorCache":true}});
    call(
        &mut dispatcher,
        &mut admin,
        "admin.config.init",
        enable.clone(),
    );
    search(&mut dispatcher, 3);
    call(&mut dispatcher, &mut admin, "admin.config.reset", json!({}));
    search(&mut dispatcher, 3);

    call(&mut dispatcher, &mut admin, "admin.config.init", disable);
    search(&mut dispatcher, 4);
    search(&mut dispatcher, 5);
    call(&mut dispatcher, &mut admin, "admin.config.init", enable);
    search(&mut dispatcher, 6);
    search(&mut dispatcher, 6);
}

#[test]
fn background_storage_errors_do_not_flood_the_worker_log() {
    let (_home, paths) = home();
    let fake = embedder(|_, _| panic!("the Core fails before the provider call"));
    let target = fake.target();
    let (mut dispatcher, mut admin) = admin_worker(&paths, None, Some(fake));
    let scope = configured_project(&mut dispatcher, &mut admin, "target-mismatch", false, true);
    save(
        &dispatcher,
        &scope,
        "record for a conflicting Vector target",
    );

    let core = dispatcher.core().unwrap();
    let cancel = Cancel::new();
    let scope = scope.parse().unwrap();
    let conflicting = FakeEmbedder {
        target: VectorTarget {
            dimensions: 1,
            ..target
        },
        send: |texts: &[&str], _: &Cancel| Ok(vec![vec![1.0]; texts.len()]),
    };
    let report = seed_vector_step(core, scope, &conflicting, 1);
    assert_eq!(
        report.outcome,
        VectorStepOutcome::Saved {
            saved: 1,
            marked: vec![]
        }
    );
    assert!(matches!(
        core.count_missing_vectors(&target, VectorSubject::Memory, &[scope], 1, &cancel),
        Err(memnive_core::Error::VectorTargetMismatch)
    ));

    let logs = paths.root.join("logs");
    let count_errors = || {
        let _log_guard = dispatcher.work.lock_logs();
        logged(&logs, "WORK_STORAGE_ERROR").len()
    };
    let threads = dispatcher.start_work().unwrap();
    wait_until(|| count_errors() > 0);
    thread::sleep(Duration::from_millis(700));
    drop(threads);
    let errors = count_errors();
    assert!((1..=2).contains(&errors), "logged {errors} storage errors");
}

#[test]
fn provider_test_defers_the_probe_until_after_dispatch() {
    let (_home, paths) = home();
    let mut dispatcher = setup(&paths, None, None);
    Arc::get_mut(&mut dispatcher.work).unwrap().generation_probe = Some(Ok(()));
    let mut admin = cli(&mut dispatcher, "global-admin");
    configure(&mut dispatcher, &mut admin, true, false);
    let method = "admin.provider.test";
    let request = request(method, json!({"providerId":GENERATION}), Uuid::now_v7());

    let (response, deferred) = runtime::receive(&mut admin, &mut dispatcher, &request).unwrap();
    assert_eq!(
        dispatcher.provider_health()[0]["observation"]["state"],
        "unknown"
    );
    let response = runtime::tests::run_deferred(
        &dispatcher,
        deferred.unwrap(),
        response,
        &request,
        dispatcher.cancel.clone(),
        None,
    );
    assert_eq!(
        returned(method, &response),
        json!({"providerId":GENERATION,"status":"passed"})
    );
    assert_eq!(
        dispatcher.provider_health()[0]["observation"]["state"],
        "ok"
    );
}

fn serve_embedding(
    listener: &std::net::TcpListener,
    expected_key: Option<&str>,
    vector: &[f32],
) -> Value {
    use std::io::{BufRead, BufReader, Write};
    let (mut stream, _) = listener.accept().unwrap();
    let mut reader = BufReader::new(&stream);
    let mut line = String::new();
    let mut authorization = None;
    loop {
        line.clear();
        assert_ne!(reader.read_line(&mut line).unwrap(), 0);
        if line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("authorization")
        {
            authorization = Some(value.trim().to_owned());
        }
    }
    assert!(authorization == expected_key.map(|key| format!("Bearer {key}")));
    let request = serde_json::Deserializer::from_reader(reader)
        .into_iter::<Value>()
        .next()
        .unwrap()
        .unwrap();
    let body = json!({"data":[{"index":0,"embedding":vector}]}).to_string();
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    request
}

#[test]
fn provider_probe_reports_detected_embedding_dimensions() {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = thread::spawn(move || {
        for key in [Some(KEY), None, Some("synthetic-probe"), Some(KEY), None] {
            let request = serve_embedding(&listener, key, &[0.0, 1.0, 0.0]);
            assert_eq!(request["input"], json!(["memnive"]));
        }
    });
    let (_home, paths) = home();
    let (mut dispatcher, mut admin) = admin_worker(&paths, None, None);
    let mut configuration = embedding(EMBEDDING, port);
    configuration["apiKey"] = json!(KEY);
    call(
        &mut dispatcher,
        &mut admin,
        "admin.provider.add",
        configuration.clone(),
    );
    configuration.as_object_mut().unwrap().remove("apiKey");
    configuration.as_object_mut().unwrap().remove("providerId");
    configuration.as_object_mut().unwrap().remove("dimensions");
    let test = "admin.provider.test";
    let discovered = call(
        &mut dispatcher,
        &mut admin,
        test,
        json!({"providerId":EMBEDDING,"configuration":configuration}),
    );
    assert_eq!(
        discovered,
        json!({"providerId":EMBEDDING,"status":"passed","dimensions":3})
    );
    configuration["apiKey"] = Value::Null;
    configuration["dimensions"] = json!(3);
    assert_eq!(
        call(
            &mut dispatcher,
            &mut admin,
            test,
            json!({"providerId":EMBEDDING,"configuration":configuration})
        ),
        json!({"providerId":EMBEDDING,"status":"passed"})
    );
    configuration["apiKey"] = json!("synthetic-probe");
    configuration["dimensions"] = json!(2);
    let mismatch = json!({"providerId":EMBEDDING,"status":"failed",
        "diagnostic":{"code":"DIMENSION_MISMATCH","providerKind":"http_embedding"}});
    assert_eq!(
        call(
            &mut dispatcher,
            &mut admin,
            test,
            json!({"providerId":EMBEDDING,"configuration":configuration})
        ),
        mismatch
    );
    let list = call(
        &mut dispatcher,
        &mut admin,
        "admin.provider.list",
        json!({}),
    );
    assert_eq!(list["items"][0]["observation"]["state"], "unknown");
    assert_eq!(
        call(
            &mut dispatcher,
            &mut admin,
            test,
            json!({"providerId":EMBEDDING})
        ),
        mismatch
    );
    let list = call(
        &mut dispatcher,
        &mut admin,
        "admin.provider.list",
        json!({}),
    );
    assert_eq!(
        list["items"][0]["observation"]["failureCode"],
        "DIMENSION_MISMATCH"
    );
    assert_eq!(list["items"][0]["dimensions"], 2);
    let mut matching = embedding("matching", port);
    matching["dimensions"] = json!(3);
    call(&mut dispatcher, &mut admin, "admin.provider.add", matching);
    assert_eq!(
        call(
            &mut dispatcher,
            &mut admin,
            test,
            json!({"providerId":"matching"})
        ),
        json!({"providerId":"matching","status":"passed"})
    );
    server.join().unwrap();
}

#[test]
fn dashboard_provider_credentials_are_global_admin_only_and_separate_from_summaries() {
    let (_home, paths) = home();
    let (mut dispatcher, mut admin) = admin_worker(&paths, None, None);
    let reference = |name: &str| json!({"kind":"environment","variableName":name});
    let custom = reference("CUSTOM_ENV");
    let openai = reference("OPENAI_API_KEY");
    let models = json!([
        {"model":"gpt-6-luna","endpoint":"https://api.openai.com/v1","credential":openai,"credentialState":"available"},
        {"model":"claude-haiku-5-5","endpoint":"https://api.anthropic.com","credential":reference("ANTHROPIC_API_KEY"),"credentialState":"missing"}
    ]);
    let mut keyed_embedding = embedding("d", 40321);
    keyed_embedding["credential"] = openai.clone();
    let mut saved_embedding = embedding("e", 40321);
    saved_embedding["apiKey"] = json!(KEY);
    for configuration in [
        keyed_embedding,
        saved_embedding,
        json!({"providerId":"b","kind":"generation","model":"gpt-6-luna"}),
        embedding("c", 40321),
        json!({"providerId":"a","kind":"generation","model":"gpt-6-luna","credential":custom}),
    ] {
        let added = call(
            &mut dispatcher,
            &mut admin,
            "admin.provider.add",
            configuration,
        );
        assert!(added.get("credential").is_none());
        assert!(added.get("generationModels").is_none());
        assert!(!added.to_string().contains(KEY));
    }
    let mut input = json!({"limit":1});
    for id in ["a", "b", "c", "d", "e"] {
        let page = call(
            &mut dispatcher,
            &mut admin,
            "admin.provider.list",
            input.clone(),
        );
        assert!(page.get("generationModels").is_none());
        assert_eq!(page["items"][0]["providerId"], id);
        assert!(page["items"][0].get("credential").is_none());
        assert!(!page.to_string().contains(KEY));
        input["cursor"] = page["nextCursor"].clone();
    }

    let operation = "admin.provider.credentials";
    let cli_credentials = call(&mut dispatcher, &mut admin, operation, json!({}));
    let scope = project(&mut dispatcher, &mut admin, "provider-credentials");
    for kind in ["scoped", "system-read", "global-admin"] {
        let mut dashboard =
            dashboard_session(&mut dispatcher, kind, (kind == "scoped").then_some(&scope));
        let response = send(
            &mut dispatcher,
            &mut dashboard,
            "dashboard.admin.execute.v1",
            json!({"schemaVersion":1,"operation":operation,"input":{}}),
        );
        if kind == "global-admin" {
            let credentials = returned(operation, &response["result"]);
            assert_eq!(cli_credentials, credentials);
            assert_eq!(
                credentials,
                json!({"generationModels":models,"providers":[
                    {"providerId":"a","credential":custom,"credentialState":"missing"},
                    {"providerId":"b","credential":openai,"credentialState":"available"},
                    {"providerId":"d","credential":openai,"credentialState":"available"},
                    {"providerId":"e","credentialState":"saved"}
                ]})
            );
            assert!(!credentials.to_string().contains(KEY));
        } else {
            assert_error("SCOPE_DENIED", &response);
        }
    }
}

#[test]
fn dashboard_provider_remove_requires_global_admin_and_current_revision() {
    let (_home, paths) = home();
    let (mut dispatcher, mut admin) = admin_worker(&paths, None, None);
    call(
        &mut dispatcher,
        &mut admin,
        "admin.provider.add",
        embedding(EMBEDDING, 40321),
    );
    let scope = project(&mut dispatcher, &mut admin, "provider-settings");
    let revision = dispatcher.config().unwrap().revision;
    let method = "dashboard.admin.execute.v1";
    let envelope = |revision| {
        json!({"schemaVersion":1,"operation":"admin.provider.remove",
        "expectedConfigRevision":revision,"input":{"providerId":EMBEDDING}})
    };
    for kind in ["scoped", "system-read", "global-admin"] {
        let mut dashboard =
            dashboard_session(&mut dispatcher, kind, (kind == "scoped").then_some(&scope));
        if kind == "global-admin" {
            assert_error(
                "CONFLICT",
                &send(
                    &mut dispatcher,
                    &mut dashboard,
                    method,
                    envelope(revision + 1),
                ),
            );
            let removed = send(&mut dispatcher, &mut dashboard, method, envelope(revision));
            assert_eq!(
                returned("admin.provider.remove", &removed["result"])["status"],
                "removed"
            );
        } else {
            assert_error(
                "SCOPE_DENIED",
                &send(&mut dispatcher, &mut dashboard, method, envelope(revision)),
            );
        }
    }
}

#[test]
fn admin_error_reason_for_registered_and_removed_provider_ids() {
    let (_home, paths) = home();
    let (mut dispatcher, mut admin) = admin_worker(&paths, None, None);
    let provider = json!({"providerId":GENERATION,"kind":"generation","model":"gpt-6-luna"});
    call(
        &mut dispatcher,
        &mut admin,
        "admin.provider.add",
        provider.clone(),
    );
    for (remove, reason) in [(false, "PROVIDER_EXISTS"), (true, "PROVIDER_REMOVED")] {
        if remove {
            call(
                &mut dispatcher,
                &mut admin,
                "admin.provider.remove",
                json!({"providerId":GENERATION}),
            );
        }
        let rejected = send(
            &mut dispatcher,
            &mut admin,
            "admin.provider.add",
            provider.clone(),
        );
        assert_error("CONFLICT", &rejected);
        assert_eq!(rejected["error"]["data"]["reason"], reason);
    }
}

#[test]
fn unavailable_storage_allows_vector_deselection() {
    let (_home, paths) = home();
    let (mut dispatcher, mut admin) = admin_worker(&paths, None, None);
    configure(&mut dispatcher, &mut admin, false, true);
    dispatcher.storage = Storage::Unavailable { kind: "InUse" };
    let revision = dispatcher.config().unwrap().revision;

    let applied = choose(&mut dispatcher, &mut admin, None, None);
    assert_eq!(applied["status"], "applied");
    let committed = dispatcher.config().unwrap();
    assert_eq!(committed.provider_selection.vector, None);
    assert_eq!(committed.revision, revision + 1);
}

#[test]
fn restarted_vector_lane_retries_cleanup_while_processing_the_selected_target() {
    let (_home, paths) = home();
    let current = embedder(|texts, _| Ok(vec![vec![1.0, 0.0]; texts.len()]));
    let stale = FakeEmbedder {
        target: VectorTarget {
            id: TargetId::from_bytes([3; 32]),
            ..current.target()
        },
        send: |texts: &[&str], _: &Cancel| Ok(vec![vec![1.0, 0.0]; texts.len()]),
    };
    let (mut dispatcher, mut admin) = admin_worker(&paths, None, Some(current.clone()));
    let scope = configured_project(&mut dispatcher, &mut admin, "restart-cleanup", false, true);
    save(&dispatcher, &scope, "saved before restart");
    let scope = scope.parse().unwrap();
    let core = dispatcher.core().unwrap();
    seed_vector_step(core, scope, &stale, 1);
    drop(dispatcher);

    let dispatcher = setup(&paths, None, Some(current.clone()));
    let db = rusqlite::Connection::open(&paths.database).unwrap();
    db.execute_batch(
        "CREATE TRIGGER fail_cleanup BEFORE DELETE ON vector_target
        BEGIN SELECT RAISE(ABORT, 'cleanup failed'); END;",
    )
    .unwrap();
    let core = dispatcher.core().unwrap();
    let missing = |target: &VectorTarget| {
        core.count_missing_vectors(target, VectorSubject::Memory, &[scope], 2, &Cancel::new())
            .unwrap()
    };
    let threads = dispatcher.start_work().unwrap();
    wait_until(|| missing(&current.target()) == 0);
    assert_eq!(missing(&stale.target), 0);
    // A second wake with the same failure must still let new work finish.
    save(&dispatcher, &scope.to_string(), "saved after restart");
    dispatcher.work.wake_lanes();
    wait_until(|| missing(&current.target()) == 0);
    assert_eq!(missing(&stale.target), 1);

    db.execute_batch("DROP TRIGGER fail_cleanup").unwrap();
    dispatcher.work.wake_lanes();
    wait_until(|| missing(&stale.target) == 2);
    assert_eq!(missing(&current.target()), 0);
    drop(threads);
    assert_eq!(
        logged(&paths.root.join("logs"), "WORK_STORAGE_ERROR").len(),
        1
    );
}

#[cfg(unix)]
#[test]
fn generation_starts_when_the_login_shell_reports_the_key_late() {
    let (home, paths) = home();
    let (mut dispatcher, mut admin) = admin_worker(&paths, None, None);
    let scope = project(&mut dispatcher, &mut admin, "late-key");
    call(
        &mut dispatcher,
        &mut admin,
        "admin.provider.add",
        json!({
            "providerId":GENERATION,"kind":"generation","model":"gpt-6-luna",
            "credential":{"kind":"environment","variableName":"MEMNIVE_TEST_LATE_KEY"}
        }),
    );
    choose(&mut dispatcher, &mut admin, Some(GENERATION), None);
    permit(&mut dispatcher, &mut admin, &scope, true, false);
    save(&dispatcher, &scope, "saved before the key is known");
    ready_now(&dispatcher);
    drop(dispatcher);

    let (called, calls) = mpsc::channel();
    let dispatcher = CoreDispatcher::with_providers(
        &paths,
        Storage::open(&paths),
        Providers {
            environment: None,
            generator: Some(generator(move |_, _| {
                let _ = called.send(());
                Ok(reply(""))
            })),
            embedder: None,
            shell: ShellEnvironment::scripted(
                home.path(),
                r"sleep 0.5; printf 'MEMNIVE_TEST_LATE_KEY=late\000\000' >/dev/fd/20",
                Duration::from_millis(50),
            ),
        },
    );
    let threads = dispatcher.start_work().unwrap();
    calls.recv_timeout(WAIT).unwrap();
    drop(threads);
}

#[test]
fn vector_summary_distinguishes_catalog_failure_from_missing_permission() {
    let (_home, paths) = home();
    let (mut dispatcher, mut admin) = admin_worker(&paths, None, None);
    configure(&mut dispatcher, &mut admin, false, true);
    let mut system = cli(&mut dispatcher, "system-read");
    let allowed = project(&mut dispatcher, &mut admin, "allowed");
    let denied = project(&mut dispatcher, &mut admin, "denied");
    permit(&mut dispatcher, &mut admin, &allowed, false, true);
    permit(&mut dispatcher, &mut admin, &denied, false, false);
    std::fs::write(paths.root.join("providers.v1.json"), "{").unwrap();
    for (scope, expected) in [
        (&allowed, "PROVIDER_UNAVAILABLE"),
        (&denied, "SCOPE_PERMISSION_REQUIRED"),
    ] {
        let work = scope_work(&mut dispatcher, &mut system, scope);
        assert_eq!(
            work_item(&work, "vector", "subject", "memory")["blocked"]["code"],
            expected
        );
    }
}

#[test]
fn selected_vector_retry_reports_a_corrupt_catalog() {
    let (_home, paths) = home();
    let (mut dispatcher, mut admin) = admin_worker(&paths, None, None);
    configure(&mut dispatcher, &mut admin, false, true);
    std::fs::write(paths.root.join("providers.v1.json"), "{").unwrap();
    let response = send(
        &mut dispatcher,
        &mut admin,
        "admin.work.retry",
        json!({"kind":"vector","confirmAllScopes":true}),
    );
    assert_error("PROVIDER_UNAVAILABLE", &response);
    assert_eq!(
        response["error"]["message"],
        "Provider catalog is unavailable"
    );
    let explicit = call(
        &mut dispatcher,
        &mut admin,
        "admin.work.retry",
        json!({"kind":"vector","confirmAllScopes":true,"targetId":"a".repeat(64)}),
    );
    assert_eq!(explicit["cleared"], 0);
}

#[test]
fn selected_vector_retry_requires_a_provider() {
    let (_home, paths) = home();
    let (mut dispatcher, mut admin) = admin_worker(&paths, None, None);
    let response = send(
        &mut dispatcher,
        &mut admin,
        "admin.work.retry",
        json!({"kind":"vector","confirmAllScopes":true}),
    );
    assert_error("INVALID_ARGUMENT", &response);
    assert_eq!(
        response["error"]["message"],
        "No Vector provider is selected"
    );
}

#[test]
fn providers_validate_persist_select_and_remove_and_vector_retry_clears_all_scopes() {
    let (_home, paths) = home();
    let (mut dispatcher, mut admin) = admin_worker(&paths, None, None);
    let first = project(&mut dispatcher, &mut admin, "first");
    let second = project(&mut dispatcher, &mut admin, "second");
    configure(&mut dispatcher, &mut admin, false, true);
    call(
        &mut dispatcher,
        &mut admin,
        "admin.provider.add",
        embedding("next", 40322),
    );
    let added = call(
        &mut dispatcher,
        &mut admin,
        "admin.provider.add",
        json!({
            "providerId":"missing-credential","kind":"generation","model":"claude-haiku-5-5",
            "credential":{"kind":"environment","variableName":"MISSING_FOR_UNIT5"}
        }),
    );
    assert_eq!(added["state"], "disabled");
    assert!(added.get("credential").is_none());
    let tested = call(
        &mut dispatcher,
        &mut admin,
        "admin.provider.test",
        json!({"providerId":"missing-credential"}),
    );
    assert_eq!(tested["status"], "failed");
    assert_eq!(tested["diagnostic"]["code"], "CREDENTIAL_MISSING");
    assert!(tested.get("dimensions").is_none());
    let result = call(
        &mut dispatcher,
        &mut admin,
        "admin.provider.credential.check",
        json!({"kind":"environment","variableName":"OPENAI_API_KEY"}),
    );
    assert_eq!(result, json!({"state":"available"}));
    let listed = call(
        &mut dispatcher,
        &mut admin,
        "admin.provider.list",
        json!({"limit":1}),
    );
    assert_eq!(listed["selection"]["vector"], EMBEDDING);
    assert!(listed["nextCursor"].is_string());
    assert_error(
        "CONFLICT",
        &send(
            &mut dispatcher,
            &mut admin,
            "admin.provider.remove",
            json!({"providerId":EMBEDDING}),
        ),
    );

    let catalog = paths.root.join("providers.v1.json");
    let provider = crate::providers::registry::Registry::new(&catalog)
        .get(EMBEDDING)
        .unwrap()
        .unwrap();
    let target = dispatcher.work.target(&provider);
    let cancel = Cancel::new();
    for scope in [&first, &second] {
        save(&dispatcher, scope, "first body");
        let rejected = save(&dispatcher, scope, "second body");
        let fake = FakeEmbedder {
            target,
            send: |texts: &[&str], _: &Cancel| {
                Ok(texts
                    .iter()
                    .map(|&text| {
                        if text == "second body" {
                            vec![0.0, 0.0]
                        } else {
                            vec![1.0, 0.0]
                        }
                    })
                    .collect())
            },
        };
        let report = seed_vector_step(dispatcher.core().unwrap(), scope.parse().unwrap(), &fake, 8);
        assert_eq!(
            report.outcome,
            VectorStepOutcome::Saved {
                saved: 1,
                marked: vec![(VectorSubjectId::Memory(rejected), VectorMark::NotComparable)]
            }
        );
    }
    let target_id = crate::encoding::hex(target.id.as_bytes());
    permit(&mut dispatcher, &mut admin, &first, false, true);
    let mut system = cli(&mut dispatcher, "system-read");
    let work = scope_work(&mut dispatcher, &mut system, &first);
    assert_eq!(
        work_item(&work, "vector", "subject", "memory")["targetId"],
        target_id
    );
    assert!(
        work_item(&work, "llm", "stage", "plan")
            .get("targetId")
            .is_none()
    );
    assert_error(
        "INVALID_ARGUMENT",
        &send(
            &mut dispatcher,
            &mut admin,
            "admin.work.retry",
            json!({
                "kind":"vector","targetId":target_id,"confirmAllScopes":false,
            }),
        ),
    );
    assert_eq!(
        call(
            &mut dispatcher,
            &mut admin,
            "admin.work.retry",
            json!({"kind":"vector","confirmAllScopes":true})
        )["cleared"],
        2
    );
    assert_eq!(
        call(
            &mut dispatcher,
            &mut admin,
            "admin.work.retry",
            json!({"kind":"vector","targetId":target_id,"confirmAllScopes":true})
        )["cleared"],
        0
    );
    let next = dispatcher.work.target(
        &crate::providers::registry::Registry::new(&catalog)
            .get("next")
            .unwrap()
            .unwrap(),
    );
    let next_embedder = FakeEmbedder {
        target: next,
        send: |texts: &[&str], _: &Cancel| Ok(vec![vec![1.0, 0.0]; texts.len()]),
    };
    seed_vector_step(
        dispatcher.core().unwrap(),
        first.parse().unwrap(),
        &next_embedder,
        8,
    );
    let config_before = dispatcher.config().unwrap().revision;
    let bad = send(
        &mut dispatcher,
        &mut admin,
        "admin.provider.select",
        json!({
            "mode":"apply","confirmedPlanHash":"0".repeat(64),"generation":null,"vector":"next",
            "expectedConfigRevision":config_before
        }),
    );
    assert_error("CONFLICT", &bad);
    assert_eq!(
        choose(&mut dispatcher, &mut admin, None, Some("next"))["configRevision"],
        config_before + 1
    );
    let missing = |target, scope: &str| {
        dispatcher
            .core()
            .unwrap()
            .count_missing_vectors(
                target,
                VectorSubject::Memory,
                &[scope.parse().unwrap()],
                100,
                &cancel,
            )
            .unwrap()
    };
    for scope in [&first, &second] {
        assert_eq!(
            missing(&target, scope),
            1,
            "apply must preserve Vectors in {scope}"
        );
    }
    let threads = dispatcher.start_work().unwrap();
    wait_until(|| {
        [&first, &second]
            .iter()
            .all(|scope| missing(&target, scope) == 2)
    });
    assert_eq!(missing(&next, &first), 0);
    drop(threads);
    let removed = call(
        &mut dispatcher,
        &mut admin,
        "admin.provider.remove",
        json!({"providerId":EMBEDDING}),
    );
    assert_eq!(removed["status"], "removed");
    assert!(!fs::read_to_string(&catalog).unwrap().contains(KEY));
    assert!(
        !fs::read_to_string(paths.root.join("config.json"))
            .unwrap()
            .contains(KEY)
    );
    drop(dispatcher);
    let (mut dispatcher, mut admin) = admin_worker(&paths, None, None);
    let listed = call(
        &mut dispatcher,
        &mut admin,
        "admin.provider.list",
        json!({}),
    );
    assert_eq!(listed["selection"]["vector"], "next");
    assert_eq!(listed["items"].as_array().unwrap().len(), 2);
}

struct TestRuntime {
    client: WorkerClient,
    work: Arc<Work>,
    stopped: mpsc::Receiver<()>,
    thread: Option<thread::JoinHandle<()>>,
}

impl TestRuntime {
    fn start(paths: PlatformPaths, generator: Arc<dyn Generator>) -> Self {
        let (sender, receiver) = mpsc::channel::<Command>();
        let client = WorkerClient::new(sender);
        let runtime_client = client.clone();
        let (ready, started) = mpsc::channel();
        let (done, stopped) = mpsc::channel();
        let thread = thread::spawn(move || {
            let mut dispatcher = setup(&paths, Some(generator), None);
            dispatcher.set_client(runtime_client.clone());
            let work = dispatcher.start_work().unwrap();
            ready.send(dispatcher.work.clone()).unwrap();
            runtime::dispatch_with_capture(
                &mut dispatcher,
                &runtime_client,
                &receiver,
                Some(Duration::from_millis(150)),
                || false,
            );
            runtime::finish_work(&mut dispatcher, &receiver, work);
            done.send(()).unwrap();
        });
        Self {
            client,
            work: started.recv_timeout(WAIT).unwrap(),
            stopped,
            thread: Some(thread),
        }
    }

    fn join(&mut self) {
        self.stopped.recv_timeout(WAIT).unwrap();
        self.thread.take().unwrap().join().unwrap();
    }
}

impl Drop for TestRuntime {
    fn drop(&mut self) {
        self.client.stop();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn seed_runtime(paths: &PlatformPaths) -> String {
    let (mut dispatcher, mut admin) = admin_worker(paths, None, None);
    let scope = configured_project(&mut dispatcher, &mut admin, "background", true, false);
    ready_now(&dispatcher);
    save(&dispatcher, &scope, "idle work");
    scope
}

fn runtime_usage(paths: &PlatformPaths, scope: &str, completed: bool) {
    let core = Core::open(&paths.database).unwrap();
    let scope = scope.parse().unwrap();
    let cancel = Cancel::new();
    let usage = core.llm_usage(scope, Period::default(), &cancel).unwrap();
    if completed {
        assert_eq!(usage.len(), 1);
        assert_eq!(usage[0].calls, 1);
        assert!(usage[0].completed);
    } else {
        assert!(usage.is_empty());
    }
    let status = core
        .llm_work_status(LlmWorkQuery::Plan, &[scope], 100, &cancel)
        .unwrap();
    // A cancelled call must release its lease, not leave the work active.
    let expected = if completed { (0, 0) } else { (1, 0) };
    assert_eq!((status.pending_unleased, status.active_requests), expected);
}

fn pause_call(
    cancel: &Cancel,
    ready: &mpsc::Sender<()>,
    release: Option<&AtomicBool>,
) -> Result<Reply, ApiError> {
    ready.send(()).unwrap();
    wait_until(|| {
        cancel.is_cancelled() || release.is_some_and(|release| release.load(Ordering::SeqCst))
    });
    if cancel.is_cancelled() {
        return Err(ApiErrorKind::Cancelled.into());
    }
    Ok(reply(r#"{"claims":[]}"#))
}

#[test]
fn idle_waits_for_reply_to_be_saved_and_usage_to_be_recorded() {
    let (_home, paths) = home();
    let scope = seed_runtime(&paths);
    let (ready, started) = mpsc::channel();
    let release = Arc::new(AtomicBool::new(false));
    let unblock = release.clone();
    let mut runtime = TestRuntime::start(
        paths.clone(),
        generator(move |_, cancel| pause_call(cancel, &ready, Some(&unblock))),
    );
    started.recv_timeout(WAIT).unwrap();
    wait_until(|| runtime.work.lock().draining);
    assert!(runtime.stopped.try_recv().is_err());
    release.store(true, Ordering::SeqCst);
    runtime.join();
    runtime_usage(&paths, &scope, true);
}

#[test]
fn opening_storage_releases_leases_left_by_an_unfinished_step() {
    let (_home, paths) = home();
    let scope: ScopeId = seed_runtime(&paths).parse().unwrap();
    let cancel = Cancel::new();
    let status = |core: &Core| {
        let status = core
            .llm_work_status(LlmWorkQuery::Plan, &[scope], 100, &cancel)
            .unwrap();
        (status.pending_unleased, status.active_requests)
    };
    {
        let core = Core::open(&paths.database).unwrap();
        let leased = core
            .lease_llm_requests(
                &single_lease(&scope, LlmWorkQuery::Plan, 100_000, reply("").generator_id),
                &cancel,
            )
            .unwrap();
        assert_eq!(leased.requests.len(), 1);
        assert_eq!(status(&core), (0, 1));
    }
    let Storage::Available { core, .. } = Storage::open(&paths) else {
        panic!("storage is unavailable");
    };
    assert_eq!(status(&core), (1, 0));
}

async fn request_connection(
    connection: &mut WorkerConnection,
    method: &str,
    input: Value,
) -> Value {
    connection
        .request(request(method, input, Uuid::now_v7()))
        .await
        .unwrap()
        .value
}

#[tokio::test]
async fn new_connection_cancels_idle_shutdown_and_explicit_stop_cancels_the_call() {
    let (_home, paths) = home();
    let scope = seed_runtime(&paths);
    let (ready, started) = mpsc::channel();
    let mut runtime = TestRuntime::start(
        paths.clone(),
        generator(move |_, cancel| pause_call(cancel, &ready, None)),
    );
    started.recv_timeout(WAIT).unwrap();
    wait_until(|| runtime.work.lock().draining);
    let mut connection = runtime.client.connect().await.unwrap();
    let hello = request_connection(
        &mut connection,
        "system.hello",
        json!({"protocolVersion":1,"connectionKind":"global-admin","client":{"kind":"cli"}}),
    )
    .await;
    assert!(valid_hello_output(&hello["result"]), "{hello}");
    assert!(!runtime.work.lock().draining);
    let result = request_connection(&mut connection, "admin.worker.stop", json!({})).await;
    assert_eq!(result["result"]["ok"], true, "{result}");
    runtime.join();
    runtime_usage(&paths, &scope, false);
}

#[test]
fn restore_cancels_both_workers_and_resumes_with_restored_core() {
    let (_home, paths) = home();
    let (entered, started) = mpsc::channel();
    let (cancelled, observed) = mpsc::channel();
    let generation_count = AtomicUsize::new(0);
    let vector_count = AtomicUsize::new(0);
    let game = |name: &'static str,
                count: &AtomicUsize,
                cancel: &Cancel,
                entered: &mpsc::Sender<&'static str>,
                cancelled: &mpsc::Sender<&'static str>| {
        if count.fetch_add(1, Ordering::SeqCst) == 0 {
            entered.send(name).unwrap();
            wait_until(|| cancel.is_cancelled());
            cancelled.send(name).unwrap();
            return Err(ApiError::new(ApiErrorKind::Cancelled));
        }
        Ok(())
    };
    let generation_started = entered.clone();
    let generation_cancelled = cancelled.clone();
    let fake_generator = generator(move |_, cancel| {
        game(
            "llm",
            &generation_count,
            cancel,
            &generation_started,
            &generation_cancelled,
        )?;
        Ok(reply(r#"{"claims":[]}"#))
    });
    let fake_embedder = embedder(move |texts, cancel| {
        game("vector", &vector_count, cancel, &entered, &cancelled)?;
        Ok(vec![vec![1.0, 0.0]; texts.len()])
    });
    let (mut dispatcher, mut admin) =
        admin_worker(&paths, Some(fake_generator), Some(fake_embedder.clone()));
    let scope = configured_project(&mut dispatcher, &mut admin, "restore", true, true);
    ready_now(&dispatcher);
    save(&dispatcher, &scope, "present in backup");
    let backup = call(
        &mut dispatcher,
        &mut admin,
        "admin.backup.create",
        json!({"kind":"manual"}),
    );
    let plan = call(
        &mut dispatcher,
        &mut admin,
        "admin.backup.restore",
        json!({"backupId":backup["backupId"], "dryRun":true}),
    );
    let threads = dispatcher.start_work().unwrap();
    assert_eq!(
        BTreeSet::from([
            started.recv_timeout(WAIT).unwrap(),
            started.recv_timeout(WAIT).unwrap()
        ]),
        BTreeSet::from(["llm", "vector"])
    );
    assert_eq!(
        call(
            &mut dispatcher,
            &mut admin,
            "admin.backup.restore",
            json!({
                "backupId":backup["backupId"],"confirmedBackupId":backup["backupId"],
                "expectedConfigRevision":plan["configRevision"],"confirmedManifestDigest":plan["manifestDigest"]
            })
        )["status"],
        "restored"
    );
    assert_eq!(
        BTreeSet::from([
            observed.recv_timeout(WAIT).unwrap(),
            observed.recv_timeout(WAIT).unwrap()
        ]),
        BTreeSet::from(["llm", "vector"])
    );
    wait_for_calls(&dispatcher, &scope, 1);
    wait_until(|| plan_pending(&dispatcher, &scope) == 0);
    wait_until(|| {
        missing_memory(
            dispatcher.core().unwrap(),
            &fake_embedder.target(),
            &scope,
            100,
        ) == 0
    });
    drop(threads);
}

#[test]
fn authentication_pauses_generation_until_the_configuration_changes() {
    let (_home, paths) = home();
    let (called, calls) = mpsc::channel();
    let attempts = AtomicUsize::new(0);
    let mut dispatcher = setup(
        &paths,
        Some(generator(move |_, _| {
            called.send(()).unwrap();
            if attempts.fetch_add(1, Ordering::SeqCst) == 0 {
                return Err(ApiErrorKind::Authentication.into());
            }
            Ok(reply(r#"{"claims":[]}"#))
        })),
        None,
    );
    let mut admin = cli(&mut dispatcher, "global-admin");
    let mut system = cli(&mut dispatcher, "system-read");
    let scope = configured_project(&mut dispatcher, &mut admin, "authentication", true, false);
    ready_now(&dispatcher);
    save(&dispatcher, &scope, "authentication stops this work");
    let _threads = dispatcher.start_work().unwrap();
    calls.recv_timeout(WAIT).unwrap();
    wait_for_calls(&dispatcher, &scope, 1);
    let plan = wait_for_plan(&mut dispatcher, &mut system, &scope, |plan| {
        plan["blocked"]["code"] == "AUTHENTICATION_FAILED"
    });
    assert!(plan.get("nextAttemptAt").is_none());
    assert!(matches!(
        calls.recv_timeout(Duration::from_millis(1200)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
    assert_eq!(plan_pending(&dispatcher, &scope), 1);
    let mut dashboard = dashboard_session(&mut dispatcher, "global-admin", None);
    let updated = update_provider(
        &mut dispatcher,
        &mut dashboard,
        &json!({
            "providerId":GENERATION,"kind":"generation","model":"gpt-6-luna","apiKey":"synthetic-new-key"
        }),
    );
    assert_eq!(updated["provider"]["state"], "ready");
    calls.recv_timeout(WAIT).unwrap();
    wait_until(|| plan_pending(&dispatcher, &scope) == 0);
    wait_for_calls(&dispatcher, &scope, 2);
}

#[test]
fn vector_entity_min_similarity_controls_which_entities_core_compares() {
    // Orthogonal vectors have a similarity of 0.5. Only the lower floor admits the pair.
    for (floor, expected_pairs) in [(None, 0), (Some(0.45), 1)] {
        let (_home, paths) = home();
        let fake = embedder(|texts, _| {
            Ok(texts
                .iter()
                .map(|&text| {
                    if text == "Atlas" {
                        vec![1.0, 0.0]
                    } else {
                        vec![0.0, 1.0]
                    }
                })
                .collect())
        });
        let (mut dispatcher, mut admin) = admin_worker(&paths, None, Some(fake.clone()));
        let scope = project(&mut dispatcher, &mut admin, "entities");
        let mut input = embedding(EMBEDDING, 40321);
        if let Some(value) = floor {
            input["entityMinSimilarity"] = json!(value);
        }
        call(&mut dispatcher, &mut admin, "admin.provider.add", input);
        let listed = call(
            &mut dispatcher,
            &mut admin,
            "admin.provider.list",
            json!({}),
        );
        assert_eq!(listed["items"][0]["entityMinSimilarity"].as_f64(), floor);
        choose(&mut dispatcher, &mut admin, None, Some(EMBEDDING));
        permit(&mut dispatcher, &mut admin, &scope, false, true);
        for name in ["Atlas", "Beacon"] {
            let contents = json!({"topics":[], "entities":[{
                "id":"e1", "name":name, "description":name,
                "claimIds":["c1"], "targetClaimIds":["c1"]
            }]});
            publish_conversation(&dispatcher, &scope, name, &contents.to_string(), |_| {
                (100_000, reply("").generator_id)
            });
        }
        let _threads = dispatcher.start_work().unwrap();
        wait_until(|| {
            dispatcher
                .core()
                .unwrap()
                .count_missing_vectors(
                    &fake.target(),
                    VectorSubject::EntityDescription,
                    &[scope.parse().unwrap()],
                    1,
                    &Cancel::new(),
                )
                .unwrap()
                == 0
        });
        assert_eq!(
            llm_pending(&dispatcher, &scope, Stage::Entity),
            expected_pairs
        );
    }
}

#[test]
fn vector_batches_three_memories_into_two_calls() {
    let (_home, paths) = home();
    let (sent, batches) = mpsc::channel();
    let fake = embedder(move |texts, _| {
        sent.send(texts.iter().map(ToString::to_string).collect::<Vec<_>>())
            .unwrap();
        Ok(vec![vec![1.0, 0.0]; texts.len()])
    });
    let (mut dispatcher, mut admin) = admin_worker(&paths, None, Some(fake.clone()));
    let scope = project(&mut dispatcher, &mut admin, "batches");
    let mut provider = embedding(EMBEDDING, 40321);
    provider["textsPerCall"] = json!(2);
    call(&mut dispatcher, &mut admin, "admin.provider.add", provider);
    choose(&mut dispatcher, &mut admin, None, Some(EMBEDDING));
    permit(&mut dispatcher, &mut admin, &scope, false, true);
    for text in ["alpha", "beta", "gamma"] {
        save(&dispatcher, &scope, text);
    }
    let threads = dispatcher.start_work().unwrap();
    wait_until(|| missing_memory(dispatcher.core().unwrap(), &fake.target(), &scope, 3) == 0);
    drop(threads);
    let batches: Vec<_> = batches.try_iter().collect();
    assert_eq!(batches.iter().map(Vec::len).collect::<Vec<_>>(), [2, 1]);
    let mut sent: Vec<_> = batches.into_iter().flatten().collect();
    sent.sort();
    assert_eq!(sent, ["alpha", "beta", "gamma"]);
    assert_eq!(
        dispatcher
            .core()
            .unwrap()
            .clear_vector_failures(fake.target().id, &Cancel::new())
            .unwrap(),
        0
    );
}

#[test]
fn vector_marks_only_the_memory_rejected_with_http_400() {
    let (_home, paths) = home();
    let fake = embedder(|texts, _| {
        if texts.contains(&"bad input") {
            return Err(ApiErrorKind::HttpStatus(400).into());
        }
        Ok(vec![vec![1.0, 0.0]; texts.len()])
    });
    let (mut dispatcher, mut admin) = admin_worker(&paths, None, Some(fake.clone()));
    let scope = configured_project(&mut dispatcher, &mut admin, "rejected", false, true);
    save(&dispatcher, &scope, "first good");
    let rejected = save(&dispatcher, &scope, "bad input");
    save(&dispatcher, &scope, "other good");
    let threads = dispatcher.start_work().unwrap();
    let core = dispatcher.core().unwrap();
    let pending = || missing_memory(core, &fake.target(), &scope, 3);
    wait_until(|| pending() == 0);
    drop(threads);
    assert_eq!(
        core.clear_vector_failures(fake.target().id, &Cancel::new())
            .unwrap(),
        1
    );
    assert_eq!(pending(), 1);
    let log = call(
        &mut dispatcher,
        &mut admin,
        "admin.worker.logs",
        json!({"level":"warning"}),
    );
    let items = log["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["code"], "VECTOR_INPUT_REJECTED");
    assert_eq!(
        items[0]["work"],
        json!({"kind":"vector","scopeId":scope,"subject":"memory"})
    );
    let message = items[0]["message"].as_str().unwrap();
    for part in ["Memory", &rejected.to_string(), "400"] {
        assert!(message.contains(part), "{message}");
    }
}

#[test]
fn deselecting_target_during_embedding_cleans_up_after_the_in_flight_response() {
    let (_home, paths) = home();
    let (entered, started) = mpsc::channel();
    let (resume, release) = mpsc::channel();
    let release = Mutex::new(release);
    let fake = embedder(move |texts, _| {
        entered.send(()).unwrap();
        release.lock().unwrap().recv_timeout(WAIT).unwrap();
        Ok(vec![vec![1.0, 0.0]; texts.len()])
    });
    let (mut dispatcher, mut admin) = admin_worker(&paths, None, Some(fake.clone()));
    let scope = configured_project(&mut dispatcher, &mut admin, "switch-target", false, true);
    save(&dispatcher, &scope, "already embedded");
    let mut seeded = FakeEmbedder {
        target: fake.target(),
        send: |texts: &[&str], _: &Cancel| Ok(vec![vec![1.0, 0.0]; texts.len()]),
    };
    seed_vector_step(
        dispatcher.core().unwrap(),
        scope.parse().unwrap(),
        &seeded,
        1,
    );
    save(&dispatcher, &scope, "in flight during deselection");
    let threads = dispatcher.start_work().unwrap();
    started.recv_timeout(WAIT).unwrap();
    // Include a target other than the one being deselected.
    seeded.target.id = TargetId::from_bytes([3; 32]);
    seed_vector_step(
        dispatcher.core().unwrap(),
        scope.parse().unwrap(),
        &seeded,
        2,
    );
    choose(&mut dispatcher, &mut admin, None, None);
    resume.send(()).unwrap();
    let core = dispatcher.core().unwrap();
    let scope = scope.parse().unwrap();
    wait_until(|| {
        [fake.target(), seeded.target].iter().all(|target| {
            core.count_missing_vectors(target, VectorSubject::Memory, &[scope], 2, &Cancel::new())
                .unwrap()
                == 2
        })
    });
    drop(threads);
}

#[test]
fn vector_admission_waits_for_the_new_epoch() {
    let (_home, paths) = home();
    let (sent, sends) = mpsc::channel();
    let fake = embedder(move |texts, _| {
        sent.send(()).unwrap();
        Ok(vec![vec![1.0, 0.0]; texts.len()])
    });
    let (mut dispatcher, mut admin) = admin_worker(&paths, None, Some(fake.clone()));
    let scope = configured_project(&mut dispatcher, &mut admin, "epoch", false, true);
    save(&dispatcher, &scope, "selected before the epoch changes");

    let core = dispatcher.core().unwrap();
    let target = fake.target();
    let threads = dispatcher.start_work().unwrap();
    sends.recv_timeout(WAIT).unwrap();
    wait_until(|| missing_memory(core, &target, &scope, 1) == 0);
    {
        // Hold selection open while the already-running lane picks its next step.
        let _write = dispatcher.work.lock_writes();
        save(&dispatcher, &scope, "waiting for admission");
        dispatcher.work.wake_lanes();
        wait_until(|| !dispatcher.jobs.is_drained());
        assert_eq!(
            sends.recv_timeout(Duration::from_millis(200)),
            Err(mpsc::RecvTimeoutError::Timeout)
        );
        dispatcher.work.lock().change_vector(Some(target.id), None);
    }
    drop(threads);
    assert!(sends.try_recv().is_err());
    assert_eq!(missing_memory(core, &target, &scope, 1), 1);
}

#[test]
fn vector_checks_permission_again_before_sending_the_next_batch() {
    let (_home, paths) = home();
    let (sent, sends) = mpsc::channel();
    let release = Arc::new(AtomicBool::new(false));
    let unblock = release.clone();
    let fake = embedder(move |texts, cancel| {
        sent.send(texts.len()).unwrap();
        wait_until(|| unblock.load(Ordering::SeqCst) || cancel.is_cancelled());
        Ok(vec![vec![1.0, 0.0]; texts.len()])
    });
    let (mut dispatcher, mut admin) = admin_worker(&paths, None, Some(fake.clone()));
    let scope = configured_project(&mut dispatcher, &mut admin, "chunked", false, true);
    let body = "many short words separated kindly ".repeat(20);
    save(&dispatcher, &scope, &body);
    let threads = dispatcher.start_work().unwrap();
    assert_eq!(sends.recv_timeout(WAIT).unwrap(), 8);
    permit(&mut dispatcher, &mut admin, &scope, false, false);
    release.store(true, Ordering::SeqCst);
    wait_until(|| dispatcher.work.lock().running.is_empty());
    drop(threads);
    assert!(sends.try_recv().is_err());
    assert_eq!(
        missing_memory(dispatcher.core().unwrap(), &fake.target(), &scope, 1),
        1
    );
}

#[test]
fn vector_rejections_mark_bad_values_and_retry_wrong_lengths() {
    for (returned, marked) in [(vec![0.0, 0.0], true), (vec![1.0, 0.0, 0.0], false)] {
        let (_home, paths) = home();
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = calls.clone();
        let fake = embedder(move |texts, _| {
            counted.fetch_add(1, Ordering::SeqCst);
            Ok(vec![returned.clone(); texts.len()])
        });
        let (mut dispatcher, mut admin) = admin_worker(&paths, None, Some(fake.clone()));
        let mut system = cli(&mut dispatcher, "system-read");
        let scope = configured_project(&mut dispatcher, &mut admin, "vectors", false, true);
        save(&dispatcher, &scope, "a record");
        let memory = |dispatcher: &mut CoreDispatcher<'_>, system: &mut Session| {
            let work = scope_work(dispatcher, system, &scope);
            work_item(&work, "vector", "subject", "memory")
        };

        let threads = dispatcher.start_work().unwrap();
        let item = if marked {
            wait_until(|| {
                memory(&mut dispatcher, &mut system)
                    .get("blocked")
                    .is_some()
            });
            memory(&mut dispatcher, &mut system)
        } else {
            wait_until(|| {
                memory(&mut dispatcher, &mut system)
                    .get("nextAttemptAt")
                    .is_some()
            });
            memory(&mut dispatcher, &mut system)
        };
        drop(threads);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        if marked {
            assert_eq!(item["pending"], json!({"count":0,"more":false}), "{item}");
            assert_eq!(
                item["blocked"],
                json!({"code":"VECTOR_REJECTED","values":{"count":1}})
            );
        } else {
            // A wrong length is the Provider's fault: the record stays pending.
            assert_eq!(item["pending"], json!({"count":1,"more":false}), "{item}");
            assert!(item.get("blocked").is_none(), "{item}");
        }
    }
}

#[path = "persona_embedding_tests.rs"]
mod persona_embedding;
#[path = "persona_learning_tests.rs"]
mod persona_learning;
