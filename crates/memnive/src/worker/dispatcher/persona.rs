use super::{
    Connection, CoreDispatcher, DispatchError, DispatchResult, confirmation, conflict, invalid,
    records,
};
use crate::capture::{
    Store,
    persona::{PendingTurn, utterance_key},
    persona_links::RestoreEpoch,
};
use crate::platform::{
    config, ensure_private_directory, open_private_file,
    persona::{self, PersonaBinding, PersonaSelection},
    validate_private_directory,
};
use memnive_core::{InputId, Scope, ScopeId};
use psynive_core::{
    BeliefScope, Cancel, ContextDelivery, Error, Home, ScopePurpose, SharedPersona, TurnMessage,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashSet},
    io,
    path::Path,
    time::{Duration, Instant},
};

mod belief;
mod compat;
pub(super) mod context;
mod creation;
mod direction;
mod embedding;
mod forget;
mod fork;
mod http;
mod icon;
pub(super) mod learning;
mod read;
mod recovery;
pub(in crate::worker) mod search;
pub(super) mod session;
pub(super) use recovery::{pending_incomplete_archive, resume_incomplete};
mod template;
mod usage;

// A home has one user. Changing this ID would split their conversation history.
pub(super) const PARTNER_ID: &str = "memnive-user";
const PERSONA_RETRY_INTERVAL: Duration = Duration::from_secs(5);

fn check_seed_name(name: &str) -> DispatchResult<()> {
    if name == PARTNER_ID {
        let mut error =
            invalid("This seed name is reserved by Memnive. Choose a different seed name.");
        error.values = Some(Box::new(json!({"kind":"ReservedSeedName"})));
        return Err(error);
    }
    Ok(())
}

fn missing() -> DispatchError {
    DispatchError::new("NOT_FOUND", -32002, "Persona not found")
}

pub(super) fn file_error(error: io::Error) -> DispatchError {
    match error.kind() {
        io::ErrorKind::NotFound => missing(),
        _ => DispatchError::internal_with_cause(error),
    }
}

// SDK errors can quote stored content. Never attach their Display text as a log cause.
impl From<Error> for DispatchError {
    fn from(error: Error) -> Self {
        let retryable = learning::transient_storage(&error);
        let kind = match error {
            Error::SeedMissing => return missing(),
            Error::SeedMismatch => return conflict("A different seed is already registered"),
            Error::Invalid("cursor") => return memnive_core::Error::InvalidCursor.into(),
            Error::Invalid(field) => {
                return invalid(match field {
                    "learning_direction" => {
                        "Learning direction requires 1 to 2,000 characters, nonblank and without NUL"
                    }
                    "persona_id" => "Invalid persona ID",
                    "name" | "traits" | "values" | "beliefs" | "revisable_beliefs"
                    | "value_shift_steps" => "Invalid persona seed",
                    "partner_id" | "session_id" => "Invalid persona partner or session ID",
                    "scope binding" => "Invalid persona scope binding",
                    _ => "Invalid persona data or request",
                });
            }
            Error::Memory(
                inner @ (memnive_core::Error::Cancelled
                | memnive_core::Error::InvalidCursor
                | memnive_core::Error::CursorExpired
                | memnive_core::Error::KnownAtMismatch),
            ) => return inner.into(),
            Error::Memory(_) => "memory store",
            Error::Sqlite(_) => "database",
            Error::Json(_) => "JSON",
            Error::Io(_) => "I/O",
            Error::UnsupportedSchema { .. } => "schema",
            Error::ForgetChanged | Error::Forgotten => "forgetting",
            Error::PersonaMissing | Error::PersonaSymlink | Error::MemoryMissing => "storage",
            Error::Leased | Error::CommitInUse => "in use",
            Error::ConsolidationInputTooLarge { .. } => "input size",
            Error::UnknownPartner | Error::UnknownInput | Error::UtteranceMissing => {
                "unknown record"
            }
            _ => "unknown error",
        };
        DispatchError {
            retryable,
            ..DispatchError::internal_with_cause(format_args!("Persona SDK: {kind}"))
        }
    }
}

impl CoreDispatcher<'_> {
    // Check the Worker role only. Background jobs can inherit the previous
    // request's relay context, and work deletion can originate on a peer.
    pub(super) fn require_local_personas(&self) -> DispatchResult<()> {
        if !self.work.local_personas()
            || self
                .client
                .as_ref()
                .is_some_and(|client| client.relay.get().is_some())
        {
            return Err(super::denied());
        }
        Ok(())
    }

    // Handles live for one dispatch only. In particular, never cache them on a
    // connection, since close_core must release the borrowed database.
    fn with_persona<T>(
        &self,
        id: &str,
        create: bool,
        operation: impl FnOnce(SharedPersona) -> DispatchResult<T>,
    ) -> DispatchResult<T> {
        self.require_local_personas()?;
        self.check_persona_archive()?;
        let dir = Home::resolve(Some(&self.paths.root)).and_then(|home| home.persona_dir(id))?;
        let core = self.shared_core()?;
        validate_private_directory(&self.paths.root.join("personas")).map_err(file_error)?;
        validate_private_directory(&dir).map_err(file_error)?;
        if !create && creation::pending(&dir).map_err(file_error)? {
            return Err(missing());
        }

        // SQLite inherits the database file mode for its WAL. Create the file
        // with the same owner-only permissions as the rest of the store.
        let database = dir.join("persona.db");
        match open_private_file(&database, create) {
            Err(error) if create && error.kind() == io::ErrorKind::AlreadyExists => {
                open_private_file(&database, false).map_err(file_error)?;
            }
            Err(error) => return Err(file_error(error)),
            Ok(_) => {}
        }
        let persona = SharedPersona::open(&dir, core.clone())?;
        self.environment_registered(
            psynive_core::ENVIRONMENT,
            "psynive-core",
            std::env::consts::OS,
        );
        operation(persona)
    }

    fn with_bound_persona<T>(
        &self,
        binding: &PersonaBinding,
        operation: impl FnOnce(SharedPersona, &PersonaBinding) -> DispatchResult<T>,
    ) -> DispatchResult<T> {
        self.resume_forgetting(Some(&binding.persona_id))?;
        self.with_persona(&binding.persona_id, false, |persona| {
            check_seed_name(&persona.seed()?.name)?;
            operation(persona, binding)
        })
    }

    #[cfg(test)]
    pub(super) fn with_directory_persona<T>(
        &self,
        directory: &Path,
        operation: impl FnOnce(SharedPersona, &PersonaBinding) -> DispatchResult<T>,
    ) -> DispatchResult<Option<T>> {
        self.with_selected_persona(directory, &PersonaSelection::Inherit, operation)
    }

    fn with_selected_persona<T>(
        &self,
        directory: &Path,
        selection: &PersonaSelection,
        operation: impl FnOnce(SharedPersona, &PersonaBinding) -> DispatchResult<T>,
    ) -> DispatchResult<Option<T>> {
        self.resolve_binding(directory, selection)?
            .map(|binding| self.with_bound_persona(&binding, operation))
            .transpose()
    }

    fn resolve_binding(
        &self,
        directory: &Path,
        selection: &PersonaSelection,
    ) -> DispatchResult<Option<PersonaBinding>> {
        persona::resolve_with_selection(self.paths, directory, selection)
            .map(persona::Status::binding)
            .map_err(|error| {
                if error.get_ref().is_some_and(
                    <dyn std::error::Error + Send + Sync>::is::<persona::ArchivalPending>,
                ) {
                    conflict("Persona archival is pending")
                } else {
                    DispatchError::internal_with_cause(error)
                }
            })
    }

    // Both persona use and an MCP hello need a notes generation. Only
    // persona use persists the selection in the home configuration.
    pub(super) fn initialize_persona(&self, id: &str) -> DispatchResult<uuid::Uuid> {
        let binding = PersonaBinding {
            persona_id: id.into(),
        };
        self.with_bound_persona(&binding, |persona, _| {
            let notes = persona.ensure_notes_scope(PARTNER_ID, &self.cancel)?;
            Ok(uuid::Uuid::from_bytes(*notes.as_bytes()))
        })
    }

    pub(super) fn initialize_inherited_persona(
        &self,
        connection: &Connection,
    ) -> DispatchResult<()> {
        let Some(project) = connection.project_path.as_deref() else {
            return Ok(());
        };
        // The terminal resolves its own directory overrides before hello.
        let selected = if connection.peer.is_some() {
            self.config()?.persona_id
        } else {
            persona::resolve(self.paths, Path::new(project))
                .map_err(DispatchError::internal_with_cause)?
                .binding()
                .map(|binding| binding.persona_id)
        };
        if let Some(id) = selected {
            self.initialize_persona(&id)?;
        }
        Ok(())
    }

    fn persona_config(&self, input: &Value, apply: bool) -> DispatchResult<config::Config> {
        let config = self.config()?;
        if apply
            && super::integer::<i64>(&input["expectedConfigRevision"])? != Some(config.revision)
        {
            return Err(conflict("Configuration changed during review"));
        }
        Ok(config)
    }

    // Keep the permission check and any in-memory scope updates under one lock.
    fn commit_persona_config(
        &self,
        changed: Option<&mut config::Config>,
    ) -> DispatchResult<std::sync::MutexGuard<'_, crate::worker::work::State>> {
        let prepared = changed
            .map(|config| self.prepare_config(config))
            .transpose()?;
        let _publish = self.work.publish_config();
        self.cancel.check()?;
        if let Some(prepared) = prepared {
            prepared.commit().map_err(super::admin::config_error)?;
        }
        Ok(self.work.lock())
    }

    pub(super) fn persona_work_boundary(&self, input: &Value) -> DispatchResult {
        self.require_local_personas()?;
        let id = input["personaId"].as_str().expect("validated persona");
        Home::resolve(Some(&self.paths.root))?.persona_dir(id)?;
        let action = input["action"].as_str().expect("validated action");
        let apply = input["dryRun"] == false && action != "status";
        let mut config = self.persona_config(input, apply)?;
        // Always allow clearing a stale entry, including an explicit false.
        if action != "off" {
            self.with_persona(id, false, |persona| {
                let seed = persona.seed()?;
                check_seed_name(&seed.name)?;
                if action != "on" {
                    return Ok(());
                }
                let direction = persona.effective_learning_direction()?;
                if !context::context_fits(&seed, direction.statement.as_deref(), true) {
                    let mut error = invalid(
                        "The seed and learning direction leave too little space for the technical work boundary.",
                    );
                    error.values = Some(Box::new(json!({"kind":"SeedContextTooLong"})));
                    return Err(error);
                }
                Ok(())
            })?;
        }
        if apply {
            let changed = if action == "on" {
                config.persona_work_boundary.insert(id.into(), true) != Some(true)
            } else {
                config.persona_work_boundary.remove(id).is_some()
            };
            if changed {
                drop(self.commit_persona_config(Some(&mut config))?);
            }
        }
        Ok(json!({
            "personaId":id, "configRevision":config.revision, "enabled":config.work_boundary(id)
        }))
    }

    // The relay fetches the server list for this request only. A failed
    // lookup must never fall through to the terminal's own persona store.
    fn terminal_inventory(&self) -> DispatchResult<Option<&Value>> {
        let super::relay::Context::Terminal {
            persona_inventory,
            status,
            ..
        } = &self.context
        else {
            return Ok(None);
        };
        let inventory = persona_inventory
            .as_ref()
            .ok_or_else(|| super::relay::failure(status))?;
        Ok(Some(inventory))
    }

    pub(super) fn select_persona(&self, input: &Value) -> DispatchResult {
        let apply = input["dryRun"] == false;
        let mut config = self.persona_config(input, apply)?;
        let id = input["personaId"].as_str();
        if let Some(directory) = input["directory"].as_str() {
            let path = Path::new(directory);
            if !path.is_absolute() {
                return Err(invalid("Persona directory must be an absolute path"));
            }
            let key = if input.get("personaId").is_none()
                && config.persona_directories.contains_key(directory)
            {
                Ok(directory.to_owned())
            } else if input.get("personaId").is_none() {
                crate::platform::directories::match_key_allow_missing(path)
            } else {
                crate::platform::directories::match_key(path)
            }
            .map_err(|_| invalid("Invalid persona directory"))?;
            crate::platform::directories::validate_stored_key(&key)
                .map_err(|_| invalid("Invalid persona directory"))?;
            if let Some(id) = id {
                if let Some(inventory) = self.terminal_inventory()? {
                    if !inventory["personas"].as_array().is_some_and(|rows| {
                        rows.iter()
                            .any(|row| row["personaId"] == id && row["available"] == true)
                    }) {
                        return Err(missing());
                    }
                } else if apply {
                    self.initialize_persona(id)?;
                } else {
                    self.with_bound_persona(
                        &PersonaBinding {
                            persona_id: id.into(),
                        },
                        |_, _| Ok(()),
                    )?;
                }
            }
            let previous = config.persona_directories.get(&key).cloned();
            let next = if input.get("personaId").is_none() {
                None
            } else {
                Some(id.map(str::to_owned))
            };
            if apply && previous != next {
                if let Some(value) = next {
                    config.persona_directories.insert(key.clone(), value);
                } else {
                    config.persona_directories.remove(&key);
                }
                drop(self.commit_persona_config(Some(&mut config))?);
            }
            return Ok(json!({"personaId":id,"configRevision":config.revision,"directory":key}));
        }
        if let Some(id) = id {
            if apply {
                self.initialize_persona(id)?;
            } else {
                self.with_bound_persona(
                    &PersonaBinding {
                        persona_id: id.into(),
                    },
                    |_, _| Ok(()),
                )?;
            }
        }
        if apply && config.persona_id.as_deref() != id {
            config.persona_id = id.map(str::to_owned);
            drop(self.commit_persona_config(Some(&mut config))?);
        }
        Ok(json!({"personaId":id, "configRevision":config.revision}))
    }

    fn check_persona_archive(&self) -> DispatchResult<()> {
        if self.paths.archival_pending().unwrap_or(true) {
            return Err(conflict("Persona archival is pending"));
        }
        Ok(())
    }

    fn inspect_inventory_entry(
        &self,
        id: &str,
        host_scopes: &HashSet<ScopeId>,
    ) -> Option<(String, Option<String>)> {
        self.check_persona_archive().ok()?;
        let dir = self.inspection_directory(id).ok()?;
        let bindings = SharedPersona::inspect_scope_bindings(&dir).ok()?;
        if bindings
            .iter()
            .any(|(scope, _)| !host_scopes.contains(scope))
        {
            return None;
        }
        let seed = SharedPersona::inspect_seed(&dir).ok()?;
        check_seed_name(&seed.name).ok()?;
        Some((
            seed.name,
            icon::encoded(icon::stored(SharedPersona::inspect_icon(&dir))),
        ))
    }

    fn inspection_directory(&self, id: &str) -> DispatchResult<std::path::PathBuf> {
        persona::check_created(self.paths, id).map_err(file_error)?;
        Ok(self.paths.root.join("personas").join(id))
    }

    pub(super) fn list_personas(&self, connection: &Connection) -> DispatchResult {
        let mut config = self.config()?;
        if let Some(inventory) = self.terminal_inventory()? {
            return Ok(json!({
                "personaId":inventory["personaId"],
                "personas":inventory["personas"],
                "configRevision":config.revision,
                "personaDirectories":config.persona_directories,
            }));
        }
        // The peer supplies its own paths and revision after the relay hop.
        if connection.peer.is_some() {
            config.persona_directories.clear();
            config.revision = 0;
        }
        let ids = self.paths.persona_ids().map_err(|error| {
            let mut result = DispatchError::internal_with_cause(&error);
            if let Some(entry) = crate::platform::persona::unexpected_entry(&error) {
                result.values = Some(Box::new(json!(entry)));
            }
            result
        })?;
        // A live persona checks its bindings on open. Dashboard and relay reads must
        // perform the same check without resuming forgetting or releases.
        let host_scopes = if connection.global_admin && connection.peer.is_none() {
            None
        } else {
            Some(
                self.current_scopes()?
                    .into_iter()
                    .map(|scope| scope.id)
                    .collect(),
            )
        };
        let mut personas = Vec::with_capacity(ids.len());
        for persona_id in ids {
            self.cancel.check()?;
            let dir = self.paths.root.join("personas").join(&persona_id);
            if creation::pending(&dir).unwrap_or(false) {
                continue;
            }
            let binding = PersonaBinding { persona_id };
            let entry = if let Some(scopes) = &host_scopes {
                self.inspect_inventory_entry(&binding.persona_id, scopes)
            } else {
                self.with_bound_persona(&binding, |persona, _| {
                    Ok((
                        persona.seed()?.name,
                        icon::encoded(icon::stored(persona.icon())),
                    ))
                })
                .ok()
            };
            let (name, icon) = entry.unzip();
            personas.push(json!({
                "personaId":binding.persona_id,
                "seedName":name,
                "icon":icon.flatten(),
                "learningEnabled":config.learns(&binding.persona_id),
                "embeddingEnabled":config.embeds(&binding.persona_id),
                "workBoundary":config.work_boundary(&binding.persona_id),
                "available":name.is_some()
            }));
        }
        Ok(json!({
            "personaId":config.persona_id,
            "configRevision":config.revision,
            "personaDirectories":config.persona_directories,
            "personas":personas
        }))
    }

    fn connection_binding(
        &self,
        connection: &Connection,
    ) -> DispatchResult<Option<PersonaBinding>> {
        if !connection.persona_mcp || connection.persona_selection == PersonaSelection::Disabled {
            return Ok(None);
        }
        let Some(project) = connection.project_path.as_deref() else {
            return Ok(None);
        };
        if connection.peer.is_some() {
            // A peer's path belongs to its filesystem. Only the terminal
            // resolves it. The server owns both explicit and inherited personas.
            if !matches!(
                self.context,
                super::relay::Context::Operation {
                    persona_enabled: true,
                    ..
                }
            ) {
                return Ok(None);
            }
            let persona_id = match &connection.persona_selection {
                PersonaSelection::Inherit => {
                    let Some(id) = self.config()?.persona_id else {
                        return Ok(None);
                    };
                    id
                }
                PersonaSelection::Explicit(id) => id.clone(),
                PersonaSelection::Disabled => return Ok(None),
            };
            Ok(Some(PersonaBinding { persona_id }))
        } else {
            self.resolve_binding(Path::new(project), &connection.persona_selection)
        }
    }

    // Only private Core scopes with an SDK binding for this partner are eligible.
    fn persona_scopes(
        &self,
        bindings: &[(ScopeId, ScopePurpose)],
    ) -> DispatchResult<PersonaScopes> {
        let mut conversation = None;
        let mut notes = None;
        let mut readable = Vec::new();
        let scopes = self.current_scopes()?;
        if bindings
            .iter()
            .any(|(id, _)| !scopes.iter().any(|scope| &scope.id == id))
        {
            return Err(super::denied());
        }
        for scope in scopes {
            if crate::scope_host::is_work_scope(&scope.name) {
                continue;
            }
            let Some((_, purpose)) = bindings.iter().find(|(id, _)| *id == scope.id) else {
                continue;
            };
            match purpose {
                ScopePurpose::Conversation(p) if p == PARTNER_ID => conversation = Some(scope),
                ScopePurpose::Notes(p) if p == PARTNER_ID => {
                    notes = Some(scope.id);
                    readable.push(scope);
                }
                ScopePurpose::Background(BeliefScope::Partner(p)) if p == PARTNER_ID => {
                    readable.push(scope);
                }
                ScopePurpose::Background(BeliefScope::Global) => readable.push(scope),
                _ => {}
            }
        }
        Ok(PersonaScopes {
            notes: notes.ok_or_else(super::denied)?,
            conversation,
            readable,
        })
    }

    pub(super) fn persona_access(
        &self,
        connection: &Connection,
    ) -> DispatchResult<Option<PersonaAccess>> {
        let Some(binding) = self.connection_binding(connection)? else {
            return Ok(None);
        };
        self.with_bound_persona(&binding, |persona, binding| {
            let ready = self.deliver_ready(Some((&persona, binding)));
            persona.finish_forgetting(PARTNER_ID, &self.cancel)?;
            let notes = persona.ensure_notes_scope(PARTNER_ID, &self.cancel)?;
            let scopes = self.persona_scopes(&persona.scope_bindings(&self.cancel)?)?;
            if scopes.notes != notes {
                return Err(super::denied());
            }
            Ok(Some(PersonaAccess {
                persona,
                binding: binding.clone(),
                notes,
                conversation: scopes.conversation.filter(|_| ready),
            }))
        })
    }

    fn persona_read_access(
        &self,
        connection: &Connection,
        read: Inspection<'_>,
    ) -> DispatchResult<Option<ReadAccess>> {
        let Some(binding) = self.connection_binding(connection)? else {
            return Ok(None);
        };
        self.require_local_personas()?;
        self.check_persona_archive()?;
        let id = &binding.persona_id;
        let dir = self.inspection_directory(id)?;
        let snapshot = SharedPersona::inspect_access(
            &dir,
            PARTNER_ID,
            matches!(read, Inspection::Direction),
            &self.cancel,
        )?;
        check_seed_name(&snapshot.seed.name)?;
        let store = Store::local(self.paths).map_err(DispatchError::internal_with_cause)?;
        if snapshot.has_uncleaned_forgetting || store.persona_forgetting_pending(id).unwrap_or(true)
        {
            self.schedule_persona_retry();
            return Err(super::denied());
        }
        let mut scopes = self
            .persona_scopes(&snapshot.bindings)
            .inspect_err(|_| self.schedule_notes_retry(connection))?;
        // Core reads bypass the SDK's turn filtering. Only a named conversation
        // or the session inventory needs to examine pending deliveries.
        if snapshot.has_pending_release {
            self.schedule_persona_retry();
            scopes.conversation = None;
        } else if let Some(scope) = &scopes.conversation {
            let requested = match read {
                Inspection::Session => true,
                Inspection::Scopes(ids) => ids.is_some_and(|ids| ids.contains(&scope.id)),
                Inspection::Direction => false,
            };
            if !requested {
                scopes.conversation = None;
            } else {
                match store.pending_turn(&binding) {
                    Ok(PendingTurn::None) => (),
                    // A lost Hook wake must not strand a complete pair.
                    Ok(PendingTurn::Ready) => self.schedule_persona_retry(),
                    Ok(PendingTurn::Started) | Err(_) => {
                        self.schedule_persona_retry();
                        scopes.conversation = None;
                    }
                }
            }
        }
        Ok(Some(ReadAccess {
            scopes,
            binding,
            direction: snapshot.learning_direction,
        }))
    }

    pub(super) fn work_persona_read_access(
        &self,
        connection: &Connection,
        read: Inspection<'_>,
    ) -> DispatchResult<Option<PersonaScopes>> {
        self.optional_persona(self.persona_read_access(connection, read))
            .map(|access| access.map(|a| a.scopes))
    }

    // Work grants remain usable when the optional persona cannot be opened.
    pub(super) fn work_persona_access(
        &self,
        connection: &Connection,
    ) -> DispatchResult<Option<PersonaAccess>> {
        self.optional_persona(self.persona_access(connection))
    }

    fn optional_persona<T>(&self, result: DispatchResult<Option<T>>) -> DispatchResult<Option<T>> {
        result
            .inspect(|access| {
                if access.is_some() {
                    self.last_persona_error.set(None);
                }
            })
            .inspect_err(|error| {
                self.log_error("persona access", error);
                let previous = self.last_persona_error.replace(Some(error.code.clone()));
                if previous.as_ref() != Some(&error.code) {
                    self.work.log(
                        None,
                        "PERSONA_UNAVAILABLE",
                        &format!("Persona access failed ({})", error.code),
                    );
                }
            })
    }

    fn persona_directory_key(&self, directory: &str) -> DispatchResult<Option<[u8; 32]>> {
        use crate::keys::{FINGERPRINT_KEY, digest};

        if directory.is_empty() {
            return Ok(None);
        }
        // Use the raw bytes of the capture digest, before its hex encoding.
        let value = json!(["persona-directory-v1", directory]);
        Ok(Some(digest(
            &self.key(FINGERPRINT_KEY)?,
            FINGERPRINT_KEY,
            &crate::canonical::canonical_bytes(&value),
        )))
    }

    fn persona_context(
        &self,
        input: &Value,
        connection: &Connection,
        search: &mut search::Search,
    ) -> DispatchResult {
        let key = input["turnKey"].as_str().expect("validated key");
        let (Some(session), Some(project)) = (
            connection.external_session.as_deref(),
            connection.project_path.as_deref(),
        ) else {
            return Err(invalid("Missing session or project"));
        };
        if connection.persona_selection == PersonaSelection::Disabled {
            return Ok(json!({"context":null}));
        }
        let Some(turn) = Store::for_home(&self.paths.home)
            .and_then(|s| s.persona_prompt(key, session))
            .map_err(DispatchError::internal_with_cause)?
        else {
            return Ok(json!({"context":null}));
        };
        if crate::platform::resolve_directory(Path::new(project))
            .map_err(DispatchError::internal_with_cause)?
            != turn.directory
        {
            return Ok(json!({"context":null}));
        }
        let rendered = self.with_selected_persona(
            Path::new(&turn.directory),
            &connection.persona_selection,
            |persona, binding| {
                if binding != &turn.binding {
                    return Ok(None);
                }
                let config = self.config()?;
                let request = self.persona_sessions.start(
                    &binding.persona_id,
                    self.generation(&persona)?,
                    &turn.session,
                    key,
                    config.persona_full_context_interval,
                    config.work_boundary(&binding.persona_id),
                );
                let Some(rendered) = self.render_context(
                    &persona,
                    &binding.persona_id,
                    &turn.session,
                    context::Retrieval::Hook {
                        history: &request.before,
                        work_boundary: request.work_boundary(),
                        preferred_directory: self.persona_directory_key(&turn.directory)?,
                    },
                    &turn.prompt.text,
                    search,
                )?
                else {
                    return Ok(None);
                };
                // The Worker cannot observe the Hook's stdout flush. Publish at
                // final generation, never on a probe or an empty response.
                if !search.pending() && rendered.text.is_some() {
                    self.record_context(request, rendered.delivery, search)?;
                }
                Ok(Some(
                    json!({"context":rendered.text,"metrics":rendered.metrics}),
                ))
            },
        )?;
        Ok(rendered
            .flatten()
            .unwrap_or_else(|| json!({"context":null})))
    }

    fn record_context(
        &self,
        request: session::Request,
        delivery: session::Delivery,
        search: &search::Search,
    ) -> DispatchResult<()> {
        self.cancel.check()?;
        if Instant::now() < search.deadline {
            self.persona_sessions.record(request, delivery);
        }
        Ok(())
    }

    fn render_context(
        &self,
        persona: &SharedPersona,
        persona_id: &str,
        session: &str,
        retrieval: context::Retrieval<'_>,
        prompt: &str,
        request: &mut search::Search,
    ) -> DispatchResult<Option<context::Rendered>> {
        let deadline = request.deadline;
        if Instant::now() >= deadline {
            return Ok(None);
        }
        let mut rendered = context::with_time_limit(request.budget(), &self.cancel, |search| {
            context::render_session(
                retrieval,
                persona,
                session.into(),
                prompt,
                |input| {
                    self.background_search(persona_id, persona, input, search, &mut None, request)
                },
                search,
                &self.cancel,
            )
        })?;
        if request.timed_out() {
            rendered.metrics.mark_search_timed_out();
        }
        if !request.pending() && rendered.metrics.overflowed {
            let _ = crate::worker_logs::append(
                &self.paths.root.join("logs"),
                "warning",
                "PERSONA_CONTEXT_TOO_LONG",
                "The fixed persona context and notes notice exceed the Hook limit.",
                None,
            );
        }
        // Keep overflow metrics for the local Hook even when there is no text.
        rendered.text = rendered.text.filter(|s| !s.trim().is_empty());
        Ok((Instant::now() < deadline).then_some(rendered))
    }

    // Selection creates the notes Scope. Its SDK binding survives edits and
    // switches but changes when a persona is recreated under the same name.
    fn generation(&self, persona: &SharedPersona) -> DispatchResult<Option<uuid::Uuid>> {
        Ok(persona
            .scope_bindings(&self.cancel)?
            .into_iter()
            .find_map(|(id, purpose)| {
                matches!(purpose, ScopePurpose::Notes(p) if p == PARTNER_ID)
                    .then(|| uuid::Uuid::from_bytes(*id.as_bytes()))
            }))
    }

    pub(super) fn restore_epoch(&self) -> DispatchResult<RestoreEpoch> {
        super::relay::config::restore_epoch(self.paths).map_err(DispatchError::internal_with_cause)
    }

    pub(super) fn persona_generation(&self, id: &str) -> Option<uuid::Uuid> {
        let epoch = self.restore_epoch().ok()?;
        self.with_persona(id, false, |persona| self.generation(&persona))
            .ok()
            .flatten()
            .map(|notes| epoch.generation(notes))
    }

    pub(in crate::worker) fn remote_persona_context(
        &self,
        request: &search::Remote,
        search: &mut search::Search,
    ) -> memnive_protocol::relay::CaptureReply {
        use memnive_protocol::relay::CaptureReply as Reply;
        match self.render_remote(request, search) {
            Ok(reply) => reply,
            Err(error) if request.persona_id.is_some() && error.code == "NOT_FOUND" => {
                Reply::PersonaNotFound
            }
            Err(_) => Reply::NoContext,
        }
    }

    fn render_remote(
        &self,
        request: &search::Remote,
        search: &mut search::Search,
    ) -> DispatchResult<memnive_protocol::relay::CaptureReply> {
        use memnive_protocol::relay::CaptureReply as Reply;
        let deadline = search.deadline;
        if Instant::now() >= deadline {
            return Ok(Reply::NoContext);
        }
        let persona_id = match request.persona_id.clone() {
            Some(id) => id,
            None => match self.config()?.persona_id {
                Some(id) => id,
                None => return Ok(Reply::StaleGeneration),
            },
        };
        self.with_bound_persona(&PersonaBinding { persona_id }, |persona, binding| {
            let epoch = self.restore_epoch()?;
            let Some(notes) = self.generation(&persona)? else {
                return Ok(Reply::StaleGeneration);
            };
            if epoch.generation(notes) != request.generation {
                return Ok(Reply::StaleGeneration);
            }
            let config = self.config()?;
            let turn = self.persona_sessions.start(
                &binding.persona_id,
                Some(notes),
                &request.session,
                &request.key,
                config.persona_full_context_interval,
                config.work_boundary(&binding.persona_id),
            );
            let rendered = self.render_context(
                &persona,
                &binding.persona_id,
                &request.session,
                context::Retrieval::Hook {
                    history: &turn.before,
                    work_boundary: turn.work_boundary(),
                    preferred_directory: None,
                },
                &request.query,
                search,
            )?;
            if search.pending() {
                return Ok(Reply::NoContext);
            }
            let Some(context::Rendered {
                text: Some(context),
                delivery,
                ..
            }) = rendered
            else {
                return Ok(Reply::NoContext);
            };
            let ticket = Store::local(self.paths)
                .and_then(|store| {
                    store.issue_remote_turn(
                        &request.key,
                        &binding.persona_id,
                        notes,
                        epoch,
                        &request.session,
                        deadline,
                    )
                })
                .map_err(DispatchError::internal_with_cause)?;
            Ok(match ticket {
                Some(ticket) if Instant::now() < deadline => {
                    self.record_context(turn, delivery, search)?;
                    Reply::PersonaContext { context, ticket }
                }
                _ => Reply::NoContext,
            })
        })
    }

    pub(in crate::worker) fn recover_personas(&mut self) {
        self.run_persona_pass(true);
    }

    fn recover_persona_state(&self) {
        if self.core().is_err() || self.require_local_personas().is_err() {
            return;
        }
        // Re-read selection after restore. A queued turn can belong to a
        // different persona and must never cause notes to be allocated.
        self.recover_selected_notes();
        // A crash after publishing the delivery receipt leaves no queue entry.
        // The original persona may no longer be selected.
        let root = self.paths.root.join("personas");
        let entries =
            match validate_private_directory(&root).and_then(|()| std::fs::read_dir(&root)) {
                Ok(entries) => entries,
                Err(e) if e.kind() == io::ErrorKind::NotFound => return,
                Err(_) => return self.log_release_failure("directory unreadable"),
            };
        for entry in entries {
            let Ok((name, kind)) = entry.and_then(|e| Ok((e.file_name(), e.file_type()?))) else {
                self.log_release_failure("directory unreadable");
                continue;
            };
            if kind.is_dir()
                && let Some(id) = name.to_str()
            {
                match creation::pending(&root.join(id)) {
                    Ok(false) => self.release_after_forgetting(id),
                    Ok(true) => (),
                    Err(_) => self.log_release_failure("directory unreadable"),
                }
            }
        }
    }

    fn recover_selected_notes(&self) {
        let Ok(config) = self.config() else {
            return self.schedule_persona_retry();
        };
        let mut selected: HashSet<_> = config.persona_id.iter().collect();
        for (directory, id) in &config.persona_directories {
            let Some(id) = id else { continue };
            if selected.contains(id) {
                continue;
            }
            match persona::resolve(self.paths, Path::new(directory)) {
                Ok(status) if status.effective() == Some(id) => {
                    selected.insert(id);
                }
                Err(e) if e.kind() != io::ErrorKind::NotFound => self.schedule_persona_retry(),
                _ => (),
            }
        }
        // Explicit selections live only on the connection. A failed hello
        // cannot rely on a later session read to create its notes.
        for connection in self.connections.values() {
            if let PersonaSelection::Explicit(id) = &connection.persona_selection
                && connection.retry_explicit_notes.get()
                && !connection
                    .revoked
                    .as_ref()
                    .is_some_and(tokio::sync::watch::Receiver::is_closed)
            {
                selected.insert(id);
            }
        }
        selected.retain(|id| match self.initialize_persona(id) {
            Ok(_) => true,
            Err(error) => {
                self.log_error("persona notes recovery", &error);
                self.schedule_persona_retry();
                false
            }
        });
        for connection in self.connections.values() {
            if let PersonaSelection::Explicit(id) = &connection.persona_selection
                && selected.contains(id)
            {
                connection.retry_explicit_notes.set(false);
            }
        }
    }

    fn release_after_forgetting(&self, id: &str) {
        match self.resume_forgetting(Some(id)) {
            Ok(_) => self.release_persona(id),
            Err(_) => self.log_release_failure(id),
        }
    }

    // The SDK finishes forgotten originals before releasing turn text. A
    // saved turn or accepted deletion stands even when cleanup needs a retry.
    fn release_persona(&self, id: &str) {
        // Release is retention, not a user's deletion, so it leaves the fence
        // that fails running exports of work Scopes alone.
        let Ok(config) = config::read_optional(&self.paths.root.join("config.json")) else {
            return self.log_release_failure(id);
        };
        let enabled = config.unwrap_or_default().learns(id);
        let released = self.with_persona(id, false, |persona| {
            match persona.release_turn_text(PARTNER_ID, enabled, &Cancel::new()) {
                Ok(_) => Ok(true),
                Err(Error::Leased) => Ok(false),
                Err(error) => Err(error.into()),
            }
        });
        match released {
            Ok(true) => {
                self.failed_releases.borrow_mut().remove(id);
                if enabled {
                    self.wake_learning();
                }
            }
            Ok(false) => self.schedule_persona_retry(),
            Err(_) => self.log_release_failure(id),
        }
    }

    fn log_release_failure(&self, subject: &str) {
        self.schedule_persona_retry();
        if !self.failed_releases.borrow_mut().insert(subject.to_owned()) {
            return;
        }
        let _ = crate::worker_logs::append(
            &self.paths.root.join("logs"),
            "warning",
            "PERSONA_RELEASE_FAILED",
            &format!("Could not release old persona turn text ({subject}). The Worker will retry."),
            None,
        );
    }

    pub(in crate::worker) fn drain_personas(&mut self) {
        self.run_persona_pass(false);
    }

    fn run_persona_pass(&mut self, full: bool) {
        // A queue-only scan cannot clear an earlier notes or release retry.
        let previous = self.persona_retry_at.take();
        // Rebuild the earliest deadline from the signed queue on every full scan.
        self.persona_delivery_at.set(None);
        // Keep intents with originals blocked until their remote save is durable.
        if self.retry_pending_delivery().is_err() {
            self.schedule_persona_retry();
        }
        self.recover_forgetting();
        let delivered = self.deliver_ready(None);
        if full {
            self.recover_persona_state();
        }

        // SQLite waits can outlast the whole interval. Anchor retries to
        // completion, including failures observed early in the scan.
        let finished = Instant::now();
        if self.forget_retry_at.get().is_some() {
            self.forget_retry_at
                .set(Some(finished + PERSONA_RETRY_INTERVAL));
        }
        let retry = self.persona_retry_at.get().is_some();
        if retry || !delivered {
            let delay = if full {
                let next = (self.persona_backoff.get() * 2)
                    .clamp(PERSONA_RETRY_INTERVAL, Duration::from_secs(300));
                self.persona_backoff.set(next);
                next
            } else {
                self.persona_backoff
                    .get()
                    .clamp(PERSONA_RETRY_INTERVAL, Duration::from_secs(300))
            };
            let at = finished + delay;
            self.persona_delivery_retry_at = (!delivered).then_some(at);
            let next = retry.then_some(at);
            self.persona_retry_at.set(if full {
                next
            } else {
                previous.into_iter().chain(next).min()
            });
        } else {
            self.persona_delivery_retry_at = None;
            if full || previous.is_none() {
                self.persona_backoff.set(Duration::ZERO);
                self.failed_releases.get_mut().clear();
            }
            if !full {
                self.persona_retry_at.set(previous);
            }
        }
    }

    pub(super) fn schedule_notes_retry(&self, connection: &Connection) {
        connection.retry_explicit_notes.set(matches!(
            connection.persona_selection,
            PersonaSelection::Explicit(_)
        ));
        self.schedule_persona_retry();
    }

    // A newly admitted write should not wait for an unrelated long cooldown.
    // Observing an existing problem on a read leaves that cooldown intact.
    fn schedule_new_persona_retry(&self) {
        self.persona_backoff.set(Duration::ZERO);
        let at = Instant::now() + PERSONA_RETRY_INTERVAL;
        if self.persona_retry_at.get().is_none_or(|old| at < old) {
            self.persona_retry_at.set(Some(at));
        }
    }

    fn schedule_persona_retry(&self) {
        if self.persona_retry_at.get().is_none() {
            let at = self
                .persona_delivery_retry_at
                .unwrap_or_else(|| Instant::now() + PERSONA_RETRY_INTERVAL);
            self.persona_retry_at.set(Some(at));
        }
    }

    fn schedule_persona_delivery(&self, at: i64) {
        let earliest = self
            .persona_delivery_at
            .get()
            .map_or(at, |next| next.min(at));
        self.persona_delivery_at.set(Some(earliest));
    }

    pub(in crate::worker) fn persona_delivery_delay(&self) -> Option<Duration> {
        let at = self.persona_delivery_at.get()?;
        let now = chrono::Utc::now().timestamp_millis();
        Some(crate::capture::persona::staged_delay(at, now))
    }

    pub(in crate::worker) fn persona_retry_delay(&self) -> Option<Duration> {
        self.persona_retry_at
            .get()
            .into_iter()
            .chain(self.persona_delivery_retry_at)
            .min()
            .map(|at| at.saturating_duration_since(Instant::now()))
    }

    // A bound MCP persona has already resumed forgetting once for this scan.
    fn deliver_ready(&self, only: Option<(&SharedPersona, &PersonaBinding)>) -> bool {
        let logs = self.paths.root.join("logs");
        let report = |error: &io::Error| {
            let _ = crate::worker_logs::append(
                &logs,
                "warning",
                "PERSONA_QUEUE_READ_FAILED",
                &format!("Could not read the persona queue ({}).", error.kind()),
                None,
            );
        };
        let store = match Store::persona_queue(self.paths).inspect_err(report) {
            Ok(Some(store)) => store,
            Ok(None) => return true,
            Err(_) => return false,
        };
        let Ok(keys) = store.persona_keys().inspect_err(report) else {
            return false;
        };
        // Finish the scan before delivery removes files from this directory.
        let mut complete = true;
        let keys: Vec<_> = keys
            .filter_map(|key| {
                key.inspect_err(|error| {
                    complete = false;
                    report(error);
                })
                .ok()
            })
            .collect();
        for key in keys {
            if let Err(error) = self.deliver_pair(
                &store,
                &key,
                only.map(|(_, binding)| binding),
                only.map(|(persona, _)| persona),
            ) {
                complete = false;
                let _ = crate::worker_logs::append(
                    &logs,
                    "warning",
                    "PERSONA_DELIVERY_FAILED",
                    &format!(
                        "Persona turn {key} could not be saved ({}). The Worker will retry.",
                        error.code
                    ),
                    None,
                );
            }
        }
        complete
    }

    pub(super) fn deliver_persona(
        &self,
        store: &Store,
        key: &str,
        only: Option<&PersonaBinding>,
    ) -> DispatchResult<bool> {
        self.deliver_pair(store, key, only, None)
    }

    fn deliver_pair(
        &self,
        store: &Store,
        key: &str,
        only: Option<&PersonaBinding>,
        opened: Option<&SharedPersona>,
    ) -> DispatchResult<bool> {
        let deferred = |at| self.schedule_persona_delivery(at);
        let Some(turn) = store
            .persona_pair_for(key, only, None, deferred)
            .map_err(DispatchError::internal_with_cause)?
        else {
            return Ok(false);
        };
        let deliver = |persona: &SharedPersona, binding: &PersonaBinding| {
            if turn.remote_generation.is_some()
                && self.generation(persona)? != turn.remote_generation
            {
                return Err(missing());
            }
            let Some(turn) = store
                .persona_pair_for(key, None, Some(binding), deferred)
                .map_err(DispatchError::internal_with_cause)?
            else {
                return Ok(false);
            };
            self.commit_pair(persona, &turn)?;
            if let Some(http) = &turn.http {
                self.finish_http_pair(store, &turn, http)?;
            }
            store
                .complete_persona(key, &turn.work_identity, binding)
                .map_err(DispatchError::internal_with_cause)?;
            self.release_persona(&binding.persona_id);
            Ok(true)
        };
        let result = match opened {
            Some(persona) => deliver(persona, &turn.binding),
            None => self
                .with_bound_persona(&turn.binding, |persona, binding| deliver(&persona, binding)),
        };
        if turn.remote_generation.is_some() && matches!(&result, Err(e) if e.code == "NOT_FOUND") {
            store
                .retire_remote_pair(key)
                .map_err(DispatchError::internal_with_cause)?;
            return Ok(false);
        }
        result
    }

    fn commit_pair(
        &self,
        persona: &SharedPersona,
        turn: &crate::capture::persona::Turn,
    ) -> DispatchResult<(InputId, InputId)> {
        let key = &turn.key;
        let reply = turn.reply.as_ref().expect("completed pair");
        let suffix = &key[..38];
        persona
            .commit_turn_with_directory(
                PARTNER_ID,
                &turn.session,
                TurnMessage {
                    text: &turn.prompt.text,
                    occurred_at: turn.prompt.occurred_at,
                    dedupe_key: Some(&utterance_key(key)),
                },
                TurnMessage {
                    text: &reply.text,
                    occurred_at: reply.occurred_at,
                    dedupe_key: Some(&format!("a-{suffix}")),
                },
                if turn.context_supplied {
                    ContextDelivery::Supplied
                } else {
                    ContextDelivery::NotSupplied
                },
                self.persona_directory_key(&turn.directory)?,
                &Cancel::new(),
            )
            .map_err(|error| match error {
                Error::Forgotten if turn.http.is_some() => {
                    conflict("The persona turn was forgotten")
                }
                Error::Memory(memnive_core::Error::Conflict) if turn.http.is_some() => {
                    conflict("The persona turn already has different content")
                }
                other => other.into(),
            })
    }
}

#[derive(Clone, Copy)]
pub(super) enum Inspection<'a> {
    Session,
    Scopes(Option<&'a BTreeSet<ScopeId>>),
    Direction,
}

struct ReadAccess {
    scopes: PersonaScopes,
    binding: PersonaBinding,
    direction: Option<psynive_core::EffectiveLearningDirection>,
}

pub(super) struct PersonaScopes {
    pub(super) notes: ScopeId,
    pub(super) conversation: Option<Scope>,
    pub(super) readable: Vec<Scope>,
}

pub(super) struct PersonaAccess {
    persona: SharedPersona,
    binding: PersonaBinding,
    pub(super) notes: ScopeId,
    pub(super) conversation: Option<Scope>,
}

fn validate_note(body: &str) -> DispatchResult<()> {
    if body.is_empty() || body.contains('\0') {
        return Err(invalid("Invalid persona note text"));
    }
    if body.encode_utf16().nth(1_024).is_some() {
        return Err(invalid(
            "Persona notes may contain at most 1,024 UTF-16 code units",
        ));
    }
    Ok(())
}

impl PersonaAccess {
    pub(super) fn remember(
        &self,
        dispatcher: &CoreDispatcher<'_>,
        input: &Value,
        connection: &Connection,
    ) -> DispatchResult {
        let body = input["body"].as_str().expect("validated body");
        let redacted;
        let body = if connection.peer.is_some() {
            body
        } else {
            redacted = dispatcher.redactor()?(body);
            &redacted
        };
        validate_note(body)?;
        let at = records::time(&input["occurredAt"])?
            .unwrap_or_else(|| chrono::Utc::now().timestamp_millis());
        let id = self
            .persona
            .record_note(PARTNER_ID, body, at, &dispatcher.cancel)?;
        Ok(json!({"id":id.to_string()}))
    }
}

#[test]
fn persona_cancellation_preserves_the_core_rpc_error() {
    let error = DispatchError::from(Error::Memory(memnive_core::Error::Cancelled));
    assert_eq!(error.code, "CANCELLED");
    assert_eq!(error.rpc_code, -32004);
    assert!(error.log_cause.is_none());
}

#[test]
fn persona_cursors_use_core_error_reasons() {
    use memnive_core::Error as Core;
    for (error, reason) in [
        (Error::Invalid("cursor"), "INVALID_CURSOR"),
        (Error::Memory(Core::InvalidCursor), "INVALID_CURSOR"),
        (Error::Memory(Core::CursorExpired), "CURSOR_EXPIRED"),
        (Error::Memory(Core::KnownAtMismatch), "KNOWN_AT_MISMATCH"),
    ] {
        let error = DispatchError::from(error);
        assert_eq!(error.code, "INVALID_ARGUMENT");
        assert_eq!(error.rpc_code, -32602);
        assert_eq!(error.reason, Some(reason));
        assert!(error.log_cause.is_none());
    }
}

#[test]
fn invalid_persona_errors_classify_only_known_fields() {
    for (field, message) in [
        ("persona_id", "Invalid persona ID"),
        ("values", "Invalid persona seed"),
        ("session_id", "Invalid persona partner or session ID"),
        ("sensitive content", "Invalid persona data or request"),
    ] {
        let error = DispatchError::from(Error::Invalid(field));
        assert_eq!(error.code, "INVALID_ARGUMENT");
        assert_eq!(error.message, message);
        assert!(error.log_cause.is_none());
    }
}
