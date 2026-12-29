//! Save the original files by rename. Recovery needs no second database copy,
//! even when publication failed because the volume filled up.
use super::{
    Committed, DATABASE, DatabaseFile, backup_with_permissions, sync_directory, try_database_lock,
    write_json,
};
use crate::{
    WorkerSettings,
    capture::Store,
    platform::{self, PlatformPaths, config},
    worker::{dispatcher::capture_queue, relay::config::DATABASE_ID},
};
use memnive_core::{Cancel, Core};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeSet,
    fs, io,
    path::{Path, PathBuf},
};
use uuid::Uuid;

pub(super) const PERMISSIONS: &str = "scope-permissions.v1.json";
pub(super) use platform::V1_REPLACEMENT as ASIDE;
const JOURNAL: &str = "pending.json";

pub(super) fn configuration(paths: &PlatformPaths) -> io::Result<config::Config> {
    config::read_optional(&paths.root.join("config.json"))
        .map(Option::unwrap_or_default)
        .map_err(|_| io::Error::other("Cannot read local configuration."))
}

pub(super) fn permissions(database: &Path, digest: &str) -> io::Result<Option<Value>> {
    let path = database.with_file_name(PERMISSIONS);
    let file = match platform::read_private_file(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        other => other?,
    };
    let mut value: Value = serde_json::from_reader(file)?;
    if value["sha256"] != digest || !value["scopePermissions"].is_object() {
        return Err(io::Error::other(
            "Backup permissions do not match the database.",
        ));
    }
    Ok(Some(value["scopePermissions"].take()))
}

#[derive(Serialize, Deserialize)]
struct Journal {
    registration: Option<Uuid>,
    database: Option<Uuid>,
    // Damaged-database restores commit by removing restore-pending.json
    // while the replacement lock and all six rollback entries are still held.
    #[serde(default)]
    pending_restore: bool,
    existed: [bool; 6],
}

fn targets(paths: &PlatformPaths) -> [PathBuf; 6] {
    let [main, wal, shm, journal] = DatabaseFile::ALL.map(|f| f.path(&paths.database));
    [
        main,
        wal,
        shm,
        journal,
        paths.root.join("config.json"),
        paths.root.join("capture/policy.json"),
    ]
}

fn sync(paths: &PlatformPaths) -> io::Result<()> {
    for dir in [
        &paths.root,
        &paths.root.join("data"),
        &paths.root.join("capture"),
    ] {
        sync_directory(dir)?;
    }
    Ok(())
}

pub(super) fn lock(paths: &PlatformPaths) -> io::Result<super::RestoreLock> {
    let file = platform::open_lock_file(&paths.root.join("replacement.lock"))?;
    file.try_lock().map_err(io::Error::from)?;
    Ok(super::RestoreLock(file))
}

pub(super) fn recover_replacement(paths: &PlatformPaths) -> io::Result<()> {
    if !paths.root.join(ASIDE).try_exists()? {
        return Ok(());
    }
    let _lock = lock(paths)?;
    recover(paths)
}

fn recover(paths: &PlatformPaths) -> io::Result<()> {
    let aside = paths.root.join(ASIDE);
    if !aside.try_exists()? {
        return Ok(());
    }
    platform::validate_private_directory(&aside)?;
    let path = aside.join(JOURNAL);
    if path.try_exists()? {
        let journal: Journal = serde_json::from_reader(platform::read_private_file(&path)?)?;
        let identity = paths.root.join(DATABASE_ID);
        let committed = if let Some(database) = journal.database {
            identity.try_exists()?
                && serde_json::from_reader::<_, Uuid>(platform::read_private_file(&identity)?)?
                    == database
        } else if let Some(id) = journal.registration {
            let settings = WorkerSettings::read(paths)?
                .ok_or_else(|| io::Error::other("Missing registration during recovery."))?;
            if settings.registration() != Some(id.to_string().as_str()) {
                return Err(io::Error::other("Registration changed during recovery."));
            }
            !settings.is_client()
        } else if journal.pending_restore {
            !platform::present(&super::pending_path(paths))?
        } else {
            false
        };
        if !committed {
            for (i, target) in targets(paths).iter().enumerate() {
                let original = aside.join(i.to_string());
                if original.try_exists()? {
                    fs::rename(original, target)?;
                } else if !journal.existed[i] && target.try_exists()? {
                    fs::remove_file(target)?;
                }
            }
            platform::capture_since::rollback_starts(paths, &aside)?;
            if journal.database.is_some() && aside.join(DATABASE_ID).try_exists()? {
                fs::rename(aside.join(DATABASE_ID), identity)?;
            }
        }
        sync(paths)?;
        fs::remove_file(path)?;
    }
    sync_directory(&aside)?;
    fs::remove_dir_all(aside)?;
    sync_directory(&paths.root)
}

pub(super) fn permission_changes(
    paths: &PlatformPaths,
    permissions: Value,
    scopes: &[memnive_core::Scope],
) -> io::Result<Value> {
    let config = configuration(paths)?;
    let mut replacement = replacement_config(paths, &config, permissions)?;
    replacement.retain_work_permissions(scopes);
    let current = &config.scope_permissions;
    let restored = &replacement.scope_permissions;
    let added = restored
        .keys()
        .filter(|id| !current.contains_key(*id))
        .count();
    let removed = current
        .keys()
        .filter(|id| !restored.contains_key(*id))
        .count();
    // Capture epochs identify recording sessions, not permission changes.
    let policy = |p: &config::ScopePermission| config::ScopePermission {
        capture_epoch: None,
        ..*p
    };
    let changed = restored
        .iter()
        .filter(|(id, permission)| {
            current
                .get(*id)
                .is_some_and(|previous| policy(previous) != policy(permission))
        })
        .count();
    Ok(serde_json::json!({"added":added,"changed":changed,"removed":removed}))
}

fn replacement_config(
    paths: &PlatformPaths,
    config: &config::Config,
    permissions: Value,
) -> io::Result<config::Config> {
    let mut value = config.value();
    value["scopePermissions"] = permissions;
    value["revision"] = (config.revision + 1).into();
    config::parse(&paths.root.join("config.json"), &value)
        .map_err(|_| io::Error::other("Invalid replacement configuration."))
}

pub(in crate::worker) struct Replacement {
    staged: tempfile::TempDir,
    policy: crate::capture::Policy,
}

#[derive(Clone, Copy)]
pub(in crate::worker) enum ReplacementSource<'a> {
    V1(&'a BTreeSet<Uuid>),
    Snapshot,
}

pub(super) fn remove_recorded_persona_scopes(
    core: &Core,
    recorded: &BTreeSet<Uuid>,
    cancel: &Cancel,
) -> io::Result<()> {
    if recorded.is_empty() {
        return Ok(());
    }
    for scope in core.list_scopes(cancel).map_err(io::Error::other)? {
        // A reserved name alone may belong to a legacy work Scope.
        if !crate::scope_host::is_work_scope(&scope.name)
            && recorded.contains(&Uuid::from_bytes(*scope.id.as_bytes()))
        {
            core.delete_scope(scope.id, cancel)
                .map_err(io::Error::other)?;
            #[cfg(test)]
            if super::CANCEL_CLEANUP.take() {
                return Err(io::Error::other("Cancelled staged persona cleanup"));
            }
        }
    }
    Ok(())
}

// Standalone Workers keep the epoch only in the signed policy.
pub(super) fn restored_policy(
    core: &Core,
    config: &mut config::Config,
    server: bool,
) -> io::Result<crate::capture::Policy> {
    for permission in config.scope_permissions.values_mut().filter(|p| p.is_log()) {
        permission.capture_epoch.get_or_insert_with(Uuid::now_v7);
    }
    let policy = capture_queue::build_policy(core, config, &[])?;
    if !server {
        for permission in config.scope_permissions.values_mut() {
            permission.capture_epoch = None;
        }
    }
    Ok(policy)
}

impl Replacement {
    pub(in crate::worker) fn staged_database(&self) -> PathBuf {
        self.staged.path().join(DATABASE)
    }

    pub(in crate::worker) fn prepare(
        paths: &PlatformPaths,
        stage_root: &Path,
        source: &Path,
        permissions: Value,
        origin: ReplacementSource<'_>,
        server: bool,
    ) -> io::Result<Self> {
        let mut config = replacement_config(paths, &configuration(paths)?, permissions)?;
        let staged = platform::private_stage(stage_root)?;
        let db = staged.path().join(DATABASE);
        Core::restore(&db, source).map_err(io::Error::other)?;
        let core = Core::open(&db).map_err(io::Error::other)?;
        let cancel = Cancel::new();
        match origin {
            ReplacementSource::V1(recorded) => {
                remove_recorded_persona_scopes(&core, recorded, &cancel)?;
            }
            ReplacementSource::Snapshot => {
                crate::worker::relay::snapshot::archive::remove_persona_scopes(&core, &cancel)?;
            }
        }
        config.retain_work_permissions(&core.list_scopes(&cancel).map_err(io::Error::other)?);
        let policy = restored_policy(&core, &mut config, server)?;
        Store::for_home(&paths.home)?.sign_policy(&staged.path().join("policy.json"), &policy)?;
        write_json(&staged.path().join("config.json"), &config.value())?;
        drop(core);
        Ok(Self { staged, policy })
    }

    pub(in crate::worker) fn backup_local(
        paths: &PlatformPaths,
        cancel: &Cancel,
    ) -> io::Result<Option<Uuid>> {
        if super::pending_path(paths).try_exists()? {
            return Err(io::Error::other(
                "Finish the pending restore before downloading.",
            ));
        }
        if !paths.database.try_exists()? {
            return Ok(None);
        }
        let config = configuration(paths)?;
        let core = Core::open(&paths.database).map_err(io::Error::other)?;
        let backup = backup_with_permissions(&core, paths, cancel, &config)
            .map_err(|e| io::Error::other(e.message.into_owned()))?;
        sync_directory(&paths.root)?;
        Ok(Some(backup.backup_id))
    }

    pub(in crate::worker) fn install<T>(
        self,
        paths: &PlatformPaths,
        registration: Option<Uuid>,
        commit: impl FnOnce() -> io::Result<T>,
    ) -> io::Result<T> {
        self.install_with_identity(paths, registration, None, commit)
    }

    pub(super) fn install_with_identity<T>(
        self,
        paths: &PlatformPaths,
        registration: Option<Uuid>,
        database: Option<Uuid>,
        commit: impl FnOnce() -> io::Result<T>,
    ) -> io::Result<T> {
        let committed = self.install_transaction(paths, registration, database, || {
            commit().map(Committed::new)
        })?;
        match committed.cleanup_error {
            Some(error) => Err(error),
            None => Ok(committed.value),
        }
    }

    pub(super) fn install_transaction<T>(
        self,
        paths: &PlatformPaths,
        registration: Option<Uuid>,
        database: Option<Uuid>,
        commit: impl FnOnce() -> io::Result<Committed<T>>,
    ) -> io::Result<Committed<T>> {
        let _lock = lock(paths)?;
        platform::ensure_private_directory(&paths.root.join("data"))?;
        platform::ensure_private_directory(&paths.root.join("capture"))?;
        let db_lock =
            try_database_lock(paths).map_err(|e| io::Error::other(e.message.into_owned()))?;
        let aside = paths.root.join(ASIDE);
        if aside.try_exists()? || paths.bundle_replacement().try_exists()? {
            return Err(io::Error::other("Database recovery pending."));
        }
        let files = targets(paths);
        let mut journal = Journal {
            registration,
            database,
            pending_restore: registration.is_none()
                && database.is_none()
                && platform::present(&super::pending_path(paths))?,
            existed: [false; 6],
        };
        for (i, file) in files.iter().enumerate() {
            if i < DatabaseFile::ALL.len() {
                // Core files inherit the parent ACL on Windows.
                match fs::symlink_metadata(file) {
                    Ok(meta) if meta.is_file() => journal.existed[i] = true,
                    Ok(_) => return Err(io::Error::other("Expected a regular database file.")),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e),
                }
            } else {
                journal.existed[i] = file.try_exists()?;
                if journal.existed[i] {
                    platform::read_private_file(file)?;
                }
            }
        }
        platform::ensure_private_directory(&aside)?;
        let result = (|| {
            write_json(&aside.join(JOURNAL), &journal)?;
            sync_directory(&paths.root)?;
            // Record starts before exposing the policy. Rollback uses the
            // journal's additions even after a process interruption.
            self.policy
                .record_starts_with_undo(paths, None, Some(&aside))?;
            // A prospective identity must never be observable before the new DB opens.
            if database.is_some() {
                fs::rename(paths.root.join(DATABASE_ID), aside.join(DATABASE_ID))?;
                sync_directory(&aside)?;
                sync_directory(&paths.root)?;
            }
            for (i, file) in files.iter().enumerate() {
                if journal.existed[i] {
                    fs::rename(file, aside.join(i.to_string()))?;
                }
            }
            sync_directory(&aside)?;
            sync(paths)?;
            let db = self.staged_database();
            let staged = DatabaseFile::ALL.map(|kind| kind.path(&db));
            for (i, target) in files.iter().enumerate() {
                let source = if i < 4 {
                    staged[i].clone()
                } else {
                    self.staged
                        .path()
                        .join(target.file_name().expect("replacement file"))
                };
                if i == 0 || i >= 4 || source.try_exists()? {
                    fs::rename(source, target)?;
                }
            }
            sync(paths)?;
            if database.is_some() {
                drop(db_lock);
            }
            let committed = commit()?;
            if let Some(id) = database {
                write_json(&paths.root.join(DATABASE_ID), &id)?;
            }
            // Only a standalone restore with no outer decision commits here.
            if registration.is_none() && database.is_none() && !journal.pending_restore {
                return committed.unlink(&aside.join(JOURNAL));
            }
            Ok(committed)
        })();
        match result {
            Ok(mut committed) => {
                // Recovery re-syncs the decision before retiring rollback files.
                let cleanup = recover(paths).err();
                committed.cleanup_error = cleanup.or(committed.cleanup_error);
                Ok(committed)
            }
            Err(error) => {
                recover(paths)?;
                Err(error)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn handover_recovers_each_rename_and_identity_publication() {
        interruption(true);
    }

    #[test]
    fn interrupted_replacement_recovers_each_rename_and_commit() {
        interruption(false);
    }

    #[test]
    fn backup_v1_recovery_keeps_committed_generation_after_pending_marker_removal() {
        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        platform::ensure_private_directory(&paths.root).unwrap();
        for dir in ["data", "capture", ASIDE] {
            platform::ensure_private_directory(&paths.root.join(dir)).unwrap();
        }
        let aside = paths.root.join(ASIDE);
        let journal = Journal {
            registration: None,
            database: None,
            pending_restore: true,
            existed: [true; 6],
        };
        write_json(&super::super::pending_path(&paths), &Uuid::new_v4()).unwrap();
        write_json(&aside.join(JOURNAL), &journal).unwrap();
        for (i, file) in targets(&paths).iter().enumerate() {
            fs::write(aside.join(i.to_string()), b"old").unwrap();
            fs::write(file, b"new").unwrap();
        }
        super::super::clear_pending(&paths).unwrap();
        // Simulate a crash before the swap journal can be retired.
        assert!(aside.join(JOURNAL).is_file());
        for _ in 0..2 {
            recover_replacement(&paths).unwrap();
            assert!(!aside.exists());
            for file in targets(&paths) {
                assert_eq!(fs::read(file).unwrap(), b"new");
            }
        }
    }

    fn interruption(server: bool) {
        for step in 0..=13 {
            let home = tempfile::tempdir().unwrap();
            let paths = PlatformPaths::for_home(home.path()).unwrap();
            platform::ensure_private_directory(&paths.root).unwrap();
            for dir in ["data", "capture", ASIDE] {
                platform::ensure_private_directory(&paths.root.join(dir)).unwrap();
            }
            let id = Uuid::now_v7();
            let committed = step == 13;
            let settings:WorkerSettings=serde_json::from_value(serde_json::json!({"schemaVersion":1,"offline":committed,
                "upstream":{"registrationId":id,"token":"a".repeat(64),"host":"localhost","port":1}})).unwrap();
            let old = Uuid::new_v4();
            let next = Uuid::new_v4();
            let identity = paths.root.join(DATABASE_ID);
            if server {
                write_json(&identity, &old).unwrap();
            } else {
                WorkerSettings::replace(&paths, Some(&settings)).unwrap();
            }
            let aside = paths.root.join(ASIDE);
            let files = targets(&paths);
            let journal = Journal {
                registration: (!server).then_some(id),
                database: server.then_some(next),
                pending_restore: false,
                existed: [true, true, false, false, true, true],
            };
            write_json(&aside.join(JOURNAL), &journal).unwrap();
            if server {
                fs::rename(&identity, aside.join(DATABASE_ID)).unwrap();
                if committed {
                    write_json(&identity, &next).unwrap();
                }
            }
            for (i, file) in files.iter().enumerate() {
                if journal.existed[i] {
                    fs::write(file, b"old").unwrap();
                    if step > i {
                        fs::rename(file, aside.join(i.to_string())).unwrap();
                    }
                }
                if step > i + 6 {
                    fs::write(file, b"new").unwrap();
                }
            }
            for _ in 0..2 {
                recover_replacement(&paths).unwrap();
                if server {
                    let actual: Uuid =
                        serde_json::from_reader(platform::read_private_file(&identity).unwrap())
                            .unwrap();
                    assert_eq!(actual, if committed { next } else { old });
                }
                for (i, file) in files.iter().enumerate() {
                    if committed {
                        assert_eq!(fs::read(file).unwrap(), b"new");
                    } else if journal.existed[i] {
                        assert_eq!(fs::read(file).unwrap(), b"old");
                    } else {
                        assert!(!file.exists());
                    }
                }
            }
        }
    }
}
