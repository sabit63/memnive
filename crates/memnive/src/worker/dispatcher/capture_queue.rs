use super::{CoreDispatcher, DispatchError, imports::conversation};
use crate::platform::config;
use crate::{
    capture::{
        Destination, Entry, PermissionSource, Policy, PolicyScope, Scope, Store, connection_name,
    },
    directory_settings::{self, DirectorySettings},
    platform::{self, PlatformPaths},
    process_environment::InvalidEnvironment,
    worker::{jobs::CoreJobs, work::Work},
    worker_logs,
};
use memnive_core::{
    Cancel, ConversationId, Core, EnvironmentId, Error, InputId, SaveInput, ScopeId,
};
#[cfg(test)]
use serde_json::json;
use std::{
    collections::{BTreeMap, HashSet},
    io,
    path::Path,
    sync::{
        Arc, MutexGuard,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

const POLL: Duration = Duration::from_millis(200);
const MAX_RETRY_DELAY: Duration = Duration::from_secs(30);
const TURN_RETENTION_POLL: Duration = Duration::from_secs(60);

pub(in crate::worker) struct CaptureWork {
    thread: thread::JoinHandle<()>,
    waiting_for_forget: Arc<AtomicBool>,
}

impl CaptureWork {
    pub(in crate::worker) fn waiting_for_forget(&self) -> bool {
        self.waiting_for_forget.load(Ordering::Relaxed) && !self.thread.is_finished()
    }

    pub(in crate::worker) fn join(self) -> thread::Result<()> {
        self.thread.join()
    }
}

fn poll_forgotten_turns(
    jobs: &CoreJobs,
    store: &Store,
    work: &Work,
    environment_id: EnvironmentId,
    waiting: &AtomicBool,
) -> io::Result<()> {
    let mut result = Ok(false);
    jobs.run(|core, cancel| {
        result = expire_forgotten_turns(
            work,
            store,
            core,
            environment_id,
            cancel,
            chrono::Utc::now().timestamp_millis(),
        );
    });
    waiting.store(matches!(result, Ok(true)), Ordering::Relaxed);
    result.map(|_| ())
}

impl CoreDispatcher<'_> {
    pub(super) fn publish_capture(&self) {
        let Ok(core) = self.core() else {
            return;
        };
        let result = self.write_capture_policy(core);
        self.work.lock().capture.policy_failed = result.is_err();
    }

    fn write_capture_policy(&self, core: &Core) -> io::Result<()> {
        let config = capture_config(self.paths)?;
        let store = Store::for_home(&self.paths.home)?;
        // Without a readable policy every epoch is new, which drops what is pending
        // instead of saving it against a switch nobody can check.
        let previous = store.policy().map_or_else(|_| Vec::new(), |p| p.scopes);
        store.publish(&build_policy(core, &config, &previous)?)
    }

    pub(in crate::worker) fn start_capture(&self) -> io::Result<(mpsc::Sender<()>, CaptureWork)> {
        let paths = self.paths.clone();
        let jobs = self.jobs.clone();
        let environment_id = self
            .environment_id()
            .map_err(|error| io::Error::other(error.message))?;
        let work = Arc::clone(&self.work);
        let store = Store::for_home(&paths.home)?;
        let _ = store.cleanup_on_startup();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let (stop, stopped) = mpsc::channel();
        let environment = self.process_environment();
        let waiting_for_forget = Arc::new(AtomicBool::new(false));
        let waiting = Arc::clone(&waiting_for_forget);
        // Even a zero idle timeout must let an overdue turn complete at startup.
        if poll_forgotten_turns(&jobs, &store, &work, environment_id, &waiting).is_err() {
            log_warning(
                &work,
                &paths,
                "CAPTURE_DELIVERY_FAILED",
                "Automatic capture delivery failed and will be retried.",
            );
        }
        if let Err(error) = &environment {
            self.mark_capture_unavailable(InvalidEnvironment::REASON, &error.to_string());
        }
        let thread = thread::Builder::new()
            .name("memnive-capture".into())
            .spawn(move || {
                let environment = environment.ok();
                let mut after = None;
                let mut last_cleanup = Instant::now();
                let mut last_retention_check = Instant::now();
                run_capture(
                    &work,
                    |delay| stopped.recv_timeout(delay),
                    || {
                        let mut cleanup = if last_cleanup.elapsed() >= POLL {
                            last_cleanup = Instant::now();
                            poll_forgotten_turns(&jobs, &store, &work, environment_id, &waiting)
                        } else {
                            Ok(())
                        };
                        if last_retention_check.elapsed() >= TURN_RETENTION_POLL {
                            last_retention_check = Instant::now();
                            cleanup = cleanup.and(
                                store.cleanup_old_turns(chrono::Utc::now().timestamp_millis()),
                            );
                        }
                        if environment.is_some() && store.has_pending()? {
                            Ok(true)
                        } else {
                            cleanup.map(|()| false)
                        }
                    },
                    || {
                        let environment = environment.as_ref()?;
                        let mut result = None;
                        jobs.run(|core, cancel| {
                            result = attempt_capture(&work, &store, &mut after, |entry| {
                                let delivered = deliver(
                                    &work,
                                    &store,
                                    core,
                                    environment_id,
                                    cancel,
                                    &entry,
                                    |directory| {
                                        runtime.block_on(codex_settings(
                                            directory,
                                            environment,
                                            cancel,
                                        ))
                                    },
                                )
                                .inspect(|()| {
                                    // Forget a just-saved input before the lanes can send it.
                                    // A failure here is retried by the next poll.
                                    let now = chrono::Utc::now().timestamp_millis();
                                    if let Ok(armed) = expire_forgotten_turns(
                                        &work,
                                        &store,
                                        core,
                                        environment_id,
                                        cancel,
                                        now,
                                    ) {
                                        waiting.store(armed, Ordering::Relaxed);
                                        work.wake_lanes();
                                    }
                                });
                                (delivered.is_ok() || !cancel.is_cancelled()).then_some(delivered)
                            });
                        });
                        result
                    },
                    || {
                        log_warning(
                            &work,
                            &paths,
                            "CAPTURE_DELIVERY_FAILED",
                            "Automatic capture delivery failed and will be retried.",
                        );
                    },
                );
            })?;
        Ok((
            stop,
            CaptureWork {
                thread,
                waiting_for_forget,
            },
        ))
    }

    pub(in crate::worker) fn log_capture_unavailable(&self) {
        self.mark_capture_unavailable(
            "CAPTURE_UNAVAILABLE",
            "The automatic capture queue could not be started.",
        );
    }

    fn mark_capture_unavailable(&self, reason: &'static str, message: &str) {
        self.work.lock().capture.unavailable = Some(reason);
        log_warning(&self.work, self.paths, reason, message);
    }
}

pub(super) fn build_policy(
    core: &Core,
    config: &config::Config,
    previous: &[PolicyScope],
) -> io::Result<Policy> {
    let scopes = core
        .list_scopes(&Cancel::new())
        .map_err(io::Error::other)?
        .into_iter()
        .filter(|scope| crate::scope_host::is_work_scope(&scope.name))
        .filter(|scope| config.scope_permission(scope.id).is_log())
        .map(|scope| {
            let id = uuid::Uuid::from_bytes(*scope.id.as_bytes());
            let allow_capture = config.scope_permission(scope.id).captures();
            // An epoch lasts until the log is switched, so turning it back on
            // does not revive conversations that were pending when it went off.
            let epoch = config.scope_permission(scope.id).capture_epoch.map_or_else(
                || {
                    previous
                        .iter()
                        .find(|p| p.scope.id == id && p.allow_capture == allow_capture)
                        .map_or_else(
                            || uuid::Uuid::now_v7().to_string(),
                            |p| p.scope.epoch.clone(),
                        )
                },
                |id| id.to_string(),
            );
            PolicyScope {
                allow_capture,
                scope: Scope {
                    id,
                    name: scope.name,
                    epoch,
                },
            }
        })
        .collect();
    Ok(Policy {
        persona_generation: None,
        scopes,
    })
}

pub(in crate::worker) fn reconcile_epochs(paths: &PlatformPaths, server: bool) -> io::Result<()> {
    let mut config = match capture_config(paths) {
        Err(_) if !server => return Ok(()),
        result => result?,
    };
    if !config
        .scope_permissions
        .values()
        .any(|p| p.is_log() && p.capture_epoch.is_some() != server)
    {
        return Ok(());
    }
    let store = Store::for_home(&paths.home)?;
    let mut policy = store.policy().unwrap_or(Policy {
        persona_generation: None,
        scopes: Vec::new(),
    });
    for (id, permission) in &mut config.scope_permissions {
        if !permission.is_log() {
            continue;
        }
        let scope = policy
            .scopes
            .iter_mut()
            .find(|s| s.scope.id.to_string() == *id);
        if server {
            let enabled = permission.captures();
            permission.capture_epoch.get_or_insert_with(|| {
                scope
                    .filter(|s| s.allow_capture == enabled)
                    .and_then(|s| s.scope.epoch.parse().ok())
                    .unwrap_or_else(uuid::Uuid::now_v7)
            });
        } else if let Some(epoch) = permission.capture_epoch.take()
            && let Some(scope) = scope
        {
            scope.scope.epoch = epoch.to_string();
            scope.allow_capture = permission.captures();
        }
    }
    // Publish the standalone copy first so an interrupted transition can be repeated.
    if !server {
        store.publish(&policy)?;
    }
    config::prepare_save(&paths.root.join("config.json"), &config)
        .and_then(config::PreparedConfig::commit)
        .map_err(|_| io::Error::other("Cannot save capture epochs."))
}

fn capture_config(paths: &PlatformPaths) -> io::Result<config::Config> {
    config::read_optional(&paths.root.join("config.json"))
        .map(Option::unwrap_or_default)
        .map_err(|error| match error {
            config::Error::Io(error) => error,
            config::Error::Invalid { .. } => io::Error::new(
                io::ErrorKind::InvalidData,
                "Invalid capture Scope configuration",
            ),
        })
}

fn log_warning(work: &Work, paths: &PlatformPaths, code: &str, message: &str) {
    let _logs = work.lock_logs();
    let _ = worker_logs::append(&paths.root.join("logs"), "warning", code, message, None);
}

fn retry_delay(previous_failures: u32) -> Duration {
    POLL.saturating_mul(2_u32.saturating_pow(previous_failures))
        .min(MAX_RETRY_DELAY)
}

type CaptureAttempt = (Option<String>, io::Result<()>);

fn attempt_capture(
    work: &Work,
    store: &Store,
    after: &mut Option<String>,
    deliver: impl FnOnce(Entry) -> Option<io::Result<()>>,
) -> Option<CaptureAttempt> {
    let selected = match store.next_with_pending(after.as_deref(), |pending| {
        work.lock().capture.retain_pending(pending);
    }) {
        Ok(Some(selected)) => selected,
        Ok(None) => {
            *after = None;
            return None;
        }
        Err(error) => return Some((None, Err(error))),
    };
    *after = Some(selected.conversation);
    let result = match selected.entry {
        Ok(Some(entry)) => deliver(entry)?,
        // The selected event was already completed, removed, or stopped as invalid.
        Ok(None) => Ok(()),
        Err(error) => Err(error),
    };
    Some((after.clone(), result))
}

fn run_capture(
    work: &Work,
    mut wait_for_stop: impl FnMut(Duration) -> Result<(), mpsc::RecvTimeoutError>,
    mut has_pending: impl FnMut() -> io::Result<bool>,
    mut attempt: impl FnMut() -> Option<CaptureAttempt>,
    mut warn: impl FnMut(),
) {
    let mut delay = POLL;
    let mut failures = 0u32;
    while wait_for_stop(delay) == Err(mpsc::RecvTimeoutError::Timeout) {
        let outcome = match has_pending() {
            Ok(true) => attempt(),
            Ok(false) => {
                work.lock().capture.retain_pending(&HashSet::new());
                None
            }
            Err(error) => Some((None, Err(error))),
        };
        delay = match outcome {
            Some((conversation, Ok(()))) => {
                failures = 0;
                work.lock().capture.record_success(conversation.as_deref());
                Duration::ZERO
            }
            Some((conversation, Err(error))) if !delivery_interrupted(&error) => {
                let first_failure = work.lock().capture.record_failure(conversation);
                if first_failure {
                    warn();
                }
                let retry = retry_delay(failures);
                failures = failures.saturating_add(1);
                retry
            }
            _ => POLL,
        };
    }
}

fn delivery_interrupted(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::Interrupted
        || matches!(
            error.get_ref().and_then(|source| source.downcast_ref()),
            Some(Error::Cancelled)
        )
}

pub(super) fn recovery_error(error: io::Error) -> DispatchError {
    if delivery_interrupted(&error) {
        Error::Cancelled.into()
    } else {
        DispatchError::internal_with_cause(error)
    }
}

pub(in crate::worker) async fn codex_settings(
    directory: &Path,
    environment: &BTreeMap<String, String>,
    cancel: &Cancel,
) -> io::Result<DirectorySettings> {
    tokio::select! {
        result = directory_settings::read(directory, environment, Duration::from_millis(1800)) => result,
        () = async {
            while cancel.check().is_ok() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        } => Err(io::Error::new(io::ErrorKind::Interrupted, "Capture paused")),
    }
}

pub(in crate::worker) struct Candidate<'a> {
    pub scope: &'a Scope,
    connection: String,
}

impl Candidate<'_> {
    pub(in crate::worker) fn bind(self, store: &Store, entry: &Entry) -> io::Result<()> {
        if matches!(entry.scope, Destination::AwaitingSettings(_)) {
            let mut bound = entry.clone();
            bound.scope = Destination::Bound(self.scope.clone());
            bound.prepared.connection = self.connection;
            // After a partial save, retries must check the same destination.
            store.bind_destination(&bound)?;
        }
        Ok(())
    }
}

pub(in crate::worker) fn destination<'a>(
    paths: &PlatformPaths,
    stop: impl FnOnce(&'static str) -> io::Result<()>,
    cancel: &Cancel,
    entry: &'a Entry,
    read_codex: impl FnOnce(&Path) -> io::Result<DirectorySettings>,
) -> io::Result<Option<Candidate<'a>>> {
    let stop = |reason| stop(reason).map(|()| None);
    cancel.check().map_err(io::Error::other)?;
    let directory = &entry.prepared.directory;
    if !capture_directory_matches(Path::new(directory))? {
        return stop("CAPTURE_DIRECTORY_CHANGED");
    }
    let path = Path::new(directory);
    let settings = match entry.permission_source {
        PermissionSource::DirectoryConfig => read_codex(path).map(Some),
        PermissionSource::MemniveDirectories => {
            directory_settings::resolve_memnive(&paths.home, path)
                .map(|entry| entry.map(|entry| entry.settings))
        }
    };
    let settings = match settings {
        Ok(Some(settings)) => settings,
        Ok(None) => return stop("CAPTURE_PERMISSION_REVOKED"),
        Err(error) if directory_settings::InvalidDirectoryGrant::is_cause(&error) => {
            return stop("CAPTURE_PERMISSION_REVOKED");
        }
        Err(error) => return Err(error),
    };
    cancel.check().map_err(io::Error::other)?;
    let access = settings.access;
    if access.capture_scope.is_none() {
        return stop("CAPTURE_PERMISSION_REVOKED");
    }
    let admitted_scope = match &entry.scope {
        Destination::Bound(scope) => scope,
        Destination::AwaitingSettings(policy) => {
            let Some(scope) = policy
                .scopes
                .iter()
                .find(|s| Some(&s.scope.name) == access.capture_scope.as_ref())
            else {
                return stop("CAPTURE_DESTINATION_CHANGED");
            };
            if !scope.allow_capture {
                return stop("CAPTURE_PERMISSION_REVOKED");
            }
            &scope.scope
        }
    };
    let name = &admitted_scope.name;
    if !crate::scope_host::is_work_scope(name) || !access.read_scopes.contains(name) {
        return stop("CAPTURE_PERMISSION_REVOKED");
    }
    if access.capture_scope.as_ref() != Some(name) {
        return stop("CAPTURE_DESTINATION_CHANGED");
    }
    let connection = connection_name(
        settings.connection.as_deref().unwrap_or("directory"),
        directory,
    );
    let awaiting_settings = matches!(entry.scope, Destination::AwaitingSettings(_));
    if !awaiting_settings && entry.prepared.connection != connection {
        return stop("CAPTURE_SESSION_CHANGED");
    }
    let chunks = &entry.prepared.body.chunks;
    if !chunks
        .iter()
        .all(|chunk| chunk.session == entry.prepared.identity)
    {
        return stop("CAPTURE_SESSION_CHANGED");
    }
    Ok(Some(Candidate {
        scope: admitted_scope,
        connection,
    }))
}

pub(super) fn deliver(
    work: &Work,
    store: &Store,
    core: &Core,
    environment_id: EnvironmentId,
    cancel: &Cancel,
    entry: &Entry,
    read_codex: impl FnOnce(&Path) -> io::Result<DirectorySettings>,
) -> io::Result<()> {
    let paths = store.paths();
    let delivery = LocalDelivery {
        work,
        store,
        core,
        environment_id,
        cancel,
    };
    let stop_locked = |reason| {
        if store.still_pending(entry)? && !delivery.recover(entry)? {
            store.finish(entry, "stopped", Some(reason))?;
        }
        Ok(())
    };
    let stop = |reason| {
        let _delivery = work.lock_capture_delivery();
        stop_locked(reason)
    };
    let Some(candidate) = destination(paths, stop, cancel, entry, read_codex)? else {
        return Ok(());
    };
    // External settings are resolved above. Fence the live destination and
    // permission checks through save against admin.scope.update.
    let _delivery = work.lock_capture_delivery();
    let _snapshot = work.config_snapshot();
    let admitted_scope = candidate.scope;
    let name = &admitted_scope.name;
    let scopes = core.list_scopes(cancel).map_err(io::Error::other)?;
    let Some(scope) = scopes
        .into_iter()
        .find(|scope| scope.id.as_bytes() == admitted_scope.id.as_bytes() && scope.name == *name)
    else {
        return stop_locked("CAPTURE_DESTINATION_CHANGED");
    };
    let config = capture_config(paths)?;
    let permission = config.scope_permission(scope.id);
    if !permission.captures()
        || permission
            .capture_epoch
            .is_some_and(|epoch| epoch.to_string() != admitted_scope.epoch)
    {
        return stop_locked("CAPTURE_PERMISSION_REVOKED");
    }
    if !store.policy()?.scopes.iter().any(|s| {
        s.allow_capture
            && s.scope.name == *name
            && s.scope.id == admitted_scope.id
            && s.scope.epoch == admitted_scope.epoch
    }) {
        return stop_locked("CAPTURE_PERMISSION_REVOKED");
    }
    if !store.still_pending(entry)? {
        return Ok(());
    }
    if store.marked(&entry.prepared)? {
        return stop_locked("CAPTURE_FORGOTTEN");
    }
    candidate.bind(store, entry)?;
    delivery.save(entry, scope.id)
}

struct LocalDelivery<'a> {
    work: &'a Work,
    store: &'a Store,
    core: &'a Core,
    environment_id: EnvironmentId,
    cancel: &'a Cancel,
}

fn capture_key(conversation: ConversationId, chunk: &crate::history::chunks::Chunk) -> Vec<u8> {
    format!(
        "memnive-capture:{conversation}:{}:{}",
        chunk.event, chunk.index
    )
    .into_bytes()
}

impl LocalDelivery<'_> {
    // True when this entry reached a terminal state, including a content conflict.
    fn recover(&self, entry: &Entry) -> io::Result<bool> {
        let Destination::Bound(scope) = &entry.scope else {
            return Ok(false);
        };
        // Hook admission limits the masked body to a single chunk.
        let [chunk] = entry.prepared.body.chunks.as_slice() else {
            return Ok(false);
        };
        let scope = ScopeId::from_bytes(*scope.id.as_bytes());
        let conversation =
            conversation(&entry.prepared.identity).map_err(|e| io::Error::other(e.message))?;
        let scopes = self
            .core
            .dedupe_scopes(&[capture_key(conversation, chunk)], self.cancel)
            .map_err(io::Error::other)?;
        if !scopes[0].contains(&scope) {
            return Ok(false);
        }
        // Core checks the full content before returning the original ID.
        self.save(entry, scope)?;
        Ok(true)
    }

    fn save(&self, entry: &Entry, scope: ScopeId) -> io::Result<()> {
        let store = self.store;
        let stop = |reason| store.finish(entry, "stopped", Some(reason));
        let Ok(conversation) = conversation(&entry.prepared.identity) else {
            return stop("CAPTURE_INVALID_RECORD");
        };
        let mut turn = store.work_turn_receipt(entry)?;
        let _publication = turn.persona_bound.then(|| self.work.lock_persona_links());
        for chunk in &entry.prepared.body.chunks {
            let dedupe_key = capture_key(conversation, chunk);
            let receipt_key =
                crate::encoding::sha256_hex([scope.as_bytes().as_slice(), &dedupe_key].concat());
            if let Some(&saved) = turn.completed_entries.get(&receipt_key) {
                if saved != entry.id {
                    return stop("CAPTURE_INVALID_RECORD");
                }
                // Only the original admission may retry an interrupted finish.
                continue;
            }
            let result = self.core.save(
                &SaveInput {
                    environment_id: self.environment_id,
                    time_zone: None,
                    scope_id: scope,
                    speaker: Some(chunk.speaker.clone()),
                    body: chunk.content.clone(),
                    occurred_at: Some(entry.created_at),
                    source_tag: Some(entry.source.clone()),
                    conversation_id: Some(conversation),
                    dedupe_key: Some(dedupe_key),
                },
                self.cancel,
            );
            match result {
                Ok(id) => {
                    turn.inputs.insert(
                        uuid::Uuid::from_bytes(*id.as_bytes()),
                        uuid::Uuid::from_bytes(*scope.as_bytes()),
                    );
                    turn.completed_entries.insert(receipt_key, entry.id);
                    store.write_turn_receipt(&entry.prepared, &turn)?;
                }
                Err(Error::UnknownScope) => return stop("CAPTURE_DESTINATION_CHANGED"),
                Err(Error::Invalid(_) | Error::Conflict) => return stop("CAPTURE_INVALID_RECORD"),
                Err(error) => return Err(io::Error::other(error)),
            }
        }
        store.finish_work(entry, &turn)
    }
}

// Keep the guard through deletion. Once Core forgets the input, its key
// can no longer distinguish an interrupted save from a fresh capture.
pub(super) fn lock_for_deletion<'a>(
    work: &'a Work,
    store: &Store,
    core: &Core,
    environment_id: EnvironmentId,
    cancel: &Cancel,
) -> io::Result<MutexGuard<'a, ()>> {
    let guard = work.lock_capture_delivery();
    let delivery = LocalDelivery {
        work,
        store,
        core,
        environment_id,
        cancel,
    };
    for entry in store.pending_for_recovery()?.entries() {
        delivery.recover(&entry?)?;
    }
    Ok(guard)
}

pub(super) fn forget_inputs(
    work: &Work,
    store: &Store,
    core: &Core,
    environment_id: EnvironmentId,
    cancel: &Cancel,
    inputs: &BTreeMap<uuid::Uuid, uuid::Uuid>,
) -> io::Result<()> {
    if inputs.is_empty() {
        return Ok(());
    }
    let _delivery = lock_for_deletion(work, store, core, environment_id, cancel)?;
    forget_locked(work, core, cancel, inputs)
}

fn forget_locked(
    work: &Work,
    core: &Core,
    cancel: &Cancel,
    inputs: &BTreeMap<uuid::Uuid, uuid::Uuid>,
) -> io::Result<()> {
    let mut by_scope = BTreeMap::<_, Vec<_>>::new();
    for (id, scope) in inputs {
        by_scope
            .entry(scope)
            .or_default()
            .push(InputId::from_bytes(*id.as_bytes()));
    }
    let scopes = core.list_scopes(cancel).map_err(io::Error::other)?;
    for (scope, ids) in by_scope {
        if !scopes.iter().any(|s| {
            s.id.as_bytes() == scope.as_bytes() && crate::scope_host::is_work_scope(&s.name)
        }) {
            continue;
        }
        let _deletion = work.record_deletion();
        match core.forget(ScopeId::from_bytes(*scope.as_bytes()), &ids, cancel) {
            Ok(_) | Err(Error::UnknownScope) => (),
            Err(error) => return Err(io::Error::other(error)),
        }
    }
    Ok(())
}

pub(super) fn expire_forgotten_turns(
    work: &Work,
    store: &Store,
    core: &Core,
    environment_id: EnvironmentId,
    cancel: &Cancel,
    now: i64,
) -> io::Result<bool> {
    // Only this thread delivers local captures. During one poll no later
    // admission can reach Core, so list the head names once, on demand.
    let mut heads = None;
    store.expire_forgotten_turns(now, |turn| {
        if turn.inputs.is_empty() {
            return Ok(());
        }
        let _delivery = work.lock_capture_delivery();
        let pending = match &heads {
            Some(pending) => pending,
            None => heads.insert(store.pending_for_recovery()?),
        };
        if let Some(entry) = pending.for_conversation(&turn.identity)? {
            LocalDelivery {
                work,
                store,
                core,
                environment_id,
                cancel,
            }
            .recover(&entry)?;
        }
        forget_locked(work, core, cancel, &turn.inputs)
    })
}

fn capture_directory_matches(directory: &Path) -> io::Result<bool> {
    match platform::resolve_directory(directory) {
        Ok(resolved) => Ok(Some(resolved.as_str()) == directory.to_str()),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(false)
        }
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn test_work() -> Work {
        let paths = PlatformPaths::for_home(&std::env::temp_dir()).unwrap();
        Work::new(&paths, Default::default())
    }

    #[test]
    fn dispatch_alone_leaves_capture_startup_to_run() {
        use crate::worker::{WorkerClient, runtime, storage::Storage};

        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        let store = Store::for_home(home.path()).unwrap();
        drop(store.lock().unwrap());
        let interrupted = paths.root.join("capture/.capture-interrupted.tmp");
        std::fs::write(&interrupted, []).unwrap();
        let mut dispatcher = CoreDispatcher::new(&paths, Storage::RestorePending);
        let (sender, receiver) = mpsc::channel();
        let client = WorkerClient::new(sender);
        client.stop();

        runtime::dispatch(&mut dispatcher, &client, &receiver, None);
        assert!(interrupted.exists());
    }

    fn initialize_keys(home: &std::path::Path) {
        crate::keys::MemoryKeyStore::for_home(home)
            .unwrap()
            .ensure_base_keys()
            .unwrap();
    }

    #[tokio::test]
    async fn idle_waits_for_forgotten_turns_without_a_client_and_respects_explicit_stop() {
        use crate::{
            Worker,
            capture::{Content, Record},
        };
        for explicit_stop in [false, true] {
            let home = tempfile::tempdir().unwrap();
            initialize_keys(home.path());
            let store = Store::for_home(home.path()).unwrap();
            store
                .publish(&Policy {
                    persona_generation: None,
                    scopes: vec![PolicyScope {
                        allow_capture: true,
                        scope: Scope {
                            id: uuid::Uuid::now_v7(),
                            name: "other".into(),
                            epoch: "other".into(),
                        },
                    }],
                })
                .unwrap();
            let record = Record {
                source: "codex".into(),
                directory: home.path().to_str().unwrap().into(),
                session: "session".into(),
                turn: "turn".into(),
                body: Content::ForgetTurn,
            };
            store.enqueue_deferred_codex(&record).unwrap();
            assert!(!store.has_pending().unwrap());

            let worker = Worker::start_initialized(home.path(), Some(Duration::ZERO))
                .await
                .unwrap();
            assert!(
                tokio::time::timeout(POLL * 2, worker.wait_until_stopped())
                    .await
                    .is_err()
            );
            assert_eq!(worker.client.connections.available_permits(), 64);
            if explicit_stop {
                worker.client.stop();
            } else {
                assert_eq!(
                    store.enqueue_stop_only("codex", "session", "turn").unwrap()["status"],
                    "queued"
                );
            }
            tokio::time::timeout(Duration::from_secs(5), worker.wait_until_stopped())
                .await
                .unwrap();
            worker.shutdown().await.unwrap();
        }
    }

    #[test]
    fn deferred_codex_capture_retries_settings_and_only_saves_to_the_original_log_scope() {
        use crate::capture::{Content, Record};
        use memnive_protocol::access::MemoryAccess;
        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        initialize_keys(home.path());
        let core = Core::open(home.path().join("core.db")).unwrap();
        let cancel = Cancel::new();
        let mut work = Work::new(&paths, Default::default());
        let environment_id = crate::worker::environment::register_test_device(&core, home.path());
        let id = core.create_scope("log", &[], &[], &cancel).unwrap();
        let mut config = config::Config::default();
        config.scope_permissions.insert(
            id.to_string(),
            config::ScopePermission {
                capture_epoch: None,
                allow_capture: true,
                log_of: Some(core.create_scope("main", &[], &[], &Cancel::new()).unwrap()),
                allow_generation: false,
                allow_embedding: false,
            },
        );
        config::save(&paths.root.join("config.json"), &config).unwrap();
        let store = Store::for_home(home.path()).unwrap();
        let next = || {
            store
                .next_with_pending(None, |_| {})
                .unwrap()
                .unwrap()
                .entry
                .unwrap()
                .unwrap()
        };
        let original = uuid::Uuid::from_bytes(*id.as_bytes());
        for (turn, enabled, admission_id) in [
            ("off", false, original),
            ("replaced", true, uuid::Uuid::now_v7()),
            ("accepted", true, original),
            ("revoked", true, original),
            ("stale", true, original),
        ] {
            store
                .publish(&Policy {
                    persona_generation: None,
                    scopes: vec![
                        PolicyScope {
                            allow_capture: true,
                            scope: Scope {
                                id: uuid::Uuid::now_v7(),
                                name: "other".into(),
                                epoch: "other".into(),
                            },
                        },
                        PolicyScope {
                            allow_capture: enabled,
                            scope: Scope {
                                id: admission_id,
                                name: "log".into(),
                                epoch: admission_id.to_string(),
                            },
                        },
                    ],
                })
                .unwrap();
            let record = Record {
                source: "codex".into(),
                directory: home.path().to_str().unwrap().into(),
                session: "session".into(),
                turn: turn.into(),
                body: Content::User {
                    content: turn.into(),
                },
            };
            assert_eq!(
                store.enqueue_deferred_codex(&record).unwrap()["status"],
                "queued"
            );
            let timeout = deliver(
                &work,
                &store,
                &core,
                environment_id,
                &cancel,
                &next(),
                |_| Err(io::ErrorKind::TimedOut.into()),
            )
            .unwrap_err();
            assert_eq!(timeout.kind(), io::ErrorKind::TimedOut);
            // Publish Off exactly where the old delivery path had already
            // checked permissions but had not yet acquired the delivery lock.
            work.before_capture_lock = if turn == "revoked" {
                Some(|work, paths| {
                    let _publish = work.publish_config();
                    let mut off = capture_config(paths).unwrap();
                    off.scope_permissions
                        .values_mut()
                        .next()
                        .unwrap()
                        .allow_capture = false;
                    config::save(&paths.root.join("config.json"), &off).unwrap();
                })
            } else {
                None
            };
            let retry = |connection: &str| {
                deliver(
                    &work,
                    &store,
                    &core,
                    environment_id,
                    &cancel,
                    &next(),
                    |_| {
                        Ok(DirectorySettings {
                            connection: Some(connection.into()),
                            access: MemoryAccess {
                                read_scopes: vec!["log".into()],
                                capture_scope: Some("log".into()),
                                ..MemoryAccess::default()
                            },
                        })
                    },
                )
            };
            if turn == "accepted" {
                std::fs::write(paths.root.join("config.json"), "invalid").unwrap();
                assert_eq!(
                    retry("before-retry").unwrap_err().kind(),
                    io::ErrorKind::InvalidData
                );
                assert!(matches!(next().scope, Destination::AwaitingSettings(_)));
            }
            if turn == "stale" {
                config
                    .scope_permissions
                    .get_mut(&id.to_string())
                    .unwrap()
                    .capture_epoch = Some(uuid::Uuid::now_v7());
            }
            config::save(&paths.root.join("config.json"), &config).unwrap();
            retry("custom").unwrap();
            assert!(!store.has_pending().unwrap());
        }
        let memories = core
            .export_memories(id, 10, None, &cancel)
            .unwrap()
            .memories;
        assert_eq!(memories.len(), 1);
        assert_eq!(memories[0].body, "accepted");
    }

    #[test]
    fn unavailable_or_restoring_storage_preserves_the_signed_policy() {
        use crate::worker::storage::Storage;
        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        initialize_keys(home.path());
        let id = uuid::Uuid::now_v7();
        let store = Store::for_home(home.path()).unwrap();
        store
            .publish(&Policy {
                persona_generation: None,
                scopes: vec![PolicyScope {
                    allow_capture: true,
                    scope: Scope {
                        id,
                        name: "archive".into(),
                        epoch: id.to_string(),
                    },
                }],
            })
            .unwrap();
        let policy = paths.root.join("capture/policy.json");
        let previous = std::fs::read(&policy).unwrap();
        for storage in [
            Storage::Unavailable { kind: "Invalid" },
            Storage::RestorePending,
        ] {
            let dispatcher = CoreDispatcher::new(&paths, storage);
            assert!(!dispatcher.work.lock().capture.policy_failed);
            assert_eq!(std::fs::read(&policy).unwrap(), previous);
        }
    }

    #[test]
    fn capture_directory_discards_only_missing_or_changed_directories() {
        let root = tempfile::tempdir().unwrap();
        let path = std::fs::canonicalize(root.path()).unwrap();
        assert!(capture_directory_matches(&path).unwrap());
        let missing = path.join("missing");
        assert!(!capture_directory_matches(&missing).unwrap());
        std::fs::write(&missing, b"now a regular file").unwrap();
        assert!(!capture_directory_matches(&missing).unwrap());
        assert!(!capture_directory_matches(&missing.join("nested")).unwrap());
        #[cfg(unix)]
        {
            let cycle = path.join("cycle");
            std::os::unix::fs::symlink(&cycle, &cycle).unwrap();
            assert!(capture_directory_matches(&cycle).is_err());
        }
    }

    #[test]
    fn capture_read_failure_survives_other_deliveries_until_recovery_or_removal() {
        use crate::capture::{Content, Record};

        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        initialize_keys(home.path());
        let store = Store::for_home(home.path()).unwrap();
        store
            .publish(&Policy {
                persona_generation: None,
                scopes: vec![PolicyScope {
                    allow_capture: true,
                    scope: Scope {
                        id: uuid::Uuid::now_v7(),
                        name: "global".into(),
                        epoch: "epoch".into(),
                    },
                }],
            })
            .unwrap();
        let hello = json!({"memoryAccess": {
            "readScopes": ["global"], "writeScopes": [],
            "captureScope": "global"
        }});
        let enqueue = |session: &str| {
            let record = Record {
                directory: home.path().to_str().unwrap().into(),
                session: session.into(),
                source: "codex".into(),
                turn: "turn".into(),
                body: Content::User {
                    content: "queued text".into(),
                },
            };
            store
                .enqueue(PermissionSource::DirectoryConfig, &hello, &record)
                .unwrap();
        };
        let work = Work::new(&paths, Default::default());
        let mut after = None;
        let warnings = Cell::new(0);
        let mut poll = || {
            let mut waits = [Err(mpsc::RecvTimeoutError::Timeout), Ok(())].into_iter();
            run_capture(
                &work,
                |_| waits.next().unwrap(),
                || store.has_pending(),
                || {
                    attempt_capture(&work, &store, &mut after, |entry| {
                        Some(store.finish(&entry, "stored", None))
                    })
                },
                || warnings.set(warnings.get() + 1),
            );
            work.lock().capture.check()["state"].clone()
        };

        for remove_from_queue in [false, true] {
            enqueue("a");
            let a = store.next(&mut None).unwrap().unwrap();
            let receipt = paths
                .root
                .join("capture/receipts")
                .join(format!("{}.json", a.id));
            platform::ensure_private_directory(&receipt).unwrap();
            assert_eq!(poll(), "warning");
            enqueue("b");
            assert_eq!(poll(), "warning");
            assert_eq!(store.pending_counts().unwrap()["pendingCount"], 1);
            assert_eq!(poll(), "warning");

            std::fs::remove_dir(receipt).unwrap();
            if remove_from_queue {
                store.finish(&a, "stopped", None).unwrap();
                enqueue("b");
            }
            assert_eq!(poll(), "pass");
        }
        assert_eq!(warnings.get(), 2);
    }

    #[test]
    fn capture_scan_failure_with_previous_cursor_is_queue_wide() {
        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        platform::ensure_private_directory(&paths.root).unwrap();
        platform::ensure_private_directory(&paths.root.join("capture")).unwrap();
        std::fs::write(paths.root.join("capture/pending"), b"blocked").unwrap();
        let store = Store::for_home(home.path()).unwrap();
        let work = Work::new(&paths, Default::default());
        let mut after = Some("a".repeat(64));
        let (conversation, result) = attempt_capture(&work, &store, &mut after, |_| {
            panic!("scan failed before delivery")
        })
        .unwrap();
        assert!(conversation.is_none());
        assert!(result.is_err());
    }

    #[test]
    fn capture_retry_delay_doubles_and_caps_at_30_seconds() {
        assert_eq!(retry_delay(0), POLL);
        assert_eq!(retry_delay(u32::MAX), Duration::from_secs(30));
    }

    #[test]
    fn capture_retries_with_backoff_and_warns_once_until_success() {
        let fail = || Some((None, Err(io::Error::other("delivery failed"))));
        let mut outcomes = [
            fail(),
            None,
            Some((None, Err(io::ErrorKind::Interrupted.into()))),
            Some((None, Err(io::Error::other(Error::Cancelled)))),
            fail(),
            fail(),
            Some((Some("a".repeat(64)), Ok(()))),
            None,
            fail(),
            fail(),
        ]
        .into_iter();
        let attempts = Cell::new(0);
        let work = test_work();
        let mut states = Vec::new();
        let mut delays = Vec::new();
        let mut warned_at = Vec::new();
        run_capture(
            &work,
            |delay| {
                states.push(work.lock().capture.check()["state"].clone());
                delays.push(delay.as_millis());
                if attempts.get() == 10 {
                    Ok(())
                } else {
                    Err(mpsc::RecvTimeoutError::Timeout)
                }
            },
            || Ok(true),
            || {
                attempts.set(attempts.get() + 1);
                outcomes.next().expect("scripted attempt")
            },
            || warned_at.push(attempts.get()),
        );
        assert_eq!(
            json!(states),
            json!([
                "pass", "warning", "warning", "warning", "warning", "warning", "warning", "pass",
                "pass", "warning", "warning"
            ])
        );
        assert_eq!(
            (delays, warned_at),
            (
                vec![200, 200, 200, 200, 200, 400, 800, 0, 200, 200, 400],
                vec![1, 9]
            )
        );
    }

    #[test]
    fn capture_health_tracks_failed_conversations_until_success_or_empty_queue() {
        let work = test_work();
        let poll = Cell::new(0);
        let mut outcomes = [
            (None, Err(io::ErrorKind::Interrupted.into())),
            (None, Err(io::Error::other(Error::Cancelled))),
            (Some("a".into()), Err(io::Error::other("delivery failed"))),
            (Some("b".into()), Ok(())),
            (Some("a".into()), Err(io::Error::other("delivery failed"))),
            (Some("b".into()), Ok(())),
            (Some("a".into()), Ok(())),
            (Some("a".into()), Err(io::Error::other("delivery failed"))),
        ]
        .into_iter();
        let mut states = Vec::new();
        let mut warned_at = Vec::new();
        run_capture(
            &work,
            |_| {
                states.push(work.lock().capture.check()["state"].clone());
                poll.set(poll.get() + 1);
                if poll.get() > 9 {
                    Ok(())
                } else {
                    Err(mpsc::RecvTimeoutError::Timeout)
                }
            },
            || Ok(poll.get() != 9),
            || Some(outcomes.next().expect("scripted delivery")),
            || warned_at.push(poll.get()),
        );
        assert_eq!(
            json!(states),
            json!([
                "pass", "pass", "pass", "warning", "warning", "warning", "warning", "pass",
                "warning", "pass"
            ])
        );
        assert_eq!(warned_at, [3, 8]);
    }

    #[test]
    fn capture_drains_without_waiting_and_checks_for_stop_between_deliveries() {
        let (stop, stopped) = mpsc::channel();
        let mut deliveries = 0;
        let mut delays = Vec::new();
        run_capture(
            &test_work(),
            |delay| {
                delays.push(delay);
                stopped.recv_timeout(Duration::ZERO)
            },
            || Ok(true),
            || {
                deliveries += 1;
                if deliveries == 2 {
                    stop.send(()).unwrap();
                }
                Some((Some("a".repeat(64)), Ok(())))
            },
            || panic!("successful deliveries should not warn"),
        );
        assert_eq!(deliveries, 2);
        assert_eq!(delays, [POLL, Duration::ZERO, Duration::ZERO]);
    }

    #[test]
    fn capture_stop_interrupts_long_retry_wait() {
        let (stop, stopped) = mpsc::channel();
        let (waiting, wait_started) = mpsc::channel();
        let (finished, done) = mpsc::channel();
        let worker = thread::spawn(move || {
            let mut waits = 0;
            run_capture(
                &test_work(),
                |delay| {
                    waits += 1;
                    if delay == Duration::from_secs(30) {
                        waiting.send(()).unwrap();
                        stopped.recv_timeout(delay)
                    } else if waits < 12 {
                        Err(mpsc::RecvTimeoutError::Timeout)
                    } else {
                        Ok(())
                    }
                },
                || Ok(true),
                || Some((None, Err(io::Error::other("delivery failed")))),
                || {},
            );
            finished.send(()).unwrap();
        });
        let deadline = Duration::from_secs(2);
        wait_started.recv_timeout(deadline).expect("30-second wait");
        stop.send(()).unwrap();
        done.recv_timeout(deadline).expect("stop during retry wait");
        worker.join().unwrap();
    }
}
