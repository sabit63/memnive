//! The journal is immutable. Until the commit marker is durable, an entry in
//! old/ is the authority for that target. Removing pending.json is the last
//! durable action before either decision's scratch files can be discarded.
use super::super::{
    DATABASE, DatabaseFile, storage_error, swap, sync_directory, try_database_lock, write_json,
};
use super::{DispatchError, DispatchResult, LINKS, disk, layout::present};
use crate::{
    platform::{self, PlatformPaths},
    worker::relay::config::{DATABASE_ID, RESTORE_EPOCH},
};
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Path, PathBuf},
};
use uuid::Uuid;

const PENDING: &str = "pending.json";
const COMMITTED: &str = "committed";

pub(super) enum Outcome<T> {
    RolledBack(DispatchError),
    Committed {
        storage: Option<T>,
        cleanup_error: Option<io::Error>,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Target {
    Database(DatabaseFile),
    Config,
    Policy,
    Personas,
    Queue,
    Linking,
    Links(DatabaseFile),
    Epoch,
    Identity,
    RemoteSave,
}

impl Target {
    const BASE: [Self; 15] = [
        Self::Database(DatabaseFile::Main),
        Self::Database(DatabaseFile::Wal),
        Self::Database(DatabaseFile::Shm),
        Self::Database(DatabaseFile::Journal),
        Self::Config,
        Self::Policy,
        Self::Personas,
        Self::Queue,
        Self::Linking,
        Self::Links(DatabaseFile::Main),
        Self::Links(DatabaseFile::Wal),
        Self::Links(DatabaseFile::Shm),
        Self::Links(DatabaseFile::Journal),
        Self::Epoch,
        Self::Identity,
    ];

    fn path(self, root: &Path) -> PathBuf {
        root.join(match self {
            Self::Database(file) => return file.path(&root.join(DATABASE)),
            Self::Links(file) => return file.path(&root.join(LINKS)),
            Self::Config => "config.json",
            Self::Policy => "capture/policy.json",
            Self::Personas => "personas",
            Self::Queue => "capture/persona",
            Self::Linking => "capture/persona-linking",
            Self::Epoch => RESTORE_EPOCH,
            Self::Identity => DATABASE_ID,
            Self::RemoteSave => super::REMOTE_SAVE,
        })
    }

    fn live(self, paths: &PlatformPaths) -> PathBuf {
        match self {
            Self::Database(file) => file.path(&paths.database),
            _ => self.path(&paths.root),
        }
    }

    fn exists(self, path: &Path) -> io::Result<bool> {
        let meta = match fs::symlink_metadata(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            result => result?,
        };
        if matches!(self, Self::Personas | Self::Queue | Self::Linking) {
            platform::validate_private_directory(path)?;
        } else if !meta.is_file() {
            return Err(invalid());
        }
        Ok(true)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    target: Target,
    existed: bool,
    install: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Journal {
    schema_version: u8,
    transaction_id: Uuid,
    backup_id: Uuid,
    pub(super) pre_restore_backup_id: Option<Uuid>,
    #[serde(default)]
    pub(super) retire_incomplete: bool,
    targets: Vec<Entry>,
    restore_epoch: Uuid,
    database_id: Option<Uuid>,
}

fn invalid() -> io::Error {
    io::Error::other("Inconsistent bundle replacement journal")
}

fn rename(source: &Path, destination: &Path) -> io::Result<()> {
    if present(destination)? {
        return Err(invalid());
    }
    fs::rename(source, destination)?;
    checkpoint()?;
    sync_directory(destination.parent().expect("target parent"))?;
    sync_directory(source.parent().expect("source parent"))
}

// SDK validation may have checkpointed databases or created sidecars.
fn sync_tree(dir: &Path) -> io::Result<()> {
    platform::validate_private_directory(dir)?;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_dir() {
            sync_tree(&entry.path())?;
        } else if kind.is_file() {
            fs::OpenOptions::new()
                .write(true)
                .open(entry.path())?
                .sync_all()?;
        } else {
            return Err(invalid());
        }
    }
    sync_directory(dir)
}

impl Journal {
    pub(super) fn prepare(
        paths: &PlatformPaths,
        backup_id: Uuid,
        pre_restore_backup_id: Option<Uuid>,
    ) -> io::Result<Self> {
        let dir = paths.bundle_replacement();
        let new = dir.join("new");
        let old = dir.join("old");
        platform::ensure_private_directory(&old)?;
        platform::ensure_private_directory(&old.join("capture"))?;
        let restore_epoch = Uuid::new_v4();
        write_json(&new.join(RESTORE_EPOCH), &restore_epoch)?;
        let database_id = present(&paths.root.join(DATABASE_ID))?.then(Uuid::new_v4);
        if let Some(id) = database_id {
            write_json(&new.join(DATABASE_ID), &id)?;
        }
        let mut targets = Vec::new();
        for target in Target::BASE {
            targets.push(Entry {
                target,
                existed: target.exists(&target.live(paths))?,
                install: target.exists(&target.path(&new))?,
            });
        }
        // A pending delivery belongs to the unavailable database. It can only
        // leave the live home with that database, never enter from a backup.
        let target = Target::RemoteSave;
        if target.exists(&target.live(paths))? {
            targets.push(Entry {
                target,
                existed: true,
                install: false,
            });
        }
        sync_tree(&new)?;
        sync_directory(&old)?;
        sync_directory(&dir)?;
        sync_directory(&paths.root)?;
        let journal = Self {
            schema_version: 2,
            transaction_id: Uuid::now_v7(),
            backup_id,
            pre_restore_backup_id,
            retire_incomplete: pre_restore_backup_id.is_none()
                && present(&paths.incomplete_journal())?,
            targets,
            restore_epoch,
            database_id,
        };
        journal.validate()?;
        Ok(journal)
    }

    fn validate(&self) -> io::Result<()> {
        // The optional final entry keeps existing v2 journals recoverable.
        let base = match self.targets.as_slice() {
            [
                base @ ..,
                Entry {
                    target: Target::RemoteSave,
                    existed: true,
                    install: false,
                },
            ] if self.pre_restore_backup_id.is_none() => base,
            targets => targets,
        };
        if self.schema_version != 2
            || (self.retire_incomplete && self.pre_restore_backup_id.is_some())
            || base.iter().map(|e| e.target).ne(Target::BASE)
            || self.targets.iter().any(|entry| match entry.target {
                Target::Database(DatabaseFile::Main)
                | Target::Config
                | Target::Policy
                | Target::Epoch => !entry.install,
                Target::Identity => {
                    entry.install != self.database_id.is_some() || entry.install != entry.existed
                }
                _ => false,
            })
        {
            return Err(invalid());
        }
        Ok(())
    }

    pub(super) fn archive(&self, paths: &PlatformPaths) -> PathBuf {
        paths
            .database
            .with_file_name(format!("aside-{}", self.transaction_id))
    }

    pub(super) fn install_and_recover<T>(
        &self,
        paths: &PlatformPaths,
        validate: impl FnOnce() -> DispatchResult<T>,
        report_install_error: impl FnOnce(&DispatchError),
    ) -> DispatchResult<Outcome<T>> {
        let storage = match self.install(paths, validate) {
            Ok(storage) => Some(storage),
            // A visible marker may have survived a failed directory sync.
            // Keep the journal intact unless the decision is durable.
            Err(error) if self.committed(paths).map_err(|e| disk(&e))? => {
                report_install_error(&error);
                sync_directory(&paths.bundle_replacement()).map_err(|e| DispatchError {
                    message: "The bundle restore may already have completed. Restart the Worker and check whether the restore completed. Do not repeat the restore unless it was rolled back.".into(),
                    reason: Some("RESTORE_PENDING"),
                    log_cause: Some(e.to_string().into_boxed_str()),
                    ..storage_error("Io")
                })?;
                None
            }
            Err(error) => {
                recover_locked(paths).map_err(|e| disk(&e))?;
                return Ok(Outcome::RolledBack(error));
            }
        };
        Ok(Outcome::Committed {
            storage,
            cleanup_error: recover_locked(paths).err(),
        })
    }

    fn install<T>(
        &self,
        paths: &PlatformPaths,
        validate: impl FnOnce() -> DispatchResult<T>,
    ) -> DispatchResult<T> {
        let lock = try_database_lock(paths)?;
        for entry in &self.targets {
            if entry
                .target
                .exists(&entry.target.live(paths))
                .map_err(|e| disk(&e))?
                != entry.existed
            {
                return Err(super::conflict(
                    "Replacement targets changed before installation",
                ));
            }
        }
        let dir = paths.bundle_replacement();
        let new = dir.join("new");
        let old = dir.join("old");
        write_json(&dir.join(PENDING), self)
            .and_then(|()| checkpoint())
            .map_err(|e| disk(&e))?;
        for entry in &self.targets {
            if entry.existed {
                rename(&entry.target.live(paths), &entry.target.path(&old))
                    .map_err(|e| disk(&e))?;
            }
        }
        let publish = |identities| -> io::Result<()> {
            for entry in &self.targets {
                let identity = matches!(entry.target, Target::Epoch | Target::Identity);
                if entry.install && identity == identities {
                    rename(&entry.target.path(&new), &entry.target.live(paths))?;
                }
            }
            Ok(())
        };
        publish(false).map_err(|e| disk(&e))?;
        // Core takes its own lock. Keep the validated Storage alive through commit.
        drop(lock);
        let storage = validate()?;
        checkpoint().map_err(|e| disk(&e))?;
        publish(true).map_err(|e| disk(&e))?;
        write_json(&dir.join(COMMITTED), &self.transaction_id)
            .and_then(|()| {
                #[cfg(test)]
                tests::arm_commit_interrupt();
                checkpoint()
            })
            .map_err(|e| DispatchError {
                log_cause: Some(e.to_string().into_boxed_str()),
                ..disk(&e)
            })?;
        Ok(storage)
    }

    fn rollback(&self, paths: &PlatformPaths) -> io::Result<()> {
        let _db = try_database_lock(paths).map_err(|e| io::Error::other(e.message.into_owned()))?;
        let dir = paths.bundle_replacement();
        let old = dir.join("old");
        let new = dir.join("new");
        for parent in [&old, &old.join("capture"), &new, &new.join("capture")] {
            platform::validate_private_directory(parent)?;
        }
        for entry in self.targets.iter().rev() {
            let target = entry.target;
            let saved = target.path(&old);
            let live = target.live(paths);
            let has_live = target.exists(&live)?;
            if entry.existed && !target.exists(&saved)? {
                // Not yet moved, or already restored by a previous attempt.
                if !has_live {
                    return Err(invalid());
                }
                continue;
            }
            if has_live {
                // Install or a Hook can recreate live before publication. Both
                // copies are disposable, but never overwrite either during rollback.
                let slot = target.path(&new);
                if target.exists(&slot)? {
                    rename(&slot, &dir.join(format!("rejected-{}", Uuid::new_v4())))?;
                }
                rename(&live, &slot)?;
            }
            if entry.existed {
                rename(&saved, &live)?;
            }
        }
        platform::capture_since::rollback_starts(paths, &dir)?;
        // An earlier recovery may have died inside rename, before its syncs.
        for path in [
            &paths.root,
            &paths.root.join("data"),
            &paths.root.join("capture"),
            &old,
            &old.join("capture"),
        ] {
            sync_directory(path)?;
        }
        Ok(())
    }

    fn committed(&self, paths: &PlatformPaths) -> io::Result<bool> {
        let marker = paths.bundle_replacement().join(COMMITTED);
        if !present(&marker)? {
            return Ok(false);
        }
        let id: Uuid = serde_json::from_reader(platform::read_private_file(&marker)?)?;
        if id != self.transaction_id {
            return Err(invalid());
        }
        Ok(true)
    }

    fn finish(&self, paths: &PlatformPaths) -> io::Result<()> {
        let dir = paths.bundle_replacement();
        if !self.committed(paths)? {
            return self.rollback(paths);
        }
        let identity = |name: &str| -> io::Result<Uuid> {
            Ok(serde_json::from_reader(platform::read_private_file(
                &paths.root.join(name),
            )?)?)
        };
        if identity(RESTORE_EPOCH)? != self.restore_epoch
            || matches!(self.database_id, Some(id) if identity(DATABASE_ID)? != id)
        {
            return Err(invalid());
        }
        sync_directory(&dir)?;
        if self.pre_restore_backup_id.is_none() {
            // No verified snapshot of the old generation exists. Preserve its
            // entire tree, including journals, without opening any of its files.
            let old = dir.join("old");
            let archive = self.archive(paths);
            if present(&old)? {
                platform::validate_private_directory(&old)?;
                rename(&old, &archive)?;
            }
            platform::validate_private_directory(&archive)?;
            sync_directory(&paths.root.join("data"))?;
            sync_directory(&dir)?;

            // Only the archived generation can own this decision. Keep pending.json
            // until the removal is durable, even on replay after an interrupted sync.
            if self.retire_incomplete {
                let incomplete = paths.incomplete_journal();
                let parent = incomplete.parent().expect("journal parent");
                platform::validate_private_directory(parent)?;
                if present(&incomplete)? {
                    fs::remove_file(&incomplete)?;
                }
                sync_directory(parent)?;
            }
        }
        Ok(())
    }
}

pub(in crate::worker::dispatcher::backups) fn recover_replacement(
    paths: &PlatformPaths,
) -> io::Result<()> {
    if !present(&paths.bundle_replacement())? {
        return Ok(());
    }
    let _lock = swap::lock(paths)?;
    recover_locked(paths)
}

pub(super) fn recover_locked(paths: &PlatformPaths) -> io::Result<()> {
    let dir = paths.bundle_replacement();
    if !present(&dir)? {
        return Ok(());
    }
    platform::validate_private_directory(&dir)?;
    let pending = dir.join(PENDING);
    if present(&pending)? {
        platform::validate_private_directory(&paths.root.join("data"))?;
        platform::validate_private_directory(&paths.root.join("capture"))?;
        let journal: Journal = serde_json::from_reader(platform::read_private_file(&pending)?)?;
        journal.validate()?;
        journal.finish(paths)?;
        fs::remove_file(pending)?;
        checkpoint()?;
    }
    sync_directory(&dir)?;
    fs::remove_dir_all(&dir)?;
    checkpoint()?;
    sync_directory(&paths.root)
}

#[inline]
fn checkpoint() -> io::Result<()> {
    #[cfg(test)]
    tests::interrupt()?;
    Ok(())
}

#[cfg(test)]
pub(super) use tests::interrupt_after_commit;

#[cfg(test)]
mod tests;
