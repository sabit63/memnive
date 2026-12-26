//! The receiver allocates the next database ID. Record the exact copy under
//! that ID before requesting publication, so a lost reply needs no re-upload.
use super::{
    Archive, Reply, Request, STANDARD, TransferProgress, archive,
    channel::{self, Channel},
    download, invalid, target,
};
use crate::{
    WorkerSettings,
    capture::Store,
    platform::{self, PlatformPaths, WorkerLease},
    transfer_ledger::TransferLedger,
    worker::relay::{Environment, HANDSHAKE, LocalEnvironment, config},
};
use base64::Engine;
use memnive_core::{Cancel, Core};
use serde_json::{Value, json};
use std::{fs, io, path::PathBuf, sync::Arc};
use uuid::Uuid;

const RECEIPT: &str = "worker-handover.v1.json";
const OCCUPIED: &str = "The upstream database is not empty. It must have no memories, pending Scope deletions or configured Scopes except an unused global Scope.";

enum UploadSource {
    Local(Core),
    Filtered(archive::WorkCopy),
}

impl UploadSource {
    fn core(&self) -> &Core {
        match self {
            Self::Local(core) => core,
            Self::Filtered(copy) => &copy.core,
        }
    }
}

struct UploadDir(PathBuf);

impl Drop for UploadDir {
    fn drop(&mut self) {
        // Never remove another stage or an interrupted transfer's files.
        if let Err(error) = fs::remove_dir(&self.0)
            && !matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::DirectoryNotEmpty
            )
        {
            eprintln!("Could not remove upload directory: {error}");
        }
    }
}

struct CopyPlan {
    source: UploadSource,
    // Drop the scratch database before trying to remove its parent.
    root: UploadDir,
    remote: Option<String>,
    keep: Option<memnive_core::TargetId>,
    permissions: Vec<u8>,
}

struct PackedUpload {
    stage: tempfile::TempDir,
    plan: Arc<CopyPlan>,
    archive: Archive,
}

pub struct DatabaseUpload {
    progress: Option<super::Progress>,
    prepared: Option<Arc<CopyPlan>>,
    restore_requested: bool,
    root: PathBuf,
    channel: Channel,
    destination: Option<Reply>,
    id: Option<Uuid>,
    pub completed: bool,
}

impl DatabaseUpload {
    pub async fn plan(
        paths: &PlatformPaths,
        old: &WorkerSettings,
        cancel: Cancel,
    ) -> io::Result<Self> {
        let upstream = old
            .upstream
            .as_ref()
            .filter(|_| !old.is_client())
            .ok_or_else(invalid)?;
        let environment = Environment::from(&LocalEnvironment::detect(paths)?);
        let (stream, database) = channel::connect(upstream, &environment).await?;
        Self::inspect(
            paths,
            old,
            Channel {
                upstream: upstream.clone(),
                environment,
                database,
                stream: Some(stream),
                cancel,
            },
        )
        .await
    }

    #[cfg(test)]
    pub(in crate::worker::relay) async fn attached(
        paths: &PlatformPaths,
        old: &WorkerSettings,
        stream: impl crate::worker::relay::Stream + 'static,
    ) -> io::Result<Self> {
        let upstream = old.upstream.as_ref().unwrap();
        let environment = Environment::from(&LocalEnvironment::detect(paths)?);
        let (stream, database) =
            channel::authenticate(Box::new(stream), upstream, &environment).await?;
        Self::inspect(
            paths,
            old,
            Channel {
                upstream: upstream.clone(),
                environment,
                database,
                stream: Some(stream),
                cancel: Cancel::new(),
            },
        )
        .await
    }

    async fn inspect(
        paths: &PlatformPaths,
        old: &WorkerSettings,
        mut channel: Channel,
    ) -> io::Result<Self> {
        let database = channel.database;
        let restored = config::load::<Uuid>(&paths.root, RECEIPT)? == Some(database);
        let completed = old.upstream_database_id() != Some(database) && restored;
        let history = TransferLedger::existing(paths, database)?
            .map(|ledger| ledger.has_history())
            .transpose()
            .map_err(io::Error::other)?
            .unwrap_or(false);
        let destination = if history || restored {
            None
        } else {
            Some(channel.request(Request::Inspect).await?)
        };
        let id = match &destination {
            Some(Reply::Destination {
                partial: Some(id), ..
            }) => Some(id.parse().map_err(|_| invalid())?),
            _ => None,
        };
        Ok(Self {
            progress: None,
            prepared: None,
            restore_requested: false,
            root: paths.root.clone(),
            channel,
            destination,
            id,
            completed,
        })
    }

    #[cfg(test)]
    pub(in crate::worker::relay) fn cancel_flag(&self) -> Cancel {
        self.channel.cancel.clone()
    }

    pub fn database(&self) -> Uuid {
        self.channel.database
    }

    pub fn set_progress(&mut self, report: impl Fn(TransferProgress) + Send + Sync + 'static) {
        self.progress = Some(Box::new(report));
    }

    pub fn restore_requested(&self) -> bool {
        self.restore_requested
    }

    fn transferred(&self, done: u64, total: u64) {
        if let Some(report) = &self.progress {
            report(TransferProgress::Transferring { done, total });
        } else {
            eprintln!("Uploaded {done}/{total} bytes.");
        }
    }

    pub async fn preview(&mut self, lease: &WorkerLease) -> io::Result<Value> {
        if !lease.is_held() || lease.paths.root != self.root {
            return Err(invalid());
        }
        if self.completed {
            let added = self.added(&lease.paths, true).await?;
            return Ok(json!({"restored":true,"added":added}));
        }
        if lease.paths.database.metadata()?.len() == 0 {
            return Err(invalid());
        }
        let (copy, plan) = self.prepare(&lease.paths, true).await?;
        self.prepared = Some(copy);
        Ok(plan)
    }

    async fn added(&self, paths: &PlatformPaths, preview: bool) -> io::Result<u64> {
        let (local, database, flag) = (
            paths.clone(),
            self.channel.database,
            self.channel.cancel.clone(),
        );
        tokio::task::spawn_blocking(move || download::count_local(&local, database, &flag, preview))
            .await?
    }

    pub fn check_destination(&self) -> io::Result<()> {
        self.destination().map(|_| ())
    }

    fn destination(&self) -> io::Result<(Option<String>, u64, u64)> {
        match &self.destination {
            Some(Reply::Destination {
                target,
                bytes,
                available,
                ..
            }) => Ok((target.clone(), *bytes, *available)),
            Some(Reply::Occupied) => Err(io::Error::other(OCCUPIED)),
            None => Err(io::Error::other(
                "Transfer history already exists for this upstream database.",
            )),
            _ => Err(invalid()),
        }
    }

    pub async fn upload(
        &mut self,
        lease: &WorkerLease,
        confirm: impl FnOnce(&str) -> io::Result<()>,
    ) -> io::Result<Uuid> {
        if !lease.is_held() || lease.paths.root != self.root {
            return Err(invalid());
        }
        let result = self.perform(&lease.paths, confirm).await;
        if self.channel.cancel.is_cancelled() || (result.is_err() && self.channel.stream.is_some())
        {
            self.discard().await;
        }
        result
    }

    fn upload_dir(&self) -> PathBuf {
        self.root
            .join(format!("upload-{}", self.channel.upstream.registration_id))
    }

    async fn perform(
        &mut self,
        paths: &PlatformPaths,
        confirm: impl FnOnce(&str) -> io::Result<()>,
    ) -> io::Result<Uuid> {
        if self.completed {
            eprintln!(
                "The previous database upload succeeded. Switching online without sending it again."
            );
            let added = self.added(paths, false).await?;
            if added > 0 {
                eprintln!(
                    "{added} local memories were added since then and will not be uploaded. Use --upload to send them."
                );
            }
            confirm("The database has already been restored upstream. Switch online?")?;
            return Ok(self.channel.database);
        }
        let copy = match self.prepared.take() {
            Some(copy) => copy,
            None => self.prepare(paths, false).await?.0,
        };
        confirm(
            "Replace the empty upstream database and Scope permissions after a pre-restore backup, then switch online? The local database will be kept.",
        )?;
        if let Some(report) = &self.progress {
            report(TransferProgress::Preparing);
        } else {
            eprintln!("Creating and compressing the local snapshot…");
        }
        let flag = self.channel.cancel.clone();
        let packed = tokio::task::spawn_blocking(move || {
            platform::ensure_private_directory(&copy.root.0)?;
            let stage = platform::private_stage(&copy.root.0)?;
            let archive = match &copy.source {
                UploadSource::Local(core) => {
                    archive::pack_upload(core, stage.path(), copy.keep, &copy.permissions, &flag)?
                }
                UploadSource::Filtered(filtered) => {
                    filtered.pack_upload(stage.path(), copy.keep, &copy.permissions, &flag)?
                }
            };
            Ok::<_, io::Error>(PackedUpload {
                stage,
                plan: copy,
                archive,
            })
        })
        .await??;
        self.send(paths, &packed).await
    }

    async fn prepare(
        &self,
        paths: &PlatformPaths,
        preview: bool,
    ) -> io::Result<(Arc<CopyPlan>, Value)> {
        let (remote, bytes, available) = self.destination()?;
        if paths
            .database
            .with_file_name("restore-pending.json")
            .try_exists()?
            || !paths.database.try_exists()?
        {
            return Err(io::Error::other("Local database unavailable."));
        }
        let local = archive::size(paths)?;
        let keep = target(paths)?.filter(|id| Some(crate::encoding::hex(id.as_bytes())) == remote);
        if !preview {
            eprintln!("Local database: {local} bytes. Upstream database: {bytes} bytes.");
            if keep.is_some() {
                eprintln!("Vector targets match. Keeping Vectors for the selected target.");
            } else {
                eprintln!(
                    "Vector targets differ or are not selected. Removing Vectors from the copy for rebuilding upstream."
                );
            }
        }
        let free = archive::available(&paths.root)?;
        let database = paths.database.clone();
        // Use the registration's staging area so cleanup removes an interrupted copy.
        let root = UploadDir(self.upload_dir());
        let flag = self.channel.cancel.clone();
        let config_path = paths.root.join("config.json");
        let (copy, memories, work, config) = tokio::task::spawn_blocking(move || {
            let source = Core::open(database).map_err(io::Error::other)?;
            let mut work = source.list_scopes(&flag).map_err(io::Error::other)?;
            let filter = work
                .iter()
                .any(|scope| !crate::scope_host::is_work_scope(&scope.name))
                || source
                    .pending_scope_deletions(&flag)
                    .map_err(io::Error::other)?
                    != 0;
            preflight(local, free, bytes, available, filter)?;
            let source = if filter {
                platform::ensure_private_directory(&root.0)?;
                let copy = archive::WorkCopy::new(&source, &root.0, &flag)?;
                work = copy.core.list_scopes(&flag).map_err(io::Error::other)?;
                UploadSource::Filtered(copy)
            } else {
                UploadSource::Local(source)
            };
            let mut memories = 0;
            download::visit(source.core(), &flag, |_, ids| {
                memories += ids.len();
                Ok(())
            })?;
            let mut config = platform::config::read_optional(&config_path)
                .map_err(|_| io::Error::other("Cannot read Scope permissions."))?
                .unwrap_or_default();
            config.retain_work_permissions(&work);
            let permissions = serde_json::to_vec(&config.scope_permissions)?;
            let copy = Arc::new(CopyPlan {
                source,
                root,
                remote,
                keep,
                permissions,
            });
            Ok::<_, io::Error>((copy, memories, work, config))
        })
        .await??;
        if !preview {
            eprintln!(
                "No transfer history. Uploading all {memories} memories, including any forgotten upstream."
            );
        }
        let mut scopes = Vec::new();
        for scope in work {
            let p = config.scope_permission(scope.id);
            if !preview {
                eprintln!(
                    "{:?}: capture={}, generation={}, embedding={}",
                    scope.name, p.allow_capture, p.allow_generation, p.allow_embedding
                );
                continue;
            }
            let mut item = json!({
                "scopeId":scope.id.to_string(), "name":scope.name,
                "allowCapture":p.allow_capture, "allowGeneration":p.allow_generation,
                "allowEmbedding":p.allow_embedding
            });
            if let Some(main) = p.log_of {
                item["logOf"] = json!(main.to_string());
            }
            scopes.push(item);
        }
        scopes.sort_by(|a, b| a["scopeId"].as_str().cmp(&b["scopeId"].as_str()));
        let vectors = if keep.is_some() { "kept" } else { "rebuilt" };
        let plan = json!({"memories":memories,"vectors":vectors,"scopes":scopes});
        Ok((copy, plan))
    }

    async fn send(&mut self, paths: &PlatformPaths, packed: &PackedUpload) -> io::Result<Uuid> {
        let archive = &packed.archive;
        for _ in 0..4 {
            let offer = Request::Offer {
                database: self.channel.database.to_string(),
                target: packed.plan.remote.clone(),
                archive: archive.clone(),
            };
            let (id, mut offset) = match self.channel.request(offer).await? {
                Reply::Receiving { id, offset } if offset <= archive.bytes => (id, offset),
                Reply::InsufficientSpace => {
                    return Err(no_space("Not enough free space on the upstream Worker."));
                }
                Reply::Changed => return Err(changed("Upstream database changed.")),
                _ => return Err(invalid()),
            };
            let next = id.parse::<Uuid>().map_err(|_| invalid())?;
            if next == self.channel.database {
                return Err(invalid());
            }
            self.id = Some(next);
            self.transferred(offset, archive.bytes);
            let mut last = std::time::Instant::now();
            while offset < archive.bytes {
                Store::refuse_pending_forgets(paths)?;
                let bytes = archive::chunk(packed.stage.path(), offset)?;
                let end = offset + bytes.len() as u64;
                let data = STANDARD.encode(bytes);
                match self
                    .channel
                    .request(Request::Append {
                        id: id.clone(),
                        offset,
                        data,
                    })
                    .await?
                {
                    Reply::Receiving { id: ack, offset: n }
                        if ack == id && n == end && n > offset =>
                    {
                        if super::advanced(
                            offset,
                            n,
                            archive.bytes,
                            self.progress.as_ref().map(|_| last),
                        ) {
                            self.transferred(n, archive.bytes);
                            last = std::time::Instant::now();
                        }
                        offset = n;
                    }
                    Reply::Missing => break,
                    _ => return Err(invalid()),
                }
            }
            if offset < archive.bytes {
                continue;
            }
            let local = paths.clone();
            let plan = packed.plan.clone();
            let flag = self.channel.cancel.clone();
            tokio::task::spawn_blocking(move || {
                download::record(plan.source.core(), &local, next, &flag)
            })
            .await??;
            config::save(&paths.root, RECEIPT, &next)?;
            config::sync_root(paths)?;
            Store::refuse_pending_forgets(paths)?;
            if let Some(report) = &self.progress {
                report(TransferProgress::Verifying);
            } else {
                eprintln!("Verifying SHA-256 and restoring the upstream database…");
            }
            self.restore_requested = true;
            match self.channel.request(Request::Restore { id }).await? {
                Reply::Restored => return Ok(next),
                Reply::Missing => continue,
                Reply::Occupied => return Err(changed(OCCUPIED)),
                Reply::Changed => {
                    return Err(changed(
                        "Upstream database or Vector target changed. Retry the upload.",
                    ));
                }
                Reply::Busy => {
                    return Err(io::Error::other(
                        "Upstream requests are still running. Retry the upload.",
                    ));
                }
                _ => return Err(invalid()),
            }
        }
        Err(io::Error::other(
            "Upstream snapshot repeatedly expired. Retry the upload.",
        ))
    }

    async fn discard(&mut self) {
        if let Some(id) = self.id.take() {
            self.channel.cancel = Cancel::new();
            let _ = tokio::time::timeout(
                HANDSHAKE,
                self.channel
                    .request(Request::Discard { id: id.to_string() }),
            )
            .await;
        }
    }
}

fn no_space(message: &'static str) -> io::Error {
    channel::upstream_error(io::ErrorKind::StorageFull, io::Error::other(message))
}

fn changed(message: &'static str) -> io::Error {
    channel::upstream_error(io::ErrorKind::InvalidInput, io::Error::other(message))
}

fn preflight(local: u64, free: u64, bytes: u64, available: u64, filter: bool) -> io::Result<()> {
    // WorkCopy stays open alongside the uncompressed backup and gzip stream.
    if free < archive::required(local).saturating_add(if filter { local } else { 0 }) {
        return Err(io::Error::new(
            io::ErrorKind::StorageFull,
            "Not enough free space for the local snapshot.",
        ));
    }
    if available
        < archive::required(local)
            .saturating_add(local)
            .saturating_add(bytes)
    {
        return Err(no_space(
            "Not enough free space for the upstream restore and backup.",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn space_failures_distinguish_local_snapshot_and_upstream_backup() {
        let db = 1_u64 << 31;
        let local = archive::required(db) + db;
        let remote = archive::required(db) + db + 1024;
        assert!(preflight(db, archive::required(db), 1024, remote, false).is_ok());
        let error = preflight(db, local - 1, 1024, remote, true).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::StorageFull);
        assert_eq!(channel::upstream_kind(&error), None);
        let error = preflight(db, local, 1024, remote - 1, true).unwrap_err();
        assert_eq!(
            channel::upstream_kind(&error),
            Some(io::ErrorKind::StorageFull)
        );
        assert!(preflight(db, local, 1024, remote, true).is_ok());
    }
}
