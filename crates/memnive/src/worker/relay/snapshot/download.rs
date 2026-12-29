#[cfg(test)]
use super::channel::authenticate;
use super::{
    Archive, LIFETIME, Reply, Request, STANDARD, TransferProgress, archive,
    channel::{self, Channel, connect},
    invalid,
};
use crate::{
    WorkerSettings,
    capture::{Pending, Store, Switch},
    platform::{self, PlatformPaths, WorkerLease},
    transfer_ledger::TransferLedger,
    worker::{
        dispatcher::backups::{Replacement, ReplacementSource},
        relay::{self, Environment, HANDSHAKE, LocalEnvironment, config},
    },
};
use base64::Engine;
use memnive_core::{Cancel, Core};
#[cfg(test)]
use std::time::Duration;
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};
use tokio::time::timeout;
use uuid::Uuid;

const RESUME: &str = "resume.json";
const PART: &str = "snapshot.gz";

pub struct Download {
    paths: PlatformPaths,
    old: WorkerSettings,
    directory: PathBuf,
    channel: Channel,
    id: String,
    prepared: Option<(Replacement, String)>,
    defer_record: bool,
    progress: Option<super::Progress>,
    pub unuploaded: u64,
    pub backup_id: Option<Uuid>,
}

pub(super) fn visit(
    core: &Core,
    cancel: &Cancel,
    mut page: impl FnMut(Uuid, &[Uuid]) -> io::Result<()>,
) -> io::Result<()> {
    for scope in core.list_scopes(cancel).map_err(io::Error::other)? {
        if !crate::scope_host::is_work_scope(&scope.name) {
            continue;
        }
        let mut after = None;
        loop {
            let result = core
                .export_memories(scope.id, 32, after, cancel)
                .map_err(io::Error::other)?;
            let ids = result
                .memories
                .iter()
                .map(|m| Uuid::from_bytes(*m.attributes.input_id.as_bytes()))
                .collect::<Vec<_>>();
            page(Uuid::from_bytes(*scope.id.as_bytes()), &ids)?;
            after = result.next;
            if after.is_none() {
                break;
            }
        }
    }
    Ok(())
}

pub(super) fn count_local(
    paths: &PlatformPaths,
    database: Uuid,
    cancel: &Cancel,
    preview: bool,
) -> io::Result<u64> {
    if paths
        .database
        .with_file_name("restore-pending.json")
        .try_exists()?
    {
        return Err(io::Error::other(
            "Finish the pending database restore first.",
        ));
    }
    if !paths.database.try_exists()? {
        return Ok(0);
    }
    if preview && paths.database.metadata()?.len() == 0 {
        return Err(invalid());
    }
    let core = Core::open(&paths.database).map_err(io::Error::other)?;
    let ledger = if preview {
        TransferLedger::existing(paths, database)?
    } else {
        Some(TransferLedger::open(paths, database)?)
    };
    let mut missing = 0;
    visit(&core, cancel, |_, ids| {
        for &id in ids {
            if let Some(ledger) = &ledger
                && ledger.contains_confirmed(id).map_err(io::Error::other)?
            {
                continue;
            }
            missing += 1;
        }
        Ok(())
    })?;
    Ok(missing)
}

fn prepare(
    paths: &PlatformPaths,
    directory: &Path,
    record_for: Option<Uuid>,
    archive: &Archive,
    cancel: &Cancel,
) -> io::Result<Replacement> {
    let temp = platform::private_stage(directory)?;
    let db = temp.path().join("backup");
    let permissions = archive::unpack(directory, &db, archive, cancel)?;
    let replacement = Replacement::prepare(
        paths,
        directory,
        &db,
        permissions,
        ReplacementSource::Snapshot,
        false,
    )?;
    if let Some(database) = record_for {
        let core = Core::open(db).map_err(io::Error::other)?;
        record(&core, paths, database, cancel)?;
    }
    Ok(replacement)
}

pub(super) fn record(
    core: &Core,
    paths: &PlatformPaths,
    database: Uuid,
    cancel: &Cancel,
) -> io::Result<()> {
    let mut ledger = TransferLedger::open(paths, database)?;
    let mut previous = None;
    let mut batch = Vec::new();
    visit(core, cancel, |scope, ids| {
        if previous != Some(scope) {
            ledger.map_scope(scope, scope).map_err(io::Error::other)?;
            previous = Some(scope);
        }
        batch.extend_from_slice(ids);
        if batch.len() >= 4096 {
            ledger.record(batch.drain(..)).map_err(io::Error::other)?;
        }
        Ok(())
    })?;
    ledger.record(batch).map_err(io::Error::other)
}

fn preflight(bytes: u64, available: u64, local: u64, free: u64) -> io::Result<()> {
    if available < archive::required(bytes) {
        return Err(channel::upstream_error(
            io::ErrorKind::StorageFull,
            io::Error::other("Not enough free space on the upstream Worker."),
        ));
    }
    let required = archive::required(bytes)
        .saturating_add(bytes)
        .saturating_add(local);
    require_space(free, required)
}

fn require_space(available: u64, required: u64) -> io::Result<()> {
    if available < required {
        return Err(io::Error::new(
            io::ErrorKind::StorageFull,
            format!(
                "Not enough free space for download and pre-restore backup ({required} bytes needed, {available} available)."
            ),
        ));
    }
    Ok(())
}

pub(super) fn clear(dir: &Path) -> io::Result<()> {
    if dir.try_exists()? {
        platform::validate_private_directory(dir)?;
        fs::remove_dir_all(dir)?;
    }
    Ok(())
}

pub(in crate::worker) fn expire(paths: &PlatformPaths) -> io::Result<()> {
    let _lock = WorkerSettings::lock_remote(paths)?;
    Download::cleanup(paths)
}

impl Download {
    pub fn check_home(paths: &PlatformPaths) -> io::Result<()> {
        if paths.discard_stage().try_exists().unwrap_or(true) {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Cannot replace the local database while persona archival is pending.",
            ));
        }
        if paths.has_personas() {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Cannot replace the local database while personas are present. Use memnive remote offline --no-download.",
            ));
        }
        Ok(())
    }

    pub fn upstream_kind(error: &io::Error) -> Option<io::ErrorKind> {
        channel::upstream_kind(error)
    }

    pub fn set_progress(&mut self, report: impl Fn(TransferProgress) + Send + Sync + 'static) {
        self.progress = Some(Box::new(report));
    }

    fn transferred(&self, done: u64, total: u64) {
        if let Some(report) = &self.progress {
            report(TransferProgress::Transferring { done, total });
        } else {
            eprintln!("Downloaded {done}/{total} bytes.");
        }
    }

    /// Remove copies that the current registration cannot resume. The caller owns
    /// remote.lock, so only abandoned staging directories can be present. Running this
    /// while offline keeps a copy left by a killed CLI from being reused later.
    pub fn cleanup(paths: &PlatformPaths) -> io::Result<()> {
        let settings = WorkerSettings::read(paths)?;
        let active = settings
            .as_ref()
            .filter(|s| s.is_client())
            .and_then(WorkerSettings::registration);
        for entry in fs::read_dir(&paths.root)? {
            let entry = entry?;
            let name = entry.file_name();
            if name
                .to_str()
                .and_then(|s| s.strip_prefix("upload-"))
                .is_some_and(|s| s.parse::<Uuid>().is_ok())
            {
                clear(&entry.path())?;
            }
            if let Some(registration) = name
                .to_str()
                .and_then(|s| s.strip_prefix("download-"))
                .filter(|s| s.parse::<Uuid>().is_ok())
            {
                let path = entry.path();
                platform::validate_private_directory(&path)?;
                let part = path.join(PART);
                let modified = if part.try_exists()? {
                    part.metadata()?
                } else {
                    path.metadata()?
                }
                .modified()?;
                if active != Some(registration)
                    || modified.elapsed().is_ok_and(|elapsed| elapsed >= LIFETIME)
                {
                    clear(&path)?;
                } else {
                    for stage in fs::read_dir(&path)? {
                        let stage = stage?;
                        if stage
                            .file_name()
                            .to_string_lossy()
                            .starts_with(".snapshot-")
                        {
                            clear(&stage.path())?;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    pub async fn plan(
        paths: &PlatformPaths,
        old: &WorkerSettings,
        cancel: Cancel,
    ) -> io::Result<Self> {
        Self::inspect(paths, old, cancel, false).await
    }

    pub async fn preview(
        paths: &PlatformPaths,
        old: &WorkerSettings,
        cancel: Cancel,
    ) -> io::Result<Self> {
        Self::inspect(paths, old, cancel, true).await
    }

    pub fn database(&self) -> Uuid {
        self.channel.database
    }

    async fn inspect(
        paths: &PlatformPaths,
        old: &WorkerSettings,
        cancel: Cancel,
        preview: bool,
    ) -> io::Result<Self> {
        Self::check_home(paths)?;
        let upstream = old
            .upstream
            .as_ref()
            .filter(|_| old.is_client())
            .ok_or_else(invalid)?;
        let pending = Store::local(paths)?.pending()?;
        if !pending.empty() {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                format!(
                    "Local queue has {} pending captures and {} pending forget requests. Run memnive remote offline --no-download first to process them in the local database.",
                    pending.captures, pending.forgets
                ),
            ));
        }
        let environment = Environment::from(&LocalEnvironment::detect(paths)?);
        let (stream, database) = connect(upstream, &environment).await?;
        Self::plan_on(paths, old, cancel, stream, database, environment, preview).await
    }

    #[cfg(test)]
    pub(in crate::worker::relay) async fn attached(
        paths: &PlatformPaths,
        old: &WorkerSettings,
        stream: impl relay::Stream + 'static,
        preview: bool,
    ) -> io::Result<Self> {
        let environment = Environment::from(&LocalEnvironment::detect(paths)?);
        let (stream, database) = authenticate(
            Box::new(stream),
            old.upstream.as_ref().unwrap(),
            &environment,
        )
        .await?;
        Self::plan_on(
            paths,
            old,
            Cancel::new(),
            stream,
            database,
            environment,
            preview,
        )
        .await
    }

    async fn plan_on(
        paths: &PlatformPaths,
        old: &WorkerSettings,
        cancel: Cancel,
        stream: Box<dyn relay::Stream>,
        database: Uuid,
        environment: Environment,
        preview: bool,
    ) -> io::Result<Self> {
        Self::check_home(paths)?;
        let upstream = old.upstream.as_ref().ok_or_else(invalid)?;
        let directory = paths
            .root
            .join(format!("download-{}", upstream.registration_id));
        let id =
            config::load::<Uuid>(&directory, RESUME)?.map_or_else(String::new, |id| id.to_string());
        let mut download = Self {
            paths: paths.clone(),
            old: old.clone(),
            directory,
            channel: Channel {
                upstream: upstream.clone(),
                environment,
                database,
                stream: Some(stream),
                cancel: cancel.clone(),
            },
            id,
            prepared: None,
            defer_record: preview,
            progress: None,
            unuploaded: 0,
            backup_id: None,
        };
        if let Some(archive) = download.resume().await? {
            let part = download.directory.join(PART);
            let received = if part.try_exists()? {
                platform::read_private_file(&part)?.metadata()?.len()
            } else {
                0
            };
            let remaining = archive.bytes.saturating_sub(received);
            let local = archive::size(paths)?;
            eprintln!(
                "Resuming the snapshot from {}: {} bytes. Memories added upstream since then are not included. Local database: {local} bytes.",
                archive.created_at, archive.database_bytes
            );
            require_space(
                archive::available(&paths.root)?,
                archive::required(archive.database_bytes)
                    .saturating_add(remaining)
                    .saturating_add(local),
            )?;
        } else {
            download.prepare_fresh_download(preview).await?;
        }
        let local = paths.clone();
        download.unuploaded =
            tokio::task::spawn_blocking(move || count_local(&local, database, &cancel, preview))
                .await??;
        if old.upstream_database_id() != Some(database) {
            eprintln!(
                "Upstream database changed. Transfer history is specific to each database. Previously forgotten memories may be uploaded if you upload later."
            );
        }
        Ok(download)
    }

    async fn request(&mut self, request: Request) -> io::Result<Reply> {
        self.channel.request(request).await
    }

    async fn prepare_fresh_download(&mut self, preview: bool) -> io::Result<()> {
        if !preview {
            clear(&self.directory)?;
        }
        if !self.id.is_empty() {
            eprintln!("Snapshot expired or upstream data changed. Starting over.");
            self.id.clear();
        }
        let Reply::Plan { bytes, available } = self.request(Request::Plan).await? else {
            return Err(invalid());
        };
        let local = archive::size(&self.paths)?;
        eprintln!("Upstream database: {bytes} bytes. Local database: {local} bytes.");
        preflight(
            bytes,
            available,
            local,
            archive::available(&self.paths.root)?,
        )
    }

    async fn resume(&mut self) -> io::Result<Option<Archive>> {
        if self.id.is_empty() {
            return Ok(None);
        }
        match self
            .request(Request::Resume {
                id: self.id.clone(),
            })
            .await?
        {
            Reply::Missing => Ok(None),
            Reply::Ready { archive } => Ok(Some(archive)),
            _ => Err(invalid()),
        }
    }

    async fn start(&mut self) -> io::Result<Archive> {
        if let Some(archive) = self.resume().await? {
            return Ok(archive);
        }
        if !self.id.is_empty() {
            self.prepare_fresh_download(false).await?;
        }
        // A preview leaves an expired copy untouched until the plan is accepted.
        clear(&self.directory)?;
        platform::ensure_private_directory(&self.directory)?;
        let id = Uuid::new_v4();
        self.id = id.to_string();
        config::save(&self.directory, RESUME, &id)?;
        if self.progress.is_none() {
            eprintln!("Creating and compressing upstream snapshot…");
        }
        let Reply::Ready { archive } = self
            .request(Request::Create {
                id: self.id.clone(),
            })
            .await?
        else {
            return Err(invalid());
        };
        Ok(archive)
    }

    pub async fn receive(&mut self) -> io::Result<()> {
        Self::check_home(&self.paths)?;
        self.prepared = None;
        for _ in 0..4 {
            if let Some(report) = &self.progress {
                report(TransferProgress::Preparing);
            }
            let archive = self.start().await?;
            if !self.chunks(&archive).await? {
                continue;
            }
            if self.resume().await?.is_none() {
                continue;
            }
            if let Some(report) = &self.progress {
                report(TransferProgress::Verifying);
            } else {
                eprintln!("Verifying SHA-256 and preparing the local database…");
            }
            let (paths, dir, database, cancel) = (
                self.paths.clone(),
                self.directory.clone(),
                (!self.defer_record).then_some(self.channel.database),
                self.channel.cancel.clone(),
            );
            let digest = archive.sha256.clone();
            self.prepared = Some((
                tokio::task::spawn_blocking(move || {
                    prepare(&paths, &dir, database, &archive, &cancel)
                })
                .await??,
                digest,
            ));
            if self.backup_id.is_none() {
                let (paths, cancel) = (self.paths.clone(), self.channel.cancel.clone());
                self.backup_id =
                    tokio::task::spawn_blocking(move || Replacement::backup_local(&paths, &cancel))
                        .await??;
            }
            return Ok(());
        }
        Err(io::Error::other(
            "Upstream snapshot repeatedly invalidated. Retry the download.",
        ))
    }

    async fn chunks(&mut self, archive: &Archive) -> io::Result<bool> {
        self.channel.cancel.check().map_err(io::Error::other)?;
        let mut file = platform::append_private_file(&self.directory.join(PART))?;
        let mut offset = file.metadata()?.len();
        let mut last = std::time::Instant::now();
        if offset > archive.bytes || archive.database_bytes == 0 || archive.bytes == 0 {
            return Err(invalid());
        }
        self.transferred(offset, archive.bytes);
        while offset < archive.bytes {
            let reply = self
                .request(Request::Chunk {
                    id: self.id.clone(),
                    offset,
                })
                .await?;
            if matches!(reply, Reply::Missing) {
                return Ok(false);
            }
            let Reply::Chunk {
                offset: position,
                data,
            } = reply
            else {
                return Err(invalid());
            };
            let bytes = STANDARD.decode(data).map_err(|_| invalid())?;
            if position != offset
                || bytes.len() as u64 != (archive.bytes - offset).min(archive::CHUNK as u64)
            {
                return Err(invalid());
            }
            file.write_all(&bytes)?;
            let previous = offset;
            offset += bytes.len() as u64;
            if super::advanced(
                previous,
                offset,
                archive.bytes,
                self.progress.as_ref().map(|_| last),
            ) {
                self.transferred(offset, archive.bytes);
                last = std::time::Instant::now();
            }
        }
        file.sync_all()?;
        Ok(true)
    }

    pub async fn current(&mut self) -> io::Result<bool> {
        let Some(archive) = self.resume().await? else {
            return Ok(false);
        };
        Ok(self
            .prepared
            .as_ref()
            .is_some_and(|(_, digest)| *digest == archive.sha256))
    }

    pub fn offline(&self) -> WorkerSettings {
        let mut next = self.old.offline();
        if let Some(upstream) = next.upstream.as_mut() {
            upstream.database_id = Some(self.channel.database);
        }
        next
    }

    pub fn install(
        &mut self,
        lease: &WorkerLease,
        store: &Store,
        snapshot: &Switch,
    ) -> io::Result<Pending> {
        if lease.paths.root != self.paths.root || !lease.is_held() {
            return Err(invalid());
        }
        self.channel.cancel.check().map_err(io::Error::other)?;
        Self::check_home(&self.paths)?;
        let registration = self
            .old
            .registration()
            .ok_or_else(invalid)?
            .parse()
            .map_err(|_| invalid())?;
        if let Some(report) = &self.progress {
            report(TransferProgress::Switching);
        }
        let (prepared, _) = self.prepared.take().ok_or_else(invalid)?;
        if self.defer_record {
            // A cancelled preview must not change later upload counts or Scope mappings.
            let core = Core::open(prepared.staged_database()).map_err(io::Error::other)?;
            record(&core, &self.paths, self.channel.database, &Cancel::new())?;
        }
        WorkerSettings::invalidate_database_id(&self.paths)?;
        prepared.install(&self.paths, Some(registration), || {
            store.change_destination(&self.old, Some(&self.offline()), snapshot, false)
        })
    }

    pub fn resumable(&self) -> bool {
        self.channel.stream.is_none() && !self.id.is_empty()
    }

    pub async fn discard(&mut self) {
        self.prepared = None;
        if let Err(e) = clear(&self.directory) {
            eprintln!("Could not remove partial download: {e}");
        }
        if !self.id.is_empty() {
            self.channel.cancel = Cancel::new();
            let _ = timeout(
                HANDSHAKE,
                self.request(Request::Discard {
                    id: self.id.clone(),
                }),
            )
            .await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn download_counts_in_flight_memories_until_confirmed() {
        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        platform::ensure_private_directory(&paths.root).unwrap();
        let database = Uuid::new_v4();
        let cancel = Cancel::new();
        let crate::worker::storage::Storage::Available { core, .. } =
            crate::worker::storage::Storage::open(&paths)
        else {
            panic!("storage")
        };
        let env = LocalEnvironment::detect(&paths).unwrap();
        core.register_environment(env.id, &env.info, &cancel)
            .unwrap();
        let scope_id = core.create_scope("work", &[], &[], &cancel).unwrap();
        let id = core
            .save(
                &memnive_core::SaveInput {
                    environment_id: env.id,
                    scope_id,
                    body: "unconfirmed".into(),
                    speaker: None,
                    source_tag: None,
                    conversation_id: None,
                    time_zone: Some("UTC".into()),
                    occurred_at: None,
                    dedupe_key: None,
                },
                &cancel,
            )
            .unwrap();
        drop(core);
        let id = Uuid::from_bytes(*id.as_bytes());
        let mut ledger = TransferLedger::open(&paths, database).unwrap();
        ledger.begin_batch(&[id]).unwrap();
        assert!(
            ledger.contains(id).unwrap(),
            "uploads must skip uncertain saves"
        );
        for preview in [true, false] {
            assert_eq!(count_local(&paths, database, &cancel, preview).unwrap(), 1);
        }
        ledger.finish_batch(&[id], [id]).unwrap();
        assert_eq!(count_local(&paths, database, &cancel, true).unwrap(), 0);
    }

    #[test]
    fn pending_discard_prevents_download_even_without_personas() {
        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        Download::check_home(&paths).unwrap();
        fs::create_dir_all(paths.discard_stage()).unwrap();
        assert!(!paths.has_personas());
        let error = Download::check_home(&paths).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        assert!(error.to_string().contains("persona archival is pending"));
    }

    #[test]
    fn preflight_accounts_for_both_copies_and_the_local_backup() {
        let db = 1_u64 << 31;
        let server = archive::required(db);
        let local = server + db + 1024;
        assert!(preflight(db, server - 1, 1024, local).is_err());
        assert!(preflight(db, server, 1024, local - 1).is_err());
        assert!(preflight(db, server, 1024, local).is_ok());
        assert!(preflight(u64::MAX, server, 1024, local).is_err());
    }

    #[test]
    fn cleanup_keeps_only_recent_partial_data_for_the_active_registration() {
        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        let id = Uuid::now_v7();
        let old: WorkerSettings = serde_json::from_value(serde_json::json!({"schemaVersion":1,
            "upstream":{"registrationId":id,"token":"a".repeat(64),"host":"localhost","port":1}}))
        .unwrap();
        WorkerSettings::replace(&paths, Some(&old)).unwrap();
        let dir = paths.root.join(format!("download-{id}"));
        platform::ensure_private_directory(&dir).unwrap();
        let part = dir.join(PART);
        let file = platform::open_private_file(&part, true).unwrap();
        let abandoned = platform::private_stage(&dir).unwrap().keep();
        Download::cleanup(&paths).unwrap();
        assert!(part.exists());
        assert!(!abandoned.exists());
        file.set_modified(std::time::SystemTime::now() - LIFETIME - Duration::from_secs(5))
            .unwrap();
        drop(file);
        Download::cleanup(&paths).unwrap();
        assert!(!dir.exists());
    }
}
