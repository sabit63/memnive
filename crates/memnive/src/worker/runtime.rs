use super::{
    Command, WorkerClient, WorkerResponse, WorkerStatus,
    dispatcher::{
        BackgroundRequest, CoreDispatcher, history::ReadPlan, search, setup::IntegrationRequest,
    },
    relay,
    storage::Storage,
};
use crate::{
    RuntimeError,
    error::{DispatchError, DispatchResult},
    keys::MemoryKeyStore,
    platform::{PlatformPaths, WorkerLease},
};
use memnive_core::Cancel;
use memnive_protocol::session::Session;
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::{Arc, mpsc},
    time::Duration,
};
use tokio::{
    sync::{Mutex, oneshot, watch},
    task::JoinHandle,
};

struct PendingReply {
    response: WorkerResponse,
    reply: oneshot::Sender<crate::Result<WorkerResponse>>,
    request_id: Value,
    dashboard: bool,
    // Hold the admission slot until the delayed reply is sent.
    _permit: tokio::sync::OwnedSemaphorePermit,
}

impl PendingReply {
    fn new(
        response: WorkerResponse,
        request: &Value,
        reply: oneshot::Sender<crate::Result<WorkerResponse>>,
        permit: tokio::sync::OwnedSemaphorePermit,
    ) -> Self {
        Self {
            response,
            reply,
            request_id: request["requestId"].clone(),
            dashboard: request["method"] == "dashboard.admin.execute.v1",
            _permit: permit,
        }
    }

    fn finish(mut self, result: DispatchResult) {
        let response = &mut self.response.value;
        match result {
            // Keep the validated Dashboard envelope around the inner operation.
            Ok(value) if self.dashboard => response["result"]["result"] = value,
            Ok(value) => response["result"] = value,
            Err(error) => {
                *response = memnive_protocol::error::RpcError::from(error)
                    .response(&response["id"], Some(&self.request_id));
            }
        }
        let _ = self.reply.send(Ok(self.response));
    }
}

enum PersonaReply {
    Operation(Box<search::Operation>, PendingReply),
    Capture {
        request: search::Remote,
        peer: Box<relay::WorkerPeer>,
        reply: oneshot::Sender<std::io::Result<memnive_protocol::relay::CaptureReply>>,
        _permit: tokio::sync::OwnedSemaphorePermit,
    },
}

pub(super) struct PersonaCompletion {
    search: search::Search,
    cancel: Cancel,
    reply: PersonaReply,
}

impl PersonaCompletion {
    fn finish(self, dispatcher: &mut CoreDispatcher<'_>) {
        dispatcher.begin_request(self.cancel.clone(), None);
        let mut search = self.search;
        match self.reply {
            PersonaReply::Operation(operation, pending) => {
                let result = dispatcher.finish_persona(*operation, search, &pending.request_id);
                pending.finish(result);
            }
            PersonaReply::Capture {
                request,
                peer,
                reply,
                _permit,
            } => {
                if reply.is_closed() {
                    return;
                }
                let result = if self.cancel.is_cancelled()
                    || peer.revoked.is_closed()
                    || dispatcher.registry.is_none()
                    || !search.current(dispatcher)
                {
                    memnive_protocol::relay::CaptureReply::NoContext
                } else {
                    dispatcher.remote_persona_context(&request, &mut search)
                };
                let _ = reply.send(Ok(result));
            }
        }
    }
}

struct BackgroundTask {
    cancel: Cancel,
    handle: JoinHandle<()>,
    blocks_handover: bool,
}

#[derive(Default)]
struct BackgroundTasks {
    integration_lock: Arc<Mutex<()>>,
    history_lock: Arc<Mutex<()>>,
    tasks: Vec<BackgroundTask>,
}

impl BackgroundTasks {
    fn active_count(&self) -> usize {
        self.tasks
            .iter()
            .filter(|task| !task.handle.is_finished())
            .count()
    }

    // Embeddings hold no database handles and recheck the generation on resume.
    fn handover_active_count(&self) -> usize {
        self.tasks
            .iter()
            .filter(|task| task.blocks_handover && !task.handle.is_finished())
            .count()
    }

    fn spawn(
        &mut self,
        client: &WorkerClient,
        operation: BackgroundRequest,
        cancel: Cancel,
        pending: PendingReply,
    ) {
        let Some(runtime) = &client.runtime else {
            pending.finish(Err(DispatchError::unsupported()));
            return;
        };
        self.tasks.retain(|task| !task.handle.is_finished());
        let client = client.clone();
        let integration_lock = Arc::clone(&self.integration_lock);
        let history_lock = Arc::clone(&self.history_lock);
        let request_cancel = cancel.clone();
        let blocks_handover = !matches!(operation, BackgroundRequest::PersonaEmbedding(..));
        let task = runtime.spawn(async move {
            let result = match operation {
                BackgroundRequest::PersonaEmbedding(job, operation) => {
                    let reply = PersonaReply::Operation(operation, pending);
                    return run_embedding(client, job, request_cancel, reply).await;
                }
                BackgroundRequest::PersonaContext(query) => {
                    let result = if let Some(remote) = client.relay.get()
                        && !request_cancel.is_cancelled()
                    {
                        tokio::select! {
                            _ = cancelled(&request_cancel) => Ok(None),
                            reply = remote.persona_context(query) => reply,
                        }
                    } else {
                        Ok(None)
                    };
                    let value = match result {
                        Ok(Some((context, ticket))) => {
                            serde_json::json!({"context":context,"ticket":ticket})
                        }
                        Err(error) if error.code == "NOT_FOUND" => {
                            return pending.finish(Err(error));
                        }
                        _ => serde_json::json!({"context":null}),
                    };
                    CoreDispatcher::operation_result("persona.context", &value, &pending.request_id)
                }
                BackgroundRequest::Integration(operation) => {
                    run_integration(operation, integration_lock, request_cancel).await
                }
                BackgroundRequest::History(plan) => {
                    run_history(
                        plan,
                        client,
                        history_lock,
                        &request_cancel,
                        pending.request_id.clone(),
                    )
                    .await
                }
                BackgroundRequest::LearningStatus(work, provider, mut value) => {
                    let id = pending.request_id.clone();
                    tokio::task::spawn_blocking(move || {
                        if work.credential(&provider, &Value::Null).is_err() {
                            value["state"] = Value::from("blocked");
                            value["reason"] = Value::from("CREDENTIAL_MISSING");
                        }
                        CoreDispatcher::operation_result("admin.persona.learning", &value, &id)
                    })
                    .await
                    .unwrap_or_else(|_| Err(DispatchError::internal()))
                }
                BackgroundRequest::ProviderTest(test) => {
                    let id = pending.request_id.clone();
                    tokio::task::spawn_blocking(move || {
                        let value = test.run(&request_cancel)?;
                        CoreDispatcher::operation_result("admin.provider.test", &value, &id)
                    })
                    .await
                    .unwrap_or_else(|_| Err(DispatchError::internal()))
                }
            };
            pending.finish(result);
        });
        self.tasks.push(BackgroundTask {
            cancel,
            handle: task,
            blocks_handover,
        });
    }

    fn spawn_capture(&mut self, client: &WorkerClient, job: Box<search::Job>, reply: PersonaReply) {
        let runtime = client
            .runtime
            .as_ref()
            .expect("only runtime searches defer embedding");
        self.tasks.retain(|task| !task.handle.is_finished());
        let cancel = Cancel::new();
        let task = runtime.spawn(run_embedding(client.clone(), job, cancel.clone(), reply));
        self.tasks.push(BackgroundTask {
            cancel,
            handle: task,
            blocks_handover: false,
        });
    }

    fn cancel(&self) {
        for task in &self.tasks {
            task.cancel.cancel();
        }
    }

    fn finish(self, runtime: Option<&tokio::runtime::Handle>) {
        self.cancel();
        if let Some(runtime) = runtime {
            runtime.block_on(async {
                for task in self.tasks {
                    let _ = task.handle.await;
                }
            });
        }
    }
}

async fn run_embedding(
    client: WorkerClient,
    job: Box<search::Job>,
    cancel: Cancel,
    mut reply: PersonaReply,
) {
    let call = job.run(&cancel, Arc::clone(&client.persona_embeddings));
    let search = if let PersonaReply::Capture { peer, reply, .. } = &mut reply {
        tokio::pin!(call);
        tokio::select! {
            biased;
            () = reply.closed() => { cancel.cancel(); call.await }
            _ = peer.revoked.changed() => { cancel.cancel(); call.await }
            result = &mut call => result,
        }
    } else {
        call.await
    };
    let completion = PersonaCompletion {
        search,
        cancel,
        reply,
    };
    if let Err(command) = client.send_or_return(Command::Persona(Box::new(completion)))
        && let Command::Persona(completion) = *command
    {
        match completion.reply {
            PersonaReply::Operation(_, pending) => {
                pending.finish(Err(memnive_core::Error::Cancelled.into()));
            }
            PersonaReply::Capture { reply, .. } => {
                let _ = reply.send(Ok(memnive_protocol::relay::CaptureReply::NoContext));
            }
        }
    }
}

async fn run_history(
    plan: Box<ReadPlan>,
    client: WorkerClient,
    serial: Arc<Mutex<()>>,
    cancel: &Cancel,
    id: Value,
) -> DispatchResult {
    // A queued reader can be cancelled without occupying a blocking thread.
    let guard = tokio::select! {
        biased;
        () = cancelled(cancel) => return Err(memnive_core::Error::Cancelled.into()),
        guard = serial.lock_owned() => guard,
    };
    // The lock can wake us before the next cancellation poll.
    cancel.check()?;
    tokio::task::spawn_blocking(move || {
        let _guard = guard;
        let method = plan.method();
        let value = plan.run(|request| {
            client
                .send(Command::HistoryDatabase(request))
                .map_err(|_| DispatchError::from(memnive_core::Error::Cancelled))
        })?;
        CoreDispatcher::operation_result(method, &value, &id)
    })
    .await
    .map_err(|_| DispatchError::internal())?
}

async fn run_integration(
    operation: IntegrationRequest,
    serial: Arc<Mutex<()>>,
    cancel: Cancel,
) -> DispatchResult {
    let (stop, signal) = watch::channel(cancel.is_cancelled());
    let work = async {
        let _guard = serial.lock().await;
        operation.run(signal).await
    };
    tokio::pin!(work);
    tokio::select! {
        biased;
        () = cancelled(&cancel) => {
            let _ = stop.send(true);
            work.await
        },
        result = &mut work => result,
    }
}

pub(super) async fn cancelled(cancel: &Cancel) {
    while !cancel.is_cancelled() {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

// Session validates the grant and builds the response envelope before a deferred request is started.
pub(super) fn receive(
    session: &mut Session,
    dispatcher: &mut CoreDispatcher<'_>,
    request: &Value,
) -> Option<(WorkerResponse, Option<BackgroundRequest>)> {
    dispatcher.retry_pending_forgetting();
    let response = session.receive(request, dispatcher);
    let deferred = dispatcher.deferred.take();
    response.map(|mut value| {
        let deferred = deferred.filter(|_| value.get("result").is_some());
        if request["method"] == "dashboard.admin.execute.v1" && value["result"]["ok"] == true {
            value["result"] = value["result"]["value"].take();
        }
        (
            WorkerResponse {
                value,
                closed: session.closed,
            },
            deferred,
        )
    })
}

pub(super) fn run(
    paths: &PlatformPaths,
    ready: oneshot::Sender<crate::Result<Arc<WorkerLease>>>,
    client: &WorkerClient,
    receiver: &mpsc::Receiver<Command>,
    idle_timeout: Option<Duration>,
) {
    let opened = (|| {
        let lease = Arc::new(WorkerLease::acquire(paths)?);
        if !MemoryKeyStore::for_home(&paths.home)?.base_keys_present()? {
            return Err(RuntimeError::Internal("DATABASE_NOT_INITIALIZED"));
        }
        crate::capture::Store::recover_switch(paths)?;
        super::dispatcher::backups::recover_discard(paths)?;
        crate::providers::registry::Update::recover(&paths.root)?;
        let settings = relay::Settings::read(paths)?;
        let mut server = None;
        if let Some(settings) = settings {
            let _ = relay::snapshot::expire(paths);
            if let Some(port) = settings.listen_port {
                paths.check_serve()?;
                let registry = Arc::new(relay::Registry::open(&lease)?);
                server = Some((
                    relay::Server::start(port, client.clone(), registry.clone())?,
                    registry,
                ));
            } else if settings.is_client() {
                let environment = super::environment::LocalEnvironment::detect(paths)?;
                let _ = client.relay.set(Arc::new(relay::Client::new(
                    settings,
                    (&environment).into(),
                    paths.home.clone(),
                )));
            }
        }
        if client.relay.get().is_none() {
            // Leftovers never block startup and are retried on the next start.
            let _ = super::dispatcher::backups::cleanup_stages(&paths.root);
        }
        let _ = crate::dashboard_staging::cleanup_stages(&paths.root);
        Ok((lease, server))
    })();
    let (lease, server) = match opened {
        Ok(lease) => lease,
        Err(error) => {
            let _ = ready.send(Err(error));
            return;
        }
    };
    let idle_timeout = if server.is_some() { None } else { idle_timeout };
    if let Some(remote) = client.relay.get() {
        let capture = match relay::start_capture(paths, remote.clone()) {
            Ok(work) => work,
            Err(e) => {
                let _ = ready.send(Err(e.into()));
                return;
            }
        };
        // Reuse local administration and session lifetime management only.
        let mut dispatcher = CoreDispatcher::new(paths, Storage::Unavailable { kind: "Upstream" });
        dispatcher.set_client(client.clone());
        if ready.send(Ok(Arc::clone(&lease))).is_ok() {
            dispatch_with_capture(&mut dispatcher, client, receiver, idle_timeout, || {
                capture.waiting()
            });
        }
        return;
    }
    if let Err(error) = super::dispatcher::capture_queue::reconcile_epochs(paths, server.is_some())
    {
        let _ = ready.send(Err(error.into()));
        return;
    }
    let storage = Storage::open(paths);
    let mut dispatcher = CoreDispatcher::new(paths, storage);
    dispatcher.registry = server.as_ref().map(|(_, registry)| registry.clone());
    dispatcher.set_client(client.clone());
    let work = match dispatcher.start_work() {
        Ok(threads) => threads,
        Err(error) => {
            let _ = ready.send(Err(error.into()));
            return;
        }
    };
    if ready.send(Ok(Arc::clone(&lease))).is_err() {
        dispatcher.close_core();
        return;
    }

    let capture = dispatcher
        .start_capture()
        .inspect_err(|_| dispatcher.log_capture_unavailable())
        .ok();
    dispatch_with_capture(&mut dispatcher, client, receiver, idle_timeout, || {
        capture
            .as_ref()
            .is_some_and(|(_, work)| work.waiting_for_forget())
    });
    if let Some((stop, work)) = capture {
        dispatcher.pause_jobs();
        let _ = stop.send(());
        let _ = work.join();
    }
    finish_work(&mut dispatcher, receiver, work);
    drop(dispatcher);
    drop(lease);
}

pub(super) fn finish_work(
    dispatcher: &mut CoreDispatcher<'_>,
    receiver: &mpsc::Receiver<Command>,
    work: super::work::Threads,
) {
    let _ = dispatcher.retry_pending_delivery();
    dispatcher.pause_jobs();
    drop(work);
    for command in receiver.try_iter() {
        if let Command::Learning(_, super::work::learning::Request::Commit(grant, output)) = command
        {
            dispatcher.commit_learning(&grant, output);
        }
    }
    dispatcher.close_core();
}

#[cfg(test)]
pub(super) fn dispatch(
    dispatcher: &mut CoreDispatcher<'_>,
    client: &WorkerClient,
    receiver: &mpsc::Receiver<Command>,
    idle_timeout: Option<Duration>,
) {
    dispatch_with_capture(dispatcher, client, receiver, idle_timeout, || false);
    dispatcher.close_core();
}

pub(super) fn dispatch_with_capture(
    dispatcher: &mut CoreDispatcher<'_>,
    client: &WorkerClient,
    receiver: &mpsc::Receiver<Command>,
    idle_timeout: Option<Duration>,
    waiting_for_forget: impl Fn() -> bool,
) {
    let mut sessions = HashMap::new();
    let mut keepalive = false;
    let mut tasks = BackgroundTasks::default();
    let mut draining = false;
    // Recover even when no client arrives before the first idle deadline.
    dispatcher.recover_personas();
    let mut pending_command = receiver.try_recv().ok();
    let mut idle_since = std::time::Instant::now();
    loop {
        let idle = idle_timeout.filter(|_| sessions.is_empty() && !keepalive);
        let learning = dispatcher.retry_learning();
        let delivery = dispatcher.persona_delivery_delay();
        // A staged reply keeps the Worker alive. A failed scan may retry only
        // while other work keeps it alive or before the existing idle deadline.
        let retry = dispatcher.persona_retry_delay().filter(|&delay| {
            !draining
                && (delivery.is_some()
                    || learning.is_some()
                    || idle
                        .is_none_or(|timeout| delay < timeout.saturating_sub(idle_since.elapsed())))
        });
        // Alternate due passes with queued commands. Neither a busy inbox nor
        // a delivery becoming due during a slow pass may starve the other.
        let due = delivery == Some(Duration::ZERO);
        let retry_due = retry == Some(Duration::ZERO);
        if pending_command.is_none() && (due || retry_due) {
            dispatcher.begin_request(Cancel::new(), None);
            if retry_due {
                // A failed deletion or release can leave no signed turn to drain.
                dispatcher.recover_personas();
            } else {
                dispatcher.drain_personas();
            }
            if due && dispatcher.persona_retry_delay().is_some() {
                idle_since = std::time::Instant::now();
            }
            pending_command = receiver.try_recv().ok();
            continue;
        }
        let wake = learning.into_iter().chain(delivery).chain(retry).min();
        let command = match (pending_command.take(), wake, idle) {
            (Some(command), _, _) => command,
            (None, Some(delay), _) => match receiver.recv_timeout(delay) {
                Ok(command) => command,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            },
            (None, None, Some(timeout)) => {
                let poll = Duration::from_millis(20);
                let timeout = if draining
                    || (timeout < poll
                        && (waiting_for_forget() || dispatcher.waiting_for_learning()))
                {
                    poll
                } else {
                    timeout
                };
                match receiver.recv_timeout(timeout.saturating_sub(idle_since.elapsed())) {
                    Ok(command) => command,
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        idle_since = std::time::Instant::now();
                        let mut admission = client.admission.lock().expect("Worker admission lock");
                        // A connection admitted before shutdown must be processed first.
                        if let Ok(command) = receiver.try_recv() {
                            command
                        } else if !draining
                            && (waiting_for_forget() || dispatcher.waiting_for_learning())
                        {
                            continue;
                        } else {
                            if !draining {
                                draining = true;
                                dispatcher.set_draining(true);
                            }
                            if dispatcher.is_drained() {
                                client.close_admission(&mut admission);
                                break;
                            }
                            continue;
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
            (None, None, None) => match receiver.recv() {
                Ok(command) => command,
                Err(_) => break,
            },
        };
        // These external requests bypass receive(). Internal scans and
        // connection bookkeeping must not drive retries.
        if matches!(
            command,
            Command::Capture { .. }
                | Command::Snapshot(_)
                | Command::Handover(_)
                | Command::Status { .. }
        ) {
            dispatcher.retry_pending_forgetting();
        }
        // Internal scans must not renew the last client's idle deadline.
        match command {
            Command::Learning(cancel, request) => {
                request.execute(dispatcher, &cancel);
                continue;
            }
            Command::Open { key } => {
                if draining {
                    dispatcher.set_draining(false);
                    draining = false;
                }
                sessions.insert(key, Session::default());
            }
            Command::Status { reply, .. } => {
                let _ = reply.send(WorkerStatus { state: "ready" });
            }
            Command::Request {
                key,
                value,
                cancel,
                host,
                context,
                reply,
                _permit: permit,
            } => {
                client.begin_request(&cancel);
                dispatcher.begin_request(cancel.clone(), host);
                if matches!(*context, relay::Context::Terminal { stale: true, .. })
                    && let Some(session) = sessions.get_mut(&key)
                {
                    session.invalidate_generation();
                }
                dispatcher.context = *context;
                dispatcher.active_request_count = tasks.active_count();
                let result = sessions
                    .get_mut(&key)
                    .and_then(|session| receive(session, dispatcher, &value));
                let result = match result {
                    Some((response, Some(operation))) => {
                        let pending = PendingReply::new(response, &value, reply, permit);
                        tasks.spawn(client, operation, cancel, pending);
                        client.end_request();
                        continue;
                    }
                    Some((response, None)) => Ok(response),
                    None => Err(RuntimeError::Stopped),
                };
                let succeeded = result
                    .as_ref()
                    .is_ok_and(|reply| reply.value["result"]["ok"] == true);
                let _ = reply.send(result);
                if succeeded {
                    match value["method"].as_str() {
                        Some("admin.worker.start") => keepalive = true,
                        Some("admin.worker.stop") => client.stop(),
                        _ => {}
                    }
                }
                client.end_request();
                // A local Hook may have published a forget even if its hello failed.
                if value["method"] == "system.hello"
                    && matches!(dispatcher.context, relay::Context::Local)
                    && value["params"]["client"]["kind"] == "hook"
                    && value["params"]["client"]["adapterId"]
                        == crate::capture::persona::WAKE_ADAPTER
                {
                    dispatcher.drain_personas();
                }
            }
            Command::Capture {
                received,
                _permit: permit,
                peer,
                request,
                answer,
                reply,
            } => {
                if !reply.is_closed() {
                    let mut deferred = None;
                    let result = dispatcher.dispatch_capture(
                        &peer,
                        *request,
                        answer,
                        received,
                        &mut deferred,
                    );
                    if let Some((job, request)) = deferred {
                        tasks.spawn_capture(
                            client,
                            job,
                            PersonaReply::Capture {
                                request,
                                peer,
                                reply,
                                _permit: permit,
                            },
                        );
                    } else {
                        let _ = reply.send(result);
                    }
                }
            }
            Command::Persona(completion) => {
                client.begin_request(&completion.cancel);
                completion.finish(dispatcher);
                client.end_request();
            }
            Command::Snapshot(query) => {
                client.begin_request(&query.cancel);
                query.execute(dispatcher);
                client.end_request();
            }
            Command::Handover(query) => {
                client.begin_request(&query.cancel);
                query.execute(dispatcher, tasks.handover_active_count());
                client.end_request();
            }
            Command::HistoryDatabase(request) => {
                client.begin_request(request.cancel());
                request.execute(dispatcher);
                client.end_request();
            }
            Command::Release { key, .. } => {
                if let Some(mut session) = sessions.remove(&key) {
                    session.close(dispatcher);
                }
            }
            Command::Stop => break,
        }
        idle_since = std::time::Instant::now();
        if dispatcher.take_reopened() {
            // If rollback or committed cleanup failed, startup must finish it
            // before another command or persona recovery can touch this home.
            if dispatcher.replacement_recovery_pending() {
                break;
            }
            dispatcher.begin_request(Cancel::new(), None);
            dispatcher.recover_personas();
            pending_command = receiver.try_recv().ok();
            if let Some(registry) = &dispatcher.registry {
                registry.disconnect_all();
            }
            for session in sessions.values_mut() {
                session.invalidate_generation();
            }
        }
    }
    // Close admission before releasing session state and its dispatcher.
    client.close_admission(&mut client.admission.lock().expect("Worker admission lock"));
    for (_, mut session) in sessions {
        session.close(dispatcher);
    }
    tasks.finish(client.runtime.as_ref());
}

#[cfg(test)]
pub(super) mod tests;
