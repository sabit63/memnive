use super::{
    CoreDispatcher, Replacement, Storage, backup_with_permissions, recover_replacement, swap,
    sync_directory,
};
use crate::worker::relay::{
    config,
    snapshot::{self, Incoming, archive},
};
use memnive_core::Cancel;
use memnive_protocol::relay::SnapshotReply as Reply;
use std::io;

impl CoreDispatcher<'_> {
    pub(in crate::worker) fn destination(&self, cancel: &Cancel) -> io::Result<Reply> {
        // Rechecked by replace_empty even if the home changed after server startup.
        if self.paths.has_personas() {
            return Ok(Reply::Occupied);
        }
        let core = self
            .core()
            .map_err(|_| io::Error::other("Database unavailable."))?;
        let config = swap::configuration(self.paths)?;
        if core
            .pending_scope_deletions(cancel)
            .map_err(io::Error::other)?
            != 0
            || config
                .scope_permissions
                .values()
                .any(|p| *p != Default::default())
        {
            return Ok(Reply::Occupied);
        }
        let scopes = core.list_scopes(cancel).map_err(io::Error::other)?;
        match scopes.as_slice() {
            [] => (),
            [scope]
                if scope.name == "global"
                    && scope.aliases.is_empty()
                    && scope.paths.is_empty()
                    && core
                        .export_memories(scope.id, 1, None, cancel)
                        .map_err(io::Error::other)?
                        .memories
                        .is_empty() => {}
            _ => return Ok(Reply::Occupied),
        }
        Ok(Reply::Destination {
            target: snapshot::target(self.paths)?.map(|id| crate::encoding::hex(id.as_bytes())),
            bytes: archive::size(self.paths)?,
            partial: None,
            available: archive::available(&self.paths.root)?,
        })
    }

    pub(in crate::worker) fn accept_database(
        &mut self,
        upload: Incoming,
        cancel: &Cancel,
    ) -> io::Result<Reply> {
        let client = self.client.clone();
        let _admission = client
            .as_ref()
            .map(super::super::WorkerClient::pause_for_restore);
        self.retry_pending_delivery()?;
        self.jobs.pause();
        let result = self.replace_empty(upload, cancel);
        if matches!(self.storage, Storage::RestorePending) {
            // The runtime must check for a pending journal even if recovery fails.
            self.reopened = true;
            recover_replacement(self.paths)?;
            self.reopen_core();
        } else if matches!(result, Ok(Reply::Restored)) {
            self.resume_core();
        } else if let Storage::Available { core, .. } = &self.storage {
            self.jobs.resume(core);
            self.work.wake_lanes();
        }
        result
    }

    fn replace_empty(&mut self, upload: Incoming, cancel: &Cancel) -> io::Result<Reply> {
        let destination = self.destination(cancel)?;
        let Reply::Destination { target, .. } = destination else {
            return Ok(destination);
        };
        if target != upload.target || config::database_id(self.paths)? != upload.database {
            return Ok(Reply::Changed);
        }
        let dir = upload.dir.path();
        let replacement = Replacement::prepare(
            self.paths,
            dir,
            &dir.join("backup"),
            upload.permissions,
            swap::ReplacementSource::Snapshot,
            true,
        )?;
        let core = self
            .core()
            .map_err(|_| io::Error::other("Database unavailable."))?;
        backup_with_permissions(core, self.paths, cancel, &swap::configuration(self.paths)?)
            .map_err(|e| io::Error::other(e.message.into_owned()))?;
        sync_directory(&self.paths.root)?;
        cancel.check().map_err(io::Error::other)?;
        // Hook admission uses the queue lock without going through the dispatcher.
        let _queue = crate::capture::Store::for_home(&self.paths.home)?.lock()?;
        cancel.check().map_err(io::Error::other)?;
        self.close_core();
        self.storage =
            replacement.install_with_identity(self.paths, None, Some(upload.next), || {
                let storage = Storage::open(self.paths);
                let Storage::Available { core, .. } = &storage else {
                    return Err(io::Error::other("Cannot open the restored database."));
                };
                let local = self
                    .local
                    .as_ref()
                    .map_err(|e| io::Error::other(e.to_string()))?;
                core.register_environment(local.id, &local.info, cancel)
                    .map_err(io::Error::other)?;
                Ok(storage)
            })?;
        self.forget_environment_labels();
        self.reopened = true;
        Ok(Reply::Restored)
    }
}

#[test]
fn handover_invalidates_vector_cleanup_on_install_and_failed_recovery() {
    for failed_recovery in [false, true] {
        use crate::{platform, worker::dispatcher::tests::home};
        use uuid::Uuid;

        let (_home, paths) = home();
        let mut d = CoreDispatcher::new(&paths, Storage::open(&paths));
        let cancel = Cancel::new();
        let dir = platform::private_stage(&paths.root).unwrap();
        d.core()
            .unwrap()
            .backup(dir.path().join("backup"), &cancel)
            .unwrap();
        let database = Uuid::new_v4();
        super::write_json(&paths.root.join(config::DATABASE_ID), &database).unwrap();
        let upload = Incoming {
            dir: dir.into(),
            permissions: serde_json::json!({}),
            database,
            next: Uuid::new_v4(),
            target: None,
        };
        let epoch = d.work.lock().vector_epoch;
        if !failed_recovery {
            assert!(matches!(
                d.accept_database(upload, &cancel).unwrap(),
                Reply::Restored
            ));
            assert_ne!(d.work.lock().vector_epoch, epoch);
            continue;
        }
        // A malformed journal blocks both installation and subsequent recovery.
        let aside = paths.root.join(swap::ASIDE);
        platform::ensure_private_directory(&aside).unwrap();
        super::write_json(&aside.join("pending.json"), &serde_json::json!({})).unwrap();
        assert!(!d.take_reopened());
        assert!(d.accept_database(upload, &cancel).is_err());
        assert_ne!(d.work.lock().vector_epoch, epoch);
        assert!(matches!(d.storage, Storage::RestorePending));
        assert!(d.take_reopened() && d.replacement_recovery_pending());
    }
}
