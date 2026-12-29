//! Single-persona deletion shares the scope ownership checks and durable
//! publication point with recovery of incomplete imports.
use super::{
    CoreDispatcher, DispatchError, DispatchResult, Journal, PlatformPaths, State, Store, Targets,
    Value, bindings, config, conflict, damaged, disk, json, persona, platform,
};
use crate::worker::dispatcher::{admin::config_error, persona::missing};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};
use uuid::Uuid;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Deletion {
    persona_id: String,
    revision: i64,
    // Signed record hashes, never conversation bodies.
    turns: Vec<(String, String)>,
}

fn blocked(kind: &str, message: &'static str) -> DispatchError {
    let mut error = conflict(message);
    error.values = Some(Box::new(json!({"kind":kind})));
    error
}

fn busy() -> DispatchError {
    blocked(
        "PersonaBusy",
        "Wait for persona learning or forgetting to finish and retry",
    )
}

fn pending() -> DispatchError {
    blocked(
        "ArchivalPending",
        "Finish the pending archive with memnive persona recover",
    )
}

fn settings(paths: &PlatformPaths) -> DispatchResult<config::Config> {
    Ok(config::read_optional(&paths.root.join("config.json"))
        .map_err(config_error)?
        .unwrap_or_default())
}

// A lost creation receipt or missing database must not strand the remaining
// files. Only a readable SDK database can authorize removal of private scopes.
fn inspect(dir: &Path) -> DispatchResult<State> {
    platform::validate_private_directory(dir).map_err(|_| damaged())?;
    let receipt = persona::read_creation(dir).map_err(|_| damaged())?;
    let has_db = platform::present(&dir.join("persona.db")).map_err(|_| damaged())?;
    for name in [
        "persona.db",
        "persona.db-shm",
        "persona.db-wal",
        "persona.db-journal",
    ] {
        let path = dir.join(name);
        if platform::present(&path).map_err(|_| damaged())? {
            platform::read_private_sqlite_file(&path).map_err(|_| damaged())?;
        }
    }
    Ok(State {
        complete: receipt.as_ref().is_some_and(|r| r.complete),
        background_count: receipt.as_ref().map_or(0, |r| r.background_count),
        input_hash: receipt.map(|r| r.input_hash),
        has_db,
        scopes: Vec::new(),
    })
}

pub(super) fn target_state(dir: &Path) -> DispatchResult<State> {
    let mut state = inspect(dir)?;
    if state.has_db {
        state.scopes = bindings(dir)?;
    }
    Ok(state)
}

// Check persisted leases and SDK tombstones left by an interrupted Worker.
// The SDK binding inspection has already checked the shared database version.
fn check_idle(dir: &Path) -> DispatchResult<()> {
    let db = Connection::open_with_flags(dir.join("persona.db"), OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|_| damaged())?;
    let version: i64 = db
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(|_| damaged())?;
    if version != 0
        && db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM learning_lease WHERE expires_at > ?)
             OR EXISTS(SELECT 1 FROM forgotten_input WHERE memory_cleaned = 0)",
                [chrono::Utc::now().timestamp_millis()],
                |row| row.get::<_, bool>(0),
            )
            .map_err(|_| damaged())?
    {
        return Err(busy());
    }
    Ok(())
}

impl Deletion {
    fn review(
        paths: &PlatformPaths,
        store: &Store,
        settings: &config::Config,
        id: &str,
    ) -> DispatchResult<(Self, Value)> {
        if !persona::valid_id(id) {
            return Err(crate::worker::dispatcher::invalid("Invalid persona ID"));
        }
        if paths.archival_pending().map_err(disk)? {
            return Err(pending());
        }
        if !store.permits_learning(id).map_err(disk)? {
            return Err(busy());
        }
        let root = paths.root.join("personas");
        let dir = root.join(id);
        let directory = if platform::present(&root).map_err(disk)? {
            platform::validate_private_directory(&root).map_err(disk)?;
            platform::present(&dir)
                .map_err(disk)?
                .then(|| inspect(&dir))
                .transpose()?
        } else {
            None
        };
        let mut turns = store
            .pending_persona_turns_locked()
            .map_err(disk)?
            .remove(id)
            .unwrap_or_default();
        turns.sort_unstable();
        let home = settings.persona_id.as_deref() == Some(id);
        let pins = settings
            .persona_directories
            .values()
            .filter(|v| v.as_deref() == Some(id))
            .count();
        let learning = settings.persona_learning.contains_key(id);
        let embedding = settings.persona_embedding.contains_key(id);
        if directory.is_none() && !home && pins == 0 && !learning && !embedding && turns.is_empty()
        {
            return Err(missing());
        }
        let deletion = Self {
            persona_id: id.to_owned(),
            revision: settings.revision,
            turns,
        };
        let digest = crate::encoding::sha256_hex(serde_json::to_vec(&(&deletion, &directory))?);
        let result = json!({
            "personaId":id, "configRevision":settings.revision, "deleteDigest":digest,
            "archivePath":paths.root.join("discarded-personas").join("deleted").join("<uuid>").display().to_string(),
            "directoryPresent":directory.is_some(), "homeDefault":home, "directoryPins":pins,
            "learningPermission":learning, "embeddingPermission":embedding, "pendingTurns":deletion.turns.len(),
        });
        Ok((deletion, result))
    }

    pub(super) fn check_targets(
        &self,
        targets: &Targets,
        dirs: &BTreeMap<String, PathBuf>,
    ) -> DispatchResult<()> {
        let id = &self.persona_id;
        if !persona::valid_id(id)
            || targets.keys().any(|key| key != id)
            || dirs.contains_key(id) != targets.contains_key(id)
            || !(0..config::MAX_REVISION).contains(&self.revision)
        {
            return Err(damaged());
        }
        Ok(())
    }

    pub(super) fn finish(&self, paths: &PlatformPaths) -> DispatchResult<()> {
        let id = &self.persona_id;
        let mut config = settings(paths)?;
        let store = Store::local(paths).map_err(disk)?;
        // On replay, only previously reviewed records may still be present.
        let remaining = store
            .pending_persona_turns_locked()
            .map_err(disk)?
            .remove(id)
            .unwrap_or_default();
        if remaining
            .iter()
            .any(|turn| self.turns.binary_search(turn).is_err())
        {
            return Err(conflict("Persona turns changed during archival"));
        }
        if config.revision < self.revision {
            return Err(conflict("Persona settings changed during archival"));
        }
        // A later revision may belong to an unrelated update. Only skip
        // publication when the revision advanced and all references are gone.
        if config.revision == self.revision
            || config.selected_personas().any(|selected| selected == id)
            || config.persona_learning.contains_key(id)
            || config.persona_embedding.contains_key(id)
        {
            if config.revision >= config::MAX_REVISION {
                return Err(conflict("Configuration revision is exhausted"));
            }
            if config.persona_id.as_ref() == Some(id) {
                config.persona_id = None;
            }
            config
                .persona_directories
                .retain(|_, pin| pin.as_ref() != Some(id));
            config.persona_learning.remove(id);
            config.persona_embedding.remove(id);
            config.revision += 1;
            config::prepare_save(&paths.root.join("config.json"), &config)
                .map_err(config_error)?
                .commit()
                .map_err(config_error)?;
        }
        for (key, _) in remaining {
            store
                .retire_pending_persona_turn_locked(&key)
                .map_err(disk)?;
        }
        store
            .retire_persona_links_locked(id)
            .map_err(|_| damaged())?;
        Ok(())
    }
}

#[cfg(feature = "cli")]
impl crate::Worker {
    /// Inspect the target without starting delivery, recovery or learning.
    pub fn preview_persona_delete(
        paths: &PlatformPaths,
        id: &str,
    ) -> Result<Value, memnive_protocol::error::RpcError> {
        if persona::remote(paths).unwrap_or(true) {
            return Err(crate::worker::dispatcher::denied().into());
        }
        let store = Store::local(paths).map_err(disk)?;
        Ok(Deletion::review(paths, &store, &settings(paths)?, id)?.1)
    }
}

impl CoreDispatcher<'_> {
    pub(in crate::worker::dispatcher) fn delete_persona(&self, input: &Value) -> DispatchResult {
        let id = input["personaId"].as_str().expect("validated persona ID");
        let apply = input["dryRun"] == false;
        let store = Store::local(self.paths).map_err(disk)?;
        if self.learning.active_for(id) {
            return Err(busy());
        }
        if !apply {
            return Ok(Deletion::review(self.paths, &store, &self.config()?, id)?.1);
        }
        let _delivery = self.work.lock_capture_delivery();
        let _links = self.work.lock_persona_links();
        let _queue = self.recovery_lock(&store)?;
        let settings = self.persona_config(input, true)?;
        let changed = || conflict("Persona changed during review");
        let (deletion, mut result) = match Deletion::review(self.paths, &store, &settings, id) {
            Err(error) if error.code == "NOT_FOUND" => return Err(changed()),
            result => result?,
        };
        if input["expectedDeleteDigest"] != result["deleteDigest"] {
            return Err(changed());
        }
        let mut targets = Targets::new();
        if result["directoryPresent"] == true {
            let dir = self.paths.root.join("personas").join(id);
            let observed = target_state(&dir)?;
            if observed.has_db {
                check_idle(&dir)?;
            }
            targets.insert(id.to_owned(), observed);
        }
        let journal = Journal {
            archive_id: Uuid::now_v7(),
            targets,
            deletion: Some(deletion),
        };
        let core = self.core()?;
        let scopes = journal.verify(self.paths, core, false)?;
        store
            .check_persona_links_locked(id)
            .map_err(|_| conflict("Cannot verify persona links before archival"))?;
        if !store.permits_learning(id).map_err(disk)? {
            return Err(busy());
        }
        self.cancel.check()?;
        let _publish = self.work.publish_config();
        journal.publish(self.paths).map_err(disk)?;
        self.work
            .lock()
            .background_scopes
            .retain(|_, owner| owner != id);
        let archived = journal
            .finish(self.paths, core, scopes)
            .map_err(|_| pending())?;
        result["archivePath"] = archived["archivePath"].clone();
        result["configRevision"] = json!(settings.revision + 1);
        Ok(result)
    }
}

#[cfg(test)]
fn test_dispatcher(paths: &PlatformPaths) -> CoreDispatcher<'_> {
    use crate::{keys::MemoryKeyStore, worker::storage::Storage};
    MemoryKeyStore::for_home(&paths.home)
        .unwrap()
        .ensure_base_keys()
        .unwrap();
    let d = CoreDispatcher::new(paths, Storage::open(paths));
    d.create_persona(&json!({"personaId":"mira","dryRun":false,
        "seedJson":json!({"name":"mira","profile":"test","beliefs":[]}).to_string()}))
        .unwrap();
    config::select_persona(paths, Some("mira"));
    d
}

#[cfg(test)]
fn publish_deletion(paths: &PlatformPaths, store: &Store, settings: &config::Config) -> Journal {
    let (deletion, _) = Deletion::review(paths, store, settings, "mira").unwrap();
    let state = target_state(&paths.root.join("personas/mira")).unwrap();
    let journal = Journal {
        archive_id: Uuid::now_v7(),
        targets: [("mira".to_owned(), state)].into(),
        deletion: Some(deletion),
    };
    journal.publish(paths).unwrap();
    journal
}

#[test]
fn persona_delete_replays_after_config_publication_without_bumping_twice() {
    let home = tempfile::tempdir().unwrap();
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    let d = test_dispatcher(&paths);
    let scope = d.initialize_persona("mira").unwrap();
    let settings = d.config().unwrap();
    let store = Store::local(&paths).unwrap();
    let _queue = store.lock().unwrap();
    let journal = publish_deletion(&paths, &store, &settings);
    assert!(journal.targets["mira"].scopes.contains(&scope));
    journal.deletion.as_ref().unwrap().finish(&paths).unwrap();
    assert!(paths.incomplete_journal().exists());
    let core = d.core().unwrap();
    super::resume_locked(&paths, core).unwrap();
    assert!(!paths.incomplete_journal().exists());
    assert!(
        journal
            .archive(&paths)
            .join("personas/mira/persona.db")
            .is_file()
    );
    assert!(d.config().unwrap().persona_id.is_none());
    assert_eq!(d.config().unwrap().revision, settings.revision + 1);
    assert!(
        core.list_scopes(&d.cancel)
            .unwrap()
            .iter()
            .all(|s| s.id.as_bytes() != scope.as_bytes())
    );
}

#[test]
fn persona_delete_replays_after_unrelated_config_change_before_cleanup() {
    let home = tempfile::tempdir().unwrap();
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    let d = test_dispatcher(&paths);
    let store = Store::local(&paths).unwrap();
    let _queue = store.lock().unwrap();
    let file = paths.root.join("config.json");
    let mut settings = d.config().unwrap();
    let pin = platform::directories::match_key(home.path()).unwrap();
    settings
        .persona_directories
        .insert(pin, Some("mira".into()));
    settings.persona_learning.insert("mira".into(), true);
    settings.persona_embedding.insert("mira".into(), false);
    config::save(&file, &settings).unwrap();
    let journal = publish_deletion(&paths, &store, &settings);

    // Another writer advances the revision before recovery sees the journal.
    settings.revision += 1;
    settings.wait_hours = Some(12);
    settings.persona_learning.insert("yuki".into(), true);
    config::save(&file, &settings).unwrap();
    super::resume_locked(&paths, d.core().unwrap()).unwrap();

    let saved = d.config().unwrap();
    assert_eq!(saved.revision, settings.revision + 1);
    assert_eq!(saved.wait_hours, Some(12));
    assert!(saved.learns("yuki"));
    assert!(saved.persona_id.is_none());
    assert!(saved.persona_directories.is_empty());
    assert!(!saved.persona_learning.contains_key("mira"));
    assert!(!saved.persona_embedding.contains_key("mira"));
    assert!(!paths.incomplete_journal().exists());
    assert!(
        journal
            .archive(&paths)
            .join("personas/mira/persona.db")
            .is_file()
    );
}

#[test]
fn persona_delete_replay_guards_revision_rollback_and_exhaustion() {
    let home = tempfile::tempdir().unwrap();
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    let d = test_dispatcher(&paths);
    let store = Store::local(&paths).unwrap();
    let _queue = store.lock().unwrap();
    let file = paths.root.join("config.json");
    let mut settings = d.config().unwrap();
    publish_deletion(&paths, &store, &settings);
    let core = d.core().unwrap();
    for revision in [settings.revision - 1, config::MAX_REVISION] {
        settings.revision = revision;
        config::save(&file, &settings).unwrap();
        let error = super::resume_locked(&paths, core).unwrap_err();
        assert_eq!(error.code, "CONFLICT");
        assert_eq!(d.config().unwrap().value(), settings.value());
        assert!(paths.incomplete_journal().exists());
        assert!(paths.root.join("personas/mira/persona.db").is_file());
    }

    // An already published cleanup needs no further revision, even at MAX.
    settings.persona_id = None;
    config::save(&file, &settings).unwrap();
    super::resume_locked(&paths, core).unwrap();
    assert_eq!(d.config().unwrap().value(), settings.value());
    assert!(!paths.incomplete_journal().exists());
}

#[test]
fn persona_delete_rejects_bad_link_index_before_publishing() {
    let home = tempfile::tempdir().unwrap();
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    let d = test_dispatcher(&paths);
    let plan = d
        .delete_persona(&json!({"personaId":"mira","dryRun":true}))
        .unwrap();
    let request = json!({"personaId":"mira","dryRun":false,
        "expectedConfigRevision":plan["configRevision"],"expectedDeleteDigest":plan["deleteDigest"]});
    let index = paths.root.join("capture/persona-links.v1.sqlite");
    let before = d.config().unwrap().value();
    for schema in [
        None,
        Some("PRAGMA user_version = 999"),
        Some("PRAGMA user_version = 2"),
    ] {
        if let Some(sql) = schema {
            config::write_secure(&index, b"").unwrap();
            Connection::open(&index)
                .unwrap()
                .execute_batch(sql)
                .unwrap();
        } else {
            config::write_secure(&index, b"not a SQLite database").unwrap();
        }
        let error = d.delete_persona(&request).unwrap_err();
        assert_eq!(error.code, "CONFLICT");
        assert!(!paths.incomplete_journal().exists(), "{schema:?}");
        assert!(!paths.root.join("discarded-personas").exists());
        assert!(paths.root.join("personas/mira/persona.db").is_file());
        assert_eq!(d.config().unwrap().value(), before);
    }
}
