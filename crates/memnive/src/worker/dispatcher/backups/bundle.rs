//! Local snapshots contain originals. Only the authenticated local dispatcher
//! can request them. The SDK inspects live ownership read-only for retained
//! scope cleanup. Snapshot validation opens only the disposable copy.
use super::{
    CoreDispatcher, DATABASE, DispatchError, DispatchResult, INVENTORY, Kind, Storage,
    backup_core_error, backup_io, conflict, digest, digest_into, invalid, records, sync_directory,
    write_json,
};
use crate::{
    canonical::canonical_bytes,
    capture::{Store, persona_links},
    keys::{self, FINGERPRINT_KEY},
    platform::{self, config::ScopePermission},
    worker::{WorkerClient, dispatcher::persona::PARTNER_ID},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use layout::Layout;
use memnive_core::{Cancel, Core};
use psynive_core::{BeliefScope, ScopePurpose, SharedPersona};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    fs, io,
    path::Path,
    sync::Arc,
};
use uuid::Uuid;

mod layout;
mod replacement;
mod restore;

pub(super) use replacement::recover_replacement;

const CONFIG: &str = "persona-config.v1.json";
const LINKS: &str = "capture/persona-links.v1.sqlite";
const REMOTE_SAVE: &str = "capture/remote-save-pending.v1.json";
const DOMAIN: &str = "memnive/local-bundle/manifest/v2";

#[derive(Clone, Copy)]
pub(super) enum BundleOperation {
    Snapshot,
    Restore,
    Discard,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct BackupV2 {
    schema_version: u8,
    backup_id: Uuid,
    kind: Kind,
    format: String,
    application_version: String,
    created_at: String,
    bytes: u64,
    personas: Vec<Persona>,
    files: Vec<Entry>,
    absent: Vec<String>,
    manifest_mac: String,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Entry {
    path: String,
    bytes: u64,
    sha256: String,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Persona {
    id: String,
    notes_scope_id: Option<Uuid>,
    scope_bindings: Vec<Binding>,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Binding {
    scope_id: Uuid,
    purpose: String,
    partner_id: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PersonaConfig {
    persona_id: Option<String>,
    #[serde(default)]
    persona_directories: BTreeMap<String, Option<String>>,
    persona_learning: BTreeMap<String, bool>,
    persona_embedding: BTreeMap<String, bool>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    persona_work_boundary: BTreeMap<String, bool>,
    scope_permissions: BTreeMap<String, ScopePermission>,
}

fn disk(error: &io::Error) -> DispatchError {
    if let Some(entry) = platform::persona::unexpected_entry(error) {
        let mut err = invalid("Unexpected local backup entry");
        err.values = Some(Box::new(json!(entry)));
        return err;
    }
    if matches!(
        error.kind(),
        io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof
    ) {
        invalid("Invalid local backup data")
    } else {
        backup_io(error)
    }
}

fn sqlite(error: &rusqlite::Error) -> DispatchError {
    use rusqlite::{Error, ErrorCode};
    match (error.sqlite_error_code(), error) {
        (Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked), _) => {
            conflict("SQLite database is busy")
        }
        // A missing table yields SQLITE_ERROR (Unknown), even in an intact SQLite file.
        (
            Some(
                ErrorCode::DatabaseCorrupt
                | ErrorCode::NotADatabase
                | ErrorCode::TypeMismatch
                | ErrorCode::ConstraintViolation
                | ErrorCode::Unknown,
            ),
            _,
        )
        | (
            None,
            Error::FromSqlConversionFailure(..)
            | Error::InvalidColumnType(..)
            | Error::InvalidColumnIndex(..)
            | Error::InvalidColumnName(..)
            | Error::QueryReturnedNoRows
            | Error::Utf8Error(..),
        ) => invalid("Cannot snapshot or validate SQLite database"),
        // SQLite diagnostics can quote stored data.
        _ => DispatchError::internal_with_cause("SQLite operation failed"),
    }
}

fn online_backup(source: &Path, target: &Path, cancel: &Cancel) -> DispatchResult<()> {
    use rusqlite::backup::{Backup, StepResult};
    platform::read_private_sqlite_file(source).map_err(|e| disk(&e))?;
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut name = source.as_os_str().to_owned();
        name.push(suffix);
        let sidecar = Path::new(&name);
        if layout::present(sidecar).map_err(|e| disk(&e))? {
            platform::read_private_sqlite_file(sidecar).map_err(|e| disk(&e))?;
        }
    }
    // SQLite NOFOLLOW checks every component, including macOS /var.
    // Resolve only the already validated parent, never the database entry.
    let parent = source
        .parent()
        .expect("database parent")
        .canonicalize()
        .map_err(|e| disk(&e))?;
    let from = Connection::open_with_flags(
        parent.join(source.file_name().expect("database file")),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|e| sqlite(&e))?;
    let pages: i64 = from
        .pragma_query_value(None, "page_count", |row| row.get(0))
        .map_err(|e| sqlite(&e))?;
    if pages == 0 {
        return Err(invalid("Empty SQLite source"));
    }
    let file = platform::open_private_file(target, true).map_err(|e| disk(&e))?;
    {
        let mut to = Connection::open_with_flags(target, OpenFlags::SQLITE_OPEN_READ_WRITE)
            .map_err(|e| sqlite(&e))?;
        let backup = Backup::new(&from, &mut to).map_err(|e| sqlite(&e))?;
        loop {
            cancel.check()?;
            match backup.step(256).map_err(|e| sqlite(&e))? {
                StepResult::Done => break,
                StepResult::More => (),
                _ => return Err(conflict("SQLite database is busy")),
            }
        }
    }
    file.sync_all().map_err(|e| disk(&e))
}

impl CoreDispatcher<'_> {
    pub(super) fn create_bundle(&mut self, root: &Path, kind: Kind) -> DispatchResult {
        self.publish_bundle(root, kind, Self::snapshot_bundle)
            .map(|bundle| bundle.summary())
    }

    fn publish_bundle(
        &mut self,
        root: &Path,
        kind: Kind,
        snapshot: impl FnOnce(&mut Self, &Path) -> DispatchResult<Layout>,
    ) -> DispatchResult<BackupV2> {
        // Learning owns no Core job. A pause cannot drain it, and its commit
        // needs this dispatcher. Reject both manual and pre-restore snapshots
        // before copying a lease that would block learning after restore.
        if self.has_active_learning() {
            return Err(conflict(
                "Persona learning is active. Retry the backup after it finishes.",
            ));
        }
        let key = self.key(FINGERPRINT_KEY)?;
        platform::ensure_private_directory(root).map_err(|e| disk(&e))?;
        let id = Uuid::now_v7();
        let stage = root.join(format!(".{id}"));
        platform::ensure_private_directory(&stage).map_err(|e| disk(&e))?;
        let result = (|| {
            let layout = snapshot(self, &stage)?;
            layout.check_tree(&stage, false).map_err(|e| disk(&e))?;
            let (files, personas) = verify_copy(&stage, &layout, self)?;
            let mut bundle = BackupV2 {
                schema_version: 2,
                backup_id: id,
                kind,
                format: "local-bundle".into(),
                application_version: env!("CARGO_PKG_VERSION").into(),
                created_at: records::date(chrono::Utc::now().timestamp_millis())
                    .as_str()
                    .expect("current date")
                    .into(),
                bytes: files.iter().map(|f| f.bytes).sum(),
                personas,
                files,
                absent: layout.absent,
                manifest_mac: String::new(),
            };
            bundle.sign(&key)?;
            for dir in layout.dirs.iter().rev() {
                sync_directory(&stage.join(dir)).map_err(|e| disk(&e))?;
            }
            write_json(&stage.join(INVENTORY), &bundle).map_err(|e| disk(&e))?;
            self.cancel.check()?;
            fs::rename(&stage, root.join(id.to_string())).map_err(|e| disk(&e))?;
            sync_directory(root).map_err(|e| disk(&e))?;
            Ok(bundle)
        })();
        if result.is_err() {
            let _ = fs::remove_dir_all(stage);
        }
        result
    }

    fn snapshot_bundle(&mut self, stage: &Path) -> DispatchResult<Layout> {
        let client = self.client.clone();
        let _admission = client.as_ref().map(WorkerClient::pause_for_restore);
        self.retry_pending_delivery().map_err(|e| disk(&e))?;
        self.shared_core()?;
        self.jobs.pause();
        let snapshot = self.with_bundle_lock(BundleOperation::Snapshot, |dispatcher, store| {
            dispatcher.copy_locked(stage, store)
        });
        // resume_core would open live personas to refresh background bindings.
        // Neither the database nor its bindings changed during this pause.
        self.jobs.resume(self.shared_core()?);
        self.work.wake_lanes();
        snapshot
    }

    // Pause jobs before taking the delivery gates. A pre-restore snapshot and
    // its replacement must share one uninterrupted Hook admission boundary.
    pub(super) fn with_bundle_lock<T>(
        &mut self,
        purpose: BundleOperation,
        operation: impl FnOnce(&mut Self, &Store) -> DispatchResult<T>,
    ) -> DispatchResult<T> {
        let work = Arc::clone(&self.work);
        let _delivery = work.lock_capture_delivery();
        let _links = work.lock_persona_links();
        let store = Store::local(self.paths).map_err(|e| disk(&e))?;
        let queue = store.lock().map_err(|e| disk(&e))?;
        store.promote_urgent_locked(&queue).map_err(|e| disk(&e))?;
        let archive_unavailable = matches!(purpose, BundleOperation::Restore)
            && matches!(self.storage, Storage::Unavailable { .. });
        let blocked = if archive_unavailable {
            // An unavailable database may be replaced with its incomplete journal.
            let journal = self.paths.incomplete_journal();
            if platform::present(&journal).map_err(|e| disk(&e))? {
                platform::validate_private_directory(journal.parent().expect("journal parent"))
                    .map_err(|e| disk(&e))?;
            }
            platform::present(&self.paths.discard_stage())
        } else if matches!(purpose, BundleOperation::Discard) {
            platform::present(&self.paths.incomplete_journal())
        } else {
            self.paths.archival_pending()
        };
        if blocked.map_err(|e| disk(&e))? {
            return Err(conflict("Persona archival is pending"));
        }
        if !archive_unavailable
            && layout::present(&self.paths.root.join(REMOTE_SAVE)).map_err(|e| disk(&e))?
        {
            return Err(conflict("Remote delivery is pending"));
        }
        operation(self, &store)
    }

    pub(super) fn pre_restore_locked(
        &mut self,
        root: &Path,
        store: &Store,
    ) -> DispatchResult<Uuid> {
        self.publish_bundle(root, Kind::PreRestore, |d, stage| {
            d.copy_locked(stage, store)
        })
        .map(|bundle| bundle.backup_id)
    }

    // Only callers that also archive the original persona files can recover
    // from an incomplete generation. Propagate cancellation, busy and I/O errors.
    pub(super) fn pre_restore_for_archive(
        &mut self,
        root: &Path,
        store: &Store,
    ) -> DispatchResult<Option<Uuid>> {
        match self.pre_restore_locked(root, store) {
            Ok(id) => Ok(Some(id)),
            Err(error) if matches!(error.code.as_ref(), "INVALID_ARGUMENT" | "NOT_FOUND") => {
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    fn copy_locked(&self, stage: &Path, store: &Store) -> DispatchResult<Layout> {
        let root = &self.paths.root;
        let core = self.core()?;
        let layout = Layout::scan(root, true).map_err(|e| {
            let mut error = disk(&e);
            if let Some(incomplete) = e
                .get_ref()
                .and_then(|cause| cause.downcast_ref::<layout::Incomplete>())
            {
                error.message = incomplete.to_string().into();
                error.values = Some(Box::new(json!({
                    "kind": "IncompletePersona", "personaId": incomplete.0
                })));
            }
            error
        })?;
        for name in &layout.files {
            if name.starts_with(layout::FORGETTING) {
                store
                    .check_forget_intent(&root.join(name))
                    .map_err(|e| disk(&e))?;
            }
        }
        self.reclaim_retained_persona_scopes()?;
        let config = self.config()?;
        layout.prepare(stage).map_err(|e| disk(&e))?;
        write_json(
            &stage.join(CONFIG),
            &PersonaConfig {
                persona_id: config.persona_id,
                persona_directories: config.persona_directories,
                persona_learning: config.persona_learning,
                persona_embedding: config.persona_embedding,
                persona_work_boundary: config.persona_work_boundary,
                scope_permissions: config.scope_permissions,
            },
        )
        .map_err(|e| disk(&e))?;
        core.backup(stage.join(DATABASE), &self.cancel)
            .map_err(backup_core_error)?;
        for name in &layout.files {
            self.cancel.check()?;
            let source = root.join(name);
            let target = stage.join(name);
            match name.as_str() {
                DATABASE | CONFIG => (),
                _ if name == LINKS || name.ends_with("/persona.db") => {
                    online_backup(&source, &target, &self.cancel)?;
                }
                _ => {
                    let mut from = platform::read_private_file(&source).map_err(|e| disk(&e))?;
                    let mut to =
                        platform::open_private_file(&target, true).map_err(|e| disk(&e))?;
                    io::copy(&mut from, &mut to).map_err(|e| disk(&e))?;
                    to.sync_all().map_err(|e| disk(&e))?;
                }
            }
        }
        Ok(layout)
    }
}

impl BackupV2 {
    fn summary(&self) -> Value {
        json!({"backupId":self.backup_id,"kind":self.kind,"format":self.format,
            "applicationVersion":self.application_version,"createdAt":self.created_at,
            "bytes":self.bytes,"personaCount":self.personas.len(),"mayContainOriginals":true,
            "includesScopePermissions":true})
    }

    // Authenticate the document as supplied, before normalizing UUIDs or
    // interpreting absent nullable fields. Object member order is immaterial.
    fn payload(mut document: Value) -> Vec<u8> {
        document
            .as_object_mut()
            .expect("manifest object")
            .remove("manifestMac");
        canonical_bytes(&document)
    }

    fn sign(&mut self, key: &[u8; 32]) -> DispatchResult<()> {
        self.manifest_mac = URL_SAFE_NO_PAD.encode(keys::digest(
            key,
            DOMAIN,
            &Self::payload(serde_json::to_value(&*self)?),
        ));
        Ok(())
    }

    pub(super) fn authenticate(
        dispatcher: &CoreDispatcher<'_>,
        bytes: &[u8],
        document: Value,
    ) -> DispatchResult<Self> {
        // Deserialize the original bytes as well to reject duplicate fields.
        let bad = || invalid("Invalid local backup inventory");
        let bundle: Self = serde_json::from_slice(bytes).map_err(|_| bad())?;
        let tag = URL_SAFE_NO_PAD
            .decode(&bundle.manifest_mac)
            .map_err(|_| bad())?;
        if !keys::verify(
            &dispatcher.key(FINGERPRINT_KEY)?,
            DOMAIN,
            &Self::payload(document),
            &tag,
        ) {
            return Err(bad());
        }
        Ok(bundle)
    }

    pub(super) fn inspect(
        &self,
        dispatcher: &CoreDispatcher<'_>,
        root: &Path,
        id: Uuid,
        verify: bool,
    ) -> DispatchResult {
        self.checked_layout(root, id)?;
        if verify {
            let dir = root.join(id.to_string());
            for file in &self.files {
                let (bytes, sha256) = digest(&dir.join(&file.path), &dispatcher.cancel)?;
                if bytes != file.bytes || sha256 != file.sha256 {
                    return Err(invalid("Backup size or SHA-256 does not match"));
                }
            }
        }
        Ok(self.summary())
    }

    fn checked_layout(&self, root: &Path, id: Uuid) -> DispatchResult<Layout> {
        let bad = || invalid("Invalid local backup inventory");
        if self.schema_version != 2 || self.backup_id != id || self.format != "local-bundle" {
            return Err(bad());
        }
        let dir = root.join(id.to_string());
        let layout = Layout::scan(&dir, false).map_err(|e| disk(&e))?;
        layout.check_tree(&dir, true).map_err(|e| disk(&e))?;
        // Comparing in canonical order also rejects duplicates, aliases and missing files.
        if layout.absent != self.absent
            || layout.ids.iter().ne(self.personas.iter().map(|p| &p.id))
            || layout.files.iter().ne(self.files.iter().map(|f| &f.path))
            || self
                .files
                .iter()
                .try_fold(0_u64, |n, f| n.checked_add(f.bytes))
                != Some(self.bytes)
        {
            return Err(bad());
        }
        for file in &self.files {
            if !crate::capture::is_digest(&file.sha256)
                || fs::symlink_metadata(dir.join(&file.path))
                    .map_err(|e| disk(&e))?
                    .len()
                    != file.bytes
            {
                return Err(bad());
            }
        }
        Ok(layout)
    }
}

fn check_sqlite(root: &Path, name: &str) -> DispatchResult<()> {
    let db = Connection::open_with_flags(root.join(name), OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|e| sqlite(&e))?;
    if name == LINKS {
        persona_links::checked_schema_version(&db).map_err(|e| disk(&e))?;
    }
    let integrity: String = db
        .query_row("PRAGMA integrity_check", [], |row| row.get(0))
        .map_err(|e| sqlite(&e))?;
    if integrity != "ok"
        || db
            .prepare("PRAGMA foreign_key_check")
            .map_err(|e| sqlite(&e))?
            .exists([])
            .map_err(|e| sqlite(&e))?
    {
        return Err(invalid("Inconsistent SQLite backup"));
    }
    Ok(())
}

fn verify_copy(
    dir: &Path,
    layout: &Layout,
    dispatcher: &CoreDispatcher<'_>,
) -> DispatchResult<(Vec<Entry>, Vec<Persona>)> {
    let scratch =
        platform::private_stage(dir.parent().expect("backup root")).map_err(|e| disk(&e))?;
    let copy = scratch.path();
    let (files, _) = copy_checked(dir, copy, layout, dispatcher, None)?;
    let core = Arc::new(Core::open(copy.join(DATABASE)).map_err(backup_core_error)?);
    let scopes = core.list_scopes(&dispatcher.cancel)?;
    let personas = bindings(copy, &core, &scopes, layout, &dispatcher.cancel)?;
    Ok((files, personas))
}

fn copy_checked(
    dir: &Path,
    copy: &Path,
    layout: &Layout,
    dispatcher: &CoreDispatcher<'_>,
    expected: Option<&[Entry]>,
) -> DispatchResult<(Vec<Entry>, PersonaConfig)> {
    layout.prepare(copy).map_err(|e| disk(&e))?;
    let cancel = &dispatcher.cancel;
    let mut files = Vec::new();
    for name in &layout.files {
        let mut target =
            platform::open_private_file(&copy.join(name), true).map_err(|e| disk(&e))?;
        let (bytes, sha256) = digest_into(&dir.join(name), cancel, &mut target)?;
        files.push(Entry {
            path: name.clone(),
            bytes,
            sha256,
        });
    }
    if expected.is_some_and(|entries| files != entries) {
        return Err(invalid("Backup size or SHA-256 does not match"));
    }
    let store = Store::local(dispatcher.paths).map_err(|e| disk(&e))?;
    for name in &layout.files {
        cancel.check()?;
        if name == DATABASE || name == LINKS || name.ends_with("/persona.db") {
            check_sqlite(copy, name)?;
        } else if name.starts_with(layout::FORGETTING) {
            store
                .check_forget_intent(&copy.join(name))
                .map_err(|e| disk(&e))?;
        }
    }
    let config: PersonaConfig = serde_json::from_reader(
        platform::read_private_file(&copy.join(CONFIG)).map_err(|e| disk(&e))?,
    )?;
    // The home default is local, but a directory can stay pinned to a server persona offline.
    if config
        .persona_id
        .as_ref()
        .is_some_and(|id| !layout.ids.contains(id))
    {
        return Err(invalid("Selected persona is missing"));
    }
    if config
        .persona_directories
        .values()
        .flatten()
        .any(|id| !platform::persona::valid_id(id))
    {
        return Err(invalid("Invalid directory persona ID"));
    }
    Ok((files, config))
}

// A structurally sound SQLite file can still contain invalid SDK data.
// Keep transient SDK failures distinct from an unusable persona snapshot.
pub(super) fn persona_error(error: psynive_core::Error) -> DispatchError {
    use psynive_core::Error;
    match error {
        Error::Memory(memnive_core::Error::UnknownScope) => {
            invalid("Missing persona Scope binding")
        }
        Error::Sqlite(error) => sqlite(&error),
        Error::Json(_)
        | Error::UnsupportedSchema { .. }
        | Error::PersonaMissing
        | Error::MemoryMissing => invalid("Invalid persona database"),
        other => other.into(),
    }
}

fn bindings(
    copy: &Path,
    core: &Arc<Core>,
    scopes: &[memnive_core::Scope],
    layout: &Layout,
    cancel: &Cancel,
) -> DispatchResult<Vec<Persona>> {
    let mut private: HashSet<_> = scopes
        .iter()
        .filter(|s| !crate::scope_host::is_work_scope(&s.name))
        .map(|s| s.id)
        .collect();
    let mut personas = Vec::new();
    for id in &layout.ids {
        let sdk = SharedPersona::open(&copy.join("personas").join(id), Arc::clone(core))
            .map_err(persona_error)?;
        sdk.seed().map_err(persona_error)?;
        let mut persona = Persona {
            id: id.clone(),
            notes_scope_id: None,
            scope_bindings: Vec::new(),
        };
        for (scope, purpose) in sdk.scope_bindings(cancel).map_err(persona_error)? {
            if !private.remove(&scope) {
                return Err(invalid("Missing or duplicate persona Scope"));
            }
            let scope_id = Uuid::from_bytes(*scope.as_bytes());
            let (purpose, partner_id) = match purpose {
                ScopePurpose::Conversation(p) => ("conversation", Some(p)),
                ScopePurpose::Notes(p) => {
                    if p == PARTNER_ID {
                        persona.notes_scope_id = Some(scope_id);
                    }
                    ("notes", Some(p))
                }
                ScopePurpose::Background(BeliefScope::Global) => ("background", None),
                ScopePurpose::Background(BeliefScope::Partner(p)) => ("background", Some(p)),
                _ => return Err(invalid("Unsupported persona Scope purpose")),
            };
            persona.scope_bindings.push(Binding {
                scope_id,
                purpose: purpose.into(),
                partner_id,
            });
        }
        persona.scope_bindings.sort_by_key(|b| b.scope_id);
        personas.push(persona);
    }
    if !private.is_empty() {
        return Err(invalid("Unbound persona Scope"));
    }
    Ok(personas)
}

#[cfg(test)]
mod tests;
