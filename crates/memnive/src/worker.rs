use crate::{
    Result, RuntimeError,
    ipc::LocalListener,
    platform::{PlatformPaths, WorkerLease},
};
use memnive_core::Cancel;
use serde::Serialize;
use serde_json::Value;
use std::{
    path::Path,
    sync::{Arc, Mutex, mpsc},
    thread,
    time::Duration,
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, oneshot, watch};
use uuid::Uuid;

mod dispatcher;
pub(crate) use dispatcher::backups::recover_replacement;
mod environment;
mod ipc_server;
mod jobs;
mod relay;
#[cfg(test)]
pub(crate) use relay::config::advance_restore_epoch;
#[cfg(feature = "cli")]
pub use relay::upload;
pub use relay::{
    Settings as WorkerSettings,
    snapshot::{DatabaseUpload, Download, TransferProgress},
};
mod runtime;
mod storage;
mod work;

use ipc_server::IpcServer;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerStatus {
    pub state: &'static str,
}

/// One response from the shared protocol engine. A closed connection must be
/// replaced and perform a new handshake before it can issue further requests.
#[derive(Debug)]
pub struct WorkerResponse {
    pub value: Value,
    pub closed: bool,
}

enum Command {
    Open {
        key: Uuid,
    },
    Status {
        reply: oneshot::Sender<WorkerStatus>,
        _permit: OwnedSemaphorePermit,
    },
    Request {
        key: Uuid,
        value: Value,
        cancel: Cancel,
        context: Box<relay::Context>,
        host: Option<crate::error::DispatchResult<crate::scope_host::Metadata>>,
        reply: oneshot::Sender<Result<WorkerResponse>>,
        _permit: OwnedSemaphorePermit,
    },
    Capture {
        received: std::time::Instant,
        _permit: OwnedSemaphorePermit,
        peer: Box<relay::WorkerPeer>,
        request: Box<memnive_protocol::relay::CaptureRequest>,
        answer: Option<crate::capture::persona::Message>,
        reply: oneshot::Sender<std::io::Result<memnive_protocol::relay::CaptureReply>>,
    },
    Snapshot(relay::snapshot::Query),
    Handover(Box<relay::snapshot::Handover>),
    HistoryDatabase(dispatcher::history::DbRequest),
    Persona(Box<runtime::PersonaCompletion>),
    Learning(Cancel, work::learning::Request),
    Release {
        key: Uuid,
        _permit: OwnedSemaphorePermit,
    },
    Stop,
}

#[derive(Default)]
struct Admission {
    closed: bool,
    restoring: bool,
    active_request: Option<Cancel>,
}

#[derive(Clone)]
pub(crate) struct WorkerClient {
    sender: mpsc::Sender<Command>,
    pending: Arc<Semaphore>,
    persona_embeddings: Arc<Semaphore>,
    connections: Arc<Semaphore>,
    admission: Arc<Mutex<Admission>>,
    relay: Arc<std::sync::OnceLock<Arc<relay::Client>>>,
    runtime: Option<tokio::runtime::Handle>,
}
impl WorkerClient {
    fn new(sender: mpsc::Sender<Command>) -> Self {
        Self {
            sender,
            pending: Arc::new(Semaphore::new(32)),
            // Interactive searches share Vector provider capacity with background work.
            persona_embeddings: Arc::new(Semaphore::new(4)),
            connections: Arc::new(Semaphore::new(64)),
            admission: Arc::new(Mutex::new(Admission::default())),
            relay: Arc::default(),
            runtime: tokio::runtime::Handle::try_current().ok(),
        }
    }

    pub async fn connect(&self) -> Result<WorkerConnection> {
        self.open_connection(self.reserve_connection().await?)
    }
    pub async fn reserve_connection(&self) -> Result<OwnedSemaphorePermit> {
        self.connections
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| RuntimeError::Stopped)
    }
    pub fn open_connection(&self, permit: OwnedSemaphorePermit) -> Result<WorkerConnection> {
        let key = Uuid::new_v4();
        self.send(Command::Open { key })?;
        Ok(WorkerConnection {
            client: self.clone(),
            key,
            link: self.relay.get().cloned().map(relay::Link::new),
            closed: false,
            permit: Some(permit),
        })
    }
    fn send(&self, command: Command) -> Result<()> {
        self.send_or_return(command)
            .map_err(|_| RuntimeError::Stopped)
    }

    fn send_or_return(&self, command: Command) -> std::result::Result<(), Box<Command>> {
        // The same gate arbitrates idle shutdown and admission. Once shutdown
        // wins, no newly accepted write can be queued behind the stop command.
        let admission = self.admission.lock().expect("Worker admission lock");
        // The listener treats Stop on connection registration as permanent.
        // During restore it may accept peers while their RPCs are paused.
        if admission.closed
            || (admission.restoring
                && matches!(
                    command,
                    Command::Request { .. }
                        | Command::Capture { .. }
                        | Command::Snapshot(_)
                        | Command::Handover(_)
                ))
        {
            return Err(Box::new(command));
        }
        self.sender.send(command).map_err(|error| Box::new(error.0))
    }

    fn pause_for_restore(&self) -> RestoreAdmission<'_> {
        self.admission
            .lock()
            .expect("Worker admission lock")
            .restoring = true;
        RestoreAdmission(self)
    }

    fn begin_request(&self, cancel: &Cancel) {
        let mut admission = self.admission.lock().expect("Worker admission lock");
        // A request already queued when stop won still needs its flag raised.
        if admission.closed {
            cancel.cancel();
        }
        admission.active_request = Some(cancel.clone());
    }

    fn end_request(&self) {
        self.admission
            .lock()
            .expect("Worker admission lock")
            .active_request = None;
    }

    fn close_admission(&self, admission: &mut Admission) {
        admission.closed = true;
        if let Some(client) = self.relay.get() {
            client.stopping.send_replace(true);
        }
        self.pending.close();
        self.connections.close();
        if let Some(cancel) = &admission.active_request {
            cancel.cancel();
        }
    }

    fn stop(&self) {
        let mut admission = self.admission.lock().expect("Worker admission lock");
        if !admission.closed {
            self.close_admission(&mut admission);
            // Cancel now so the synchronous dispatcher can finish and reach Stop.
            let _ = self.sender.send(Command::Stop);
        }
    }

    async fn permit(&self) -> Result<OwnedSemaphorePermit> {
        self.pending
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| RuntimeError::Stopped)
    }
}

struct RestoreAdmission<'a>(&'a WorkerClient);
impl Drop for RestoreAdmission<'_> {
    fn drop(&mut self) {
        self.0
            .admission
            .lock()
            .expect("Worker admission lock")
            .restoring = false;
    }
}

/// Embedded connection with exactly the same handshake, grants and dispatch as
/// a local IPC connection. Dropping it releases its connection-specific state.
/// Calls are sequential; use separate connections for independent clients.
pub struct WorkerConnection {
    client: WorkerClient,
    key: Uuid,
    closed: bool,
    link: Option<relay::Link>,
    permit: Option<OwnedSemaphorePermit>,
}
impl WorkerConnection {
    pub async fn request(&mut self, value: Value) -> Result<WorkerResponse> {
        self.request_with_cancel(value, Cancel::new()).await
    }

    async fn request_with_cancel(
        &mut self,
        value: Value,
        cancel: Cancel,
    ) -> Result<WorkerResponse> {
        if self.closed
            || (self.link.is_some()
                && self
                    .client
                    .admission
                    .lock()
                    .expect("Worker admission lock")
                    .closed)
        {
            return Err(RuntimeError::Stopped);
        }
        // Keep the embedded boundary subject to the same object/size limits.
        memnive_protocol::frame::encode_frame(&value)?;
        let host = crate::scope_host::prepare(&value).await;
        let context = if let Some(link) = &mut self.link
            && !matches!(host, Some(Err(_)))
        {
            let mut stopping = self
                .client
                .relay
                .get()
                .expect("client link")
                .stopping
                .subscribe();
            // A previous embedded request may have been dropped mid-write.
            link.reset_progress();
            let prepared = tokio::select! {
                biased;
                _ = stopping.wait_for(|stop| *stop) => {
                    self.closed = true;
                    return link.interrupted(&value).ok_or(RuntimeError::Stopped);
                }
                result = link.prepare(&value,host.as_ref().and_then(|v|v.as_ref().ok())) => result,
            };
            match prepared {
                Ok(relay::Context::Reply(reply)) => {
                    // Shutdown can skip the policy refresh, but the write is already confirmed.
                    link.refresh_after_scope_change(&value, &reply, &mut stopping)
                        .await;
                    self.closed = reply.closed;
                    return Ok(reply);
                }
                Ok(context) => context,
                Err(error) => {
                    self.closed = true;
                    return Ok(WorkerResponse {
                        closed: true,
                        value: memnive_protocol::error::RpcError::from(error)
                            .response(&value["id"], Some(&value["requestId"])),
                    });
                }
            }
        } else {
            relay::Context::Local
        };
        let close = self
            .link
            .as_ref()
            .is_some_and(|link| link.close_after_reply(&value));
        let mut response = self.prepared(value, cancel, host, context).await?;
        if close {
            response.closed = true;
            self.closed = true;
        }
        Ok(response)
    }

    async fn prepared(
        &mut self,
        value: Value,
        cancel: Cancel,
        host: Option<crate::error::DispatchResult<crate::scope_host::Metadata>>,
        context: relay::Context,
    ) -> Result<WorkerResponse> {
        // Dropping an embedded request future cancels its dispatched work,
        // just as the IPC server does when the peer disconnects.
        struct CancelOnDrop(Cancel);
        impl Drop for CancelOnDrop {
            fn drop(&mut self) {
                self.0.cancel();
            }
        }
        let _guard = CancelOnDrop(cancel.clone());
        let permit = self.client.permit().await?;
        let (reply, receive) = oneshot::channel();
        self.client.send(Command::Request {
            key: self.key,
            value,
            cancel,
            host,
            context: Box::new(context),
            reply,
            _permit: permit,
        })?;
        let result = receive.await.map_err(|_| RuntimeError::Stopped)??;
        self.closed = result.closed;
        Ok(result)
    }
}
impl Drop for WorkerConnection {
    fn drop(&mut self) {
        let _ = self.client.sender.send(Command::Release {
            key: self.key,
            _permit: self.permit.take().expect("live connection permit"),
        });
    }
}

/// Owns the request dispatcher and the optional local IPC server.
/// `shutdown` joins the dispatcher; Drop requests cleanup without blocking
/// the host thread. No signal handlers, environment changes or process exits.
pub struct Worker {
    client: WorkerClient,
    thread: Option<thread::JoinHandle<()>>,
    lease: Option<Arc<WorkerLease>>,
    server: Option<IpcServer>,
    stopped: watch::Receiver<bool>,
}
impl Worker {
    /// Inspect the existing database while exclusively holding the Worker lease.
    pub async fn diagnose_offline(home: impl AsRef<Path>) -> Result<Value> {
        let paths = PlatformPaths::for_home(home.as_ref())?;
        tokio::task::spawn_blocking(move || {
            let _lease = WorkerLease::acquire(&paths)?;
            if WorkerSettings::read(&paths)?.is_some_and(|s| s.is_client()) {
                let mut result = relay::diagnosis(&relay::status("unchecked"));
                result["local"] = relay::local_state(&paths.home, "stopped")?;
                return Ok(result);
            }
            let mut result = storage::diagnose_existing(&paths);
            if paths.root.join("capture/discarded.json").exists() {
                result["local"] = relay::local_state(&paths.home, "stopped")?;
            }
            Ok(result)
        })
        .await
        .map_err(|_| RuntimeError::Internal("DIAGNOSTIC_TASK_ABORTED"))?
    }

    /// Start a Worker after checking the setup keys under the owner lock.
    pub async fn start_initialized(
        home: impl AsRef<Path>,
        idle_timeout: Option<Duration>,
    ) -> Result<Self> {
        let paths = PlatformPaths::for_home(home.as_ref())?;
        let (sender, receiver) = mpsc::channel();
        let (ready, startup) = oneshot::channel();
        let (stopped, stopped_rx) = watch::channel(false);
        let client = WorkerClient::new(sender);
        let runtime_client = client.clone();
        let thread = thread::Builder::new()
            .name("memnive-worker".into())
            .spawn(move || {
                runtime::run(&paths, ready, &runtime_client, &receiver, idle_timeout);
                let _ = stopped.send(true);
            })?;
        // Construct before the first await: cancelled startup still stops the
        // thread, including a race with successful delivery of the ready signal.
        let mut worker = Self {
            client,
            thread: Some(thread),
            lease: None,
            server: None,
            stopped: stopped_rx,
        };
        match startup.await {
            Ok(Ok(lease)) => {
                worker.lease = Some(lease);
                Ok(worker)
            }
            result => {
                worker.shutdown().await?;
                match result {
                    Ok(Err(error)) => Err(error),
                    _ => Err(RuntimeError::Internal("Worker startup failed")),
                }
            }
        }
    }
    /// Optional local IPC endpoint. Embedded-only hosts do not need a socket.
    pub async fn listen(&mut self) -> Result<()> {
        if self.server.is_some() {
            return Ok(());
        }
        let lease = self.lease.as_ref().ok_or(RuntimeError::Stopped)?.clone();
        let listener = LocalListener::bind(lease).await?;
        self.server = Some(IpcServer::start(listener, self.client.clone()));
        Ok(())
    }
    pub async fn connect(&self) -> Result<WorkerConnection> {
        self.client.connect().await
    }
    pub async fn status(&self) -> Result<WorkerStatus> {
        let permit = self.client.permit().await?;
        let (reply, receive) = oneshot::channel();
        self.client.send(Command::Status {
            reply,
            _permit: permit,
        })?;
        receive.await.map_err(|_| RuntimeError::Stopped)
    }
    /// Wait for idle expiry or dispatcher exit. Call
    /// `shutdown` afterward to join it and release the listener/ownership.
    pub async fn wait_until_stopped(&self) {
        let mut stopped = self.stopped.clone();
        let _ = stopped.wait_for(|value| *value).await;
    }
    /// Close the listener, drain accepted requests, and release ownership.
    pub async fn shutdown(mut self) -> Result<()> {
        self.client.stop();
        let server_result = if let Some(server) = self.server.take() {
            server.shutdown().await
        } else {
            Ok(())
        };
        if let Some(thread) = self.thread.take() {
            // The dispatcher may still need the host's blocking pool to drain history reads.
            self.wait_until_stopped().await;
            tokio::task::spawn_blocking(move || thread.join())
                .await
                .map_err(|_| RuntimeError::Internal("Worker join failed"))?
                .map_err(|_| RuntimeError::Internal("Worker thread panicked"))?;
        }
        // The listener and dispatcher have both released their leases.
        drop(self.lease.take());
        server_result
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.client.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn icon(red: u8) -> String {
        use base64::{Engine, engine::general_purpose::STANDARD};
        use image::{ImageEncoder, codecs::png::PngEncoder};
        let mut bytes = Vec::new();
        PngEncoder::new(&mut bytes)
            .write_image(&[red, 0, 0, 255], 1, 1, image::ExtendedColorType::Rgba8)
            .unwrap();
        STANDARD.encode(bytes)
    }

    #[test]
    fn shutdown_leaves_the_blocking_pool_available_to_history_readers() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        runtime.block_on(async {
            let handle = tokio::runtime::Handle::current();
            let (sender, commands) = mpsc::channel();
            let (submit_reader, gate) = mpsc::channel();
            let (stopping, stopped) = watch::channel(false);
            let dispatcher = thread::spawn(move || {
                let timeout = Duration::from_secs(2);
                assert!(matches!(commands.recv_timeout(timeout), Ok(Command::Stop)));
                gate.recv_timeout(timeout).unwrap();
                let (done, reader) = mpsc::channel();
                handle.spawn_blocking(move || {
                    let _ = done.send(());
                });
                // Bound the drain so a regression can release the Worker thread and join.
                let drained = reader.recv_timeout(timeout).is_ok();
                let _ = stopping.send(true);
                assert!(drained, "thread join occupied the only blocking pool slot");
            });
            let worker = Worker {
                client: WorkerClient::new(sender),
                thread: Some(dispatcher),
                lease: None,
                server: None,
                stopped,
            };
            let mut shutdown = Box::pin(worker.shutdown());
            // The reader is queued strictly after shutdown has first been polled.
            tokio::select! {
                biased;
                result = &mut shutdown => panic!("shutdown finished before the reader: {result:?}"),
                () = std::future::ready(()) => {}
            }
            submit_reader.send(()).unwrap();
            shutdown.await.unwrap();
        });
    }

    #[tokio::test]
    async fn restore_pauses_requests_without_closing_connection_admission() {
        let (sender, receiver) = mpsc::channel();
        let client = WorkerClient::new(sender);
        let restoring = client.pause_for_restore();
        let mut peer = client.connect().await.unwrap();
        assert!(matches!(receiver.try_recv().unwrap(), Command::Open { .. }));
        let stopped = peer.request(serde_json::json!({})).await;
        assert!(matches!(stopped, Err(RuntimeError::Stopped)));
        assert!(receiver.try_recv().is_err());

        drop(restoring);
        let mut request = Box::pin(peer.request(serde_json::json!({})));
        assert!(
            tokio::time::timeout(Duration::from_millis(20), &mut request)
                .await
                .is_err()
        );
        assert!(matches!(
            receiver.try_recv().unwrap(),
            Command::Request { .. }
        ));
    }

    #[tokio::test]
    async fn dropping_an_embedded_request_cancels_its_dispatched_work() {
        let (sender, receiver) = mpsc::channel();
        let client = WorkerClient::new(sender);
        let mut session = client.connect().await.unwrap();
        assert!(matches!(receiver.try_recv().unwrap(), Command::Open { .. }));
        let mut request = Box::pin(session.request(serde_json::json!({})));
        assert!(
            tokio::time::timeout(Duration::from_millis(20), &mut request)
                .await
                .is_err()
        );
        let Command::Request { cancel, .. } = receiver.try_recv().unwrap() else {
            panic!("request was not dispatched")
        };
        assert!(!cancel.is_cancelled());
        drop(request);
        assert!(cancel.is_cancelled());
    }

    #[test]
    fn stop_cancels_active_and_already_queued_requests() {
        let (sender, receiver) = mpsc::channel();
        let client = WorkerClient::new(sender);
        let active = Cancel::new();
        client.begin_request(&active);

        client.stop();

        assert!(active.is_cancelled());
        assert!(matches!(receiver.try_recv().unwrap(), Command::Stop));
        let queued = Cancel::new();
        client.begin_request(&queued);
        assert!(queued.is_cancelled());
    }
}
