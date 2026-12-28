//! A pending directory is the durable decision to retire the entire persona
//! generation. Only create it after verification and completion of work forgetting.
use super::{
    CoreDispatcher, DispatchResult, Storage, backup_io, backup_with_permissions,
    bundle::BundleOperation, conflict, reason, storage_error, swap, sync_directory,
};
use crate::{
    capture::Store,
    platform::{self, PlatformPaths, config, present},
};
use serde_json::{Value, json};
use std::{
    fs, io,
    path::{Path, PathBuf},
};
use uuid::Uuid;

const ENTRIES: [&str; 7] = [
    "personas",
    "capture/persona",
    "capture/persona-linking",
    "capture/persona-links.v1.sqlite",
    "capture/persona-links.v1.sqlite-wal",
    "capture/persona-links.v1.sqlite-shm",
    "capture/persona-links.v1.sqlite-journal",
];

// Rename the entry itself, including dangling links, without following it.
fn entry_present(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

pub(in crate::worker) fn recover_discard(paths: &PlatformPaths) -> io::Result<()> {
    if present(&paths.incomplete_journal())? {
        if entry_present(&paths.discard_stage())? {
            return Err(io::Error::other("Conflicting persona recovery journals"));
        }
        // Leave the journal in place for admin.persona.recover to retry with
        // the live Core. Storage diagnostics must remain available meanwhile.
        if let Err(error) = super::super::persona::resume_incomplete(paths) {
            let _ = crate::worker_logs::append(
                &paths.root.join("logs"),
                "warning",
                "PERSONA_ARCHIVAL_PENDING",
                &format!(
                    "Incomplete persona archival could not finish: {error}. Run memnive persona recover to retry."
                ),
                None,
            );
        }
        return Ok(());
    }
    if entry_present(&paths.discard_stage())? {
        let destination = archive(paths)?;
        let _ = crate::worker_logs::append(
            &paths.root.join("logs"),
            "info",
            "PERSONA_ARCHIVAL_COMPLETED",
            &format!("Persona archival completed at {}", destination.display()),
            None,
        );
    }
    Ok(())
}

fn archive(paths: &PlatformPaths) -> io::Result<PathBuf> {
    let store = Store::local(paths)?;
    let _queue = store.lock()?;
    archive_locked(paths)
}

fn archive_locked(paths: &PlatformPaths) -> io::Result<PathBuf> {
    let stage = paths.discard_stage();
    let root = stage.parent().expect("archive parent");
    platform::ensure_private_directory(root)?;
    let mut settings = swap::configuration(paths)?;
    // Invalidate outstanding confirmations even when there was no binding
    // or persona permission at the time of discard.
    settings.persona_id = None;
    settings.persona_directories.clear();
    settings.persona_learning.clear();
    settings.persona_embedding.clear();
    settings.revision = settings
        .revision
        .checked_add(1)
        .filter(|revision| *revision <= config::MAX_REVISION)
        .ok_or_else(|| io::Error::other("Configuration revision is exhausted"))?;
    let prepared = config::prepare_save(&paths.root.join("config.json"), &settings)
        .map_err(|_| io::Error::other("Cannot clear persona settings."))?;
    // Even an empty discard gets its own destination, never a prior archive.
    platform::ensure_private_directory(&stage)?;
    sync_directory(root)?;
    sync_directory(&paths.root)?;
    prepared
        .commit()
        .map_err(|_| io::Error::other("Cannot clear persona settings."))?;
    sync_directory(&paths.root)?;
    let capture = stage.join("capture");
    platform::ensure_private_directory(&capture)?;
    for name in ENTRIES {
        let from = paths.root.join(name);
        if entry_present(&from)? {
            let mut to = stage.join(name);
            // Work capture can recreate a moved index before recovery.
            if entry_present(&to)? {
                to.add_extension(Uuid::now_v7().to_string());
            }
            fs::rename(from, to)?;
        }
    }
    for dir in [&capture, &stage, &paths.root.join("capture"), &paths.root] {
        sync_directory(dir)?;
    }
    let destination = root.join(Uuid::now_v7().to_string());
    fs::rename(&stage, &destination)?;
    sync_directory(root)?;
    Ok(destination)
}

impl CoreDispatcher<'_> {
    fn check_discard_confirmation(&self, input: &Value) -> DispatchResult<()> {
        let matches = match (
            input["confirmedPersonaIds"].as_array(),
            self.paths.persona_ids(),
        ) {
            (Some(confirmed), Ok(current)) => {
                let mut confirmed: Vec<_> = confirmed
                    .iter()
                    .map(|id| id.as_str().expect("validated persona ID"))
                    .collect();
                confirmed.sort_unstable();
                confirmed == current
            }
            (None, Err(_)) => true,
            _ => false,
        };
        if !matches {
            return Err(reason(
                conflict("Personas changed during review"),
                "CONFIRMATION_REQUIRED",
            ));
        }
        let revision = self.config()?.revision;
        if revision >= config::MAX_REVISION {
            return Err(conflict("Configuration revision is exhausted"));
        }
        if super::super::integer::<i64>(&input["expectedConfigRevision"])? != Some(revision) {
            return Err(conflict("Configuration changed during review"));
        }
        Ok(())
    }

    fn pre_discard_locked(
        &mut self,
        input: &Value,
        root: &Path,
        store: &Store,
    ) -> DispatchResult<Option<Uuid>> {
        self.check_discard_confirmation(input)?;
        if !matches!(self.storage, Storage::Available { .. }) {
            return Ok(None);
        }
        // A pending archive may already contain part of this generation.
        if !present(&self.paths.discard_stage()).map_err(|e| backup_io(&e))?
            && let Some(id) = self.pre_restore_for_archive(root, store)?
        {
            return Ok(Some(id));
        }
        let backup =
            backup_with_permissions(self.core()?, self.paths, &self.cancel, &self.config()?)?;
        Ok(Some(backup.backup_id))
    }

    pub(in crate::worker::dispatcher) fn discard_and_restore(
        &mut self,
        input: &Value,
    ) -> DispatchResult {
        let dry = input["dryRun"] == true;
        if !dry && self.has_active_learning() {
            return Err(conflict(
                "Persona learning is active. Retry the restore after it finishes.",
            ));
        }
        if !dry && input["confirmedBackupId"] != input["backupId"] {
            return Err(reason(
                conflict("Backup confirmation differs"),
                "CONFIRMATION_REQUIRED",
            ));
        }
        match self.storage {
            Storage::Unavailable { kind }
                if !matches!(
                    kind,
                    "Corrupt" | "NotCoreDatabase" | "SchemaMismatch" | "StaleWal"
                ) =>
            {
                return Err(storage_error(kind));
            }
            Storage::RestorePending
                if super::read_pending(self.paths)?
                    .is_some_and(|p| matches!(p.phase, super::Phase::Abandoning)) =>
            {
                return Err(reason(
                    conflict("Finish abandoning the pending restore first"),
                    "RESTORE_PENDING",
                ));
            }
            _ => {}
        }
        // Never trust a previous CLI preview. Check the actual backup again
        // before touching bindings, queue files or persona databases.
        let root = self.paths.root.join("backups");
        let inventory = super::inventory(&root, super::backup_id(input)?)?;
        if serde_json::from_slice::<Value>(&inventory)?
            .get("schemaVersion")
            .is_some()
        {
            let mut error = super::invalid("Persona discard requires a legacy database backup");
            error.values = Some(Box::new(json!({"kind":"DatabaseBackupRequired"})));
            return Err(error);
        }
        let mut plan = self.restore_backup(
            &json!({"backupId":input["backupId"],"dryRun":true}),
            super::V1Source::Local,
        )?;
        if dry {
            let revision = self.config()?.revision;
            let ids = self.paths.persona_ids();
            plan["configRevision"] = json!(revision);
            plan["discardPersonas"] = json!(ids.ok());
            plan["archivePath"] = json!(
                self.paths
                    .root
                    .join("discarded-personas/<uuid>")
                    .display()
                    .to_string()
            );
            return Ok(plan);
        }
        self.check_discard_confirmation(input)?;
        let client = self.client.clone();
        let _admission = client
            .as_ref()
            .map(crate::worker::WorkerClient::pause_for_restore);
        if matches!(self.storage, Storage::Available { .. }) {
            self.retry_pending_delivery().map_err(|e| backup_io(&e))?;
            self.finish_work_for_discard()?;
        }
        self.cancel.check()?;
        self.reset_learning();
        self.jobs.pause();
        // Keep Hook admission closed from the snapshot through the last rename.
        let destination = self.with_bundle_lock(BundleOperation::Discard, |d, store| {
            let previous = d.pre_discard_locked(input, &root, store)?;
            d.cancel.check()?;
            let path = archive_locked(d.paths).map_err(|e| backup_io(&e))?;
            Ok((path.display().to_string(), previous))
        });
        self.resume_core();
        let (path, previous) = destination?;
        let mut result = self
            .restore(input, super::V1Source::Archived(previous))
            .map_err(|mut error| {
                error.message =
                    format!("Restore failed. Personas have already been archived at {path}.")
                        .into();
                error.values = Some(Box::new(json!({"archivePath":path})));
                error
            })?;
        result["archivePath"] = json!(path);
        Ok(result)
    }
}

#[test]
fn whole_persona_discard_ignores_incomplete_archive_namespace() {
    let home = tempfile::tempdir().unwrap();
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    crate::keys::MemoryKeyStore::for_home(&paths.home)
        .unwrap()
        .ensure_base_keys()
        .unwrap();
    let root = paths.root.join("discarded-personas");
    let nested = root.join("incomplete").join(Uuid::now_v7().to_string());
    fs::create_dir_all(nested.join("personas/partial")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let archive = archive(&paths).unwrap();
    assert_eq!(archive.parent(), Some(root.as_path()));
    assert!(super::parse_id(archive.file_name().unwrap().to_str().unwrap()).is_some());
    assert!(nested.join("personas/partial").is_dir());
    let second = self::archive(&paths).unwrap();
    assert_ne!(second, archive);
    assert!(second.is_dir());
    let mut settings = swap::configuration(&paths).unwrap();
    settings.revision = config::MAX_REVISION;
    config::save(&paths.root.join("config.json"), &settings).unwrap();
    assert!(
        self::archive(&paths)
            .unwrap_err()
            .to_string()
            .contains("exhausted")
    );
    assert!(!paths.discard_stage().exists());
}

#[cfg(unix)]
#[test]
fn persona_discard_recovery_archives_dangling_links_and_logs_destination() {
    let home = tempfile::tempdir().unwrap();
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    crate::keys::MemoryKeyStore::for_home(&paths.home)
        .unwrap()
        .ensure_base_keys()
        .unwrap();
    let stage = paths.discard_stage();
    let root = stage.parent().unwrap();
    platform::ensure_private_directory(root).unwrap();
    platform::ensure_private_directory(&stage).unwrap();
    std::os::unix::fs::symlink("missing", paths.root.join("personas")).unwrap();
    recover_discard(&paths).unwrap();
    let destination = fs::read_dir(root).unwrap().next().unwrap().unwrap().path();
    assert_ne!(destination, stage);
    assert_eq!(
        fs::read_link(destination.join("personas")).unwrap(),
        Path::new("missing")
    );
    let logs = crate::worker_logs::read(&paths.root.join("logs"), &json!({})).unwrap();
    assert!(logs["items"].as_array().unwrap().iter().any(|entry| {
        entry["code"] == "PERSONA_ARCHIVAL_COMPLETED"
            && entry["message"]
                .as_str()
                .unwrap()
                .contains(destination.to_str().unwrap())
    }));
}

#[test]
fn persona_discard_rechecks_ids_and_revision_under_bundle_lock() {
    let home = tempfile::tempdir().unwrap();
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    crate::keys::MemoryKeyStore::for_home(&paths.home)
        .unwrap()
        .ensure_base_keys()
        .unwrap();
    let mut d = CoreDispatcher::new(&paths, Storage::open(&paths));
    let input =
        json!({"confirmedPersonaIds":[], "expectedConfigRevision": d.config().unwrap().revision});
    d.check_discard_confirmation(&input).unwrap();
    let dir = paths.root.join("personas/new");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("persona.db"), []).unwrap();
    let check = |d: &mut CoreDispatcher<'_>| {
        d.with_bundle_lock(BundleOperation::Discard, |d, store| {
            d.pre_discard_locked(&input, &paths.root.join("backups"), store)
        })
        .unwrap_err()
    };
    assert_eq!(check(&mut d).reason, Some("CONFIRMATION_REQUIRED"));
    fs::remove_file(dir.join("persona.db")).unwrap();
    config::select_persona(&paths, None);
    assert!(check(&mut d).message.contains("Configuration changed"));
    assert!(!paths.discard_stage().exists());
}
