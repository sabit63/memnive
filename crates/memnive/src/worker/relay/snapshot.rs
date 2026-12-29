//! The dispatcher pins the copy and its deletion fence together. Compression
//! and reads of that immutable copy never run on the dispatcher.
pub(in crate::worker) mod archive;
pub(super) mod channel;
mod download;
mod receive;
mod upload;
pub use download::Download;
pub(in crate::worker) use download::expire;
pub(in crate::worker) use receive::{Handover, Incoming, target};
pub use upload::DatabaseUpload;

use super::{HEARTBEAT, REQUEST, Registry, Stream, invalid, read, send};
use crate::{
    platform::{self, PlatformPaths},
    worker::{Command, WorkerClient, dispatcher::CoreDispatcher},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use memnive_core::Cancel;
use memnive_protocol::relay::{Archive, SnapshotReply as Reply, SnapshotRequest as Request};
use std::{
    collections::HashMap,
    fs, io,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tempfile::TempDir;
use tokio::{
    io::AsyncReadExt,
    sync::{OwnedSemaphorePermit, oneshot, watch},
    time::{sleep, timeout},
};
use uuid::Uuid;

#[derive(Clone, Copy, serde::Serialize)]
#[serde(tag = "stage", rename_all = "camelCase")]
pub enum TransferProgress {
    Preparing,
    Transferring { done: u64, total: u64 },
    Verifying,
    Switching,
}

pub(in crate::worker::relay) type Progress = Box<dyn Fn(TransferProgress) + Send + Sync>;

pub(in crate::worker::relay) fn advanced(
    previous: u64,
    done: u64,
    total: u64,
    last: Option<Instant>,
) -> bool {
    let step = |offset| u128::from(offset) * 10 / u128::from(total.max(1));
    step(done) > step(previous)
        || last.is_some_and(|time| time.elapsed() >= Duration::from_millis(250))
}

const LIFETIME: Duration = Duration::from_secs(24 * 3600);

#[derive(Default, PartialEq)]
pub(in crate::worker) struct Fence {
    pub generation: [u8; 16],
    pub deletions: u64,
    pub knowledge_deletions: u64,
    pub permissions: [u8; 32],
}

pub(in crate::worker) struct Query {
    _permit: OwnedSemaphorePermit,
    revoked: watch::Receiver<()>,
    destination: Option<Arc<TempDir>>,
    pub cancel: Cancel,
    reply: oneshot::Sender<io::Result<(Fence, Vec<u8>)>>,
}

impl Query {
    pub(in crate::worker) fn execute(self, dispatcher: &CoreDispatcher<'_>) {
        if self.reply.is_closed() || !matches!(self.revoked.has_changed(), Ok(false)) {
            return;
        }
        let result =
            dispatcher.snapshot(self.destination.as_deref().map(TempDir::path), &self.cancel);
        let _ = self.reply.send(result);
    }
}

enum Direction {
    Download(Fence),
    Upload {
        database: Uuid,
        target: Option<String>,
    },
}

struct Snapshot {
    id: String,
    dir: Arc<TempDir>,
    direction: Direction,
    archive: Archive,
    touched: Instant,
}

type Slot = Arc<tokio::sync::Mutex<Option<Snapshot>>>;

#[derive(Default)]
pub(super) struct Snapshots(Mutex<HashMap<String, Slot>>);
impl Snapshots {
    pub(super) fn new(paths: &PlatformPaths) -> io::Result<Self> {
        let root = paths.root.join("worker-snapshots");
        if root.try_exists()? {
            platform::validate_private_directory(&root)?;
            fs::remove_dir_all(root)?;
        }
        Ok(Self::default())
    }
    pub(super) fn expire(&self) {
        self.expire_at(Instant::now());
    }
    fn expire_at(&self, now: Instant) {
        self.0.lock().expect("snapshots").retain(|_, slot| {
            Arc::strong_count(slot) > 1
                || slot.try_lock().is_ok_and(|s| {
                    s.as_ref()
                        .is_some_and(|s| now.saturating_duration_since(s.touched) < LIFETIME)
                })
        });
    }
    fn slot(&self, id: &str) -> Slot {
        self.0
            .lock()
            .expect("snapshots")
            .entry(id.into())
            .or_default()
            .clone()
    }
}

struct CancelOnDrop(Cancel);
impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

async fn handle(
    client: &WorkerClient,
    paths: &PlatformPaths,
    slot: &Slot,
    revoked: &watch::Receiver<()>,
    request: Request,
) -> io::Result<Reply> {
    let cancel = CancelOnDrop(Cancel::new());
    let query = |destination| async {
        let (reply, response) = oneshot::channel();
        client
            .send(Command::Snapshot(Query {
                _permit: client.permit().await.map_err(io::Error::other)?,
                revoked: revoked.clone(),
                destination,
                cancel: cancel.0.clone(),
                reply,
            }))
            .map_err(io::Error::other)?;
        response.await.map_err(io::Error::other)?
    };
    let mut state = slot.lock().await;
    if state
        .as_ref()
        .is_some_and(|s| s.touched.elapsed() >= LIFETIME)
    {
        *state = None;
    }
    match request {
        Request::Inspect
        | Request::Offer { .. }
        | Request::Append { .. }
        | Request::Restore { .. } => {
            receive::handle(client, paths, &mut state, revoked, request, &cancel.0).await
        }
        Request::Plan => Ok(Reply::Plan {
            bytes: archive::size(paths)?,
            available: archive::available(&paths.root)?,
        }),
        Request::Discard { id } => {
            if state.as_ref().is_some_and(|s| s.id == id) {
                *state = None;
            }
            Ok(Reply::Discarded)
        }
        Request::Create { id } => {
            id.parse::<Uuid>().map_err(|_| invalid())?;
            *state = None;
            if archive::available(&paths.root)? < archive::required(archive::size(paths)?) {
                return Ok(Reply::Failed);
            }
            let root = paths.root.join("worker-snapshots");
            platform::ensure_private_directory(&root)?;
            let dir = Arc::new(platform::private_stage(&root)?);
            let created_at = chrono::Utc::now().to_rfc3339();
            let (fence, permissions) = query(Some(dir.clone())).await?;
            let source = dir.clone();
            let flag = cancel.0.clone();
            let archive = tokio::task::spawn_blocking(move || {
                archive::pack(source.path(), &permissions, created_at, &flag)
            })
            .await??;
            *state = Some(Snapshot {
                id,
                dir,
                direction: Direction::Download(fence),
                archive: archive.clone(),
                touched: Instant::now(),
            });
            Ok(Reply::Ready { archive })
        }
        Request::Resume { id } => {
            let Some(snapshot) = state.as_mut().filter(|s| s.id == id) else {
                return Ok(Reply::Missing);
            };
            let Direction::Download(fence) = &snapshot.direction else {
                return Ok(Reply::Missing);
            };
            if *fence != query(None).await?.0
                || !snapshot.dir.path().join("snapshot.gz").try_exists()?
            {
                *state = None;
                return Ok(Reply::Missing);
            }
            snapshot.touched = Instant::now();
            Ok(Reply::Ready {
                archive: snapshot.archive.clone(),
            })
        }
        Request::Chunk { id, offset } => {
            let Some(snapshot) = state.as_mut().filter(|s| s.id == id) else {
                return Ok(Reply::Missing);
            };
            if !matches!(snapshot.direction, Direction::Download(_))
                || offset >= snapshot.archive.bytes
            {
                return Err(invalid());
            }
            let dir = snapshot.dir.clone();
            let data = tokio::task::spawn_blocking(move || {
                archive::chunk(dir.path(), offset).map(|buf| STANDARD.encode(buf))
            })
            .await?;
            match data {
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Reply::Missing),
                result => {
                    let data = result?;
                    snapshot.touched = Instant::now();
                    Ok(Reply::Chunk { offset, data })
                }
            }
        }
    }
}

pub(super) async fn serve(
    stream: &mut impl Stream,
    client: &WorkerClient,
    registry: &Registry,
    id: &str,
    revoked: watch::Receiver<()>,
) -> crate::Result<()> {
    let _permit = client
        .connections
        .clone()
        .try_acquire_owned()
        .map_err(|_| invalid())?;
    let paths = registry.writer()?.paths.clone();
    let slot = registry.snapshots.slot(id);
    loop {
        let request = timeout(REQUEST, read(stream, 2 * archive::CHUNK))
            .await
            .map_err(|_| invalid())??;
        let work = handle(client, &paths, &slot, &revoked, request);
        tokio::pin!(work);
        let mut byte = [0];
        let reply = loop {
            tokio::select! {
                _=stream.read(&mut byte)=>return Ok(()),
                result=&mut work=>break result.unwrap_or(Reply::Failed),
                _=sleep(HEARTBEAT)=>timeout(HEARTBEAT,send(stream,&Reply::Alive)).await.map_err(|_|invalid())??,
            }
        };
        timeout(REQUEST, send(stream, &reply))
            .await
            .map_err(|_| invalid())??;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stop_cancels_queued_snapshot_and_clears_active_request() {
        use crate::worker::{runtime, storage::Storage};

        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        platform::ensure_private_directory(&paths.root).unwrap();
        let storage = Storage::open(&paths);
        assert!(matches!(storage, Storage::Available { .. }));
        let mut dispatcher = CoreDispatcher::new(&paths, storage);
        let (sender, commands) = std::sync::mpsc::channel();
        let client = WorkerClient::new(sender);
        let (_signal, revoked) = watch::channel(());
        let (reply, response) = oneshot::channel();
        let cancel = Cancel::new();
        let dir = Arc::new(tempfile::tempdir().unwrap());
        client
            .send(Command::Snapshot(Query {
                _permit: client.pending.clone().try_acquire_owned().unwrap(),
                revoked,
                destination: Some(dir.clone()),
                cancel: cancel.clone(),
                reply,
            }))
            .unwrap();
        // Stop wins admission while the snapshot is waiting in the queue.
        client.stop();
        runtime::dispatch(&mut dispatcher, &client, &commands, None);
        assert!(cancel.is_cancelled());
        assert!(response.blocking_recv().unwrap().is_err());
        assert!(!dir.path().join("backup").exists());
        assert!(client.admission.lock().unwrap().active_request.is_none());
    }

    #[test]
    fn upstream_removes_expired_and_pre_restart_copies() {
        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        platform::ensure_private_directory(&paths.root).unwrap();
        let root = paths.root.join("worker-snapshots");
        platform::ensure_private_directory(&root).unwrap();
        let previous = platform::private_stage(&root).unwrap().keep();
        let snapshots = Snapshots::new(&paths).unwrap();
        assert!(!previous.exists());
        platform::ensure_private_directory(&root).unwrap();
        let dir = platform::private_stage(&root).unwrap();
        let path = dir.path().to_owned();
        *snapshots.slot("terminal").blocking_lock() = Some(Snapshot {
            id: Uuid::new_v4().to_string(),
            dir: Arc::new(dir),
            direction: Direction::Download(Fence::default()),
            archive: Archive {
                bytes: 1,
                database_bytes: 1,
                sha256: String::new(),
                created_at: String::new(),
            },
            touched: Instant::now(),
        });
        snapshots.expire_at(Instant::now() + LIFETIME);
        assert!(!path.exists());
    }
}
