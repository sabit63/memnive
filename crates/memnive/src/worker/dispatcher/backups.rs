use super::{
    CoreDispatcher, DispatchError, DispatchResult, Storage, conflict, invalid, reason, records,
    storage_error,
};
pub(super) use crate::platform::sync_directory;
use crate::{
    encoding,
    platform::{self, PlatformPaths},
};
use memnive_core::{Cancel, Core, Error};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs::{self, File, OpenOptions, TryLockError},
    io::{self, Write},
    path::{Path, PathBuf},
};
use uuid::Uuid;

const DATABASE: &str = "memory.sqlite3";
const INVENTORY: &str = "backup.json";

#[cfg(test)]
thread_local! {
    static FAIL_COMMIT_SYNC: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(super) static CANCEL_CLEANUP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
enum Kind {
    Manual,
    PreRestore,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BackupV1 {
    backup_id: Uuid,
    kind: Kind,
    application_version: String,
    bytes: u64,
    created_at: String,
    sha256: String,
    // V1 records permissions in a separate file, never in backup.json.
    #[serde(skip)]
    includes_scope_permissions: bool,
    // Older databases may contain ordinary work under a now-reserved name.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    persona_scopes: BTreeSet<Uuid>,
}

impl BackupV1 {
    fn summary(&self) -> Value {
        json!({
            "backupId":self.backup_id,"kind":self.kind,"applicationVersion":self.application_version,
            "bytes":self.bytes,"createdAt":self.created_at,
            "format":"database","mayContainOriginals":true,"personaCount":0,
            "includesScopePermissions":self.includes_scope_permissions,
        })
    }
}

#[derive(Clone, Copy)]
enum V1Source {
    Local,
    Remote,
    Archived(Option<Uuid>),
}

mod bundle;
mod discard;
pub(in crate::worker) use discard::recover_discard;
mod handover;
mod swap;
pub(in crate::worker) use swap::{Replacement, ReplacementSource};

pub(crate) fn recover_replacement(paths: &PlatformPaths) -> io::Result<()> {
    bundle::recover_replacement(paths)?;
    swap::recover_replacement(paths)
}

impl CoreDispatcher<'_> {
    pub(in crate::worker) fn snapshot(
        &self,
        dir: Option<&Path>,
        cancel: &Cancel,
    ) -> io::Result<(crate::worker::relay::snapshot::Fence, Vec<u8>)> {
        let Storage::Available { core, generation } = &self.storage else {
            return Err(io::Error::other("Database unavailable."));
        };
        let mut config = swap::configuration(self.paths)?;
        let scopes = core.list_scopes(cancel).map_err(io::Error::other)?;
        config.retain_work_permissions(&scopes);
        let permissions = serde_json::to_vec(&config.scope_permissions)?;
        let fence = crate::worker::relay::snapshot::Fence {
            generation: *generation,
            deletions: self.work.deletions(),
            knowledge_deletions: self.knowledge_deletions,
            permissions: Sha256::digest(&permissions).into(),
        };
        let Some(dir) = dir else {
            return Ok((fence, Vec::new()));
        };
        crate::capture::Store::refuse_pending_forgets(self.paths)?;
        let copy;
        let source = if scopes
            .iter()
            .any(|s| !crate::scope_host::is_work_scope(&s.name))
            || core
                .pending_scope_deletions(cancel)
                .map_err(io::Error::other)?
                != 0
        {
            copy = crate::worker::relay::snapshot::archive::WorkCopy::new(core, dir, cancel)?;
            &copy.core
        } else {
            core.as_ref()
        };
        source
            .backup(dir.join("backup"), cancel)
            .map_err(io::Error::other)?;
        Ok((fence, permissions))
    }

    pub(super) fn backups(&mut self, method: &str, input: &Value, remote: bool) -> DispatchResult {
        let root = self.paths.root.join("backups");
        // A peer may only address an identifiable v1 backup. A damaged or
        // unsigned bundle cannot be classified safely, even for deletion.
        if remote
            && matches!(
                method,
                "admin.backup.show" | "admin.backup.restore" | "admin.backup.delete"
            )
            && input["abandon"] != true
        {
            let backup = load_v1(&root, backup_id(input)?).map_err(|_| super::denied())?;
            if method == "admin.backup.show" {
                return Ok(backup.summary());
            }
        }
        match method {
            "admin.backup.restore" => {
                // Keep the local bundle path separate from v1 discard and peer restores.
                if !remote && input["abandon"] != true {
                    let id = backup_id(input)?;
                    let bytes = inventory(&root, id)?;
                    let document: Value = serde_json::from_slice(&bytes)?;
                    if document.get("schemaVersion").is_some() {
                        self.require_local_personas()?;
                        let bundle = bundle::BackupV2::authenticate(self, &bytes, document)?;
                        let digest = encoding::sha256_hex(&bytes);
                        return self.restore_bundle(&root, id, &bundle, &digest, input);
                    }
                }
                if input.get("confirmedManifestDigest").is_some() {
                    return Err(conflict("Expected a local bundle"));
                }
                self.restore(
                    input,
                    if remote {
                        V1Source::Remote
                    } else {
                        V1Source::Local
                    },
                )
            }
            "admin.backup.create" => {
                let kind = serde_json::from_value(input["kind"].clone())?;
                // Peers predating the format field can only consume database backups.
                let bundle = input
                    .get("format")
                    .map_or(!remote, |format| format == "local-bundle");
                if bundle {
                    if remote {
                        return Err(super::denied());
                    }
                    self.require_local_personas()?;
                    return self.create_bundle(&root, kind);
                }
                Ok(self.create_backup(&root, kind)?.summary())
            }
            "admin.backup.list" => list(self, &root, input, remote),
            "admin.backup.show" => summary(self, &root, backup_id(input)?, true),
            "admin.backup.delete" => {
                let id = backup_id(input)?;
                platform::validate_private_directory(&root).map_err(|error| backup_io(&error))?;
                if read_pending(self.paths)?.is_some_and(|pending| pending.backup_id == id) {
                    return Err(reason(
                        conflict("Backup is part of a pending restore"),
                        "RESTORE_PENDING",
                    ));
                }
                let original = root.join(id.to_string());
                let hidden = root.join(format!(".delete-{}", Uuid::new_v4()));
                fs::rename(original, &hidden).map_err(|error| backup_io(&error))?;
                sync_directory(&root).map_err(|error| backup_io(&error))?;
                remove_backup_entry(&hidden).map_err(|error| backup_io(&error))?;
                sync_directory(&root).map_err(|error| backup_io(&error))?;
                Ok(json!({"id":id,"status":"removed"}))
            }
            _ => unreachable!("backup operation"),
        }
    }

    fn create_backup(&self, root: &Path, kind: Kind) -> DispatchResult<BackupV1> {
        backup(
            self.core()?,
            root,
            kind,
            &self.cancel,
            None,
            persona_scopes(self.paths, Err)?,
        )
    }

    // A legacy restore can be the way out of an interrupted discard or a
    // lost persona. In those homes there is no complete generation to bind.
    // Decide before copying. Never retry a failed bundle as a database.
    fn legacy_pre_restore(
        &mut self,
        root: &Path,
        store: &crate::capture::Store,
    ) -> DispatchResult<Uuid> {
        let ids = self.paths.persona_ids().map_err(|e| backup_io(&e))?;
        let config = self.config()?;
        let missing = config.selected_personas().any(|id| !ids.contains(id));
        if missing
            || (ids.is_empty()
                && self
                    .current_scopes()?
                    .iter()
                    .any(|s| !crate::scope_host::is_work_scope(&s.name)))
        {
            return backup_with_permissions(self.core()?, self.paths, &self.cancel, &config)
                .map(|backup| backup.backup_id);
        }
        self.pre_restore_locked(root, store)
    }

    pub(in crate::worker) fn replacement_recovery_pending(&self) -> bool {
        self.paths.replacement_pending().unwrap_or(true)
    }

    fn check_v1_recovery(&mut self, dry_run: bool) -> DispatchResult<()> {
        if !self.replacement_recovery_pending() {
            return Ok(());
        }
        // Never replay a journal against an open Core or during preview.
        // A retry with a closed Core must reconcile before reading config,
        // changing the outer restore decision, or installing even a plain DB.
        if !dry_run
            && matches!(self.storage, Storage::RestorePending)
            && recover_replacement(self.paths)
                .inspect_err(|e| {
                    self.work
                        .log(None, "RESTORE_RECOVERY_PENDING", &e.to_string());
                })
                .is_ok()
            && !self.replacement_recovery_pending()
        {
            return Ok(());
        }
        self.close_core();
        self.reopened = true;
        Err(reason(
            conflict("Restart the Worker to finish database recovery"),
            "RESTORE_PENDING",
        ))
    }

    fn restore(&mut self, input: &Value, source: V1Source) -> DispatchResult {
        if matches!(source, V1Source::Archived(_)) {
            debug_assert!(
                self.jobs.cancel_token().is_none(),
                "discard resumed the old Core"
            );
        }
        // Core never replaces these databases, so the preview refuses them too.
        if let Storage::Unavailable {
            kind: kind @ ("InUse" | "NewerDatabase"),
        } = self.storage
        {
            return Err(storage_error(kind));
        }
        self.check_v1_recovery(input["dryRun"] == true)?;
        if input["abandon"] == true {
            if !matches!(self.storage, Storage::RestorePending) {
                return Err(reason(
                    conflict("There is no pending restore"),
                    "RESTORE_NOT_PENDING",
                ));
            }
            let client = self.client.clone();
            let _admission = client.as_ref().map(super::WorkerClient::pause_for_restore);
            crate::WorkerSettings::invalidate_database_id(self.paths).map_err(|e| backup_io(&e))?;
            self.close_core();
            abandon(self.paths)?;
            self.reopen_core();
            return Ok(json!({"status":"abandoned"}));
        }
        if self.paths.has_personas() || self.paths.discard_stage().try_exists().unwrap_or(true) {
            let mut error = conflict("Cannot restore a database while personas are present");
            error.values = Some(Box::new(json!({"kind":"PersonasPresent"})));
            return Err(error);
        }
        self.restore_backup(input, source)
    }

    fn restore_backup(&mut self, input: &Value, source: V1Source) -> DispatchResult {
        let root = self.paths.root.join("backups");
        let id = backup_id(input)?;
        let dry_run = input["dryRun"] == true;
        if !dry_run && input["confirmedBackupId"] != input["backupId"] {
            return Err(reason(
                conflict("Backup confirmation differs"),
                "CONFIRMATION_REQUIRED",
            ));
        }
        let backup = load_v1(&root, id)?;
        let mut path = root.join(id.to_string()).join(DATABASE);
        if digest(&path, &self.cancel)? != (backup.bytes, backup.sha256.clone()) {
            return Err(invalid("Backup size or SHA-256 does not match"));
        }
        let permissions = swap::permissions(&path, &backup.sha256).map_err(|e| backup_io(&e))?;
        if backup.includes_scope_permissions != permissions.is_some() {
            return Err(conflict(
                "Backup permissions changed. Preview the restore again.",
            ));
        }
        // Plain V1 installs use Core::restore, which reads a single file.
        // Keep a clean snapshot (including staged WAL changes) until it returns.
        let stage;
        if dry_run || (permissions.is_none() && !backup.persona_scopes.is_empty()) {
            stage = platform::private_stage(&root).map_err(|e| backup_io(&e))?;
            let db = stage.path().join(DATABASE);
            Core::restore(&db, &path).map_err(backup_core_error)?;
            let core = Core::open(db).map_err(backup_core_error)?;
            swap::remove_recorded_persona_scopes(&core, &backup.persona_scopes, &self.cancel)
                .map_err(|e| backup_io(&e))?;
            if dry_run {
                let replacement = if let Some(permissions) = permissions {
                    let scopes = core.list_scopes(&self.cancel).map_err(backup_core_error)?;
                    swap::permission_changes(self.paths, permissions, &scopes)
                        .map_err(|e| backup_io(&e))?
                } else {
                    Value::Null
                };
                self.cancel.check()?;
                return Ok(json!({"status":"planned","backup":backup.summary(),
                    "scopePermissionReplacement":replacement,"notices":[
                    {"code":"FORGOTTEN_MEMORIES_RETURN","values":{}}
                ]}));
            }
            path = stage.path().join("clean.sqlite3");
            core.backup(&path, &self.cancel)
                .map_err(backup_core_error)?;
        }

        let client = self.client.clone();
        let _admission = client
            .as_ref()
            .filter(|_| !matches!(source, V1Source::Archived(_)))
            .map(super::WorkerClient::pause_for_restore);
        if matches!(source, V1Source::Local) && matches!(self.storage, Storage::Available { .. }) {
            self.retry_pending_delivery().map_err(|e| backup_io(&e))?;
        }
        let replacement = permissions
            .map(|permissions| {
                Replacement::prepare(
                    self.paths,
                    &root,
                    &path,
                    permissions,
                    ReplacementSource::V1(&backup.persona_scopes),
                    self.registry.is_some(),
                )
            })
            .transpose()
            .map_err(|e| backup_io(&e))?;
        self.jobs.pause();
        let prepared = match self.storage {
            Storage::Available { ref core, .. } => match source {
                V1Source::Archived(previous) => Ok(previous),
                V1Source::Local => self
                    .with_bundle_lock(bundle::BundleOperation::Snapshot, |d, store| {
                        d.legacy_pre_restore(&root, store).map(Some)
                    }),
                V1Source::Remote if replacement.is_none() => self
                    .create_backup(&root, Kind::PreRestore)
                    .map(|backup| Some(backup.backup_id)),
                V1Source::Remote => self
                    .config()
                    .and_then(|config| {
                        backup_with_permissions(core, self.paths, &self.cancel, &config)
                    })
                    .map(|backup| Some(backup.backup_id)),
            },
            Storage::Unavailable { kind }
                if !matches!(
                    kind,
                    "Corrupt" | "NotCoreDatabase" | "SchemaMismatch" | "StaleWal"
                ) =>
            {
                Err(storage_error(kind))
            }
            _ => Ok(None),
        };
        let pre_restore = match prepared.and_then(|backup| {
            self.cancel.check()?;
            crate::WorkerSettings::invalidate_database_id(self.paths).map_err(|e| backup_io(&e))?;
            Ok(backup)
        }) {
            Ok(backup) => backup,
            Err(error) => {
                self.resume_core();
                return Err(error);
            }
        };
        let needs_aside = !matches!(self.storage, Storage::Available { .. });
        self.close_core();
        let result: DispatchResult<Committed<()>> = (|| {
            if needs_aside {
                prepare_aside(self.paths, id)?;
            }
            let commit = || {
                if needs_aside {
                    clear_pending(self.paths)
                } else {
                    Ok(Committed::new(()))
                }
            };
            if let Some(replacement) = replacement {
                replacement.install_transaction(self.paths, None, None, commit)
            } else {
                Core::restore(&self.paths.database, path).map_err(backup_core_error)?;
                commit()
            }
            .map_err(|e| backup_io(&e))
        })();
        // A failed rollback or incomplete cleanup must be finished by startup.
        // Never run stale recovery *after* a plain Core::restore.
        let recovery_pending = self.replacement_recovery_pending();
        if recovery_pending {
            self.reopened = true;
        } else {
            self.reopen_core();
        }
        let committed = result?;
        let mut result = json!({"status":"restored","backup":backup.summary()});
        if let Some(error) = committed.cleanup_error {
            self.work
                .log(None, "RESTORE_CLEANUP_PENDING", &error.to_string());
            result["notices"] = json!([{"code":"RESTORE_CLEANUP_PENDING","values":{}}]);
        }
        if !recovery_pending {
            self.core()?;
        }
        if let Some(previous) = pre_restore {
            result["preRestoreBackupId"] = json!(previous);
        }
        Ok(result)
    }
}

fn persona_scopes(
    paths: &PlatformPaths,
    on_damage: impl Fn(DispatchError) -> DispatchResult<()>,
) -> DispatchResult<BTreeSet<Uuid>> {
    let mut private = BTreeSet::new();
    let root = paths.root.join("personas");
    let ids = paths
        .persona_ids_with_damage(|error| {
            on_damage(invalid("Invalid persona directory")).map_err(|_| error)
        })
        .map_err(|e| backup_io(&e))?;
    for id in ids {
        // Background import can bind a private Scope before the creation
        // receipt is complete. Keep the same filesystem checks as check_created.
        let dir = root.join(id);
        platform::validate_private_directory(&root)
            .and_then(|()| platform::validate_private_directory(&dir))
            .map_err(|e| backup_io(&e))?;
        let db = dir.join("persona.db");
        if !fs::symlink_metadata(&db)
            .map_err(|e| backup_io(&e))?
            .is_file()
        {
            on_damage(invalid("Expected a regular persona database file"))?;
            continue;
        }
        platform::read_private_sqlite_file(&db).map_err(|e| backup_io(&e))?;
        match psynive_core::SharedPersona::inspect_scope_bindings(&dir) {
            Ok(bindings) => private.extend(
                bindings
                    .into_iter()
                    .map(|(id, _)| Uuid::from_bytes(*id.as_bytes())),
            ),
            Err(error) => on_damage(bundle::persona_error(error))?,
        }
    }
    Ok(private)
}

fn backup_with_permissions(
    core: &Core,
    paths: &PlatformPaths,
    cancel: &Cancel,
    config: &platform::config::Config,
) -> DispatchResult<BackupV1> {
    backup(
        core,
        &paths.root.join("backups"),
        Kind::PreRestore,
        cancel,
        Some(config),
        persona_scopes(paths, Err)?,
    )
}

fn backup(
    core: &Core,
    root: &Path,
    kind: Kind,
    cancel: &Cancel,
    config: Option<&platform::config::Config>,
    persona_scopes: BTreeSet<Uuid>,
) -> DispatchResult<BackupV1> {
    platform::ensure_private_directory(root).map_err(|error| backup_io(&error))?;
    let id = Uuid::now_v7();
    let stage = root.join(format!(".{id}"));
    platform::ensure_private_directory(&stage).map_err(|error| backup_io(&error))?;
    let result = (|| {
        let path = stage.join(DATABASE);
        core.backup(&path, cancel).map_err(backup_core_error)?;
        let (bytes, sha256) = digest(&path, cancel)?;
        let backup = BackupV1 {
            backup_id: id,
            kind,
            application_version: env!("CARGO_PKG_VERSION").into(),
            bytes,
            created_at: records::date(chrono::Utc::now().timestamp_millis())
                .as_str()
                .expect("current date")
                .into(),
            sha256,
            includes_scope_permissions: config.is_some(),
            persona_scopes,
        };
        if let Some(config) = config {
            write_json(
                &stage.join(swap::PERMISSIONS),
                &json!({"sha256":backup.sha256,"scopePermissions":config.scope_permissions}),
            )
            .map_err(|error| backup_io(&error))?;
        }
        write_json(&stage.join(INVENTORY), &backup).map_err(|error| backup_io(&error))?;
        fs::rename(&stage, root.join(id.to_string())).map_err(|error| backup_io(&error))?;
        sync_directory(root).map_err(|error| backup_io(&error))?;
        Ok(backup)
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(stage);
    }
    result
}

fn backup_id(input: &Value) -> DispatchResult<Uuid> {
    parse_id(input["backupId"].as_str().expect("validated backup ID"))
        .ok_or_else(|| invalid("Invalid backup ID"))
}

fn parse_id(text: &str) -> Option<Uuid> {
    let id = Uuid::parse_str(text).ok()?;
    (id.get_version_num() == 7 && id.to_string() == text).then_some(id)
}

fn remove_backup_entry(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    prepare_backup_removal(path)?;
    // remove_dir_all unlinks directory symlinks without following them.
    match fs::remove_dir_all(path) {
        Err(error) if error.kind() == io::ErrorKind::NotADirectory => fs::remove_file(path),
        result => result,
    }
}

#[cfg(unix)]
fn prepare_backup_removal(path: &Path) -> io::Result<()> {
    use std::{
        ffi::CString,
        os::unix::{ffi::OsStrExt, fs::MetadataExt},
    };

    let metadata = fs::symlink_metadata(path)?;
    // SAFETY: getuid has no preconditions.
    let owned = metadata.uid() == unsafe { libc::getuid() };
    if owned && metadata.is_dir() && metadata.mode() & 0o700 != 0o700 {
        let name = CString::new(path.as_os_str().as_bytes())?;
        // SAFETY: name is NUL-terminated and live throughout the call.
        // The parent is private and the final component is never followed.
        if unsafe {
            libc::fchmodat(
                libc::AT_FDCWD,
                name.as_ptr(),
                0o700,
                libc::AT_SYMLINK_NOFOLLOW,
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    if metadata.is_dir() {
        for child in fs::read_dir(path)? {
            let child = child?;
            if child.file_type()?.is_dir() {
                prepare_backup_removal(&child.path())?;
            }
        }
    }
    Ok(())
}

pub(in crate::worker) fn cleanup_stages(worker_root: &Path) -> io::Result<()> {
    let root = worker_root.join("backups");
    match platform::validate_private_directory(&root) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        result => result?,
    }
    for entry in fs::read_dir(&root)?.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let backup = name
            .strip_prefix(".delete-")
            .or_else(|| name.strip_prefix('.'))
            .is_some_and(|suffix| {
                Uuid::parse_str(suffix).is_ok_and(|uuid| uuid.hyphenated().to_string() == suffix)
            });
        if (backup || name.starts_with(".snapshot-"))
            && entry.file_type().is_ok_and(|kind| kind.is_dir())
        {
            let path = entry.path();
            let _ = remove_backup_entry(&path);
        }
    }
    Ok(())
}

fn list(
    dispatcher: &CoreDispatcher<'_>,
    root: &Path,
    input: &Value,
    remote: bool,
) -> DispatchResult {
    let invalid_cursor = || invalid("Invalid backup cursor");
    let cursor = input["cursor"]
        .as_str()
        .map(|text| parse_id(text).ok_or_else(invalid_cursor))
        .transpose()?;
    let limit = super::integer::<usize>(&input["limit"])?.unwrap_or(50);
    let entries = match fs::symlink_metadata(root) {
        Ok(_) => {
            platform::validate_private_directory(root).map_err(|error| backup_io(&error))?;
            fs::read_dir(root).map_err(|error| backup_io(&error))?
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(json!({"items":[]})),
        Err(error) => return Err(backup_io(&error)),
    };
    let mut ids = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| backup_io(&error))?;
        if let Some(id) = entry.file_name().to_str().and_then(parse_id)
            && cursor.is_none_or(|cursor| id < cursor)
        {
            ids.push(id);
        }
    }
    ids.sort_unstable_by(|left, right| right.cmp(left));
    let mut items = Vec::new();
    let mut cursor = None;
    for id in ids {
        dispatcher.cancel.check()?;
        let item = if remote {
            let Ok(backup) = load_v1(root, id) else {
                continue;
            };
            backup.summary()
        } else {
            summary(dispatcher, root, id, false)
                .unwrap_or_else(|_| json!({"backupId":id,"status":"corrupt"}))
        };
        if items.len() == limit {
            return Ok(json!({"items":items, "nextCursor":cursor}));
        }
        items.push(item);
        cursor = Some(id);
    }
    Ok(json!({"items":items}))
}

fn inventory(root: &Path, id: Uuid) -> DispatchResult<Vec<u8>> {
    use std::io::Read;
    let directory = root.join(id.to_string());
    platform::validate_private_directory(root).map_err(|error| backup_io(&error))?;
    platform::validate_private_directory(&directory).map_err(|error| backup_io(&error))?;
    let mut file = platform::read_private_file(&directory.join(INVENTORY))
        .map_err(|error| backup_io(&error))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).map_err(|e| backup_io(&e))?;
    Ok(bytes)
}

fn summary(dispatcher: &CoreDispatcher<'_>, root: &Path, id: Uuid, verify: bool) -> DispatchResult {
    let bytes = inventory(root, id)?;
    // V1 never had a schemaVersion. Reject every other version explicitly.
    let document: Value = serde_json::from_slice(&bytes)?;
    match document.get("schemaVersion") {
        None => return Ok(parse_v1(root, id, &bytes)?.summary()),
        Some(version) if version == 2 => (),
        _ => return Err(invalid("Unknown backup version")),
    }
    let bundle = bundle::BackupV2::authenticate(dispatcher, &bytes, document)?;
    let summary = bundle.inspect(dispatcher, root, id, verify)?;
    if !memnive_protocol::contract::operation_output("admin.backup.show", &summary) {
        return Err(invalid("Invalid backup inventory"));
    }
    Ok(summary)
}

fn load_v1(root: &Path, id: Uuid) -> DispatchResult<BackupV1> {
    parse_v1(root, id, &inventory(root, id)?)
}

fn parse_v1(root: &Path, id: Uuid, bytes: &[u8]) -> DispatchResult<BackupV1> {
    let directory = root.join(id.to_string());
    let mut backup: BackupV1 =
        serde_json::from_slice(bytes).map_err(|_| invalid("Expected database backup"))?;
    for entry in fs::read_dir(&directory).map_err(|e| backup_io(&e))? {
        let entry = entry.map_err(|e| backup_io(&e))?;
        match entry.file_name().to_str() {
            Some(swap::PERMISSIONS) => backup.includes_scope_permissions = true,
            Some(INVENTORY | DATABASE) => (),
            _ => return Err(invalid("Unexpected database backup entry")),
        }
        platform::read_private_file(&entry.path()).map_err(|e| backup_io(&e))?;
    }
    platform::read_private_file(&directory.join(DATABASE)).map_err(|error| backup_io(&error))?;
    if backup.backup_id != id {
        return Err(invalid("Backup inventory ID does not match"));
    }
    if !memnive_protocol::contract::operation_output("admin.backup.show", &backup.summary())
        || backup.sha256.len() != 64
        || !backup.sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(invalid("Invalid backup inventory"));
    }
    Ok(backup)
}

fn digest(path: &Path, cancel: &Cancel) -> DispatchResult<(u64, String)> {
    digest_into(path, cancel, &mut io::sink())
}

fn digest_into(
    path: &Path,
    cancel: &Cancel,
    target: &mut impl Write,
) -> DispatchResult<(u64, String)> {
    let mut file = platform::read_private_file(path).map_err(|error| backup_io(&error))?;
    let mut hash = Sha256::new();
    let mut bytes = 0;
    let mut buffer = vec![0; 64 * 1024];
    loop {
        use std::io::Read;
        cancel.check()?;
        let count = file.read(&mut buffer).map_err(|error| backup_io(&error))?;
        if count == 0 {
            return Ok((bytes, encoding::hex(&hash.finalize())));
        }
        bytes += count as u64;
        target
            .write_all(&buffer[..count])
            .map_err(|e| backup_io(&e))?;
        hash.update(&buffer[..count]);
    }
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
enum Phase {
    Moving,
    Restoring,
    Abandoning,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Pending {
    aside: String,
    backup_id: Uuid,
    phase: Phase,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum DatabaseFile {
    Main,
    Wal,
    Shm,
    Journal,
}

impl DatabaseFile {
    const ALL: [Self; 4] = [Self::Main, Self::Wal, Self::Shm, Self::Journal];

    fn path(self, database: &Path) -> PathBuf {
        let suffix = match self {
            Self::Main => "",
            Self::Wal => "-wal",
            Self::Shm => "-shm",
            Self::Journal => "-journal",
        };
        let mut full = database.as_os_str().to_owned();
        full.push(suffix);
        PathBuf::from(full)
    }
}

fn pending_path(paths: &PlatformPaths) -> PathBuf {
    paths.database.with_file_name("restore-pending.json")
}

fn read_pending(paths: &PlatformPaths) -> DispatchResult<Option<Pending>> {
    match platform::read_private_file(&pending_path(paths)) {
        Ok(file) => {
            let pending: Pending = serde_json::from_reader(file)?;
            if !pending.aside.strip_prefix("aside-").is_some_and(|name| {
                !name.is_empty()
                    && name
                        .bytes()
                        .all(|byte| byte.is_ascii_hexdigit() || byte == b'-')
            }) {
                return Err(invalid("Invalid restore journal"));
            }
            Ok(Some(pending))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(backup_io(&error)),
    }
}

// Unlink decides the restore. A later durability or cleanup error must
// never send the caller back through rollback or a second restore.
struct Committed<T> {
    value: T,
    cleanup_error: Option<io::Error>,
}

impl<T> Committed<T> {
    fn new(value: T) -> Self {
        Self {
            value,
            cleanup_error: None,
        }
    }

    fn unlink(mut self, marker: &Path) -> io::Result<Self> {
        fs::remove_file(marker)?;
        let parent = marker.parent().expect("restore marker parent");
        let sync = || {
            #[cfg(test)]
            if FAIL_COMMIT_SYNC.take() {
                return Err(io::Error::other("simulated commit directory sync failure"));
            }
            sync_directory(parent)
        };
        if let Err(error) = sync() {
            // A plain restore has no inner journal to retry this sync during
            // cleanup. Retry here while still reporting the durability fault.
            self.cleanup_error = Some(sync_directory(parent).err().unwrap_or(error));
        }
        Ok(self)
    }
}

fn clear_pending(paths: &PlatformPaths) -> io::Result<Committed<()>> {
    Committed::new(()).unlink(&pending_path(paths))
}

fn prepare_aside(paths: &PlatformPaths, id: Uuid) -> DispatchResult<()> {
    let _lock = try_database_lock(paths)?;
    let mut pending = match read_pending(paths)? {
        Some(pending) => pending,
        None => Pending {
            aside: format!(
                "aside-{}-{}",
                chrono::Utc::now().timestamp_millis(),
                Uuid::new_v4()
            ),
            backup_id: id,
            phase: Phase::Moving,
        },
    };
    if matches!(pending.phase, Phase::Abandoning) {
        return Err(reason(
            conflict("Finish abandoning the pending restore first"),
            "RESTORE_PENDING",
        ));
    }
    pending.backup_id = id;
    write_json(&pending_path(paths), &pending).map_err(|error| backup_io(&error))?;
    if matches!(pending.phase, Phase::Moving) {
        let aside = paths.database.with_file_name(&pending.aside);
        platform::ensure_private_directory(&aside).map_err(|error| backup_io(&error))?;
        move_files(&paths.database, &aside.join(DATABASE))?;
        pending.phase = Phase::Restoring;
        write_json(&pending_path(paths), &pending).map_err(|error| backup_io(&error))?;
    }
    Ok(())
}

fn abandon(paths: &PlatformPaths) -> DispatchResult<()> {
    let Some(mut pending) = read_pending(paths)? else {
        return Err(reason(
            conflict("There is no pending restore"),
            "RESTORE_NOT_PENDING",
        ));
    };
    // A previous in-process rollback may itself have failed. Resolve it
    // before changing the marker that also decides the permission swap.
    swap::recover_replacement(paths).map_err(|e| backup_io(&e))?;
    let _lock = try_database_lock(paths)?;
    let aside = paths.database.with_file_name(&pending.aside);
    if matches!(pending.phase, Phase::Restoring) {
        platform::validate_private_directory(&aside).map_err(|error| backup_io(&error))?;
        // A crash can leave the restored copy in place before the journal
        // is cleared. Remove that copy before moving any old files back.
        for file in DatabaseFile::ALL {
            match fs::remove_file(file.path(&paths.database)) {
                Ok(()) => (),
                Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                Err(error) => return Err(backup_io(&error)),
            }
        }
    }
    pending.phase = Phase::Abandoning;
    write_json(&pending_path(paths), &pending).map_err(|error| backup_io(&error))?;
    match fs::symlink_metadata(&aside) {
        Ok(_) => {
            platform::validate_private_directory(&aside).map_err(|error| backup_io(&error))?;
            move_files(&aside.join(DATABASE), &paths.database)?;
            fs::remove_dir(&aside).map_err(|error| backup_io(&error))?;
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => (),
        Err(error) => return Err(backup_io(&error)),
    }
    let committed = clear_pending(paths).map_err(|e| backup_io(&e))?;
    if let Some(error) = committed.cleanup_error {
        let _ = crate::worker_logs::append(
            &paths.root.join("logs"),
            "warning",
            "RESTORE_CLEANUP_PENDING",
            &error.to_string(),
            None,
        );
    }
    Ok(())
}

// A concurrent fork can retain the same open file description until exec.
// Release the advisory lock at the end of the operation even if a duplicate
// descriptor is still open when recovery immediately reacquires it.
struct RestoreLock(File);

impl Drop for RestoreLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

// Match the pinned Core's advisory lock before moving its database. The
// Worker owner lock remains held while Core::restore acquires it itself.
fn try_database_lock(paths: &PlatformPaths) -> DispatchResult<RestoreLock> {
    let mut lock_path = paths.database.as_os_str().to_owned();
    lock_path.push(".lock");
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.read(true).write(true).create(true).truncate(false);
    let file = options.open(lock_path).map_err(|error| backup_io(&error))?;
    match file.try_lock() {
        Ok(()) => Ok(RestoreLock(file)),
        Err(TryLockError::WouldBlock) => Err(storage_error("InUse")),
        Err(TryLockError::Error(error)) => Err(backup_io(&error)),
    }
}

fn move_files(from: &Path, to: &Path) -> DispatchResult<()> {
    for file in DatabaseFile::ALL {
        let source = file.path(from);
        let target = file.path(to);
        match fs::symlink_metadata(&source) {
            Ok(metadata) if metadata.is_file() => {
                match fs::symlink_metadata(&target) {
                    Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                    Err(error) => return Err(backup_io(&error)),
                    Ok(_) => return Err(conflict("Database recovery destination already exists")),
                }
                fs::rename(source, target).map_err(|error| backup_io(&error))?;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(error) => return Err(backup_io(&error)),
            Ok(_) => return Err(invalid("Database recovery expected a regular file")),
        }
    }
    sync_directory(from.parent().expect("database path parent"))
        .map_err(|error| backup_io(&error))?;
    sync_directory(to.parent().expect("database path parent")).map_err(|error| backup_io(&error))
}

pub(super) fn write_json(path: &Path, value: &impl Serialize) -> io::Result<()> {
    let parent = path.parent().expect("private JSON path parent");
    let temporary = parent.join(format!(".{}.tmp", Uuid::new_v4()));
    let result = (|| {
        let mut file = platform::open_private_file(&temporary, true)?;
        serde_json::to_writer(&mut file, value)?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        drop(file);
        let temporary = tempfile::TempPath::try_from_path(&temporary)?;
        temporary
            .persist(platform::long_path(path)?)
            .map_err(|error| error.error)?;
        sync_directory(parent)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}

fn backup_io(error: &io::Error) -> DispatchError {
    if error.kind() == io::ErrorKind::NotFound {
        DispatchError::new("NOT_FOUND", -32002, "Backup or recovery file not found")
    } else {
        storage_error("Io")
    }
}

fn backup_core_error(error: Error) -> DispatchError {
    match error {
        Error::Cancelled => error.into(),
        _ => storage_error(super::super::storage::error_kind(&error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v1_retry_reconciles_before_install_and_stops_on_failed_rollback() {
        use crate::worker::dispatcher::tests::home;

        for blocked in [true, false] {
            let (_home, paths) = home();
            let d = CoreDispatcher::new(&paths, Storage::open(&paths));
            d.core()
                .unwrap()
                .create_scope("saved", &[], &[], &d.cancel)
                .unwrap();
            let id = d
                .create_backup(&paths.root.join("backups"), Kind::Manual)
                .unwrap()
                .backup_id;
            drop(d);
            prepare_aside(&paths, id).unwrap();
            let pending = fs::read(pending_path(&paths)).unwrap();
            let aside = paths.root.join(swap::ASIDE);
            platform::ensure_private_directory(&aside).unwrap();
            let journal = aside.join("pending.json");
            write_json(
                &journal,
                &json!({"registration":null,"database":null,
                "pending_restore":blocked,"existed":[true,false,false,false,true,true]}),
            )
            .unwrap();
            // A retry must not publish its database before this rollback.
            drop(Core::open(aside.join("0")).unwrap());
            if blocked {
                fs::create_dir(&paths.database).unwrap();
            }
            let mut d = CoreDispatcher::new(&paths, Storage::open(&paths));
            let result = d.backups(
                "admin.backup.restore",
                &json!({"backupId":id,"confirmedBackupId":id}),
                false,
            );
            if blocked {
                assert_eq!(result.unwrap_err().reason, Some("RESTORE_PENDING"));
                assert!(d.take_reopened() && d.replacement_recovery_pending());
                assert!(d.jobs.cancel_token().is_none());
                assert!(journal.is_file());
                assert_eq!(fs::read(pending_path(&paths)).unwrap(), pending);
            } else {
                assert_eq!(result.unwrap()["status"], "restored");
                assert!(
                    d.current_scopes()
                        .unwrap()
                        .iter()
                        .any(|s| s.name == "saved")
                );
                assert!(!journal.exists());
            }
        }
    }

    #[test]
    fn v1_commit_sync_failures_keep_the_installed_generation() {
        use crate::worker::dispatcher::tests::home;

        for (damaged, permissions) in [(true, false), (true, true), (false, true)] {
            let (_home, paths) = home();
            let mut d = CoreDispatcher::new(&paths, Storage::open(&paths));
            let core = d.core().unwrap();
            core.create_scope("saved", &[], &[], &d.cancel).unwrap();
            let saved = if permissions {
                backup_with_permissions(core, &paths, &d.cancel, &d.config().unwrap()).unwrap()
            } else {
                d.create_backup(&paths.root.join("backups"), Kind::Manual)
                    .unwrap()
            };
            core.create_scope("later", &[], &[], &d.cancel).unwrap();
            if damaged {
                d.close_core();
                fs::write(&paths.database, b"damaged").unwrap();
                d.reopen_core();
            }
            let id = saved.backup_id;
            FAIL_COMMIT_SYNC.set(true);
            let result = d
                .backups(
                    "admin.backup.restore",
                    &json!({"backupId":id,"confirmedBackupId":id}),
                    false,
                )
                .unwrap();
            assert_eq!(result["status"], "restored");
            assert_eq!(
                result["notices"],
                json!([{"code":"RESTORE_CLEANUP_PENDING","values":{}}])
            );
            assert!(memnive_protocol::contract::operation_output(
                "admin.backup.restore",
                &result
            ));
            assert!(!d.replacement_recovery_pending());
            d.core().unwrap();
            assert!(!FAIL_COMMIT_SYNC.get());
            let logs = fs::read_to_string(paths.root.join("logs/worker.v1.jsonl")).unwrap();
            assert!(logs.contains("RESTORE_CLEANUP_PENDING"));
            drop(d);
            recover_replacement(&paths).unwrap();
            assert!(!pending_path(&paths).exists());
            let d = CoreDispatcher::new(&paths, Storage::open(&paths));
            let scopes = d.current_scopes().unwrap();
            assert!(scopes.iter().any(|s| s.name == "saved"));
            assert!(!scopes.iter().any(|s| s.name == "later"));
        }
    }

    #[test]
    fn v1_cleanup_notice_does_not_mask_a_failed_reopen() {
        let (_home, paths) = crate::worker::dispatcher::tests::home();
        let mut d = CoreDispatcher::new(&paths, Storage::open(&paths));
        let id = d
            .create_backup(&paths.root.join("backups"), Kind::Manual)
            .unwrap()
            .backup_id;
        d.close_core();
        fs::write(&paths.database, b"damaged").unwrap();
        d.reopen_core();
        d.local = Err(io::Error::other("environment registration unavailable"));
        FAIL_COMMIT_SYNC.set(true);
        let error = d
            .backups(
                "admin.backup.restore",
                &json!({"backupId":id,"confirmedBackupId":id}),
                false,
            )
            .unwrap_err();
        assert!(!FAIL_COMMIT_SYNC.get());
        assert!(!d.replacement_recovery_pending());
        assert_eq!(error.code, "STORAGE_UNAVAILABLE");
        assert_eq!(error.values.unwrap()["kind"], "Environment");
    }

    #[test]
    fn backup_v1_abandon_after_permission_install_restores_the_old_generation() {
        for existed in [false, true] {
            check_abandon(existed, false);
        }
    }

    #[test]
    fn backup_v1_failed_clear_pending_rolls_back_permissions_and_allows_abandon() {
        check_abandon(true, true);
    }

    fn check_abandon(existed: bool, fail_clear: bool) {
        use crate::worker::dispatcher::tests::home;

        let (_home, paths) = home();
        let d = CoreDispatcher::new(&paths, Storage::open(&paths));
        let saved =
            backup_with_permissions(d.core().unwrap(), &paths, &d.cancel, &d.config().unwrap())
                .unwrap();
        drop(d);
        let old = b"damaged original database";
        fs::write(&paths.database, old).unwrap();
        let config = paths.root.join("config.json");
        let policy = paths.root.join("capture/policy.json");
        if existed {
            write_json(&config, &json!({"schemaVersion":1,"revision":7})).unwrap();
            write_json(&policy, &json!({"old":true})).unwrap();
        } else {
            fs::remove_file(&policy).unwrap();
        }
        let settings = || {
            [&config, &policy]
                .map(|path| path.try_exists().unwrap().then(|| fs::read(path).unwrap()))
        };
        let previous = settings();
        let root = paths.root.join("backups");
        let source = root.join(saved.backup_id.to_string()).join(DATABASE);
        let replacement = Replacement::prepare(
            &paths,
            &root,
            &source,
            swap::permissions(&source, &saved.sha256).unwrap().unwrap(),
            ReplacementSource::V1(&saved.persona_scopes),
            false,
        )
        .unwrap();
        prepare_aside(&paths, saved.backup_id).unwrap();
        // Install all files, leaving the outer restore decision pending.
        let installed = replacement.install(&paths, None, || {
            assert_ne!(fs::read(&paths.database).unwrap(), old);
            for (path, before) in [&config, &policy].into_iter().zip(&previous) {
                assert_ne!(Some(fs::read(path).unwrap()), *before);
            }
            if fail_clear {
                // Make unlink fail even when the tests run as root.
                let marker = pending_path(&paths);
                let saved = marker.with_extension("saved");
                fs::rename(&marker, &saved)?;
                fs::create_dir(&marker)?;
                let result = clear_pending(&paths).map(drop);
                fs::remove_dir(&marker)?;
                fs::rename(saved, marker)?;
                return result;
            }
            Ok(())
        });
        assert_eq!(installed.is_err(), fail_clear);
        assert!(read_pending(&paths).unwrap().is_some());
        assert!(!paths.database.exists());
        assert_eq!(settings(), previous);
        recover_replacement(&paths).unwrap();
        let mut d = CoreDispatcher::new(&paths, Storage::open(&paths));
        d.backups("admin.backup.restore", &json!({"abandon":true}), false)
            .unwrap();
        assert_eq!(fs::read(&paths.database).unwrap(), old);
        assert_eq!(settings(), previous);
        assert!(!pending_path(&paths).exists());
        assert!(!paths.root.join(swap::ASIDE).exists());

        let id = saved.backup_id;
        d.backups(
            "admin.backup.restore",
            &json!({"backupId":id,"confirmedBackupId":id,"dryRun":false}),
            false,
        )
        .unwrap();
        assert!(d.core().is_ok());
        assert!(config.is_file() && policy.is_file());
        assert!(!pending_path(&paths).exists());
        assert!(!paths.root.join(swap::ASIDE).exists());
    }

    #[test]
    fn v1_list_show_and_preview_report_permission_replacement() {
        use crate::worker::dispatcher::tests::{call, cli, home};

        let (_home, paths) = home();
        let mut d = CoreDispatcher::new(&paths, Storage::open(&paths));
        let mut admin = cli(&mut d, "global-admin");
        let main = call(
            &mut d,
            &mut admin,
            "admin.scope.create",
            json!({"name":"work","allowGeneration":true}),
        );
        let plain = call(
            &mut d,
            &mut admin,
            "admin.backup.create",
            json!({"format":"database","kind":"manual"}),
        );
        assert_eq!(plain["includesScopePermissions"], false);
        let saved =
            backup_with_permissions(d.core().unwrap(), &paths, &d.cancel, &d.config().unwrap())
                .unwrap();
        call(
            &mut d,
            &mut admin,
            "admin.scope.update",
            json!({"scopeId":main["scopeId"],"allowEmbedding":true}),
        );
        let log = call(
            &mut d,
            &mut admin,
            "admin.scope.create",
            json!({"logOf":main["scopeId"]}),
        );
        let mut epochs = d.config().unwrap().value()["scopePermissions"].clone();
        epochs[log["scopeId"].as_str().unwrap()]["captureEpoch"] = json!(Uuid::now_v7());
        assert_eq!(
            swap::permission_changes(&paths, epochs, &d.current_scopes().unwrap()).unwrap(),
            json!({"added":0,"changed":0,"removed":0})
        );
        let list = call(&mut d, &mut admin, "admin.backup.list", json!({}));
        for (id, included) in [
            (plain["backupId"].clone(), false),
            (json!(saved.backup_id), true),
        ] {
            let summary = call(
                &mut d,
                &mut admin,
                "admin.backup.show",
                json!({"backupId":id}),
            );
            assert_eq!(summary["format"], "database");
            assert_eq!(summary["includesScopePermissions"], included);
            assert!(list["items"].as_array().unwrap().contains(&summary));
            let plan = call(
                &mut d,
                &mut admin,
                "admin.backup.restore",
                json!({"backupId":id,"dryRun":true}),
            );
            assert_eq!(plan["backup"], summary);
            let expected = if included {
                json!({"added":0,"changed":1,"removed":1})
            } else {
                Value::Null
            };
            assert_eq!(plan["scopePermissionReplacement"], expected);
        }
        assert_eq!(d.config().unwrap().scope_permissions.len(), 2);
    }

    #[cfg(unix)]
    #[test]
    fn recovery_locks_release_while_an_inherited_descriptor_is_open() {
        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        platform::ensure_private_directory(&paths.root).unwrap();
        platform::ensure_private_directory(&paths.root.join("data")).unwrap();
        let replacement = swap::lock(&paths).unwrap();
        let database = try_database_lock(&paths).unwrap();
        let _inherited = (
            replacement.0.try_clone().unwrap(),
            database.0.try_clone().unwrap(),
        );
        assert!(swap::lock(&paths).is_err());
        assert!(try_database_lock(&paths).is_err());
        drop((replacement, database));
        let _replacement = swap::lock(&paths).unwrap();
        let _database = try_database_lock(&paths).unwrap();
    }

    #[test]
    fn cleanup_removes_only_hidden_backup_and_snapshot_stages() {
        let home = tempfile::tempdir().unwrap();
        cleanup_stages(home.path()).unwrap();
        let root = home.path().join("backups");
        platform::ensure_private_directory(&root).unwrap();
        let id = Uuid::now_v7();
        let stale = [
            platform::private_stage(&root).unwrap().keep(),
            root.join(format!(".{id}")),
            root.join(format!(".delete-{}", Uuid::new_v4())),
        ];
        let kept = [
            root.join(id.to_string()),
            root.join(".delete-other"),
            root.join(".keep"),
        ];
        for path in stale.iter().chain(&kept) {
            fs::create_dir_all(path).unwrap();
            fs::write(path.join("contents"), "test").unwrap();
        }
        #[cfg(unix)]
        let link = {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&stale[0], fs::Permissions::from_mode(0o000)).unwrap();
            fs::set_permissions(&stale[1], fs::Permissions::from_mode(0o500)).unwrap();
            let path = root.join(format!(".{}", Uuid::new_v4()));
            std::os::unix::fs::symlink(&kept[0], &path).unwrap();
            path
        };
        cleanup_stages(home.path()).unwrap();
        assert!(stale.iter().all(|path| !path.exists()));
        assert!(kept.iter().all(|path| path.join("contents").exists()));
        #[cfg(unix)]
        assert!(link.is_symlink());
    }

    #[cfg(unix)]
    #[test]
    fn deletes_inaccessible_backup_directories_without_following_links() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        platform::ensure_private_directory(&paths.root).unwrap();
        let root = paths.root.join("backups");
        platform::ensure_private_directory(&root).unwrap();
        let mut dispatcher = CoreDispatcher::new(&paths, Storage::RestorePending);
        let target = home.path().join("outside-backups");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("keep"), b"sentinel").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o500)).unwrap();
        for mode in [0o000, 0o500] {
            let id = Uuid::now_v7();
            let path = root.join(id.to_string());
            fs::create_dir(&path).unwrap();
            fs::write(path.join(DATABASE), b"corrupt").unwrap();
            symlink(&target, path.join(INVENTORY)).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
            let result = dispatcher
                .backups("admin.backup.delete", &json!({"backupId":id}), false)
                .unwrap();
            assert_eq!(result["status"], "removed");
            assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
        }
        let id = Uuid::now_v7();
        symlink(&target, root.join(id.to_string())).unwrap();
        dispatcher
            .backups("admin.backup.delete", &json!({"backupId":id}), false)
            .unwrap();
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o500
        );
        assert_eq!(fs::read(target.join("keep")).unwrap(), b"sentinel");
        fs::set_permissions(&target, fs::Permissions::from_mode(0o700)).unwrap();
    }
}
