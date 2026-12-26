use super::{
    Command, CoreDispatcher, Direction, PlatformPaths, Reply, Request, STANDARD, Snapshot,
    WorkerClient, archive, invalid, platform,
};
use crate::{providers::registry::Registry, worker::relay::config};
use base64::Engine;
use memnive_core::{Cancel, Embedder, TargetId};
use std::{
    io::{self, Write},
    sync::Arc,
    time::Instant,
};
use tempfile::TempDir;
use tokio::sync::{OwnedSemaphorePermit, oneshot, watch};
use uuid::Uuid;

pub(in crate::worker) fn target(paths: &PlatformPaths) -> io::Result<Option<TargetId>> {
    let config = platform::config::read_optional(&paths.root.join("config.json"))
        .map_err(|_| io::Error::other("Cannot read configuration."))?
        .unwrap_or_default();
    let Some(id) = config.provider_selection.vector else {
        return Ok(None);
    };
    let provider = Registry::new(&paths.root.join("providers.v1.json"))
        .get(&id)
        .map_err(io::Error::other)?
        .filter(|p| p.model().is_none())
        .ok_or_else(|| io::Error::other("Invalid Vector Provider."))?;
    Ok(Some(
        provider
            .http_embedder(None, None)
            .map_err(io::Error::other)?
            .target()
            .id,
    ))
}

pub(in crate::worker) struct Incoming {
    pub dir: Arc<TempDir>,
    pub permissions: serde_json::Value,
    pub database: Uuid,
    pub next: Uuid,
    pub target: Option<String>,
}

pub(in crate::worker) struct Handover {
    _permit: OwnedSemaphorePermit,
    revoked: watch::Receiver<()>,
    pub cancel: Cancel,
    upload: Option<Incoming>,
    reply: oneshot::Sender<io::Result<Reply>>,
}

impl Handover {
    pub(in crate::worker) fn execute(self, dispatcher: &mut CoreDispatcher<'_>, active: usize) {
        if self.reply.is_closed() || !matches!(self.revoked.has_changed(), Ok(false)) {
            return;
        }
        let result = match self.upload {
            None => dispatcher.destination(&self.cancel),
            Some(_) if active != 0 => Ok(Reply::Busy),
            Some(upload) => dispatcher.accept_database(upload, &self.cancel),
        };
        let _ = self.reply.send(result);
    }
}

pub(super) async fn handle(
    client: &WorkerClient,
    paths: &PlatformPaths,
    state: &mut Option<Snapshot>,
    revoked: &watch::Receiver<()>,
    request: Request,
    cancel: &Cancel,
) -> io::Result<Reply> {
    let dispatch = |upload| async move {
        let (reply, response) = oneshot::channel();
        client
            .send(Command::Handover(Box::new(Handover {
                _permit: client.permit().await.map_err(io::Error::other)?,
                revoked: revoked.clone(),
                cancel: cancel.clone(),
                upload,
                reply,
            })))
            .map_err(io::Error::other)?;
        response.await.map_err(io::Error::other)?
    };
    match request {
        Request::Inspect => {
            let mut reply = dispatch(None).await?;
            if let Reply::Destination {
                available, partial, ..
            } = &mut reply
                && let Some(copy) = state
                    .as_ref()
                    .filter(|s| matches!(s.direction, Direction::Upload { .. }))
            {
                // An offer either reuses these bytes or frees them before receiving.
                let path = copy.dir.path().join("snapshot.gz");
                if path.try_exists()? {
                    *available = available
                        .saturating_add(platform::read_private_file(&path)?.metadata()?.len());
                    *partial = Some(copy.id.clone());
                }
            }
            Ok(reply)
        }
        Request::Offer {
            database,
            target,
            archive,
        } => {
            let database = database.parse::<Uuid>().map_err(|_| invalid())?;
            if database != config::database_id(paths)? {
                return Ok(Reply::Changed);
            }
            if !config::digest(&archive.sha256)
                || archive.database_bytes == 0
                || archive.bytes == 0
                || archive.bytes > archive::required(archive.database_bytes)
            {
                return Err(invalid());
            }
            let reusable = state.as_ref().is_some_and(|copy| {
                matches!(&copy.direction, Direction::Upload{database:old,target:t} if *old == database && *t == target)
                    && copy.archive.sha256 == archive.sha256 && copy.archive.bytes == archive.bytes
                    && copy.archive.database_bytes == archive.database_bytes
                    && copy.dir.path().join("snapshot.gz").is_file()
            });
            if !reusable {
                *state = None;
                let root = paths.root.join("worker-snapshots");
                platform::ensure_private_directory(&root)?;
                let dir = Arc::new(platform::private_stage(&root)?);
                platform::open_private_file(&dir.path().join("snapshot.gz"), true)?;
                *state = Some(Snapshot {
                    id: Uuid::new_v4().to_string(),
                    dir,
                    archive,
                    direction: Direction::Upload { database, target },
                    touched: Instant::now(),
                });
            }
            let copy = state.as_mut().ok_or_else(invalid)?;
            let offset = platform::read_private_file(&copy.dir.path().join("snapshot.gz"))?
                .metadata()?
                .len();
            let required = copy
                .archive
                .bytes
                .saturating_sub(offset)
                .saturating_add(archive::required(copy.archive.database_bytes))
                .saturating_add(archive::size(paths)?);
            if archive::available(&paths.root)? < required {
                *state = None;
                return Ok(Reply::InsufficientSpace);
            }
            copy.touched = Instant::now();
            Ok(Reply::Receiving {
                id: copy.id.clone(),
                offset,
            })
        }
        Request::Append { id, offset, data } => {
            let Some(copy) = state
                .as_mut()
                .filter(|s| s.id == id && matches!(s.direction, Direction::Upload { .. }))
            else {
                return Ok(Reply::Missing);
            };
            let path = copy.dir.path().join("snapshot.gz");
            if !path.try_exists()? {
                return Ok(Reply::Missing);
            }
            let mut file = platform::append_private_file(&path)?;
            let current = file.metadata()?.len();
            if current == offset {
                let bytes = STANDARD.decode(data).map_err(|_| invalid())?;
                if offset >= copy.archive.bytes
                    || bytes.len() as u64
                        != (copy.archive.bytes - offset).min(archive::CHUNK as u64)
                {
                    return Err(invalid());
                }
                file.write_all(&bytes)?;
                copy.touched = Instant::now();
            }
            Ok(Reply::Receiving {
                id,
                offset: file.metadata()?.len(),
            })
        }
        Request::Restore { id } => {
            if !state
                .as_ref()
                .is_some_and(|s| s.id == id && matches!(s.direction, Direction::Upload { .. }))
            {
                return Ok(Reply::Missing);
            }
            let copy = state.take().ok_or_else(invalid)?;
            let Direction::Upload { database, target } = copy.direction else {
                return Err(invalid());
            };
            if !copy.dir.path().join("snapshot.gz").try_exists()? {
                return Ok(Reply::Missing);
            }
            let flag = cancel.clone();
            let dir = copy.dir;
            let source = dir.clone();
            let permissions = tokio::task::spawn_blocking(move || {
                archive::unpack(
                    source.path(),
                    &source.path().join("backup"),
                    &copy.archive,
                    &flag,
                )
            })
            .await??;
            dispatch(Some(Incoming {
                dir,
                permissions,
                database,
                target,
                next: id.parse().map_err(|_| invalid())?,
            }))
            .await
        }
        _ => Err(invalid()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use memnive_protocol::relay::Archive;

    #[tokio::test]
    async fn handover_resumes_chunks_and_discards_invalid_or_cancelled_copies() {
        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        platform::ensure_private_directory(&paths.root).unwrap();
        config::ensure_database_id(&paths).unwrap();
        let database = config::database_id(&paths).unwrap();
        let (sender, _commands) = std::sync::mpsc::channel();
        let client = WorkerClient::new(sender);
        let (_connected, revoked) = watch::channel(());
        let slot = super::super::Slot::default();
        let request = async |frame| {
            super::super::handle(&client, &paths, &slot, &revoked, frame)
                .await
                .unwrap()
        };
        let offer = |size| Request::Offer {
            database: database.to_string(),
            target: None,
            archive: Archive {
                bytes: archive::CHUNK as u64 + 5,
                database_bytes: size,
                sha256: "0".repeat(64),
                created_at: String::new(),
            },
        };
        assert!(matches!(
            request(offer(u64::MAX)).await,
            Reply::InsufficientSpace
        ));
        let size = archive::CHUNK as u64;
        let Reply::Receiving { id, offset: 0 } = request(offer(size)).await else {
            panic!("missing upload")
        };
        let chunk = || Request::Append {
            id: id.clone(),
            offset: 0,
            data: STANDARD.encode(vec![1; archive::CHUNK]),
        };
        for operation in [chunk(), chunk(), offer(size)] {
            let Reply::Receiving { id: ack, offset } = request(operation).await else {
                panic!("missing upload")
            };
            assert_eq!(ack, id);
            assert_eq!(offset, size);
        }
        assert!(matches!(
            request(Request::Discard { id: id.clone() }).await,
            Reply::Discarded
        ));
        assert!(matches!(request(chunk()).await, Reply::Missing));
        let Reply::Receiving { id, offset: 0 } = request(offer(size)).await else {
            panic!("missing upload")
        };
        assert!(
            super::super::handle(&client, &paths, &slot, &revoked, Request::Restore { id })
                .await
                .is_err()
        );
        assert!(slot.lock().await.is_none());
        assert_eq!(config::database_id(&paths).unwrap(), database);
        assert_eq!(
            std::fs::read_dir(paths.root.join("worker-snapshots"))
                .unwrap()
                .count(),
            0
        );
    }
}
