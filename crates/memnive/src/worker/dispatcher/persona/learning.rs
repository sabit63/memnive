use super::{
    Cancel, CoreDispatcher, DispatchError, DispatchResult, Error, PARTNER_ID, PersonaBinding,
    SharedPersona, Store, Value, check_seed_name, json,
};
use crate::{
    platform::config::Config,
    providers::registry::GENERATION_MODELS,
    worker::{
        dispatcher::BackgroundRequest,
        work::{
            Capability, LANE_RECHECK,
            generation::plan_wait_ms,
            learning::{Grant, Lease, Outcome, Scan},
        },
    },
};
use chrono::Utc;
use memnive_core::GenerationModel;
use psynive_core::{
    AcquireConsolidation, AcquireReflection, ConsolidationStatus, LearningLeaseToken,
    REFLECTION_FAILURE_LIMIT, ReflectionStatus, ScopePurpose,
};
use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

// Reflection may make a second call. Leave a minute for the dispatcher to commit.
fn lease_ttl() -> Duration {
    let longest = GENERATION_MODELS
        .into_iter()
        .map(GenerationModel::timeout)
        .max()
        .expect("at least one registered generation model");
    longest * 2 + Duration::from_secs(60)
}

#[derive(Default)]
pub(in crate::worker::dispatcher) struct Learning {
    last: Option<String>,
    active: Option<ActiveLearning>,
    acquire_failures: HashSet<String>,
}

struct ActiveLearning {
    grant: Grant,
    cancel: Cancel,
    deadline: Instant,
    token: LearningLeaseToken,
    expires_at: i64,
    retry: Option<CommitRetry>,
}

struct CommitRetry {
    output: Outcome,
    next: Instant,
    delay: Duration,
}

pub(super) fn transient_storage(error: &Error) -> bool {
    use rusqlite::ErrorCode;
    use std::io::ErrorKind;
    match error {
        Error::CommitInUse | Error::Memory(memnive_core::Error::InUse) => true,
        Error::Sqlite(error) => matches!(
            error.sqlite_error_code(),
            Some(
                ErrorCode::DatabaseBusy
                    | ErrorCode::DatabaseLocked
                    | ErrorCode::SystemIoFailure
                    | ErrorCode::DiskFull
            )
        ),
        Error::Io(error) | Error::Memory(memnive_core::Error::Io(error)) => matches!(
            error.kind(),
            ErrorKind::Interrupted
                | ErrorKind::WouldBlock
                | ErrorKind::TimedOut
                | ErrorKind::StorageFull
                | ErrorKind::ResourceBusy
        ),
        _ => false,
    }
}

impl Learning {
    pub(super) fn active_for(&self, id: &str) -> bool {
        self.unexpired().is_some_and(|active| active.grant.id == id)
    }

    // A successful channel send can race the learner dropping its receiver.
    // In that case there is no commit to clear the dispatcher state.
    fn unexpired(&self) -> Option<&ActiveLearning> {
        self.active.as_ref().filter(|active| {
            Instant::now() < active.deadline && Utc::now().timestamp_millis() < active.expires_at
        })
    }
}

enum Step {
    Idle,
    Pending,
    Waiting(i64),
    Blocked(&'static str),
    Running(i64),
    Acquired(Lease),
}

fn blocked(status: &ReflectionStatus, limit: u32) -> Option<&'static str> {
    if !status.input_rejected.is_empty() {
        Some("INPUT_REJECTED")
    } else if status
        .too_large
        .iter()
        .any(|size| size.required_bytes > limit as usize)
    {
        Some("REFLECTION_INPUT_TOO_LARGE")
    } else if status
        .failures
        .iter()
        .any(|f| f.failures >= REFLECTION_FAILURE_LIMIT)
    {
        Some("REFLECTION_FAILED")
    } else {
        None
    }
}

pub(in crate::worker::dispatcher) fn ready_at(
    core: &memnive_core::Core,
    persona: &SharedPersona,
    config: &Config,
    prompt: Option<i64>,
    now: i64,
    cancel: &Cancel,
) -> DispatchResult<Option<i64>> {
    let wait = plan_wait_ms(config);
    if wait == 0 {
        return Ok(None);
    }
    // After a server clock correction, a future local timestamp cannot
    // establish when the quiet period began.
    let mut latest = prompt.filter(|&at| at <= now);
    let scope = persona
        .scope_bindings(cancel)?
        .into_iter()
        .find_map(|(id, purpose)| {
            matches!(purpose, ScopePurpose::Conversation(p) if p == PARTNER_ID).then_some(id)
        });
    if let Some(scope) = scope {
        // Core returns both timestamps in the hit. A future-dated page can
        // precede the entire live window, so continue until no hit can improve it.
        let mut query = memnive_core::FindInput {
            scope_ids: vec![scope],
            period: Some(memnive_core::Period {
                from: Some(now.saturating_sub(wait)),
                to: None,
            }),
            limit: Some(100),
            ..Default::default()
        };
        'pages: loop {
            let page = core.find(&query, cancel)?;
            for hit in page.hits {
                if latest.is_some_and(|at| hit.at <= at) {
                    break 'pages;
                }
                if let memnive_core::FindRecord::Memory(memory) = hit.record {
                    let at = hit.at.min(memory.saved_at);
                    if at <= now {
                        latest = latest.max(Some(at));
                    }
                }
            }
            query.cursor = page.next_cursor;
            if query.cursor.is_none() {
                break;
            }
        }
    }
    Ok(latest
        .map(|last| last.saturating_add(wait))
        .filter(|&at| at > now))
}

#[derive(Default)]
struct Activity {
    latest_prompt: Option<i64>,
    complete: Vec<String>,
}

struct Pending {
    store: Store,
    by_persona: HashMap<String, Activity>,
}

impl Pending {
    fn scan(paths: &crate::platform::PlatformPaths) -> std::io::Result<Option<Self>> {
        let Some(store) = Store::persona_queue(paths)? else {
            return Ok(None);
        };
        let mut by_persona = HashMap::<String, Activity>::new();
        for key in store.persona_keys()? {
            let key = key?;
            let Some((id, at, complete)) = store.persona_activity(&key)? else {
                continue;
            };
            let activity = by_persona.entry(id).or_default();
            if complete {
                activity.complete.push(key);
            } else if at <= Utc::now().timestamp_millis() {
                // An ahead-of-clock prompt must not hide a more recent valid one.
                activity.latest_prompt = activity.latest_prompt.max(Some(at));
            }
        }
        Ok(Some(Self { store, by_persona }))
    }
}

impl CoreDispatcher<'_> {
    // Generation consumes the SDK lease. The resulting opaque
    // attempt cannot be converted to Aborted. Keep its exact token so a failed
    // forget can release just this lease without applying the generated reply.
    fn abort_active_lease(&self, active: &ActiveLearning) {
        let dir = self.paths.root.join("personas").join(&active.grant.id);
        if crate::platform::persona::check_created(self.paths, &active.grant.id).is_err()
            || SharedPersona::abort_learning_lease(&dir, &active.token).is_err()
        {
            self.work.log(
                None,
                "PERSONA_LEARNING_ABORT_FAILED",
                &format!(
                    "Could not release learning lease for persona {}.",
                    active.grant.id
                ),
            );
        }
    }

    pub(in crate::worker::dispatcher) fn reset_learning(&mut self) {
        if let Some(active) = self.learning.active.take()
            && active.retry.is_some()
        {
            self.abort_active_lease(&active);
        }
        self.learning = Default::default();
        let mut state = self.work.lock();
        state.learning = None;
        state.learning_grant = None;
    }

    pub(in crate::worker::dispatcher) fn has_active_learning(&mut self) -> bool {
        if self.learning.unexpired().is_some() {
            return true;
        }
        if let Some(active) = self.learning.active.take() {
            self.work.lock().learning_grant = None;
            self.abort_active_lease(&active);
        }
        false
    }

    #[cfg(test)]
    pub(in crate::worker::dispatcher) fn expire_learning(&mut self) {
        self.learning.active.as_mut().unwrap().deadline = Instant::now();
    }

    pub(super) fn wake_learning(&self) {
        self.work.lock().learning = None;
        self.work.wake_lanes();
    }

    pub(in crate::worker) fn waiting_for_learning(&self) -> bool {
        // An already sent request still commits if its permission was revoked.
        if self
            .learning
            .unexpired()
            .is_some_and(|active| !active.cancel.is_cancelled())
        {
            return true;
        }
        if self.core().is_err() || self.require_local_personas().is_err() {
            return false;
        }
        let Ok(config) = self.config() else {
            return false;
        };
        if !config.persona_learning.values().any(|&on| on) {
            return false;
        }
        let Some(provider) = self.work.selected(Capability::Generation, &config) else {
            return false;
        };
        let state = self.work.lock();
        state.can_wait_for_learning(&provider, config.revision)
            && state
                .learning
                .as_ref()
                .is_none_or(|scan| scan.revision != config.revision || scan.pending)
    }

    fn pending_activity(
        &self,
        snapshot: Option<&Pending>,
        id: &str,
        deliver: bool,
    ) -> DispatchResult<(Option<i64>, bool)> {
        let Some(queue) = snapshot else {
            return Ok((None, false));
        };
        let Some(activity) = queue.by_persona.get(id) else {
            return Ok((None, false));
        };
        if !deliver || activity.complete.is_empty() {
            return Ok((activity.latest_prompt, !activity.complete.is_empty()));
        }
        let binding = PersonaBinding {
            persona_id: id.into(),
        };
        let mut pending = false;
        for key in &activity.complete {
            // Only the key is a hint. Delivery rereads the signed pair under
            // queue.lock and checks its binding before starting a write.
            if self
                .deliver_persona(&queue.store, key, Some(&binding))
                .is_err()
                || queue
                    .store
                    .persona_activity(key)
                    .map_err(DispatchError::internal_with_cause)?
                    .is_some_and(|(owner, _, _)| owner == id)
            {
                pending = true;
            }
        }
        Ok((activity.latest_prompt, pending))
    }

    fn learning_step(
        &self,
        id: &str,
        config: &Config,
        limit: u32,
        acquire: bool,
        snapshot: Option<&Pending>,
        cancel: &Cancel,
    ) -> DispatchResult<(Step, usize)> {
        let invalid_forget = self.resume_forgetting(Some(id))?;
        let permits_learning = Store::local(self.paths)
            .and_then(|store| store.permits_learning(id))
            .map_err(super::file_error)?;
        let (prompt, pending) = self.pending_activity(snapshot, id, acquire)?;
        self.with_persona(id, false, |persona| {
            check_seed_name(&persona.seed()?.name)?;
            persona.finish_forgetting(PARTNER_ID, cancel)?;
            let status = persona.reflection_status()?;
            let count = status.pending_traces;
            if let Some(lease) = status.lease {
                return Ok((Step::Running(lease.expires_at), count));
            }
            if invalid_forget || !permits_learning {
                return Ok((Step::Blocked("FORGETTING_INVALID"), count));
            }
            if pending {
                return Ok((Step::Blocked("SAVE_PENDING"), count));
            }
            if let Some(reason) = blocked(&status, limit) {
                return Ok((Step::Blocked(reason), count));
            }
            let wait = ready_at(
                self.core()?,
                &persona,
                config,
                prompt,
                Utc::now().timestamp_millis(),
                cancel,
            )?;
            let run = acquire && wait.is_none();
            if count != 0 {
                if !run {
                    return Ok((wait.map_or(Step::Pending, Step::Waiting), count));
                }
                let step = match persona.acquire_reflection_lease(limit, lease_ttl(), cancel)? {
                    AcquireReflection::Acquired(lease) => Step::Acquired(Lease::Reflection(lease)),
                    AcquireReflection::InputTooLarge { .. } => {
                        Step::Blocked("REFLECTION_INPUT_TOO_LARGE")
                    }
                    AcquireReflection::Leased { expires_at, .. } => Step::Running(expires_at),
                    AcquireReflection::Idle => Step::Idle,
                    _ => {
                        return Err(DispatchError::internal_with_cause(
                            "Unknown reflection lease state",
                        ));
                    }
                };
                return Ok((step, count));
            }
            if !run {
                let step = match persona.consolidation_status(limit, cancel)? {
                    ConsolidationStatus::Idle => Step::Idle,
                    ConsolidationStatus::Pending => wait.map_or(Step::Pending, Step::Waiting),
                    ConsolidationStatus::Leased { expires_at, .. } => Step::Running(expires_at),
                    ConsolidationStatus::InputTooLarge { .. } => {
                        Step::Blocked("CONSOLIDATION_INPUT_TOO_LARGE")
                    }
                    _ => {
                        return Err(DispatchError::internal_with_cause(
                            "Unknown consolidation status",
                        ));
                    }
                };
                return Ok((step, count));
            }
            let step = match persona.acquire_consolidation_lease(limit, lease_ttl(), cancel) {
                Ok(AcquireConsolidation::Acquired(lease)) => {
                    Step::Acquired(Lease::Consolidation(lease))
                }
                Ok(AcquireConsolidation::Idle) => Step::Idle,
                Ok(AcquireConsolidation::Leased { expires_at, .. }) => Step::Running(expires_at),
                Ok(_) => {
                    return Err(DispatchError::internal_with_cause(
                        "Unknown consolidation lease state",
                    ));
                }
                Err(Error::ConsolidationInputTooLarge { .. }) => {
                    Step::Blocked("CONSOLIDATION_INPUT_TOO_LARGE")
                }
                Err(error) => return Err(error.into()),
            };
            Ok((step, count))
        })
    }

    pub(in crate::worker) fn acquire_learning(
        &mut self,
        revision: i64,
        limit: Option<u32>,
        cancel: &Cancel,
    ) -> Option<(Grant, Lease)> {
        let config = self.config().ok()?;
        if self.has_active_learning()
            || revision != config.revision
            || self.require_local_personas().is_err()
            || self.work.lock().draining
        {
            return None;
        }
        let mut delay = LANE_RECHECK;
        let mut pending = false;
        if let Some(limit) = limit
            && config.persona_learning.values().any(|&on| on)
        {
            let snapshot = Pending::scan(self.paths);
            let ids: Vec<_> = config
                .persona_learning
                .iter()
                .filter_map(|(id, on)| on.then_some(id))
                .collect();
            let start =
                ids.partition_point(|id| Some(id.as_str()) <= self.learning.last.as_deref());
            for id in ids[start..].iter().chain(&ids[..start]).copied() {
                let Some((step, _)) = snapshot.as_ref().ok().and_then(|pending| {
                    self.learning_step(id, &config, limit, true, pending.as_ref(), cancel)
                        .ok()
                }) else {
                    if self.learning.acquire_failures.insert(id.clone()) {
                        self.work.log(
                            None,
                            "PERSONA_LEARNING_ACQUIRE_FAILED",
                            &format!("Could not prepare learning for persona {id}."),
                        );
                    }
                    continue;
                };
                self.learning.acquire_failures.remove(id);
                match step {
                    Step::Acquired(lease) => {
                        self.learning.last = Some(id.clone());
                        let grant = Grant {
                            id: id.clone(),
                            generation: uuid::Uuid::new_v4(),
                        };
                        let (token, expires_at) = match &lease {
                            Lease::Reflection(lease) => (lease.token(), lease.expires_at()),
                            Lease::Consolidation(lease) => (lease.token(), lease.expires_at()),
                        };
                        self.learning.active = Some(ActiveLearning {
                            grant: grant.clone(),
                            cancel: cancel.clone(),
                            deadline: Instant::now() + lease_ttl(),
                            token,
                            expires_at,
                            retry: None,
                        });
                        self.work.lock().learning_grant = Some(grant.clone());
                        return Some((grant, lease));
                    }
                    Step::Waiting(at) | Step::Running(at) => {
                        pending = true;
                        delay = delay.min(Duration::from_millis(
                            at.saturating_sub(Utc::now().timestamp_millis()).max(0) as u64,
                        ));
                    }
                    _ => {}
                }
            }
        }
        self.work.lock().learning = Some(Scan {
            revision,
            has_key: limit.is_some(),
            pending,
            next: Instant::now() + delay,
        });
        None
    }

    pub(super) fn revoke_learning_call(&self, id: &str) {
        let mut state = self.work.lock();
        if state
            .learning_grant
            .as_ref()
            .is_some_and(|grant| grant.id == id)
        {
            state.learning_grant = None;
        }
    }

    pub(in crate::worker) fn abort_learning(&mut self, grant: &Grant, lease: Lease) {
        self.commit_learning(grant, lease.abort());
    }

    // Keep retry scheduling on the dispatcher. Even with no further requests
    // or a disabled provider, the lease can settle without a new model call.
    pub(in crate::worker) fn retry_learning(&mut self) -> Option<Duration> {
        let active = self.learning.active.as_ref()?;
        active.retry.as_ref()?;
        if !self.has_active_learning() {
            self.wake_learning();
            return None;
        }
        let active = self.learning.active.as_mut()?;
        if active.retry.as_ref()?.next <= Instant::now() {
            let retry = active.retry.take()?;
            let grant = active.grant.clone();
            self.try_commit_learning(&grant, retry.output, retry.delay);
        }
        let active = self.learning.active.as_ref()?;
        let next = active.retry.as_ref()?.next.min(active.deadline);
        Some(next.saturating_duration_since(Instant::now()))
    }

    pub(in crate::worker) fn commit_learning(&mut self, grant: &Grant, output: Outcome) {
        self.try_commit_learning(grant, output, Duration::ZERO);
    }

    fn try_commit_learning(&mut self, grant: &Grant, output: Outcome, delay: Duration) {
        // The active lease belongs to one opening of the database. Close and
        // restore clear it before replacing the Core.
        if !self.has_active_learning()
            || !self
                .learning
                .active
                .as_ref()
                .is_some_and(|active| &active.grant == grant && active.retry.is_none())
        {
            return;
        }
        let id = &grant.id;
        let api_called = output.has_api_call();
        if !api_called {
            if let Some(active) = self.learning.active.take() {
                self.work.lock().learning_grant = None;
                self.abort_active_lease(&active);
                self.wake_learning();
            }
            return;
        }
        // Revoking the next model call does not invalidate an attempt already
        // sent. After forgetting settles, the SDK rejects stale output while
        // retaining usage. Only this opening's unexpired lease can commit.
        let deferred = || DispatchError {
            retryable: true,
            ..DispatchError::internal()
        };
        let result = match self.resume_forgetting(Some(id)) {
            Ok(false) => self.with_persona(id, false, |persona| {
                // Recheck after opening the database, which may have waited on SQLite.
                if self.learning.unexpired().is_none() {
                    return Err(DispatchError::internal());
                }
                if !Store::local(self.paths)
                    .and_then(|store| store.permits_learning(id))
                    .map_err(|_| deferred())?
                {
                    return Err(deferred());
                }
                let result = match &output {
                    Outcome::Reflection { attempt, .. } => {
                        persona.commit_reflection_attempt(attempt).map(|_| ())
                    }
                    Outcome::Consolidation { attempt, .. } => {
                        persona.commit_consolidation_attempt(attempt).map(|_| ())
                    }
                };
                match result {
                    Ok(()) => Ok(()),
                    Err(error) if error.is_cancelled() => Ok(()),
                    Err(error) => Err(error.into()),
                }
            }),
            Ok(true) => Err(DispatchError::internal()),
            Err(_) => Err(deferred()),
        };
        if result.as_ref().is_err_and(|error| error.retryable)
            && self.learning.unexpired().is_some()
        {
            let next_delay = (delay * 2).clamp(Duration::from_millis(250), LANE_RECHECK);
            if let Some(active) = self.learning.active.as_mut() {
                active.retry = Some(CommitRetry {
                    output,
                    next: Instant::now() + next_delay,
                    delay: next_delay,
                });
            }
            if delay.is_zero() {
                self.work.log(
                    None,
                    "PERSONA_LEARNING_COMMIT_RETRY",
                    "Learning commit deferred while storage or forgetting is pending.",
                );
            }
            return;
        }
        let active = self.learning.active.take();
        self.work.lock().learning_grant = None;
        if result.is_ok() {
            self.release_persona(id);
        } else {
            if let Some(active) = active {
                self.abort_active_lease(&active);
            }
            self.work.log(
                None,
                "PERSONA_LEARNING_COMMIT_FAILED",
                &format!("Could not commit learning for persona {id}."),
            );
            self.wake_learning();
        }
    }
}

impl CoreDispatcher<'_> {
    pub(in crate::worker::dispatcher) fn persona_learning(
        &mut self,
        input: &Value,
    ) -> DispatchResult {
        self.require_local_personas()?;
        let id = input["personaId"].as_str().expect("validated persona");
        super::Home::resolve(Some(&self.paths.root)).and_then(|home| home.persona_dir(id))?;
        let action = input["action"].as_str().expect("validated action");
        let apply = input["dryRun"] == false && action != "status";
        let mut config = self.persona_config(input, apply)?;
        let binding = PersonaBinding {
            persona_id: id.into(),
        };
        if apply && action == "retry" {
            self.with_bound_persona(&binding, |persona, _| {
                persona.clear_reflection_failures(PARTNER_ID)?;
                Ok(())
            })?;
        }
        let changed =
            apply && matches!(action, "on" | "off") && config.learns(id) != (action == "on");
        if changed {
            if action == "on" {
                config.persona_learning.insert(id.into(), true);
            } else {
                config.persona_learning.remove(id);
            }
        }
        let enabled = config.learns(id);
        let provider = self.work.selected(Capability::Generation, &config);
        let model = provider
            .as_ref()
            .and_then(crate::providers::registry::Provider::model)
            .map(memnive_core::GenerationModel::model_id);
        let inspect = |config: &Config| {
            if enabled && let Some(provider) = &provider {
                let limit = self.work.learning_limit(provider);
                let pending =
                    Pending::scan(self.paths).map_err(DispatchError::internal_with_cause)?;
                self.learning_step(id, config, limit, false, pending.as_ref(), &self.cancel)
            } else {
                self.with_bound_persona(&binding, |persona, _| {
                    let count = persona.reflection_status()?.pending_traces;
                    Ok((Step::Blocked("PROVIDER_MISSING"), count))
                })
            }
        };
        // Validate before granting permission. Revocation must work even if
        // the queue or persona is unreadable, including during preview.
        let before = (action != "off").then(|| inspect(&config)).transpose()?;
        if changed {
            drop(self.commit_persona_config(Some(&mut config))?);
        }
        if changed && !enabled {
            self.release_after_forgetting(id);
        }
        if apply {
            self.wake_learning();
        }
        let snapshot = before.or_else(|| inspect(&config).ok());
        let count = snapshot.as_ref().map(|(_, count)| *count);
        let (state, reason) = match snapshot.map(|(step, _)| step) {
            _ if !enabled => ("off", None),
            None => ("unknown", None),
            Some(Step::Blocked(reason)) => ("blocked", Some(reason)),
            Some(Step::Running(_)) => ("running", None),
            Some(Step::Idle) => ("idle", None),
            Some(Step::Waiting(_)) => ("waiting", Some("WAIT_HOURS")),
            Some(Step::Pending) => ("pending", None),
            Some(Step::Acquired(_)) => unreachable!(),
        };
        if changed && !enabled {
            self.learning.acquire_failures.remove(id);
        }
        let mut value = json!({
            "personaId":id, "configRevision":config.revision, "enabled":enabled,
            "model":model, "state":state, "reason":reason, "pendingTraces":count
        });
        if enabled
            && let Some(provider) = provider
            && !matches!(state, "blocked" | "running" | "unknown")
        {
            let health = self.work.lock();
            if let Some(reason) = health.blocked(&provider, config.revision) {
                value["state"] = json!("blocked");
                value["reason"] = json!(reason);
            } else if health.next_attempt(&provider, config.revision).is_some() {
                value["state"] = json!("waiting");
                value["reason"] = json!("PROVIDER_RETRY");
            } else if action == "status" {
                self.deferred = Some(BackgroundRequest::LearningStatus(
                    self.work.clone(),
                    provider,
                    value,
                ));
                return Ok(Value::Null);
            }
        }
        Ok(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn learning_lease_covers_two_calls_for_every_registered_model() {
        let calls = lease_ttl() - Duration::from_secs(60);
        assert!(
            GENERATION_MODELS
                .iter()
                .all(|model| model.timeout() * 2 <= calls)
        );
        assert!(
            GENERATION_MODELS
                .iter()
                .any(|model| model.timeout() * 2 == calls)
        );
    }
}
