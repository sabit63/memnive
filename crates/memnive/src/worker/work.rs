use super::jobs::CoreJobs;
use crate::{
    platform::{
        PlatformPaths,
        config::{self, Config, MAX_GENERATION_CONCURRENCY},
    },
    providers::registry::{Provider, Registry},
    worker_logs,
};
use chrono::{DateTime, Utc};
use memnive_core::{
    ApiKey, Cancel, Core, Embedder, Generator, HttpGenerator, ScopeId, Stage, TargetId,
    VectorSubject, VectorTarget,
};
use serde_json::{Value, json};
#[cfg(test)]
use std::collections::BTreeMap;
use std::{
    collections::{HashMap, HashSet},
    io,
    sync::{
        Arc, Condvar, Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

pub(super) mod generation;
mod health;
pub(super) use health::failure_code;
use health::{CaptureHealth, Health, next_backoff};
pub(super) mod learning;
#[cfg(unix)]
pub(super) mod shell_environment;
mod summary;
mod vector;
pub(super) use vector::QueryEmbedding;

pub(super) const LANE_RECHECK: Duration = Duration::from_secs(30);
const SUMMARY_INTERVAL: Duration = Duration::from_secs(10);
const QUERY_TIMEOUT_SECONDS: u32 = 10;

fn storage_backoff_after(
    previous: Duration,
    outcome: &memnive_core::Result<bool>,
) -> Option<Duration> {
    match outcome {
        Ok(_) => Some(Duration::ZERO),
        Err(memnive_core::Error::Cancelled | memnive_core::Error::UnknownScope) => None,
        Err(_) => Some(next_backoff(previous)),
    }
}

pub(super) const SUBJECTS: [VectorSubject; 4] = [
    VectorSubject::Memory,
    VectorSubject::Claim,
    VectorSubject::EntityName,
    VectorSubject::EntityDescription,
];

pub(super) const EMBEDDING_REQUIRED: &str = "EMBEDDING_REQUIRED";
pub(super) const VECTORS_PENDING: &str = "VECTORS_PENDING";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Kind {
    Llm(Stage),
    Vector(VectorSubject),
}

impl Kind {
    fn capability(self) -> Capability {
        match self {
            Self::Llm(_) => Capability::Generation,
            Self::Vector(_) => Capability::Vector,
        }
    }

    pub(super) fn requires_embedding(self) -> bool {
        matches!(self, Self::Llm(Stage::Entity))
    }

    pub(super) fn fields(self, scope: ScopeId) -> Value {
        let scope = scope.to_string();
        match self {
            Self::Llm(stage) => json!({"kind":"llm","stage":stage.as_str(),"scopeId":scope}),
            Self::Vector(subject) => json!({
                "kind":"vector","scopeId":scope,"subject":match subject {
                    VectorSubject::Memory => "memory",
                    VectorSubject::Claim => "claim",
                    VectorSubject::EntityName => "entityName",
                    VectorSubject::EntityDescription => "entityDescription",
                }
            }),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Capability {
    Generation,
    Vector,
}

impl Capability {
    pub(super) const ALL: [Self; 2] = [Self::Generation, Self::Vector];

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Generation => "generation",
            Self::Vector => "vector",
        }
    }

    pub(super) fn matches(self, provider: &Provider) -> bool {
        (self == Self::Generation) == provider.model().is_some()
    }

    pub(super) fn selected(self, config: &Config) -> Option<&str> {
        match self {
            Self::Generation => config.provider_selection.generation.as_deref(),
            Self::Vector => config.provider_selection.vector.as_deref(),
        }
    }

    pub(super) fn permitted(self, config: &Config, scope: ScopeId) -> bool {
        let permission = config.scope_permission(scope);
        match self {
            Self::Generation => permission.allow_generation,
            Self::Vector => permission.allow_embedding,
        }
    }

    pub(super) fn permitted_scopes(
        self,
        core: &Core,
        config: &Config,
        cancel: &Cancel,
    ) -> memnive_core::Result<Vec<ScopeId>> {
        Ok(core
            .list_scopes(cancel)?
            .into_iter()
            .filter(|scope| crate::scope_host::is_work_scope(&scope.name))
            .map(|scope| scope.id)
            .filter(|&scope| self.permitted(config, scope))
            .collect())
    }
}

pub(super) type WorkKey = (ScopeId, Kind);

/// What `stateSince` dates. A busy row leaves `running` between steps,
/// so pending and running share one phase.
#[derive(Clone, PartialEq, Eq)]
pub(super) enum Phase {
    Idle,
    Active,
    Blocked(String),
}

/// A background thread. Generation thread `n` runs only while `n` is below the
/// configured concurrency. Thread 0 alone also judges Entities, so identity
/// judgment never runs on two threads and one thread behaves as before.
#[derive(Clone, Copy)]
pub(super) enum Lane {
    Generation(usize),
    Vector,
}

impl Lane {
    fn all() -> impl Iterator<Item = Self> {
        (0..MAX_GENERATION_CONCURRENCY)
            .map(Self::Generation)
            .chain([Self::Vector])
    }

    fn capability(self) -> Capability {
        match self {
            Self::Generation(_) => Capability::Generation,
            Self::Vector => Capability::Vector,
        }
    }

    fn name(self) -> String {
        match self {
            Self::Generation(index) => format!("memnive-generation-{index}"),
            Self::Vector => "memnive-vector".to_owned(),
        }
    }

    fn active(self, config: &Config) -> bool {
        match self {
            Self::Generation(index) => index < config.generation_concurrency(),
            Self::Vector => true,
        }
    }
}

/// When the Worker let a call start, and under which configuration revision.
#[derive(Clone, Copy)]
pub(super) struct Admission {
    revision: i64,
    at: Instant,
}

#[derive(Default)]
pub(super) struct Providers {
    #[cfg(unix)]
    pub(super) shell: shell_environment::ShellEnvironment,
    #[cfg(test)]
    pub(super) environment: Option<BTreeMap<String, String>>,
    #[cfg(test)]
    pub(super) generator: Option<Arc<dyn Generator>>,
    #[cfg(test)]
    pub(super) embedder: Option<Arc<dyn Embedder>>,
}

impl Providers {
    fn variable(&self, name: &str) -> Option<String> {
        #[cfg(test)]
        if let Some(environment) = &self.environment {
            return environment.get(name).filter(|v| !v.is_empty()).cloned();
        }
        let value = std::env::var(name).ok().filter(|v| !v.is_empty());
        #[cfg(unix)]
        let value = value.or_else(|| self.shell.get(name));
        #[cfg(all(windows, not(test)))]
        let value = value.or_else(|| crate::platform::environment::variable(name));
        value
    }
}

pub(super) struct Work {
    #[cfg(test)]
    pub(super) before_capture_lock: Option<fn(&Work, &PlatformPaths)>,
    #[cfg(test)]
    pub(super) generation_probe: Option<Result<(), &'static str>>,
    paths: PlatformPaths,
    providers: Providers,
    state: Mutex<State>,
    publication: RwLock<()>,
    provider_update_pending: AtomicBool,
    lanes_changed: Condvar,
    summary_lock: Mutex<()>,
    writes: Mutex<()>,
    capture_delivery: Mutex<()>,
    persona_links: Mutex<()>,
    logs: Mutex<()>,
    deletions: AtomicU64,
}

#[must_use]
pub(super) struct Deletion<'a>(&'a AtomicU64);

impl Drop for Deletion<'_> {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

#[derive(Default)]
pub(super) struct State {
    pub(super) draining: bool,
    pub(super) learning: Option<learning::Scan>,
    // Lane zero has at most one outstanding lease. Forget revokes its next call.
    pub(super) learning_grant: Option<learning::Grant>,
    pub(super) background_scopes: HashMap<ScopeId, String>,
    lane_revision: u64,
    pub(super) vector_epoch: u64,
    /// How many threads are running each work item.
    pub(super) running: HashMap<WorkKey, usize>,
    pub(super) since: HashMap<WorkKey, (Phase, DateTime<Utc>)>,
    pub(super) capture: CaptureHealth,
    embedding_required: HashSet<WorkKey>,
    health: HashMap<String, Health>,
}

struct Running<'a> {
    work: &'a Work,
    key: WorkKey,
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        let mut state = self.work.lock();
        if let Some(count) = state.running.get_mut(&self.key) {
            *count -= 1;
            if *count == 0 {
                state.running.remove(&self.key);
            }
        }
    }
}

pub(super) struct Threads {
    work: Arc<Work>,
    stopped: Arc<AtomicBool>,
    handles: Vec<thread::JoinHandle<()>>,
}

impl Drop for Threads {
    fn drop(&mut self) {
        // Wake even a lane that started waiting between observing the flag and
        // going to sleep. wait_timeout_while checks it under the same mutex.
        self.stopped.store(true, Ordering::Release);
        self.work.wake_lanes();
        for thread in self.handles.drain(..) {
            let _ = thread.join();
        }
    }
}

impl Work {
    pub(super) fn new(paths: &PlatformPaths, providers: Providers) -> Self {
        Self {
            #[cfg(test)]
            before_capture_lock: None,
            #[cfg(test)]
            generation_probe: None,
            paths: paths.clone(),
            providers,
            state: Mutex::default(),
            publication: RwLock::default(),
            provider_update_pending: AtomicBool::new(false),
            lanes_changed: Condvar::new(),
            summary_lock: Mutex::default(),
            writes: Mutex::default(),
            capture_delivery: Mutex::default(),
            persona_links: Mutex::default(),
            logs: Mutex::default(),
            deletions: AtomicU64::new(0),
        }
    }

    /// Hold the result until the deletion ends. Exports run on another thread, so
    /// one that opens mid-deletion must also see the count change afterwards.
    pub(super) fn record_deletion(&self) -> Deletion<'_> {
        self.deletions.fetch_add(1, Ordering::SeqCst);
        Deletion(&self.deletions)
    }

    pub(super) fn deletions(&self) -> u64 {
        self.deletions.load(Ordering::SeqCst)
    }

    pub(super) fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("Worker work lock")
    }

    // Hold from Scope listing through publication, so an older observation
    // cannot overwrite a newer phase or recreate dates after Scope deletion.
    pub(super) fn lock_summary(&self) -> MutexGuard<'_, ()> {
        self.summary_lock.lock().expect("Worker summary lock")
    }

    // Serialize work retries and Vector admission with target deletion and selection.
    pub(super) fn lock_writes(&self) -> MutexGuard<'_, ()> {
        self.writes.lock().expect("Worker work writes lock")
    }

    // Serialize local saves through completion with recovery through deletion.
    // Take capture delivery first, then persona links before the capture file.
    // Delivery reads publication before locking the file. Creation and deletion
    // publish under the file lock, so both paths must hold capture delivery.
    // Release the gates before external settings commands or waiting for jobs to stop.
    pub(super) fn lock_capture_delivery(&self) -> MutexGuard<'_, ()> {
        #[cfg(test)]
        if let Some(before) = self.before_capture_lock {
            before(self, &self.paths);
        }
        self.capture_delivery
            .lock()
            .expect("Worker capture delivery lock")
    }

    pub(super) fn lock_persona_links(&self) -> MutexGuard<'_, ()> {
        self.persona_links
            .lock()
            .expect("Worker persona links lock")
    }

    pub(super) fn lock_logs(&self) -> MutexGuard<'_, ()> {
        self.logs.lock().expect("Worker logs lock")
    }

    // Order: writes (when needed), publication, State. Admission reads both
    // files under a shared guard, then takes State only for its final checks.
    pub(super) fn publish_config(&self) -> RwLockWriteGuard<'_, ()> {
        self.publication.write().expect("configuration publication")
    }

    pub(super) fn config_snapshot(&self) -> RwLockReadGuard<'_, ()> {
        self.publication.read().expect("configuration snapshot")
    }

    pub(super) fn set_update_pending(&self, pending: bool) {
        self.provider_update_pending
            .store(pending, Ordering::Release);
    }

    pub(super) fn update_pending(&self) -> bool {
        self.provider_update_pending.load(Ordering::Acquire)
    }

    pub(super) fn local_personas(&self) -> bool {
        crate::platform::persona::remote(&self.paths).is_ok_and(|remote| !remote)
    }

    pub(super) fn read_config(&self) -> config::Result<Config> {
        if self.update_pending() {
            return Err(io::Error::other("PROVIDER_UPDATE_INCOMPLETE").into());
        }
        Ok(config::read_optional(&self.paths.root.join("config.json"))?.unwrap_or_default())
    }

    pub(super) fn selected(&self, capability: Capability, config: &Config) -> Option<Provider> {
        self.try_selected(capability, config).ok().flatten()
    }

    pub(super) fn try_selected(
        &self,
        capability: Capability,
        config: &Config,
    ) -> crate::Result<Option<Provider>> {
        let Some(id) = capability.selected(config) else {
            return Ok(None);
        };
        let path = self.paths.root.join("providers.v1.json");
        Ok(Registry::new(&path)
            .get(id)?
            .filter(|provider| capability.matches(provider)))
    }

    pub(super) fn key(&self, name: &str) -> Option<ApiKey> {
        ApiKey::new(self.providers.variable(name)?).ok()
    }

    pub(super) fn credential(
        &self,
        provider: &Provider,
        transient: &Value,
    ) -> Result<Option<ApiKey>, &'static str> {
        if let Some(key) = provider.saved_key() {
            return ApiKey::new(key).map(Some).map_err(|_| "CREDENTIAL_MISSING");
        }
        provider
            .credential()
            .map(|name| {
                let supplied = transient["variableName"] == name;
                if supplied {
                    transient["value"]
                        .as_str()
                        .and_then(|value| ApiKey::new(value).ok())
                } else {
                    self.key(name)
                }
                .ok_or("CREDENTIAL_MISSING")
            })
            .transpose()
    }

    pub(super) fn learning_limit(&self, provider: &Provider) -> u32 {
        #[cfg(test)]
        if let Some(generator) = &self.providers.generator {
            return generator.input_limit_bytes(Stage::Contents);
        }
        provider
            .generation_settings()
            .expect("generation provider")
            .input_limit_bytes(Stage::Contents)
    }

    pub(super) fn generator(
        &self,
        provider: &Provider,
    ) -> Result<Arc<dyn Generator>, &'static str> {
        let key = self
            .credential(provider, &Value::Null)?
            .ok_or("CREDENTIAL_MISSING")?;
        #[cfg(test)]
        if let Some(generator) = &self.providers.generator {
            return Ok(Arc::clone(generator));
        }
        let model = provider.model().ok_or("UNKNOWN")?;
        Ok(Arc::new(HttpGenerator::new(model, key)))
    }

    pub(super) fn embedder(&self, provider: &Provider) -> Result<Arc<dyn Embedder>, &'static str> {
        self.embedder_with_timeout_limit(provider, None)
    }

    fn query_embedder(&self, provider: &Provider) -> Result<Arc<dyn Embedder>, &'static str> {
        self.embedder_with_timeout_limit(provider, Some(QUERY_TIMEOUT_SECONDS))
    }

    fn embedder_with_timeout_limit(
        &self,
        provider: &Provider,
        timeout_limit: Option<u32>,
    ) -> Result<Arc<dyn Embedder>, &'static str> {
        let key = self.credential(provider, &Value::Null)?;
        #[cfg(test)]
        if let Some(embedder) = &self.providers.embedder {
            return Ok(Arc::clone(embedder));
        }
        provider
            .http_embedder(key, timeout_limit)
            .map(|embedder| Arc::new(embedder) as Arc<dyn Embedder>)
            .map_err(|_| "UNKNOWN")
    }

    pub(super) fn target(&self, provider: &Provider) -> VectorTarget {
        #[cfg(test)]
        if let Some(embedder) = &self.providers.embedder {
            return embedder.target();
        }
        provider
            .http_embedder(None, None)
            .expect("validated embedding provider")
            .target()
    }

    /// Publishes a change that may make work available to any lane. Each lane
    /// remembers its revision so a change during a running step is not lost.
    pub(super) fn wake_lanes(&self) {
        let mut state = self.lock();
        state.lane_revision = state.lane_revision.wrapping_add(1);
        self.lanes_changed.notify_all();
    }

    fn wait_for_work(
        &self,
        revision: Option<u64>,
        delay: Duration,
        stopped: &AtomicBool,
    ) -> Option<u64> {
        let (state, _) = self
            .lanes_changed
            .wait_timeout_while(self.lock(), delay, |state| {
                !stopped.load(Ordering::Acquire)
                    && revision.is_none_or(|seen| seen == state.lane_revision)
            })
            .expect("Worker work lock");
        (!stopped.load(Ordering::Acquire)).then_some(state.lane_revision)
    }

    pub(super) fn start(
        self: &Arc<Self>,
        jobs: &CoreJobs,
        client: Option<&super::WorkerClient>,
    ) -> io::Result<Threads> {
        let mut threads = Threads {
            work: Arc::clone(self),
            stopped: Arc::new(AtomicBool::new(false)),
            handles: Vec::new(),
        };
        for lane in Lane::all() {
            let work = Arc::clone(self);
            let job_access = jobs.clone();
            let stopped = Arc::clone(&threads.stopped);
            let client = client
                .filter(|_| matches!(lane, Lane::Generation(0)))
                .cloned();
            let thread = thread::Builder::new().name(lane.name()).spawn(move || {
                work.run_lane(lane, &job_access, &stopped, client.as_ref());
            });
            threads.handles.push(thread.inspect_err(|_| jobs.pause())?);
        }
        let work = Arc::clone(self);
        let job_access = jobs.clone();
        let stopped = Arc::clone(&threads.stopped);
        let thread = thread::Builder::new()
            .name("memnive-work-summary".to_owned())
            .spawn(move || {
                let mut delay = Duration::ZERO;
                let mut last_failure = None;
                while work.wait_for_work(None, delay, &stopped).is_some() {
                    delay = SUMMARY_INTERVAL;
                    job_access.run(|core, cancel| {
                        work.refresh_summary(core, cancel, &mut last_failure);
                    });
                }
            })
            .inspect_err(|_| jobs.pause())?;
        threads.handles.push(thread);
        Ok(threads)
    }

    fn run_lane(
        &self,
        lane: Lane,
        jobs: &CoreJobs,
        stopped: &AtomicBool,
        client: Option<&super::WorkerClient>,
    ) {
        let mut delay = Duration::ZERO;
        let mut revision = 0;
        let mut storage_backoff = Duration::ZERO;
        let mut retry_storage_at: Option<Instant> = None;
        let mut last_failure = None;
        let mut cleanup = vector::VectorCleanup::default();
        while let Some(current) = self.wait_for_work(Some(revision), delay, stopped) {
            revision = current;
            delay = LANE_RECHECK;
            // Read the epoch before the selection. Cleanup rechecks it under the write lock.
            let epoch = self.lock().vector_epoch;
            let Ok(config) = self.read_config() else {
                continue;
            };
            if !lane.active(&config) {
                continue;
            }
            let provider = self.selected(lane.capability(), &config);
            if matches!(lane, Lane::Vector) && cleanup.epoch != Some(epoch) {
                let keep = match &provider {
                    Some(provider) => Some(self.target(provider).id),
                    None if config.provider_selection.vector.is_none() => None,
                    None => continue, // Cannot resolve the selected target.
                };
                jobs.run(|core, cancel| cleanup.run(self, core, cancel, epoch, keep));
            }
            let Some(provider) = provider else {
                continue;
            };
            {
                let state = self.lock();
                if state.draining || state.authentication_block(&provider, config.revision) {
                    continue;
                }
                if let Some(wait) = state.retry_delay(&provider, config.revision) {
                    delay = delay.min(wait);
                    continue;
                }
            }
            // Resolve the credential once, outside both the dispatcher and
            // CoreJobs. A late shell report needs another pass through the lane.
            #[cfg(unix)]
            let shell_reported = self.providers.shell.reported() == Some(true);
            let generator = match lane {
                Lane::Generation(_) => self.generator(&provider).ok(),
                Lane::Vector => None,
            };
            if let Some(wait) =
                retry_storage_at.and_then(|at| at.checked_duration_since(Instant::now()))
            {
                delay = delay.min(wait);
            } else {
                jobs.run(|core, cancel| {
                    let outcome = match lane {
                        Lane::Generation(_) => match &generator {
                            Some(generator) => self.generate(
                                core,
                                cancel,
                                &config,
                                &provider,
                                lane,
                                generator.as_ref(),
                            ),
                            None => Ok(false),
                        },
                        Lane::Vector => self.vector(core, cancel, &config, &provider, epoch),
                    };
                    if let Some(backoff) = storage_backoff_after(storage_backoff, &outcome) {
                        storage_backoff = backoff;
                        self.log_changed_failure(
                            &mut last_failure,
                            outcome.as_ref().err().map(super::storage::error_kind),
                            "WORK_STORAGE_ERROR",
                            "Could not process background work",
                        );
                        if !backoff.is_zero() {
                            retry_storage_at = Some(Instant::now() + backoff);
                            delay = delay.min(backoff);
                        } else if matches!(outcome, Ok(true)) {
                            // A saved step can release work for the other capability
                            // (published Claims need Vectors, Vectors enable judgments).
                            self.wake_lanes();
                        }
                    }
                });
            }
            if let Some(client) = client {
                self.learn(
                    client,
                    jobs,
                    stopped,
                    &learning::LearningContext {
                        config: &config,
                        provider: &provider,
                        generator: generator.as_deref(),
                    },
                    &mut delay,
                );
            }
            #[cfg(unix)]
            if !shell_reported && self.providers.shell.reported().is_some() {
                delay = delay.min(Duration::from_secs(1));
            }
        }
    }

    fn log_changed_failure(
        &self,
        previous: &mut Option<&'static str>,
        current: Option<&'static str>,
        code: &str,
        context: &str,
    ) {
        if current != *previous {
            *previous = current;
            if let Some(reason) = current {
                self.log(None, code, &format!("{context} ({reason})"));
            }
        }
    }

    // Admission reads config and the catalog under the publication guard,
    // then checks the lane and retry state under State. Both guards are
    // released before the blocking call. Every retry needs fresh admission.
    fn admit(
        &self,
        key: WorkKey,
        provider: &Provider,
        cancel: &Cancel,
        lane: Lane,
        expected_epoch: Option<u64>,
    ) -> Option<Admission> {
        self.admit_if(provider, cancel, lane, |state, config| {
            expected_epoch.is_none_or(|epoch| state.vector_epoch == epoch)
                && key.1.capability().permitted(config, key.0)
        })
    }

    fn admit_if(
        &self,
        provider: &Provider,
        cancel: &Cancel,
        lane: Lane,
        permitted: impl FnOnce(&State, &Config) -> bool,
    ) -> Option<Admission> {
        if cancel.is_cancelled() {
            return None;
        }
        let _snapshot = self.config_snapshot();
        let config = self.read_config().ok()?;
        if !lane.active(&config)
            || self.selected(lane.capability(), &config).as_ref() != Some(provider)
        {
            return None;
        }
        let state = self.lock();
        (!state.draining
            && !state.suspended(provider, config.revision)
            && permitted(&state, &config)
            && !cancel.is_cancelled())
        .then(|| Admission {
            revision: config.revision,
            at: Instant::now(),
        })
    }

    fn running(&self, key: WorkKey) -> Running<'_> {
        let mut state = self.lock();
        *state.running.entry(key).or_default() += 1;
        // A run that starts and ends between two summaries still dates the
        // row: the next summary sees it idle again and dates that.
        if let Some(since) = state.since.get_mut(&key)
            && since.0 == Phase::Idle
        {
            *since = (Phase::Active, Utc::now());
        }
        Running { work: self, key }
    }

    pub(super) fn log(&self, key: Option<WorkKey>, code: &str, message: &str) {
        let _logs = self.lock_logs();
        let work = key.map(|(scope, kind)| kind.fields(scope));
        let _ = worker_logs::append(
            &self.paths.root.join("logs"),
            "warning",
            code,
            message,
            work.as_ref(),
        );
    }
}

impl State {
    pub(super) fn reset_database(&mut self) {
        self.background_scopes.clear();
        self.since.clear();
        // Even an unchanged target needs cleanup on the replacement database.
        self.vector_epoch = self.vector_epoch.wrapping_add(1);
    }

    /// A cleared row that blocks again before the next summary gets a new date.
    pub(super) fn clear_blocked_since(&mut self, cleared: impl Fn(&WorkKey) -> bool) {
        self.since
            .retain(|key, (phase, _)| !(matches!(phase, Phase::Blocked(_)) && cleared(key)));
    }

    pub(super) fn change_vector(&mut self, previous: Option<TargetId>, next: Option<TargetId>) {
        if previous != next {
            self.vector_epoch = self.vector_epoch.wrapping_add(1);
            self.clear_blocked_since(|(_, kind)| matches!(kind, Kind::Vector(_)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::config::{ProviderSelection, ScopePermission};
    use memnive_core::{ApiError, ApiErrorKind, Core, SearchInput};
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct QueryEmbedder {
        outcomes: Vec<Result<(), ApiErrorKind>>,
        calls: AtomicUsize,
    }

    impl Embedder for QueryEmbedder {
        fn target(&self) -> VectorTarget {
            VectorTarget {
                id: TargetId::from_bytes([1; 32]),
                dimensions: 2,
                max_chars: 40,
            }
        }

        fn embed(&self, _: &[&str], _: &Cancel) -> Result<Vec<Vec<f32>>, ApiError> {
            let call = self.calls.fetch_add(1, Ordering::Relaxed);
            self.outcomes[call]
                .map(|()| vec![vec![1.0, 0.0]])
                .map_err(ApiError::from)
        }
    }

    fn admitted_now(revision: i64) -> Admission {
        Admission {
            revision,
            at: Instant::now(),
        }
    }

    fn embedding_provider(timeout_seconds: u32) -> Provider {
        Provider::new(
            json!({"providerId":"embedding-for-test","kind":"http_embedding",
                "endpoint":"http://127.0.0.1:40321/v1","modelId":"test","dimensions":2,
                "maxChars":40,"timeoutSeconds":timeout_seconds}),
            Utc::now().to_rfc3339(),
        )
        .unwrap()
    }

    fn register_provider(paths: &PlatformPaths, provider: &Provider) {
        let registry_path = paths.root.join("providers.v1.json");
        let registry = Registry::new(&registry_path);
        registry.add(registry.read().unwrap(), provider).unwrap();
    }

    fn query_work(
        paths: &PlatformPaths,
        scope: ScopeId,
        provider: &Provider,
        outcomes: Vec<Result<(), ApiErrorKind>>,
    ) -> (Work, Arc<QueryEmbedder>) {
        register_provider(paths, provider);
        config::save(
            &paths.root.join("config.json"),
            &Config {
                revision: 1,
                provider_selection: ProviderSelection {
                    vector: Some(provider.id().to_owned()),
                    ..ProviderSelection::default()
                },
                scope_permissions: BTreeMap::from([(
                    scope.to_string(),
                    ScopePermission {
                        capture_epoch: None,
                        log_of: None,
                        allow_capture: false,
                        allow_generation: false,
                        allow_embedding: true,
                    },
                )]),
                ..Config::default()
            },
        )
        .unwrap();
        let embedder = Arc::new(QueryEmbedder {
            outcomes,
            calls: AtomicUsize::new(0),
        });
        let work = Work::new(
            paths,
            Providers {
                embedder: Some(embedder.clone()),
                ..Providers::default()
            },
        );
        (work, embedder)
    }

    fn query_database(directory: &std::path::Path) -> (Core, ScopeId) {
        let core = Core::open(directory.join("query.db")).unwrap();
        let scope = core
            .create_scope("query", &[], &[], &Cancel::new())
            .unwrap();
        (core, scope)
    }

    #[test]
    fn persona_scopes_stay_out_of_generation_and_vector_work_even_with_permissions() {
        let temp = tempfile::tempdir().unwrap();
        let (core, work) = query_database(temp.path());
        let cancel = Cancel::new();
        let reserved = core
            .create_scope(
                "psynive-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                &[],
                &[],
                &cancel,
            )
            .unwrap();
        let mut config = Config::default();
        for id in [work, reserved] {
            config.scope_permissions.insert(
                id.to_string(),
                ScopePermission {
                    allow_generation: true,
                    allow_embedding: true,
                    ..Default::default()
                },
            );
        }
        for capability in Capability::ALL {
            assert_eq!(
                capability
                    .permitted_scopes(&core, &config, &cancel)
                    .unwrap(),
                [work]
            );
        }
    }

    #[test]
    fn config_publication_leaves_state_available_and_fences_admission() {
        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        let scope = ScopeId::from_bytes(*uuid::Uuid::new_v4().as_bytes());
        let provider = embedding_provider(20);
        let (work, _) = query_work(&paths, scope, &provider, vec![]);
        let key = (scope, Kind::Vector(VectorSubject::Memory));
        let admit = || work.admit(key, &provider, &Cancel::new(), Lane::Vector, None);
        assert!(admit().is_some());
        let publication = work.publish_config();
        let (started, waiting) = std::sync::mpsc::channel();
        thread::scope(|threads| {
            let call = threads.spawn(|| {
                started.send(()).unwrap();
                admit()
            });
            waiting.recv().unwrap();
            assert!(work.state.try_lock().is_ok());
            let mut config = work.read_config().unwrap();
            config.scope_permissions.clear();
            config.revision += 1;
            config::save(&paths.root.join("config.json"), &config).unwrap();
            assert!(!call.is_finished());
            drop(publication);
            assert!(call.join().unwrap().is_none());
        });
    }

    #[test]
    fn admission_rejects_a_provider_with_the_previous_key() {
        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        let scope = ScopeId::from_bytes(*uuid::Uuid::new_v4().as_bytes());
        let mut input = json!({"providerId":"embedding","kind":"http_embedding",
            "endpoint":"http://127.0.0.1/v1","modelId":"test","dimensions":2,
            "maxChars":40,"apiKey":"synthetic-old-key"});
        let created_at = Utc::now().to_rfc3339();
        let old = Provider::new(input.clone(), created_at.clone()).unwrap();
        let (work, _) = query_work(&paths, scope, &old, vec![]);
        let path = paths.root.join("providers.v1.json");
        let registry = Registry::new(&path);
        let admit = |provider: &Provider| {
            work.admit(
                (scope, Kind::Vector(VectorSubject::Memory)),
                provider,
                &Cancel::new(),
                Lane::Vector,
                None,
            )
        };
        assert!(admit(&old).is_some());
        input["apiKey"] = json!("synthetic-new-key");
        let current = Provider::new(input, created_at).unwrap();
        registry.update(registry.read().unwrap(), &current).unwrap();
        let mut config = work.read_config().unwrap();
        config.revision += 1;
        config::save(&paths.root.join("config.json"), &config).unwrap();
        assert!(admit(&old).is_none());
        assert_eq!(admit(&current).unwrap().revision, config.revision);
    }

    #[test]
    fn stale_query_and_background_results_preserve_the_new_providers_health() {
        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        let scope = ScopeId::from_bytes(*uuid::Uuid::new_v4().as_bytes());
        let old = embedding_provider(30);
        let (work, _) = query_work(&paths, scope, &old, vec![]);
        let cancel = Cancel::new();
        let query = work.query_embedder_for(&[scope], &cancel).unwrap().unwrap();
        let path = paths.root.join("providers.v1.json");
        let registry = Registry::new(&path);
        registry
            .update(registry.read().unwrap(), &embedding_provider(45))
            .unwrap();
        let current = registry.get(old.id()).unwrap().unwrap();
        let mut config = work.read_config().unwrap();
        config.revision += 1;
        config::save(&paths.root.join("config.json"), &config).unwrap();
        let key = (scope, Kind::Vector(VectorSubject::Memory));
        work.retry(
            key,
            &current,
            admitted_now(config.revision),
            ApiErrorKind::Authentication,
        );
        let wait = work.lock().retry_window(&current).unwrap();
        assert_eq!(
            query.record(&work, memnive_core::SemanticSearch::Used, &cancel),
            Ok("available")
        );
        let failed = memnive_core::SemanticSearch::Failed(ApiErrorKind::Timeout.into());
        assert_eq!(query.record(&work, failed, &cancel), Err("TIMEOUT"));
        work.success(&old, Some(Instant::now()));
        work.retry(key, &old, admitted_now(1), ApiErrorKind::Connection);
        assert_eq!(work.last_failure(&current), Some("AUTHENTICATION_FAILED"));
        let state = work.lock();
        assert!(state.authentication_block(&current, config.revision));
        assert_eq!(state.retry_window(&current), Some(wait));
        assert!(state.health[current.id()].query_retry.is_none());
    }

    fn search_route(
        work: &Work,
        core: &Core,
        scope: ScopeId,
    ) -> Result<&'static str, &'static str> {
        let cancel = Cancel::new();
        let query = work.query_embedder_for(&[scope], &cancel)?.unwrap();
        let input = SearchInput {
            scope_ids: vec![scope],
            query: "query".into(),
            min_similarity: Some(query.provider.min_similarity()),
            ..SearchInput::default()
        };
        let output = core
            .search(&input, Some(query.embedder.as_ref()), &cancel)
            .unwrap();
        query.record(work, output.semantic, &cancel)
    }

    #[test]
    fn query_embedding_waits_after_failure_and_clears_retry_on_success() {
        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        let (core, scope) = query_database(home.path());
        let provider = embedding_provider(30);
        let (work, embedder) = query_work(
            &paths,
            scope,
            &provider,
            vec![
                Err(ApiErrorKind::Timeout),
                Err(ApiErrorKind::Connection),
                Ok(()),
                Ok(()),
            ],
        );
        let query = || search_route(&work, &core, scope);

        assert_eq!(query().err(), Some("TIMEOUT"));
        let skipped = query();
        assert_eq!(embedder.calls.load(Ordering::Relaxed), 1);
        assert_eq!(skipped.err(), Some("TIMEOUT"));

        let expire_retry = |backoff| {
            let mut state = work.lock();
            let retry = state
                .health
                .get_mut(provider.id())
                .unwrap()
                .query_retry
                .as_mut()
                .unwrap();
            assert_eq!(retry.backoff, Duration::from_secs(backoff));
            retry.until = Instant::now();
        };
        expire_retry(1);
        assert_eq!(query().err(), Some("CONNECTION_FAILED"));
        assert_eq!(embedder.calls.load(Ordering::Relaxed), 2);

        expire_retry(2);
        assert_eq!(query(), Ok("available"));
        assert!(work.lock().health[provider.id()].query_retry.is_none());
        assert_eq!(query(), Ok("available"));
        assert_eq!(embedder.calls.load(Ordering::Relaxed), 4);
    }

    #[test]
    fn cached_query_preserves_provider_success_and_background_retry() {
        use memnive_core::{SaveInput, SemanticSearch, VectorPolicy};

        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        let (core, scope) = query_database(home.path());
        let provider = embedding_provider(30);
        let (work, embedder) = query_work(&paths, scope, &provider, vec![Ok(()); 3]);
        let cancel = Cancel::new();
        core.save(
            &SaveInput {
                environment_id: crate::worker::environment::register_test_device(
                    &core,
                    home.path(),
                ),
                time_zone: None,
                scope_id: scope,
                body: "record".into(),
                speaker: None,
                occurred_at: None,
                source_tag: None,
                conversation_id: None,
                dedupe_key: None,
            },
            &cancel,
        )
        .unwrap();
        core.run_vector_step(
            &[scope],
            embedder.as_ref(),
            &|_, _| true,
            &VectorPolicy::default(),
            &cancel,
        )
        .unwrap();

        let search = |text: &str, expected| {
            let query = work.query_embedder_for(&[scope], &cancel).unwrap().unwrap();
            let input = SearchInput {
                scope_ids: vec![scope],
                query: text.into(),
                query_vector_cache: true,
                ..SearchInput::default()
            };
            let result = core
                .search(&input, Some(query.embedder.as_ref()), &cancel)
                .unwrap();
            assert_eq!(result.semantic, expected);
            assert_eq!(
                query.record(&work, result.semantic, &cancel),
                Ok("available")
            );
        };
        search("query", SemanticSearch::Used);
        let key = (scope, Kind::Vector(VectorSubject::Memory));
        work.retry(key, &provider, admitted_now(1), ApiErrorKind::Timeout);
        let previous = "2000-01-01T00:00:00.000Z";
        work.lock()
            .health
            .get_mut(provider.id())
            .unwrap()
            .last_success = Some(previous.into());

        search("query", SemanticSearch::Cached);
        {
            let state = work.lock();
            assert_eq!(
                state.health[provider.id()].last_success.as_deref(),
                Some(previous)
            );
            assert!(state.health[provider.id()].retry.is_some());
        }
        assert_eq!(embedder.calls.load(Ordering::Relaxed), 2);

        search("different query", SemanticSearch::Used);
        let state = work.lock();
        assert!(state.health[provider.id()].retry.is_none());
        assert_ne!(
            state.health[provider.id()].last_success.as_deref(),
            Some(previous)
        );
        assert_eq!(embedder.calls.load(Ordering::Relaxed), 3);
    }

    #[test]
    fn query_embedding_runs_during_background_retry() {
        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        let (core, scope) = query_database(home.path());
        let provider = embedding_provider(30);
        let (work, embedder) = query_work(&paths, scope, &provider, vec![Ok(())]);
        let key = (scope, Kind::Vector(VectorSubject::Memory));

        work.retry(
            key,
            &provider,
            admitted_now(1),
            ApiErrorKind::HttpStatus(400),
        );
        assert!(work.lock().next_attempt(&provider, 1).is_some());

        assert_eq!(search_route(&work, &core, scope), Ok("available"));
        assert_eq!(embedder.calls.load(Ordering::Relaxed), 1);
        assert!(work.lock().health[provider.id()].retry.is_none());
    }

    #[test]
    fn query_embedding_authentication_failure_blocks_provider() {
        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        let (core, scope) = query_database(home.path());
        let provider = embedding_provider(30);
        let (work, embedder) = query_work(
            &paths,
            scope,
            &provider,
            vec![Err(ApiErrorKind::Authentication)],
        );

        assert_eq!(
            search_route(&work, &core, scope).err(),
            Some("AUTHENTICATION_FAILED")
        );
        assert_eq!(
            work.lock().blocked(&provider, 1),
            Some("AUTHENTICATION_FAILED")
        );
        assert_eq!(
            search_route(&work, &core, scope).err(),
            Some("AUTHENTICATION_FAILED")
        );
        assert_eq!(embedder.calls.load(Ordering::Relaxed), 1);
        let seen = work.lock().lane_revision;
        work.observe(&provider, Ok(()));
        let state = work.lock();
        assert_eq!(state.blocked(&provider, 1), None);
        assert_ne!(
            state.lane_revision, seen,
            "successful probe releases idle lanes"
        );
    }

    #[test]
    fn query_embedding_timeout_is_capped() {
        for (seconds, query_seconds) in [(5, 5), (30, 10), (1800, 10)] {
            let provider = embedding_provider(seconds);
            let query = provider
                .endpoint(None, Some(QUERY_TIMEOUT_SECONDS))
                .unwrap();
            assert_eq!(query.timeout(), Duration::from_secs(query_seconds));
            let background = provider.endpoint(None, None).unwrap();
            assert_eq!(
                background.timeout(),
                Duration::from_secs(u64::from(seconds))
            );
        }
    }

    #[test]
    fn lanes_remember_wakes_during_a_step_and_recheck_after_timeout() {
        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        let work = Work::new(&paths, Providers::default());
        let stopped = AtomicBool::new(false);
        let initial = work.lock().lane_revision;
        work.wake_lanes();
        work.wake_lanes();
        let seen = work
            .wait_for_work(Some(initial), LANE_RECHECK, &stopped)
            .unwrap();
        assert_ne!(seen, initial);

        let delay = Duration::from_millis(25);
        let start = Instant::now();
        assert_eq!(work.wait_for_work(Some(seen), delay, &stopped), Some(seen));
        assert!(start.elapsed() >= delay);

        stopped.store(true, Ordering::Release);
        assert_eq!(work.wait_for_work(Some(seen), LANE_RECHECK, &stopped), None);
    }

    #[test]
    fn provider_failures_log_once_per_reason_and_again_after_success() {
        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        crate::platform::ensure_private_directory(&paths.root).unwrap();
        let work = Work::new(&paths, Providers::default());
        let provider = embedding_provider(30);
        register_provider(&paths, &provider);
        let key = (
            ScopeId::from_bytes([1; 16]),
            Kind::Vector(VectorSubject::Memory),
        );
        let reasons = [
            ApiErrorKind::Timeout,
            ApiErrorKind::HttpStatus(429),
            ApiErrorKind::HttpStatus(503),
        ];
        for reason in reasons {
            work.retry(key, &provider, admitted_now(1), reason);
            work.retry(key, &provider, admitted_now(1), reason);
        }
        work.success(&provider, None);
        work.retry(
            key,
            &provider,
            admitted_now(1),
            ApiErrorKind::HttpStatus(503),
        );
        let log = worker_logs::read(&paths.root.join("logs"), &json!({})).unwrap();
        let entries = log["items"].as_array().unwrap();
        assert_eq!(entries.len(), 4, "{log}");
        assert_eq!(entries[0]["code"], "TIMEOUT");
        assert!(entries[1]["message"].as_str().unwrap().contains("429"));
        for entry in &entries[2..] {
            assert!(entry["message"].as_str().unwrap().contains("503"));
        }
        assert!(
            entries
                .iter()
                .all(|entry| entry["work"] == key.1.fields(key.0))
        );
    }

    #[test]
    fn summary_logs_changed_reasons_and_recovers() {
        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        let work = Work::new(&paths, Providers::default());
        let (core, _) = query_database(home.path());
        let cancel = Cancel::new();
        let mut last_failure = None;
        let config = paths.root.join("config.json");
        config::write_secure(&config, b"broken").unwrap();
        for _ in 0..2 {
            work.refresh_summary(&core, &cancel, &mut last_failure);
        }
        std::fs::remove_file(&config).unwrap();
        crate::platform::ensure_private_directory(&config).unwrap();
        work.refresh_summary(&core, &cancel, &mut last_failure);
        std::fs::remove_dir(&config).unwrap();
        work.refresh_summary(&core, &cancel, &mut last_failure);
        assert_eq!(last_failure, None);
        crate::platform::ensure_private_directory(&config).unwrap();
        work.refresh_summary(&core, &cancel, &mut last_failure);

        let log = worker_logs::read(&paths.root.join("logs"), &json!({})).unwrap();
        let entries = log["items"].as_array().unwrap();
        assert_eq!(entries.len(), 3, "{log}");
        assert!(
            entries
                .iter()
                .all(|entry| entry["code"] == "WORK_SUMMARY_ERROR")
        );
        assert!(
            entries[0]["message"]
                .as_str()
                .unwrap()
                .contains("CONFIG_INVALID")
        );
        for entry in &entries[1..] {
            assert!(entry["message"].as_str().unwrap().contains("CONFIG_IO"));
        }
    }

    #[test]
    fn background_storage_backoff_doubles_caps_and_resets() {
        let failure = Err(memnive_core::Error::VectorTargetMismatch);
        let mut backoff = Duration::ZERO;
        for seconds in [1, 2, 4, 8, 16, 32, 60, 60] {
            backoff = storage_backoff_after(backoff, &failure).unwrap();
            assert_eq!(backoff, Duration::from_secs(seconds));
        }
        for ignored in [
            memnive_core::Error::Cancelled,
            memnive_core::Error::UnknownScope,
        ] {
            assert_eq!(storage_backoff_after(backoff, &Err(ignored)), None);
        }
        for processed in [false, true] {
            let reset = storage_backoff_after(backoff, &Ok(processed)).unwrap();
            assert_eq!(reset, Duration::ZERO);
            assert_eq!(
                storage_backoff_after(reset, &failure),
                Some(Duration::from_secs(1))
            );
        }
    }

    #[test]
    fn successful_provider_observation_clears_authentication_block_and_retry() {
        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        let work = Work::new(
            &paths,
            Providers {
                environment: Some(BTreeMap::from([(
                    "OPENAI_API_KEY".into(),
                    "synthetic-test-key".into(),
                )])),
                ..Providers::default()
            },
        );
        let provider = Provider::new(
            json!({"providerId":"generation-for-test","kind":"generation","model":"gpt-6-luna"}),
            Utc::now().to_rfc3339(),
        )
        .unwrap();
        register_provider(&paths, &provider);
        let key = (ScopeId::from_bytes([0; 16]), Kind::Llm(Stage::Plan));
        let revision = 1;
        work.retry(
            key,
            &provider,
            admitted_now(revision),
            ApiErrorKind::Authentication,
        );
        assert_eq!(work.observation(&provider, revision)["state"], "disabled");
        assert_eq!(work.lock().blocked(&provider, revision + 1), None);

        work.observe(&provider, Err("CONNECTION_FAILED"));
        assert_eq!(
            work.lock().blocked(&provider, revision),
            Some("AUTHENTICATION_FAILED"),
        );
        assert_eq!(work.observation(&provider, revision)["state"], "disabled");

        work.observe(&provider, Ok(()));
        assert_eq!(work.lock().blocked(&provider, revision), None);
        assert_eq!(work.observation(&provider, revision)["state"], "ok");
        assert!(work.lock().health[provider.id()].retry.is_none());
    }

    #[test]
    fn learning_keeps_the_worker_until_the_background_wait_reaches_its_cap() {
        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        let work = Work::new(&paths, Providers::default());
        let provider = Provider::new(
            json!({"providerId":"shared","kind":"generation","model":"gpt-6-luna"}),
            Utc::now().to_rfc3339(),
        )
        .unwrap();
        register_provider(&paths, &provider);
        for seconds in [1, 2, 4, 8, 16, 32, 60] {
            work.retry_provider(
                &provider,
                1,
                ApiErrorKind::Timeout,
                Some((None, Instant::now())),
            );
            let mut state = work.lock();
            assert_eq!(state.can_wait_for_learning(&provider, 1), seconds < 60);
            let retry = state
                .health
                .get_mut(provider.id())
                .unwrap()
                .retry
                .as_mut()
                .unwrap();
            assert_eq!(retry.backoff, Duration::from_secs(seconds));
            retry.until = Instant::now();
        }
        work.success(&provider, Some(Instant::now()));
        assert!(work.lock().can_wait_for_learning(&provider, 1));
    }

    #[test]
    fn calls_running_when_a_wait_starts_neither_end_nor_lengthen_it() {
        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        let work = Work::new(&paths, Providers::default());
        let provider = Provider::new(
            json!({"providerId":"generation-for-test","kind":"generation","model":"gpt-6-luna"}),
            Utc::now().to_rfc3339(),
        )
        .unwrap();
        register_provider(&paths, &provider);
        let key = (ScopeId::from_bytes([0; 16]), Kind::Llm(Stage::Plan));
        let backoff = |work: &Work| {
            let state = work.lock();
            assert!(state.next_attempt(&provider, 1).is_some());
            state.health[provider.id()].retry.as_ref().unwrap().backoff
        };
        let running = admitted_now(1);
        let rate_limited = ApiErrorKind::HttpStatus(429);
        work.retry(key, &provider, admitted_now(1), rate_limited);
        assert_eq!(backoff(&work), Duration::from_secs(1));

        work.retry(key, &provider, running, rate_limited);
        assert_eq!(backoff(&work), Duration::from_secs(1));
        work.success(&provider, Some(running.at));
        assert_eq!(backoff(&work), Duration::from_secs(1));

        // A call admitted under an older revision cannot replace the wait either.
        let older = Admission {
            revision: 0,
            at: running.at,
        };
        work.retry(key, &provider, older, rate_limited);
        assert_eq!(backoff(&work), Duration::from_secs(1));

        // A call admitted after the wait ended reports the Provider's state now.
        work.lock()
            .health
            .get_mut(provider.id())
            .unwrap()
            .retry
            .as_mut()
            .unwrap()
            .until = Instant::now();
        work.retry(key, &provider, admitted_now(1), rate_limited);
        assert_eq!(backoff(&work), Duration::from_secs(2));
        work.success(&provider, Some(Instant::now()));
        assert!(work.lock().health[provider.id()].retry.is_none());

        // An authentication block outlasts a call that was already running.
        let running = admitted_now(1);
        work.retry(
            key,
            &provider,
            admitted_now(1),
            ApiErrorKind::Authentication,
        );
        work.success(&provider, Some(running.at));
        assert_eq!(
            work.lock().blocked(&provider, 1),
            Some("AUTHENTICATION_FAILED")
        );

        // A newer revision's failure starts its own wait, even for a call
        // admitted before the older revision's wait started.
        let newer = Admission {
            revision: 2,
            at: running.at,
        };
        work.retry(key, &provider, newer, rate_limited);
        assert!(work.lock().next_attempt(&provider, 2).is_some());
    }

    #[test]
    fn a_run_between_summaries_updates_the_idle_row_date() {
        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        let (core, scope) = query_database(home.path());
        let (work, _) = query_work(&paths, scope, &embedding_provider(30), vec![]);
        let config = work.read_config().unwrap();
        let idle_since = || {
            let rows = work
                .summary(&core, &Cancel::new(), &config, &[scope])
                .unwrap();
            let row = rows.iter().find(|row| row["subject"] == "memory").unwrap();
            assert_eq!(row["running"], false);
            row["stateSince"].as_str().unwrap().to_owned()
        };
        let before = idle_since();
        std::thread::sleep(Duration::from_millis(2));
        drop(work.running((scope, Kind::Vector(VectorSubject::Memory))));
        assert!(idle_since() > before);
    }
}
