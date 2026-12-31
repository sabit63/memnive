//! Durable archival for incomplete imports and explicit deletion. Only the
//! persona database can establish which private scopes belong to a target.
mod delete;

use super::{
    CoreDispatcher, DispatchError, DispatchResult, Store, Value, confirmation, conflict, json,
};
use crate::{
    platform::{self, PlatformPaths, config, persona},
    worker::{
        dispatcher::backups::{sync_directory, write_json},
        storage::Storage,
    },
};
use memnive_core::{Cancel, Core, ScopeId};
use psynive_core::SharedPersona;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    fs, io,
    path::{Path, PathBuf},
};
use uuid::Uuid;

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct State {
    input_hash: Option<String>,
    background_count: usize,
    complete: bool,
    has_db: bool,
    scopes: Vec<Uuid>,
}

type Targets = BTreeMap<String, State>;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Journal {
    archive_id: Uuid,
    targets: Targets,
    // Absent in existing incomplete-import journals.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    deletion: Option<delete::Deletion>,
}

fn damaged() -> DispatchError {
    conflict("Cannot verify persona creation or private scope ownership")
}

fn disk(error: io::Error) -> DispatchError {
    DispatchError::internal_with_cause(error)
}

// Replay must still verify ownership after a crash has removed host scopes.
fn bindings(dir: &Path) -> DispatchResult<Vec<Uuid>> {
    inspect_bindings(dir).map_err(|_| damaged())
}

fn inspect_bindings(dir: &Path) -> psynive_core::Result<Vec<Uuid>> {
    let mut scopes: Vec<_> = SharedPersona::inspect_scope_bindings(dir)?
        .into_iter()
        .map(|(scope, _)| Uuid::from_bytes(*scope.as_bytes()))
        .collect();
    scopes.sort_unstable();
    Ok(scopes)
}

fn inspection_error(error: &io::Error) -> DispatchError {
    let mut result = damaged();
    if let Some(entry) = persona::unexpected_entry(error) {
        result.values = Some(Box::new(json!(entry)));
        result.message = entry.to_string().into();
    } else {
        result.message = "Cannot verify persona directory or creation receipt".into();
    }
    result
}

fn directories(root: &Path) -> DispatchResult<BTreeMap<String, PathBuf>> {
    let mut dirs = BTreeMap::new();
    match platform::validate_private_directory(root) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(dirs),
        result => result.map_err(disk)?,
    }
    for entry in fs::read_dir(root).map_err(disk)? {
        let entry = entry.map_err(disk)?;
        let kind = entry.file_type().map_err(disk)?;
        // Finder metadata and other regular files are not persona directories.
        // Never skip links, even when their names look like metadata.
        if kind.is_file() {
            continue;
        }
        let name = entry.file_name();
        let id = name
            .to_str()
            .filter(|id| persona::valid_id(id))
            .ok_or_else(|| inspection_error(&persona::unexpected(None, &name)))?
            .to_owned();
        if !kind.is_dir() {
            return Err(inspection_error(&persona::unexpected(None, &name)));
        }
        dirs.insert(id, entry.path());
    }
    Ok(dirs)
}

fn state(dir: &Path, receipt: Option<persona::Creation>) -> DispatchResult<State> {
    let has_db = dir.join("persona.db").try_exists().map_err(disk)?;
    let complete = receipt.as_ref().is_some_and(|r| r.complete);
    if complete && !has_db {
        return Err(damaged());
    }
    Ok(State {
        complete,
        has_db,
        background_count: receipt.as_ref().map_or(0, |r| r.background_count),
        input_hash: receipt.map(|r| r.input_hash),
        scopes: if has_db { bindings(dir)? } else { Vec::new() },
    })
}

fn candidates(
    paths: &PlatformPaths,
    filter: Option<&str>,
    cancel: &Cancel,
) -> DispatchResult<(Targets, Vec<Value>)> {
    let mut excluded = Vec::new();
    let mut targets = Targets::new();
    for (id, dir) in directories(&paths.root.join("personas"))? {
        cancel.check()?;
        if filter.is_some_and(|target| target != id) {
            continue;
        }
        // A damaged persona can still have undeliverable turns. Keep that
        // review available, but never offer its directory for disposal.
        let observed = persona::inspect_creation(&dir, true)
            .map_err(|e| inspection_error(&e))
            .and_then(|receipt| {
                if receipt.as_ref().is_some_and(|r| r.complete) {
                    Ok(None)
                } else {
                    state(&dir, receipt).map(Some)
                }
            });
        match observed {
            Ok(Some(observed)) => {
                targets.insert(id, observed);
            }
            Ok(None) => {}
            Err(error) => excluded.push(json!({"personaId":id, "reason":error.message})),
        }
    }
    Ok((targets, excluded))
}

fn digest(targets: &Targets, revision: i64) -> DispatchResult<Option<String>> {
    if targets.is_empty() {
        return Ok(None);
    }
    Ok(Some(crate::encoding::sha256_hex(serde_json::to_vec(&(
        targets, revision,
    ))?)))
}

const RETAINED: &str = "retained-persona-scopes.v1.json";

#[derive(Clone, Debug, PartialEq, Eq)]
enum ScopePlan {
    Delete(Vec<ScopeId>),
    Retain(Vec<ScopeId>),
}

fn retained(paths: &PlatformPaths) -> DispatchResult<BTreeSet<Uuid>> {
    let path = paths.root.join(RETAINED);
    if !platform::present(&path).map_err(disk)? {
        return Ok(BTreeSet::new());
    }
    Ok(serde_json::from_reader(
        platform::read_private_file(&path).map_err(disk)?,
    )?)
}

impl CoreDispatcher<'_> {
    // Called under the bundle's delivery, persona-link and queue locks, with
    // no pending archive. Never infer deletion from an unbound scope alone.
    pub(in crate::worker::dispatcher) fn reclaim_retained_persona_scopes(
        &self,
    ) -> DispatchResult<()> {
        let mut pending = retained(self.paths)?;
        if pending.is_empty() {
            return Ok(());
        }
        let mut owned = HashSet::new();
        for dir in directories(&self.paths.root.join("personas"))?.values() {
            self.cancel.check()?;
            match delete::other_bindings(dir)? {
                delete::OwnerBindings::Known(ids) => owned.extend(ids),
                delete::OwnerBindings::Damaged => return Ok(()),
            }
        }
        // Recheck the reserved name in the current database. Missing scopes
        // include those deleted before a previous cleanup was interrupted.
        let core = self.core()?;
        for scope in self.current_scopes()? {
            let id = Uuid::from_bytes(*scope.id.as_bytes());
            if pending.contains(&id)
                && !owned.contains(&id)
                && psynive_core::is_shared_scope_name(&scope.name)
            {
                core.delete_scope(scope.id, &self.cancel)?;
            }
        }
        pending.retain(|id| owned.contains(id));
        let path = self.paths.root.join(RETAINED);
        if pending.is_empty() {
            fs::remove_file(path).map_err(disk)?;
            sync_directory(&self.paths.root).map_err(disk)
        } else {
            write_json(&path, &pending).map_err(disk)
        }
    }
}

fn commit_settings(paths: &PlatformPaths, mut settings: config::Config) -> DispatchResult<()> {
    use crate::worker::dispatcher::admin::config_error;
    if settings.revision >= config::MAX_REVISION {
        return Err(conflict("Configuration revision is exhausted"));
    }
    settings.revision += 1;
    config::prepare_save(&paths.root.join("config.json"), &settings)
        .map_err(config_error)?
        .commit()
        .map_err(config_error)
}

impl Journal {
    fn namespace(&self) -> &'static str {
        if self.deletion.is_some() {
            "deleted"
        } else {
            "incomplete"
        }
    }

    fn archive(&self, paths: &PlatformPaths) -> PathBuf {
        paths
            .root
            .join("discarded-personas")
            .join(self.namespace())
            .join(self.archive_id.to_string())
    }

    // Verify every owner before the first deletion, including other unfinished
    // imports and directories already moved by an interrupted attempt.
    fn verify(
        &self,
        paths: &PlatformPaths,
        core: &Core,
        replay: bool,
    ) -> DispatchResult<ScopePlan> {
        let mut dirs = directories(&paths.root.join("personas"))?;
        if replay {
            let archive = self.archive(paths);
            platform::validate_private_directory(archive.parent().expect("archive namespace"))
                .map_err(disk)?;
            platform::validate_private_directory(&archive).map_err(disk)?;
            platform::validate_private_directory(&archive.join("personas")).map_err(disk)?;
            for (id, dir) in directories(&archive.join("personas"))? {
                if !self.targets.contains_key(&id) || dirs.insert(id, dir).is_some() {
                    return Err(damaged());
                }
            }
        }
        if let Some(deletion) = &self.deletion {
            deletion.check_targets(&self.targets, &dirs)?;
            if self.targets.is_empty() {
                return Ok(ScopePlan::Delete(Vec::new()));
            }
        } else if self.targets.is_empty() || self.targets.keys().any(|id| !dirs.contains_key(id)) {
            return Err(damaged());
        }
        let cancel = Cancel::new();
        let live: BTreeMap<_, _> = core
            .list_scopes(&cancel)?
            .into_iter()
            .map(|scope| (scope.id, psynive_core::is_shared_scope_name(&scope.name)))
            .collect();
        let mut owned = HashSet::new();
        let mut remove = Vec::new();
        // A new incomplete-import discard still requires a clean inventory.
        // Explicit deletion and published decisions only need other owners
        // for scopes that would actually be removed.
        let check_bindings_only = self.deletion.is_some() || replay;
        for (id, dir) in &dirs {
            let target = self.targets.get(id);
            if check_bindings_only && target.is_none() {
                continue;
            }
            let observed = if self.deletion.is_some() {
                delete::target_state(dir)?
            } else {
                let receipt =
                    persona::inspect_creation(dir, true).map_err(|e| inspection_error(&e))?;
                state(dir, receipt)?
            };
            if target.is_some_and(|expected| {
                (self.deletion.is_none() && observed.complete) || expected != &observed
            }) {
                return Err(damaged());
            }
            for scope in observed.scopes {
                let scope = ScopeId::from_bytes(*scope.as_bytes());
                if !owned.insert(scope) {
                    return Err(damaged());
                }
                match live.get(&scope) {
                    Some(true) if target.is_some() => remove.push(scope),
                    Some(true) => {}
                    None if replay && target.is_some() => {}
                    _ => return Err(damaged()),
                }
            }
        }
        let mut unknown = false;
        if check_bindings_only && !remove.is_empty() {
            for (id, dir) in dirs {
                if self.targets.contains_key(&id) {
                    continue;
                }
                let delete::OwnerBindings::Known(scopes) = delete::other_bindings(&dir)? else {
                    // Still check the remaining directories for conflicts or transient errors.
                    unknown = true;
                    continue;
                };
                if scopes
                    .iter()
                    .any(|id| owned.contains(&ScopeId::from_bytes(*id.as_bytes())))
                {
                    return Err(damaged());
                }
            }
        }
        Ok(if unknown {
            ScopePlan::Retain(remove)
        } else {
            ScopePlan::Delete(remove)
        })
    }

    // References gate publication only. After publication, scopes may
    // already be gone and new, unrelated forgets cannot undo the decision.
    fn check_references(&self, store: &Store, settings: &config::Config) -> DispatchResult<()> {
        for id in self.targets.keys() {
            if settings.persona_work_boundary.contains_key(id)
                && settings.revision >= config::MAX_REVISION
            {
                return Err(conflict("Configuration revision is exhausted"));
            }
            // The learning guard also checks signed forget intents, quarantined
            // requests and urgent markers published outside the queue lock.
            if settings.selected_personas().any(|selected| selected == id)
                || settings.persona_learning.contains_key(id)
                || settings.persona_embedding.contains_key(id)
                || store.has_pending_persona_turn(id).map_err(disk)?
                || !store.permits_learning(id).map_err(disk)?
            {
                return Err(conflict(
                    "Incomplete persona is still referenced by settings, turns or pending forgetting",
                ));
            }
        }
        Ok(())
    }

    fn publish(&self, paths: &PlatformPaths) -> io::Result<()> {
        let root = paths.root.join("discarded-personas");
        let namespace = root.join(self.namespace());
        let archive = self.archive(paths);
        if platform::present(&archive)? {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        for dir in [&root, &namespace, &archive, &archive.join("personas")] {
            platform::ensure_private_directory(dir)?;
            sync_directory(dir.parent().expect("archive parent"))?;
        }
        write_json(&paths.incomplete_journal(), self)
    }

    fn finish(&self, paths: &PlatformPaths, core: &Core, scopes: ScopePlan) -> DispatchResult {
        let source = paths.root.join("personas");
        let archive = self.archive(paths);
        let destination = archive.join("personas");
        // Replay can have already moved some targets. Check every remaining
        // move before deleting any scope or moving the first directory.
        let check_destination = |path: &Path| {
            if platform::present(path).map_err(disk)? {
                return Err(damaged());
            }
            Ok(())
        };
        let mut moves = Vec::new();
        for id in self.targets.keys() {
            let live = source.join(id);
            if live.try_exists().map_err(disk)? {
                let archived = destination.join(id);
                check_destination(&archived)?;
                moves.push((live, archived));
            }
        }
        // After journal publication, caller cancellation cannot undo the decision.
        if let Some(deletion) = &self.deletion {
            deletion.finish(paths)?;
        } else {
            // A fork can crash after publishing its boundary but before completing
            // its receipt. Only advance the revision once, even on journal replay.
            let mut settings = delete::settings(paths)?;
            let before = settings.persona_work_boundary.len();
            settings
                .persona_work_boundary
                .retain(|id, _| !self.targets.contains_key(id));
            if settings.persona_work_boundary.len() != before {
                commit_settings(paths, settings)?;
            }
        }
        match scopes {
            ScopePlan::Delete(scopes) => {
                for scope in scopes {
                    core.delete_scope(scope, &Cancel::new())?;
                }
            }
            ScopePlan::Retain(scopes) => {
                // Persist before moving the owner or retiring the journal. A
                // replay after either write can safely merge the same IDs.
                let mut pending = retained(paths)?;
                pending.extend(scopes.iter().map(|s| Uuid::from_bytes(*s.as_bytes())));
                write_json(&paths.root.join(RETAINED), &pending).map_err(disk)?;
            }
        }
        for (live, archived) in moves {
            // Deleting scopes can take time. Recheck before a replacing rename.
            check_destination(&archived)?;
            fs::rename(live, archived).map_err(disk)?;
        }
        sync_directory(&destination).map_err(disk)?;
        if !self.targets.is_empty() {
            sync_directory(&source).map_err(disk)?;
        }
        let journal = paths.incomplete_journal();
        fs::remove_file(&journal).map_err(disk)?;
        sync_directory(journal.parent().expect("journal parent")).map_err(disk)?;
        Ok(json!({"archivePath":archive.display().to_string()}))
    }
}

impl CoreDispatcher<'_> {
    pub(super) fn preview_incomplete(
        &self,
        result: &mut Value,
        filter: Option<&str>,
    ) -> DispatchResult<()> {
        let (targets, excluded) = candidates(self.paths, filter, &self.cancel)?;
        if !excluded.is_empty() {
            result["damagedPersonas"] = Value::Array(excluded);
        }
        result["incompletePersonasDigest"] = json!(digest(&targets, self.config()?.revision)?);
        result["incompletePersonas"] = targets.keys().map(|id| json!({"personaId":id})).collect();
        Ok(())
    }

    pub(super) fn discard_incomplete(&self, store: &Store, input: &Value) -> DispatchResult {
        let _delivery = self.work.lock_capture_delivery();
        let _links = self.work.lock_persona_links();
        let _queue = self.recovery_lock(store)?;
        let settings = self.config()?;
        let (targets, _) = candidates(self.paths, input["personaId"].as_str(), &self.cancel)?;
        if digest(&targets, settings.revision)?
            .as_deref()
            .is_none_or(|expected| input["expectedIncompletePersonasDigest"] != expected)
        {
            return Err(confirmation::rejected(
                "Incomplete personas changed during review",
            ));
        }
        let journal = Journal {
            deletion: None,
            archive_id: Uuid::now_v7(),
            targets,
        };
        let core = self.core()?;
        let scopes = journal.verify(self.paths, core, false)?;
        journal.check_references(store, &settings)?;
        self.cancel.check()?;
        let _publish = self.work.publish_config();
        journal.publish(self.paths).map_err(disk)?;
        journal.finish(self.paths, core, scopes)
    }
}

pub(in crate::worker::dispatcher) fn resume(paths: &PlatformPaths) -> io::Result<()> {
    platform::read_private_sqlite_file(&paths.database)?;
    let Storage::Available { core, .. } = Storage::open(paths) else {
        return Err(io::Error::other(
            "Cannot open memory database for persona recovery",
        ));
    };
    let store = Store::local(paths)?;
    let _queue = store.lock()?;
    resume_locked(paths, &core).map_err(|error| {
        io::Error::other(
            error
                .log_cause
                .map_or_else(|| error.message.into_owned(), String::from),
        )
    })
}

fn read_journal(paths: &PlatformPaths) -> DispatchResult<Journal> {
    let path = paths.incomplete_journal();
    platform::validate_private_directory(path.parent().expect("journal parent")).map_err(disk)?;
    Ok(serde_json::from_reader(
        platform::read_private_file(&path).map_err(disk)?,
    )?)
}

// A damaged journal must not prevent a bundle restore. Only report an archive
// that can be identified from the old decision and verified on disk.
pub(in crate::worker::dispatcher) fn pending_incomplete_archive(
    paths: &PlatformPaths,
) -> Option<PathBuf> {
    let archive = read_journal(paths).ok()?.archive(paths);
    platform::validate_private_directory(archive.parent()?).ok()?;
    platform::validate_private_directory(&archive).ok()?;
    Some(archive)
}

pub(super) fn resume_locked(paths: &PlatformPaths, core: &Core) -> DispatchResult<()> {
    let journal = read_journal(paths)?;
    let scopes = journal.verify(paths, core, true)?;
    journal.finish(paths, core, scopes).map(drop)
}

#[test]
fn persona_recovery_replays_deleted_scopes_and_partial_moves_on_startup() {
    use crate::{keys::MemoryKeyStore, worker::dispatcher::backups::recover_discard};
    let home = tempfile::tempdir().unwrap();
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    MemoryKeyStore::for_home(&paths.home)
        .unwrap()
        .ensure_base_keys()
        .unwrap();
    let d = CoreDispatcher::new(&paths, Storage::open(&paths));
    for id in ["live", "partial"] {
        d.create_persona(&json!({"personaId":id,"dryRun":false,
            "seedJson":json!({"name":id,"profile":"Profile","beliefs":[]}).to_string(),
            "backgroundsJson":json!([{"text":"Orion star atlas"}]).to_string()}))
            .unwrap();
    }
    let personas = paths.root.join("personas");
    platform::ensure_private_directory(&personas.join("empty")).unwrap();
    let dir = personas.join("partial");
    let mut receipt = persona::read_creation(&dir).unwrap().unwrap();
    receipt.complete = false;
    write_json(&dir.join(persona::CREATION_FILE), &receipt).unwrap();
    let journal = Journal {
        deletion: None,
        archive_id: Uuid::now_v7(),
        targets: candidates(&paths, None, &d.cancel).unwrap().0,
    };
    journal.publish(&paths).unwrap();
    let scope = journal.targets["partial"].scopes[0];
    let collision = journal.archive(&paths).join("personas/partial");
    fs::write(&collision, b"obstruction").unwrap();
    let core = d.core().unwrap();
    let scopes = journal.verify(&paths, core, false).unwrap();
    assert!(matches!(&scopes, ScopePlan::Delete(ids) if !ids.is_empty()));
    assert!(journal.finish(&paths, core, scopes.clone()).is_err());
    assert_eq!(journal.verify(&paths, core, false).unwrap(), scopes);
    assert!(personas.join("empty").is_dir());
    fs::remove_file(collision).unwrap();
    d.core()
        .unwrap()
        .delete_scope(ScopeId::from_bytes(*scope.as_bytes()), &d.cancel)
        .unwrap();
    let archived = journal.archive(&paths).join("personas");
    fs::rename(personas.join("empty"), archived.join("empty")).unwrap();
    let intents = paths.root.join("capture/persona/forgetting");
    platform::ensure_private_directory(&paths.root.join("capture")).unwrap();
    platform::ensure_private_directory(&paths.root.join("capture/persona")).unwrap();
    platform::ensure_private_directory(&intents).unwrap();
    let invalid = intents.join(format!("{}.invalid", Uuid::new_v4()));
    fs::write(&invalid, b"corrupt").unwrap();
    assert!(!paths.discard_stage().exists());
    drop(d);
    let pending = paths.root.join("data/restore-pending.json");
    fs::write(&pending, b"{}").unwrap();
    recover_discard(&paths).unwrap();
    assert!(paths.incomplete_journal().is_file());
    assert!(
        fs::read_to_string(paths.root.join("logs/worker.v1.jsonl"))
            .unwrap()
            .contains("Cannot open memory database for persona recovery")
    );
    assert!(dir.is_dir());
    fs::remove_file(pending).unwrap();
    recover_discard(&paths).unwrap();
    recover_discard(&paths).unwrap();
    assert!(!paths.incomplete_journal().exists());
    assert!(archived.join("empty").exists());
    assert!(archived.join("partial/persona.db").is_file());
    assert!(!dir.exists());
    assert!(personas.join("live/persona.db").is_file());
    fs::remove_file(invalid).unwrap();
    let mut d = CoreDispatcher::new(&paths, Storage::open(&paths));
    let backup = d
        .backups(
            "admin.backup.create",
            &json!({"kind":"manual","format":"local-bundle"}),
            false,
        )
        .unwrap();
    assert_eq!(backup["personaCount"], 1);
}

#[test]
fn persona_recovery_retries_a_pending_journal_on_the_live_dispatcher() {
    let home = tempfile::tempdir().unwrap();
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    crate::keys::MemoryKeyStore::for_home(&paths.home)
        .unwrap()
        .ensure_base_keys()
        .unwrap();
    let mut d = CoreDispatcher::new(&paths, Storage::open(&paths));
    let target = paths.root.join("personas/empty");
    platform::ensure_private_directory(&paths.root.join("personas")).unwrap();
    platform::ensure_private_directory(&target).unwrap();
    let journal = Journal {
        deletion: None,
        archive_id: Uuid::now_v7(),
        targets: candidates(&paths, None, &d.cancel).unwrap().0,
    };
    journal.publish(&paths).unwrap();
    let archived = journal.archive(&paths).join("personas/empty");
    fs::write(&archived, b"obstruction").unwrap();
    assert!(
        journal
            .finish(&paths, d.core().unwrap(), ScopePlan::Delete(vec![]))
            .is_err()
    );
    assert!(target.is_dir());
    assert_eq!(fs::read(&archived).unwrap(), b"obstruction");
    assert!(d.persona_recover(&json!({"dryRun":true})).is_err());
    assert!(paths.incomplete_journal().exists());
    assert!(
        fs::read_to_string(paths.root.join("logs/worker.v1.jsonl"))
            .unwrap()
            .contains("admin.persona.recover")
    );
    fs::remove_file(&archived).unwrap();
    let preview = d.persona_recover(&json!({"dryRun":true})).unwrap();
    assert_eq!(preview["incompletePersonas"], json!([]));
    assert!(archived.is_dir());
    assert!(!paths.incomplete_journal().exists());
}

#[test]
fn inspected_bindings_match_live_persona_in_sorted_order() {
    let home = tempfile::tempdir().unwrap();
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    crate::keys::MemoryKeyStore::for_home(&paths.home)
        .unwrap()
        .ensure_base_keys()
        .unwrap();
    let d = CoreDispatcher::new(&paths, Storage::open(&paths));
    d.create_persona(&json!({"personaId":"test","dryRun":false,
        "seedJson":json!({"name":"test","profile":"Profile","beliefs":[]}).to_string(),
        "backgroundsJson":json!([{"text":"Orion star atlas"}]).to_string()}))
        .unwrap();
    d.initialize_persona("test").unwrap();
    let dir = paths.root.join("personas/test");
    let persona = SharedPersona::open(&dir, d.shared_core().unwrap().clone()).unwrap();
    let mut expected: Vec<_> = persona
        .scope_bindings(&d.cancel)
        .unwrap()
        .into_iter()
        .map(|(scope, _)| Uuid::from_bytes(*scope.as_bytes()))
        .collect();
    expected.sort();
    drop(persona);
    assert!(!expected.is_empty());
    assert_eq!(bindings(&dir).unwrap(), expected);
}
