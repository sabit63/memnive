use super::{
    CoreDispatcher, DispatchError, DispatchResult, Home, PARTNER_ID, Store, check_seed_name,
    config, conflict, context, ensure_private_directory, invalid, validate_private_directory,
};
use crate::platform::PlatformPaths;
use crate::platform::persona::{CREATION_FILE, Creation, read_creation};
use psynive_core::{BackgroundsJson, Psynive, Seed};
use serde_json::{Value, json};
#[cfg(test)]
use std::fs;
use std::{
    fs::File,
    io,
    path::{Path, PathBuf},
};

pub(super) fn pending(dir: &Path) -> io::Result<bool> {
    Ok(read_creation(dir)?.is_none_or(|state| !state.complete))
}

pub(super) fn count(dir: &Path) -> DispatchResult<usize> {
    read_creation(dir)
        .map_err(DispatchError::internal_with_cause)?
        .filter(|state| state.complete)
        .map(|state| state.background_count)
        .ok_or_else(super::missing)
}

fn background_error(index: Option<usize>, partner: bool) -> DispatchError {
    let mut error = invalid("Invalid backgrounds JSON");
    error.values = Some(Box::new(json!({
        "kind": if partner { "BackgroundPartner" } else { "InvalidBackground" },
        "index": index,
    })));
    error
}

fn check_previous_persona(store: &Store, id: &str) -> DispatchResult<config::Config> {
    let config = config::read_optional(&store.paths().root.join("config.json"))
        .map_err(super::super::admin::config_error)?
        .unwrap_or_default();
    let (kind, message) = if config.embeds(id) {
        (
            "ExistingEmbeddingPermission",
            "Revoke the previous persona's embedding permission first",
        )
    } else if config.learns(id) {
        (
            "ExistingLearningPermission",
            "Revoke the previous persona's learning permission first",
        )
    } else if config.persona_work_boundary.contains_key(id) {
        (
            "ExistingWorkBoundary",
            "Clear the previous persona's work boundary first",
        )
    } else if config.persona_id.as_deref() == Some(id) {
        (
            "ExistingPersonaSelection",
            "Clear the previous persona selection first",
        )
    } else if config
        .persona_directories
        .values()
        .any(|selected| selected.as_deref() == Some(id))
    {
        (
            "ExistingPersonaDirectorySelection",
            "Clear the previous persona's directory selection first",
        )
    } else if store
        .has_pending_persona_turn(id)
        .map_err(DispatchError::internal_with_cause)?
    {
        (
            "PendingPersonaTurns",
            "The previous persona has pending turns",
        )
    } else {
        return Ok(config);
    };
    let mut error = conflict(message);
    error.values = Some(Box::new(json!({"kind":kind,"personaId":id})));
    Err(error)
}

pub(super) struct Destination {
    dir: PathBuf,
    pub(super) new: bool,
    pub(super) state: Creation,
}

struct Import {
    destination: Destination,
    seed: Seed,
    documents: BackgroundsJson,
    icon: Option<super::icon::Icon>,
    total_bytes: usize,
}

pub(super) fn context_too_long() -> DispatchError {
    let mut error =
        invalid("The fixed persona context is too long. Shorten the seed or learning direction.");
    error.values = Some(Box::new(json!({"kind":"SeedContextTooLong"})));
    error
}

pub(super) fn validate_seed(seed: &Seed) -> DispatchResult<()> {
    check_seed_name(&seed.name)?;
    Psynive::seed_fit(seed)?;
    if !context::seed_fits(seed) {
        return Err(context_too_long());
    }
    Ok(())
}

impl Import {
    fn plan(paths: &PlatformPaths, input: &Value) -> DispatchResult<Self> {
        let id = input["personaId"]
            .as_str()
            .ok_or_else(|| invalid("Missing persona ID"))?;
        let seed_json = input["seedJson"]
            .as_str()
            .ok_or_else(|| invalid("Missing seed"))?;
        let seed: Seed =
            serde_json::from_str(seed_json).map_err(|_| invalid("Invalid seed JSON"))?;
        validate_seed(&seed)?;
        let source = input["backgroundsJson"].as_str();
        let documents = BackgroundsJson::parse(source.unwrap_or("[]").as_bytes())
            .map_err(|error| background_error(super::compat::background_index(&error), false))?;
        // Preserve the original order and duplicates for identity and diagnostics.
        // The SDK has already validated the array and removed duplicate documents.
        let original = source.map(serde_json::from_str::<Vec<Value>>).transpose()?;
        if let Some(index) = original.as_ref().and_then(|a| {
            a.iter()
                .position(|b| b["partner_id"].as_str().is_some_and(|p| p != PARTNER_ID))
        }) {
            return Err(background_error(Some(index), true));
        }
        let icon = match input.get("icon") {
            None => None,
            Some(Value::String(encoded)) => Some(super::icon::convert(encoded)?),
            Some(_) => return Err(super::icon::invalid_icon()),
        };
        let mut inputs = vec![
            serde_json::to_value(&seed)?,
            original.map_or(Value::Null, Value::Array),
        ];
        // Keep receipts from before icons valid for the same two inputs.
        if let Some(icon) = &icon {
            inputs.push(json!(icon.source_sha256));
        }
        let mut identity = Value::Array(inputs);
        identity.sort_all_objects();
        let hash = crate::encoding::sha256_hex(serde_json::to_vec(&identity)?);
        let destination = Destination::plan(paths, id, hash, Some(documents.backgrounds.len()))?;
        Ok(Self {
            destination,
            seed,
            documents,
            total_bytes: seed_json.len()
                + source.map_or(0, str::len)
                + icon.as_ref().map_or(0, |i| i.source_bytes),
            icon,
        })
    }

    fn summary(&self, id: &Value) -> Value {
        let mut summary = json!({"personaId": id, "creationState":self.destination.status(), "backgroundInputCount": self.documents.input_count,
            "backgroundCount": self.destination.state.background_count, "totalBytes": self.total_bytes});
        if let Some(icon) = &self.icon {
            summary["icon"] = json!({
                "sourceFormat":icon.source_format, "sourceBytes":icon.source_bytes,
                "storedBytes":icon.png.len(), "sourceSha256":icon.source_sha256
            });
        }
        summary
    }
}

impl Destination {
    // Fork retries can check a complete receipt before resolving the source again.
    pub(super) fn plan(
        paths: &PlatformPaths,
        id: &str,
        hash: String,
        background_count: Option<usize>,
    ) -> DispatchResult<Self> {
        let dir = Home::resolve(Some(&paths.root))?.persona_dir(id)?;
        let mut state = Creation {
            // A fork uses creation time as a replay-stable default for undated notes.
            instance_id: Some(if background_count.is_some() {
                uuid::Uuid::new_v4()
            } else {
                uuid::Uuid::now_v7()
            }),
            input_hash: hash,
            background_count: background_count.unwrap_or_default(),
            complete: false,
        };
        if paths.archival_pending().unwrap_or(true) {
            return Err(conflict("Persona archival is pending"));
        }
        let existing = validate_private_directory(&paths.root.join("personas"))
            .and_then(|()| validate_private_directory(&dir));
        let new = match existing {
            Ok(()) => {
                let db = dir
                    .join("persona.db")
                    .try_exists()
                    .map_err(DispatchError::internal_with_cause)?;
                match read_creation(&dir).map_err(DispatchError::internal_with_cause)? {
                    Some(saved)
                        if saved.input_hash == state.input_hash
                            && background_count
                                .is_none_or(|count| count == saved.background_count) =>
                    {
                        if saved.complete && !db {
                            return Err(super::missing());
                        }
                        state = saved;
                        false
                    }
                    None if !db => true,
                    _ => return Err(conflict("Different persona creation inputs")),
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => true,
            Err(e) => return Err(DispatchError::internal_with_cause(e)),
        };
        if new {
            let store = Store::local(paths).map_err(DispatchError::internal_with_cause)?;
            check_previous_persona(&store, id)?;
        }
        Ok(Self { dir, new, state })
    }

    pub(super) fn status(&self) -> &'static str {
        if self.new {
            "new"
        } else if self.state.complete {
            "alreadyComplete"
        } else {
            "resume"
        }
    }

    pub(super) fn complete(&mut self, paths: &PlatformPaths) -> DispatchResult<()> {
        let store = Store::local(paths).map_err(DispatchError::internal_with_cause)?;
        let queue = store.lock().map_err(DispatchError::internal_with_cause)?;
        self.state.complete = true;
        self.publish(&queue)
    }

    // Both receipt writes take queue.lock, so a matching file cannot be live.
    fn cleanup_temps(&self, _queue: &File) -> io::Result<()> {
        crate::platform::persona::cleanup_temps(&self.dir)
    }

    fn publish(&self, _queue: &File) -> DispatchResult<()> {
        config::write_secure(
            &self.dir.join(CREATION_FILE),
            &serde_json::to_vec(&self.state)?,
        )
        .map_err(DispatchError::internal_with_cause)
    }
}

#[cfg(feature = "cli")]
impl crate::Worker {
    /// Validate before bootstrapping a home or starting any recovery jobs.
    pub fn preview_persona(
        paths: &PlatformPaths,
        input: &Value,
    ) -> Result<Value, memnive_protocol::error::RpcError> {
        if crate::platform::persona::remote(paths).unwrap_or(true) {
            return Err(super::super::denied().into());
        }
        Ok(Import::plan(paths, input)?.summary(&input["personaId"]))
    }
}

impl CoreDispatcher<'_> {
    pub(super) fn begin_persona_creation(
        &self,
        id: &str,
        import: &Destination,
    ) -> DispatchResult<()> {
        // A Hook may have staged a turn since the read-only preview.
        let store = Store::local(self.paths).map_err(DispatchError::internal_with_cause)?;
        let _delivery = self.work.lock_capture_delivery();
        let queue = store.lock().map_err(DispatchError::internal_with_cause)?;
        if !import.new {
            self.cancel.check()?;
            return import
                .cleanup_temps(&queue)
                .map_err(DispatchError::internal_with_cause);
        }
        let mut config = check_previous_persona(&store, id)?;
        let prepared = self.prepare_config(&mut config)?;
        self.cancel.check()?;
        ensure_private_directory(&self.paths.root.join("personas"))
            .and_then(|()| ensure_private_directory(&import.dir))
            .and_then(|()| import.cleanup_temps(&queue))
            .map_err(DispatchError::internal_with_cause)?;
        let _publish = self.work.publish_config();
        // Invalidate reviews before a crash can turn this into a resume.
        prepared
            .commit()
            .map_err(super::super::admin::config_error)?;
        import.publish(&queue)
    }

    pub(in crate::worker::dispatcher) fn create_persona(&self, input: &Value) -> DispatchResult {
        let mut import = Import::plan(self.paths, input)?;
        let summary = import.summary(&input["personaId"]);
        if input["dryRun"] == false {
            let id = input["personaId"].as_str().expect("validated persona");
            if import.destination.state.complete {
                return Ok(summary);
            }
            self.shared_core()?;
            self.begin_persona_creation(id, &import.destination)?;
            // All three writes can be repeated after any interruption.
            self.with_persona(id, true, |persona| {
                persona.import_seed(&import.seed)?;
                if let Some(icon) = &import.icon {
                    persona.set_icon(&icon.png)?;
                }
                if !import.documents.backgrounds.is_empty() {
                    persona.record_backgrounds(&import.documents.backgrounds, &self.cancel)?;
                }
                Ok(())
            })?;
            import.destination.complete(self.paths)?;
        }
        Ok(summary)
    }
}

#[test]
fn creation_rechecks_turns_published_after_planning() {
    use crate::{
        capture::persona::Action,
        hook::{Host, capture_event},
        keys::MemoryKeyStore,
        worker::storage::Storage,
    };
    let home = tempfile::tempdir().unwrap();
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    MemoryKeyStore::for_home(home.path())
        .unwrap()
        .ensure_base_keys()
        .unwrap();
    let mut d = CoreDispatcher::new(&paths, Storage::open(&paths));
    let store = Store::local(&paths).unwrap();
    config::select_persona(&paths, Some("mira"));
    let prompt = json!({"cwd":paths.home,"session_id":"session","turn_id":"turn",
        "hook_event_name":"UserPromptSubmit","prompt":"private question"});
    let event = capture_event(Host::ClaudeCode, &prompt).unwrap().unwrap();
    let Action::Context(request) = store.stage_persona(&event).unwrap() else {
        panic!("missing prompt")
    };
    config::select_persona(&paths, None);
    let pending = paths
        .root
        .join(format!("capture/persona/pending/{}.json", request.key));
    let staged = pending.with_extension("tmp");
    fs::rename(&pending, &staged).unwrap();
    let config = paths.root.join("config.json");
    let settings = fs::read(&config).unwrap();
    let turn = fs::read(&staged).unwrap();
    let seed = json!({"name":"new","profile":"New persona","beliefs":[]});
    let input = json!({"personaId":"mira","seedJson":seed.to_string(),"dryRun":false});
    let import = Import::plan(&paths, &input).unwrap();
    assert!(import.destination.new);
    // A Hook can still take queue.lock just before creation takes delivery.
    let work = std::sync::Arc::get_mut(&mut d.work).unwrap();
    work.before_capture_lock = Some(|_, paths| {
        let store = Store::local(paths).unwrap();
        let _queue = store.lock().unwrap();
        let staged = fs::read_dir(paths.root.join("capture/persona/pending"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        fs::rename(&staged, staged.with_extension("json")).unwrap();
    });
    let error = d
        .begin_persona_creation("mira", &import.destination)
        .unwrap_err();
    assert_eq!(error.code, "CONFLICT");
    assert_eq!(error.values.unwrap()["kind"], "PendingPersonaTurns");
    assert!(!import.destination.dir.exists());
    assert_eq!(fs::read(config).unwrap(), settings);
    assert_eq!(fs::read(pending).unwrap(), turn);
}

#[cfg(feature = "cli")]
#[test]
fn create_preview_rejects_present_non_string_icons() {
    let home = tempfile::tempdir().unwrap();
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    let seed = json!({"name":"mira","profile":"Local","beliefs":[]});
    let mut input = json!({"personaId":"mira","seedJson":seed.to_string(),"dryRun":true});
    crate::Worker::preview_persona(&paths, &input).unwrap();
    for icon in [Value::Null, json!(false), json!([])] {
        input["icon"] = icon;
        assert!(crate::Worker::preview_persona(&paths, &input).is_err());
    }
}

#[test]
fn cancelled_persona_creation_does_not_publish_a_directory() {
    use crate::{keys::MemoryKeyStore, worker::storage::Storage};
    let home = tempfile::tempdir().unwrap();
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    MemoryKeyStore::for_home(home.path())
        .unwrap()
        .ensure_base_keys()
        .unwrap();
    let d = CoreDispatcher::new(&paths, Storage::open(&paths));
    let seed = json!({"name":"mira","profile":"Local","beliefs":[]});
    let input = json!({"personaId":"mira","seedJson":seed.to_string(),"dryRun":false});
    let import = Import::plan(&paths, &input).unwrap();
    d.cancel.cancel();
    assert_eq!(
        d.begin_persona_creation("mira", &import.destination)
            .unwrap_err()
            .code,
        "CANCELLED"
    );
    assert!(!import.destination.dir.exists());
}
