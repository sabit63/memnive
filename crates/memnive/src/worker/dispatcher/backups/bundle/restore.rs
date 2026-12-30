//! Local bundles preserve the SDK's private Scopes. No v1 database import,
//! discard, or relay snapshot filtering is involved in this path.
use super::super::{Storage, pending_path, reason, storage_error, swap};
use super::{
    BackupV2, BundleOperation, CoreDispatcher, DATABASE, DispatchResult, Layout, Store,
    WorkerClient, backup_core_error, bindings, conflict, copy_checked, disk, invalid,
    layout::present,
    replacement::{self, Journal, Outcome},
    write_json,
};
use crate::{
    capture::Policy,
    platform::{self, PlatformPaths, config},
    worker::work::Capability,
};
use memnive_core::{Core, Scope};
use serde_json::{Value, json};
use std::{collections::HashMap, path::Path, sync::Arc};
use uuid::Uuid;

struct Staged {
    config: config::Config,
    policy: Policy,
    scopes: Vec<Scope>,
}

impl Staged {
    fn scope_grants(&self) -> (Vec<&str>, Vec<&str>) {
        let names: HashMap<_, _> = self
            .scopes
            .iter()
            .map(|scope| (scope.id.to_string(), scope.name.as_str()))
            .collect();
        let mut generation = Vec::new();
        let mut embedding = Vec::new();
        for (id, permission) in &self.config.scope_permissions {
            let name = names.get(id).copied().unwrap_or(id);
            if !crate::scope_host::is_work_scope(name) {
                continue;
            }
            if permission.allow_generation {
                generation.push(name);
            }
            if permission.allow_embedding {
                embedding.push(name);
            }
        }
        generation.sort_unstable();
        embedding.sort_unstable();
        (generation, embedding)
    }
}

impl BackupV2 {
    fn stage(
        &self,
        d: &CoreDispatcher<'_>,
        root: &Path,
        layout: &Layout,
        new: &Path,
    ) -> DispatchResult<Staged> {
        let source = root.join(self.backup_id.to_string());
        let (_, saved) = copy_checked(&source, new, layout, d, Some(&self.files))?;
        let core = Arc::new(Core::open(new.join(DATABASE)).map_err(backup_core_error)?);
        let scopes = core.list_scopes(&d.cancel)?;
        if bindings(new, &core, &scopes, layout, &d.cancel)? != self.personas {
            return Err(invalid("Invalid local backup persona bindings"));
        }
        let mut config = d.config()?;
        config.revision = config
            .revision
            .checked_add(1)
            .filter(|revision| *revision <= config::MAX_REVISION)
            .ok_or_else(|| conflict("Configuration revision is exhausted"))?;
        config.persona_id = saved.persona_id;
        config.persona_directories = saved.persona_directories;
        config.persona_learning = saved.persona_learning;
        config.persona_embedding = saved.persona_embedding;
        config.persona_work_boundary = saved.persona_work_boundary;
        config.scope_permissions = saved.scope_permissions;
        let policy = swap::restored_policy(&core, &mut config, d.registry.is_some())
            .map_err(|e| disk(&e))?;
        let value = config.value();
        let path = new.join("config.json");
        let config =
            config::parse(&path, &value).map_err(|_| invalid("Invalid restored configuration"))?;
        write_json(&path, &value).map_err(|e| disk(&e))?;
        Store::local(d.paths)
            .and_then(|s| s.sign_policy(&new.join("capture/policy.json"), &policy))
            .map_err(|e| disk(&e))?;
        Ok(Staged {
            config,
            policy,
            scopes,
        })
    }

    fn open_installed(
        &self,
        d: &CoreDispatcher<'_>,
        store: &Store,
        layout: &Layout,
        staged: &Staged,
    ) -> DispatchResult<Storage> {
        let storage = Storage::open(d.paths);
        let core = match &storage {
            Storage::Available { core, .. } => core,
            Storage::Unavailable { kind } => return Err(storage_error(kind)),
            Storage::RestorePending => return Err(conflict("Pending database restore")),
        };
        if d.config()?.value() != staged.config.value()
            || store.policy().map_err(|e| disk(&e))? != staged.policy
            || bindings(
                &d.paths.root,
                core,
                &core.list_scopes(&d.cancel)?,
                layout,
                &d.cancel,
            )? != self.personas
        {
            return Err(invalid("Installed bundle does not match the backup"));
        }
        let local = d
            .local
            .as_ref()
            .map_err(super::DispatchError::internal_with_cause)?;
        core.register_environment(local.id, &local.info, &d.cancel)?;
        d.cancel.check()?;
        staged
            .policy
            .record_starts_with_undo(d.paths, None, Some(&d.paths.bundle_replacement()))
            .map_err(|e| disk(&e))?;
        Ok(storage)
    }
}

impl CoreDispatcher<'_> {
    pub(in crate::worker::dispatcher::backups) fn restore_bundle(
        &mut self,
        root: &Path,
        id: Uuid,
        bundle: &BackupV2,
        digest: &str,
        input: &Value,
    ) -> DispatchResult {
        match self.storage {
            Storage::Available { .. }
            | Storage::Unavailable {
                kind: "Corrupt" | "NotCoreDatabase" | "SchemaMismatch" | "StaleWal",
            } => (),
            Storage::Unavailable { kind } => return Err(storage_error(kind)),
            Storage::RestorePending => return Err(pending()),
        }
        check_pending(self.paths)?;
        let dry = input["dryRun"] == true;
        if !dry && self.has_active_learning() {
            return Err(conflict(
                "Persona learning is active. Retry the restore after it finishes.",
            ));
        }
        if !dry
            && (input["confirmedBackupId"] != input["backupId"]
                || input["confirmedManifestDigest"] != digest)
        {
            return Err(reason(
                conflict("Backup confirmation differs"),
                "CONFIRMATION_REQUIRED",
            ));
        }
        let layout = bundle.checked_layout(root, id)?;
        let summary = bundle.summary();
        if !memnive_protocol::contract::operation_output("admin.backup.show", &summary) {
            return Err(invalid("Invalid backup inventory"));
        }
        if dry {
            let scratch = platform::private_stage(root).map_err(|e| disk(&e))?;
            let current = self.config()?;
            let staged = bundle.stage(self, root, &layout, scratch.path())?;
            let (scope_generation, scope_embedding) = staged.scope_grants();
            let saved = &staged.config;
            let learning: Vec<_> = saved
                .persona_learning
                .keys()
                .filter(|id| saved.learns(id))
                .collect();
            let embedding: Vec<_> = saved
                .persona_embedding
                .keys()
                .filter(|id| saved.embeds(id))
                .collect();
            let work_boundary: Vec<_> = saved
                .persona_work_boundary
                .keys()
                .filter(|id| saved.work_boundary(id))
                .collect();
            let mut notices = vec![json!({"code":"FORGOTTEN_MEMORIES_RETURN","values":{}})];
            if !learning.is_empty() {
                notices.push(json!({"code":"PERSONA_LEARNING_RESTORED","values":{}}));
            }
            if !embedding.is_empty() {
                notices.push(json!({"code":"PERSONA_EMBEDDING_RESTORED","values":{}}));
            }
            let generation_model = self
                .work
                .selected(Capability::Generation, &current)
                .and_then(|provider| provider.model())
                .map(memnive_core::GenerationModel::model_id);
            let vector_provider = self.work.selected(Capability::Vector, &current).map(|provider| {
                let details = provider.summary(Value::Null);
                json!({"providerId":details["providerId"],"endpoint":details["endpoint"],"model":details["modelId"]})
            });
            return Ok(json!({
                "status":"planned","backup":summary,"notices":notices,
                "configRevision":current.revision,"manifestDigest":digest,
                "currentPersonas":self.paths.persona_ids().map_err(|e| disk(&e))?,
                "restoredPersonas":layout.ids,
                "currentPersonaId":current.persona_id,"restoredPersonaId":saved.persona_id,
                "restoredLearning":learning,"restoredEmbedding":embedding,
                "restoredWorkBoundary":work_boundary,
                "restoredScopeGeneration":scope_generation,"restoredScopeEmbedding":scope_embedding,
                "generationModel":generation_model,"vectorProvider":vector_provider,
            }));
        }

        let client = self.client.clone();
        let _admission = client.as_ref().map(WorkerClient::pause_for_restore);
        if matches!(self.storage, Storage::Available { .. }) {
            self.retry_pending_delivery().map_err(|e| disk(&e))?;
        }
        self.jobs.pause();
        let result = self.with_bundle_lock(BundleOperation::Restore, |d, store| {
            let _lock = swap::lock(d.paths).map_err(|e| disk(&e))?;
            if super::super::super::integer::<i64>(&input["expectedConfigRevision"])?
                != Some(d.config()?.revision)
            {
                return Err(conflict("Configuration changed during review"));
            }
            let dir = d.paths.bundle_replacement();
            check_pending(d.paths)?;
            platform::ensure_private_directory(&dir).map_err(|e| disk(&e))?;
            d.replace_bundle(root, bundle, &layout, store)
        });

        // The queue must be unlocked before publishing policy or resuming jobs.
        if self.replacement_recovery_pending() {
            self.close_core();
            self.reopened = true;
        } else if matches!(self.storage, Storage::RestorePending) {
            self.reopen_core();
        } else if result.is_ok() {
            self.resume_core();
        } else if let Storage::Available { core, .. } = &self.storage {
            self.jobs.resume(core);
            self.work.wake_lanes();
        }
        result
    }

    fn prepare_bundle(
        &mut self,
        root: &Path,
        bundle: &BackupV2,
        layout: &Layout,
        store: &Store,
    ) -> DispatchResult<(Staged, Journal)> {
        let new = self.paths.bundle_replacement().join("new");
        platform::ensure_private_directory(&new).map_err(|e| disk(&e))?;
        let staged = bundle.stage(self, root, layout, &new)?;
        let available = matches!(self.storage, Storage::Available { .. });
        let previous = if available {
            self.pre_restore_for_archive(root, store)?
        } else {
            None
        };
        self.cancel.check()?;
        self.close_core();
        let journal =
            Journal::prepare(self.paths, bundle.backup_id, previous).map_err(|e| disk(&e))?;
        Ok((staged, journal))
    }

    fn replace_bundle(
        &mut self,
        root: &Path,
        bundle: &BackupV2,
        layout: &Layout,
        store: &Store,
    ) -> DispatchResult {
        let available = matches!(self.storage, Storage::Available { .. });
        let (staged, journal) = match self.prepare_bundle(root, bundle, layout, store) {
            Ok(prepared) => prepared,
            Err(error) => {
                replacement::recover_locked(self.paths).map_err(|e| disk(&e))?;
                return Err(error);
            }
        };
        let incomplete_archive = if journal.retire_incomplete {
            crate::worker::dispatcher::persona::pending_incomplete_archive(self.paths)
        } else {
            None
        };
        let outcome = journal
            .install_and_recover(
                self.paths,
                || bundle.open_installed(self, store, layout, &staged),
                |error| {
                    self.work.log(
                        None,
                        "BUNDLE_INSTALL_AFTER_COMMIT",
                        error.log_cause.as_deref().unwrap_or(&error.message),
                    );
                },
            )
            .inspect_err(|error| {
                if error.reason == Some("RESTORE_PENDING")
                    && journal.pre_restore_backup_id.is_none()
                {
                    self.work.log(
                        None,
                        "BUNDLE_RESTORE_PENDING_ARCHIVE",
                        &journal.archive(self.paths).display().to_string(),
                    );
                }
            })?;
        let cleanup_error = match outcome {
            Outcome::RolledBack(error) => return Err(error),
            Outcome::Committed {
                storage,
                cleanup_error,
            } => {
                self.storage = storage.unwrap_or(Storage::RestorePending);
                cleanup_error
            }
        };
        self.pending_delivery = None;
        self.forget_environment_labels();
        self.reopened = true;
        let mut result = json!({"status":"restored", "backup":bundle.summary()});
        let mut notices = Vec::new();
        if let Some(id) = journal.pre_restore_backup_id {
            result["preRestoreBackupId"] = json!(id);
        } else {
            let code = if available {
                "DAMAGED_PERSONAS_PRESERVED"
            } else {
                "DAMAGED_DATABASE_PRESERVED"
            };
            notices.push(json!({"code":code,"values":{"path":journal.archive(self.paths).display().to_string()}}));
        }
        if let Some(path) = incomplete_archive {
            notices.push(json!({"code":"INCOMPLETE_PERSONAS_PRESERVED","values":{"path":path.display().to_string()}}));
        }
        if let Some(error) = cleanup_error {
            self.work
                .log(None, "BUNDLE_CLEANUP_PENDING", &error.to_string());
            notices.push(json!({"code":"BUNDLE_CLEANUP_PENDING","values":{}}));
        }
        if !notices.is_empty() {
            result["notices"] = Value::Array(notices);
        }
        Ok(result)
    }
}

fn check_pending(paths: &PlatformPaths) -> DispatchResult<()> {
    for path in [
        pending_path(paths),
        paths.root.join(swap::ASIDE),
        paths.bundle_replacement(),
    ] {
        if present(&path).map_err(|e| disk(&e))? {
            return Err(pending());
        }
    }
    Ok(())
}

fn pending() -> super::DispatchError {
    reason(
        conflict("Complete or abandon the pending restore first"),
        "RESTORE_PENDING",
    )
}
