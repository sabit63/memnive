use super::{
    WorkerClient,
    jobs::CoreJobs,
    relay,
    storage::Storage,
    work::{Providers, Threads, Work},
};
use crate::{
    api::{maintenance, memory},
    dashboard_staging::Store,
    error::{DispatchError, DispatchResult},
    platform::{PlatformPaths, persona::PersonaSelection},
    process_environment::{self, InvalidEnvironment},
    scope_host::Metadata,
};
use memnive_core::{Cancel, Core, Error};
use memnive_protocol::{
    contract::{operation_input, operation_output},
    error::RpcError,
    methods,
    session::Dispatcher,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    cell::Cell,
    collections::{BTreeMap, HashMap, HashSet},
    io,
    sync::Arc,
    time::Instant,
};
use uuid::Uuid;

mod admin;
pub(super) mod backups;
pub(super) mod capture_queue;
mod confirmation;
mod connection;
pub(super) mod history;
mod imports;
mod jsonl;
mod knowledge;
mod persona;
mod providers;
mod read;
mod records;
mod relay_capture;
pub(super) mod setup;
pub(super) mod transfer;
mod work;
mod write;
pub(super) use persona::search;
pub(super) use write::protect;
#[cfg(feature = "cli")]
pub(super) use write::redactor;

use connection::Connection;

pub(super) enum BackgroundRequest {
    PersonaEmbedding(Box<search::Job>, Box<search::Operation>),
    PersonaContext(crate::capture::remote_persona::Query),
    Integration(setup::IntegrationRequest),
    History(Box<history::ReadPlan>),
    ProviderTest(providers::ProviderTest),
    LearningStatus(Arc<Work>, crate::providers::registry::Provider, Value),
}

pub(super) struct CoreDispatcher<'a> {
    paths: &'a PlatformPaths,
    pub(super) registry: Option<Arc<relay::Registry>>,
    capture_delivery_locked: bool,
    pending_delivery: Option<relay_capture::PendingDelivery>,
    pub(super) context: relay::Context,
    storage: Storage,
    local: io::Result<super::environment::LocalEnvironment>,
    environment_labels: std::sync::Mutex<Option<Arc<records::EnvironmentLabelMap>>>,
    unavailable_generation: Uuid,
    knowledge_deletions: u64,
    query_cache_epoch: Cell<u64>,
    persona_sessions: persona::session::Sessions,
    persona_delivery_at: Cell<Option<i64>>,
    persona_delivery_retry_at: Option<Instant>,
    persona_retry_at: Cell<Option<Instant>>,
    persona_backoff: Cell<std::time::Duration>,
    failed_releases: std::cell::RefCell<HashSet<String>>,
    last_persona_error: Cell<Option<std::borrow::Cow<'static, str>>>,
    last_background_search_error: Cell<Option<std::mem::Discriminant<psynive_core::Error>>>,
    used_confirmations: HashSet<[u8; 32]>,
    forget_retry_at: Cell<Option<Instant>>,
    learning: persona::learning::Learning,
    stages: Store,
    jobs: CoreJobs,
    work: Arc<Work>,
    client: Option<WorkerClient>,
    pub(super) active_request_count: usize,
    pub(super) deferred: Option<BackgroundRequest>,
    reopened: bool,
    connections: HashMap<String, Connection>,
    cancel: Cancel,
    host: Option<DispatchResult<Metadata>>,
    #[cfg(test)]
    test_environment: Option<Vec<(std::ffi::OsString, std::ffi::OsString)>>,
}

impl<'a> CoreDispatcher<'a> {
    pub(super) fn new(paths: &'a PlatformPaths, storage: Storage) -> Self {
        Self::with_providers(paths, storage, Providers::default())
    }

    pub(super) fn with_providers(
        paths: &'a PlatformPaths,
        storage: Storage,
        providers: Providers,
    ) -> Self {
        let mut dispatcher = Self {
            local: super::environment::LocalEnvironment::detect(paths),
            environment_labels: std::sync::Mutex::new(None),
            paths,
            storage,
            registry: None,
            capture_delivery_locked: false,
            pending_delivery: Some(relay_capture::PendingDelivery::CheckFile),
            context: relay::Context::Local,
            unavailable_generation: Uuid::new_v4(),
            knowledge_deletions: 0,
            query_cache_epoch: Cell::new(0),
            persona_sessions: Default::default(),
            persona_delivery_at: Cell::new(None),
            persona_delivery_retry_at: None,
            persona_retry_at: Cell::new(None),
            persona_backoff: Cell::default(),
            failed_releases: Default::default(),
            last_persona_error: Cell::new(None),
            last_background_search_error: Cell::new(None),
            used_confirmations: HashSet::new(),
            forget_retry_at: Cell::new(None),
            learning: Default::default(),
            stages: Store {
                root: paths.root.join("run/dashboard"),
            },
            jobs: CoreJobs::default(),
            work: Arc::new(Work::new(paths, providers)),
            client: None,
            active_request_count: 0,
            deferred: None,
            reopened: false,
            connections: HashMap::new(),
            cancel: Cancel::new(),
            host: None,
            #[cfg(test)]
            test_environment: None,
        };
        dispatcher.register_environment();
        if matches!(dispatcher.storage, Storage::Available { .. }) {
            let _permission = dispatcher.work.publish_config();
            if let Err(error) = dispatcher.reconcile_scope_delete() {
                dispatcher.log_error("reconcile_scope_delete", &error);
            }
        }
        // Recover before starting capture or resuming any accepted forget.
        // Keep a failed repair pending so the next conflicting request retries it.
        let _ = dispatcher.retry_pending_delivery();
        dispatcher.resume_core();
        dispatcher
    }

    pub(super) fn set_client(&mut self, client: WorkerClient) {
        self.client = Some(client);
    }

    fn process_environment(&self) -> Result<BTreeMap<String, String>, InvalidEnvironment> {
        #[cfg(test)]
        if let Some(environment) = &self.test_environment {
            return process_environment::collect(environment.iter().cloned());
        }
        process_environment::read()
    }

    pub(super) fn take_reopened(&mut self) -> bool {
        if self.reopened {
            // The old connections cannot select personas in the restored home.
            for connection in self.connections.values() {
                connection.retry_explicit_notes.set(false);
            }
        }
        std::mem::take(&mut self.reopened)
    }

    pub(super) fn start_work(&self) -> io::Result<Threads> {
        self.work.start(&self.jobs, self.client.as_ref())
    }

    pub(super) fn set_draining(&self, draining: bool) {
        self.work.lock().draining = draining;
        self.jobs.set_draining(draining);
        if !draining {
            self.work.wake_lanes();
        }
    }

    pub(super) fn is_drained(&self) -> bool {
        self.jobs.is_drained()
    }

    pub(super) fn pause_jobs(&self) {
        self.jobs.pause();
    }

    pub(super) fn close_core(&mut self) {
        self.jobs.pause();
        self.reset_learning();
        self.work.lock().reset_database();
        self.used_confirmations.clear();
        self.persona_sessions = Default::default();
        self.storage = Storage::RestorePending;
    }

    fn reopen_core(&mut self) {
        self.storage = Storage::open(self.paths);
        self.register_environment();
        self.resume_core();
        self.reopened = true;
    }

    fn environment_id(&self) -> DispatchResult<memnive_core::EnvironmentId> {
        self.local
            .as_ref()
            .map(|local| local.id)
            .map_err(DispatchError::internal_with_cause)
    }

    fn register_environment(&mut self) {
        self.forget_environment_labels();
        if let Storage::Available { core, .. } = &self.storage {
            let result = match &self.local {
                Ok(local) => core
                    .register_environment(local.id, &local.info, &Cancel::new())
                    .map_err(|error| {
                        (
                            super::storage::error_kind(&error),
                            DispatchError::internal_with_cause(error),
                        )
                    }),
                Err(error) => Err(("Environment", DispatchError::internal_with_cause(error))),
            };
            if let Err((kind, error)) = result {
                self.log_error("register_environment", &error);
                self.storage = Storage::Unavailable { kind };
            }
        }
    }

    fn resume_core(&self) {
        self.publish_capture();
        if let Storage::Available { core, .. } = &self.storage {
            self.load_background_scopes();
            self.jobs.resume(core);
            self.work.wake_lanes();
        }
    }

    pub(super) fn begin_request(&mut self, cancel: Cancel, host: Option<DispatchResult<Metadata>>) {
        self.cancel = cancel;
        self.host = host;
    }

    fn core(&self) -> DispatchResult<&Core> {
        self.shared_core().map(Arc::as_ref)
    }

    fn shared_core(&self) -> DispatchResult<&Arc<Core>> {
        match &self.storage {
            Storage::Available { core, .. } => Ok(core),
            Storage::Unavailable { kind } => Err(storage_error(kind)),
            Storage::RestorePending => Err(storage_error("RestorePending")),
        }
    }

    fn log_error(&self, method: &str, error: &DispatchError) {
        if let Some(cause) = &error.log_cause {
            let _ = crate::worker_logs::append(
                &self.paths.root.join("logs"),
                "error",
                "INTERNAL",
                &format!("{method}: {cause}"),
                None,
            );
        }
    }

    fn operation(
        &mut self,
        method: &str,
        input: &Value,
        request_id: &Value,
        hello: &Value,
        credential: &Value,
    ) -> DispatchResult {
        if !handles(method) {
            return Err(DispatchError::internal());
        }
        // An empty source is equivalent to an absent source.
        let mut normalized;
        let input = if method == "memory.remember" && input["sourceTag"] == "" {
            normalized = input.clone();
            normalized
                .as_object_mut()
                .expect("sourceTag is a field")
                .remove("sourceTag");
            &normalized
        } else {
            input
        };
        validate_input(method, input)?;
        self.cancel.check()?;
        let work;
        let delivery = if method == "memory.forget"
            || (method == "admin.data.purge" && input["dryRun"] != true)
        {
            self.retry_pending_delivery()
                .map_err(DispatchError::internal_with_cause)?;
            let store = crate::capture::Store::local(self.paths)
                .map_err(DispatchError::internal_with_cause)?;
            work = Arc::clone(&self.work);
            let guard = capture_queue::lock_for_deletion(
                &work,
                &store,
                self.core()?,
                self.environment_id()?,
                &self.cancel,
            )
            .map_err(capture_queue::recovery_error)?;
            Some(guard)
        } else {
            None
        };
        // Nested forget recovery shares the outer delivery guard.
        self.capture_delivery_locked = delivery.is_some();
        let result = self.execute_operation(method, input, request_id, hello, credential);
        self.capture_delivery_locked = false;
        result
    }

    fn execute_operation(
        &mut self,
        method: &str,
        input: &Value,
        request_id: &Value,
        hello: &Value,
        credential: &Value,
    ) -> DispatchResult {
        let connection = self
            .connections
            .get(hello["connectionId"].as_str().expect("validated hello"))
            .ok_or_else(DispatchError::internal)?;
        // The authenticated origin stays on the connection across requests.
        if let Some(access) = methods::persona_access(method) {
            use methods::PersonaAccess;
            if connection.peer.is_some() && access != PersonaAccess::Inventory {
                return Err(denied());
            }
            let terminal = matches!(self.context, relay::Context::Terminal { .. });
            if terminal {
                match access {
                    PersonaAccess::Inventory => {}
                    PersonaAccess::DirectorySelection if input["directory"].is_string() => {}
                    PersonaAccess::DirectorySelection | PersonaAccess::LocalOnly => {
                        return Err(denied());
                    }
                    PersonaAccess::Context => {
                        let (Some(session), Some(project)) =
                            (&connection.external_session, &connection.project_path)
                        else {
                            return Err(denied());
                        };
                        let query = crate::capture::Store::for_home(&self.paths.home)
                            .and_then(|store| store.remote_query(input, session, project))
                            .map_err(DispatchError::internal_with_cause)?;
                        if let Some(query) = query {
                            self.deferred = Some(BackgroundRequest::PersonaContext(query));
                            return Ok(Value::Null);
                        }
                        return Self::operation_result(
                            method,
                            &json!({"context":null}),
                            request_id,
                        );
                    }
                }
            } else {
                self.require_local_personas()?;
            }
            if access == PersonaAccess::Context && input.get("remote").is_some() {
                return Err(denied());
            }
        }
        if method.starts_with("admin.backup.") || method == "admin.persona.discard" {
            let value = if method == "admin.persona.discard" {
                self.discard_and_restore(input)?
            } else {
                self.backups(method, input, connection.peer.is_some())?
            };
            return Self::operation_result(method, &value, request_id);
        }
        if method.starts_with("admin.")
            && let Some(scope) = input["scopeId"].as_str().and_then(|id| id.parse().ok())
        {
            self.check_work_target(scope)?;
        }
        let remote = connection.peer.is_some() || !matches!(self.context, relay::Context::Local);
        let value = match method {
            "memory.capture" => self.capture(input, connection)?,
            "persona.context" | "persona.http-context" | "admin.persona.inspect" => {
                let mut search =
                    search::Search::new(Instant::now() + crate::host::PERSONA_CONTEXT_TIMEOUT);
                // Mask before excerpting, and retain only the masked query for a deferred search.
                let mut input = std::borrow::Cow::Borrowed(input);
                if method == "admin.persona.inspect"
                    && (input["query"].is_string() || input["priorQueries"].is_array())
                {
                    let mask = self.redactor()?;
                    let input = input.to_mut();
                    if let Some(query) = input["query"].as_str() {
                        input["query"] = Value::String(mask(query));
                    }
                    if let Some(prior) = input.get_mut("priorQueries").and_then(Value::as_array_mut)
                    {
                        for query in prior {
                            *query = Value::String(mask(query.as_str().expect("validated query")));
                        }
                    }
                }
                let value = self.search_persona(method, &input, connection, &mut search)?;
                if let Some(job) = search.into_job() {
                    let operation = search::Operation {
                        method: method.into(),
                        input: input.into_owned(),
                        connection: hello["connectionId"]
                            .as_str()
                            .expect("validated hello")
                            .into(),
                        context: std::mem::take(&mut self.context),
                    };
                    self.deferred = Some(BackgroundRequest::PersonaEmbedding(
                        job,
                        Box::new(operation),
                    ));
                    return Ok(Value::Null);
                }
                value
            }
            "persona.http-turn" => self.http_turn(input, connection)?,
            "persona.direction.show" => self.show_direction(connection)?,
            "persona.direction.update" => self.scoped_direction(input, connection)?,
            "admin.persona.direction.show" | "admin.persona.direction.update" => {
                self.admin_direction(input)?
            }
            "session.get" => {
                let persona = if input["workOnly"] == true {
                    Ok(None)
                } else {
                    self.work_persona_read_access(connection, persona::Inspection::Session)
                };
                connection.session(self, persona)?
            }
            "memory.search"
            | "memory.find"
            | "memory.context"
            | "memory.conversations"
            | "memory.recent"
            | "memory.remembered"
            | "memory.related"
            | "memory.get"
            | "memory.sources"
            | "memory.export"
            | "topic.list"
            | "profile.list"
            | "profile.history" => self.read(method, input, connection)?,
            "memory.remember" | "memory.forget" | "topic.rebuild" => {
                self.write(method, input, connection)?
            }
            "admin.history.scan" | "admin.history.import" => {
                let plan = self.prepare_history(method, input)?;
                self.deferred = Some(BackgroundRequest::History(Box::new(plan)));
                return Ok(Value::Null);
            }
            "admin.integration.list"
            | "admin.integration.add"
            | "admin.integration.update"
            | "admin.integration.test"
            | "admin.integration.remove" => {
                let operation = self.prepare_integration(method, input, request_id)?;
                self.deferred = Some(BackgroundRequest::Integration(operation));
                return Ok(Value::Null);
            }
            "admin.data.export" | "admin.data.import" => self.data(method, input, connection)?,
            "admin.persona.conversations"
            | "admin.persona.evidence"
            | "admin.persona.history"
            | "admin.persona.memories"
            | "admin.persona.memory"
            | "admin.persona.seed"
            | "admin.persona.state" => self.read_persona(method, input)?,
            "admin.persona.fork" => self.fork_persona(input)?,
            "admin.persona.create" => self.create_persona(input)?,
            "admin.persona.embedding" => self.persona_embedding(input)?,
            "admin.persona.work-boundary" => self.persona_work_boundary(input)?,
            "admin.persona.export" => self.export_persona(input)?,
            "admin.persona.icon.update" => self.update_icon(input)?,
            "admin.persona.inventory" => self.list_personas(connection)?,
            "admin.persona.usage.show" => self.persona_usage(input)?,
            "admin.persona.usage.intervals" => self.persona_usage_intervals(input)?,
            "admin.persona.belief.delete" => self.delete_belief(input)?,
            "admin.persona.delete" => self.delete_persona(input)?,
            "admin.persona.recover" => self.persona_recover(input)?,
            "admin.persona.select" => self.select_persona(input)?,
            "admin.persona.learning" => {
                let value = self.persona_learning(input)?;
                if self.deferred.is_some() {
                    return Ok(Value::Null);
                }
                value
            }
            "admin.provider.add"
            | "admin.provider.update"
            | "admin.provider.credentials"
            | "admin.provider.list"
            | "admin.provider.remove"
            | "admin.provider.select"
            | "admin.provider.credential.check" => {
                self.provider_operation(method, input, remote)?
            }
            "admin.provider.test" => {
                let test = self.prepare_provider_test(input, credential, remote)?;
                self.deferred = Some(BackgroundRequest::ProviderTest(test));
                return Ok(Value::Null);
            }
            "admin.config.init" | "admin.config.reset" => self.write_config(method, input)?,
            "admin.remote.code" | "admin.remote.devices" | "admin.remote.revoke" => self
                .registry
                .as_ref()
                .ok_or_else(|| {
                    DispatchError::new("FAILED_PRECONDITION", -32002, "Worker is not serving TCP")
                })?
                .admin(method, input)?,
            "admin.worker.status"
                if input["expectedHome"].as_str().is_some_and(|home| {
                    !crate::platform::same_directory(&self.paths.home, std::path::Path::new(home))
                }) =>
            {
                return Err(DispatchError::new(
                    "FAILED_PRECONDITION",
                    -32002,
                    "Worker home differs from the requested Agent home.",
                ));
            }
            "admin.worker.status" | "admin.worker.start" | "admin.worker.stop" => json!({
                "state": if method == "admin.worker.stop" { "stopping" } else { "ready" },
                "processId": std::process::id(),
                "activeRequestCount": self.active_request_count,
            }),
            "admin.knowledge.delete" => {
                self.delete_knowledge(connection.knowledge_scope(input)?, input)?
            }
            "admin.knowledge.outdated" => self.outdated_knowledge(input, connection)?,
            "admin.knowledge.rebuild" => {
                self.rebuild_knowledge(input, connection.knowledge_scope(input)?)?
            }
            "admin.knowledge.rejudge" => {
                self.rejudge_entities(input, connection.knowledge_scope(input)?)?
            }
            "admin.knowledge.sessions" => self.knowledge_sessions(input, connection)?,
            "system.work"
            | "admin.work.retry"
            | "admin.usage.intervals"
            | "admin.usage.show"
            | "admin.worker.logs" => self.work_operation(method, input, connection)?,
            _ => {
                let result = self.admin(method, input, connection);
                // A directory sync or compensation can fail after metadata changed.
                if methods::changes_scope(method) {
                    self.publish_capture();
                }
                result?
            }
        };
        if wakes_lanes(method, &value) {
            self.work.wake_lanes();
        }
        Self::operation_result(method, &value, request_id)
    }

    pub(super) fn operation_result(
        method: &str,
        value: &Value,
        request_id: &Value,
    ) -> DispatchResult {
        if !operation_output(method, value) {
            return Err(DispatchError::internal());
        }
        Ok(success(value, request_id))
    }
}

impl Drop for CoreDispatcher<'_> {
    fn drop(&mut self) {
        self.close_core();
    }
}

impl CoreDispatcher<'_> {
    fn open_session(&mut self, input: &Value) -> DispatchResult {
        self.cancel.check()?;
        let host = self
            .host
            .take()
            .transpose()
            .inspect_err(|error| self.log_error("system.hello", error))?;
        if let relay::Context::Terminal { hello, .. } = &mut self.context {
            let result = hello.take().ok_or_else(DispatchError::internal)?;
            let mut connection = Connection::default();
            connection.global_admin = input["connectionKind"] == "global-admin";
            if input["client"]["kind"] == "hook" && input["connectionKind"] == "scoped" {
                connection.external_session =
                    input["externalSessionId"].as_str().map(str::to_owned);
                connection.project_path = input["projectPath"].as_str().map(str::to_owned);
            }
            self.connections.insert(
                result["connectionId"]
                    .as_str()
                    .expect("validated connection")
                    .to_owned(),
                connection,
            );
            return Ok(result);
        }
        let (peer, revoked) = if let relay::Context::Peer(env, signal) = &self.context {
            if signal.is_closed() {
                return Err(denied());
            }
            let id = env.id.parse().map_err(|_| invalid("Invalid Environment"))?;
            if let Ok(core) = self.core() {
                core.register_environment(
                    id,
                    &memnive_core::EnvironmentInfo {
                        name: env.name.clone(),
                        os: env.os.clone(),
                        os_version: env.os_version.clone(),
                    },
                    &self.cancel,
                )?;
                self.environment_registered(id, &env.name, &env.os);
            }
            (Some(id), Some(signal.clone()))
        } else {
            (None, None)
        };
        let (mut connection, scope_id) = self
            .connect_from(input, host.as_ref(), peer)
            .inspect_err(|error| self.log_error("system.hello", error))?;
        let initialization = if let PersonaSelection::Explicit(id) = &connection.persona_selection {
            // Validate the ID separately: initialization can reject unrelated seed data.
            if let Err(error @ psynive_core::Error::Invalid("persona_id")) =
                psynive_core::Home::resolve(Some(&self.paths.root))
                    .and_then(|home| home.persona_dir(id))
            {
                return Err(error.into());
            }
            if input["client"]["kind"] == "hook" {
                // persona.context opens the SDK against the signed prompt.
                crate::platform::persona::check_created(self.paths, id).map_err(persona::file_error)
            } else {
                self.initialize_persona(id).map(|_| ())
            }
        } else if connection.persona_mcp
            && connection.persona_selection == PersonaSelection::Inherit
        {
            self.initialize_inherited_persona(&connection)
        } else {
            Ok(())
        };
        if let Err(error) = initialization {
            if error.code == "NOT_FOUND"
                && matches!(connection.persona_selection, PersonaSelection::Explicit(_))
            {
                return Err(error);
            }
            self.log_error("system.hello", &error);
            connection.persona_unavailable();
            if connection.persona_mcp {
                self.schedule_notes_retry(&connection);
            }
        }
        connection.revoked = revoked;
        connection.deletions_at_open = self.work.deletions();
        let id = Uuid::now_v7().to_string();
        let generation = match &self.storage {
            Storage::Available { generation, .. } => generation,
            _ => self.unavailable_generation.as_bytes(),
        };
        let mut digest = Sha256::new();
        digest.update(b"memnive-generation");
        digest.update(generation);
        let mut result = json!({
            "protocolVersion": 1,
            "generation": crate::encoding::hex(&digest.finalize()[..16]),
            "connectionId": id,
            "connectionKind": input["connectionKind"],
            "capabilities": {"fts": self.fts(), "vector": self.vector_state()},
        });
        if let Some(scope_id) = scope_id {
            result["scopeId"] = json!(scope_id.to_string());
        }
        // Hooks do not connect while the last published policy says off, so any
        // connection retries a failed publication.
        let unpublished = self.work.lock().capture.policy_failed;
        if unpublished || (input["client"]["kind"] == "hook" && self.captures(&connection)?) {
            self.publish_capture();
        }
        self.connections.insert(id, connection);
        Ok(result)
    }
}

impl Dispatcher for CoreDispatcher<'_> {
    fn hello(&mut self, input: &Value, _: &str) -> Result<Value, RpcError> {
        self.open_session(input).map_err(RpcError::from)
    }

    fn dispatch(&mut self, request: &Value, hello: &Value, _: &str) -> Result<Value, RpcError> {
        let method = request["method"].as_str().expect("validated method");
        if !matches!(
            method,
            "admin.worker.status" | "admin.worker.stop" | "system.status"
        ) && self.work.update_pending()
        {
            let _publish = self.work.publish_config();
            crate::providers::registry::Update::recover(&self.paths.root)
                .map_err(|_| DispatchError::internal())?;
            self.work.set_update_pending(false);
            self.work.wake_lanes();
        }
        // Revocation and restore run on this thread. The TCP task may still be
        // waiting to observe the disconnect when its queued request reaches us.
        if self
            .connections
            .get(hello["connectionId"].as_str().expect("validated hello"))
            .and_then(|c| c.revoked.as_ref())
            .is_some_and(tokio::sync::watch::Receiver::is_closed)
        {
            return Err(denied().into());
        }
        if matches!(self.context, relay::Context::Transfer { .. }) {
            let relay::Context::Transfer { generation, action } = std::mem::take(&mut self.context)
            else {
                unreachable!()
            };
            return self
                .transfer(request, hello, &generation, *action)
                .map_err(RpcError::from);
        }
        let terminal = if let relay::Context::Terminal {
            status,
            persona_inventory,
            ..
        } = &self.context
        {
            if !relay::local(request) && persona_inventory.is_none() {
                if methods::diagnostic(method) && status["state"] != "connected" {
                    if !operation_input(method, &request["params"]) {
                        return Err(invalid("Invalid method parameters").into());
                    }
                    let value = relay::diagnostics(&self.paths.home, method, status)?;
                    return Ok(Self::operation_result(
                        method,
                        &value,
                        &request["requestId"],
                    )?);
                }
                return Err(relay::failure(status).into());
            }
            true
        } else {
            false
        };
        // Direct CLI updates merge a previous list result. Dashboard checks
        // its revision on the enclosing request instead.
        if method == "admin.provider.update"
            && request["params"].get("expectedConfigRevision").is_none()
        {
            return Err(invalid("Provider update requires a configuration revision").into());
        }
        let result = if method == "dashboard.admin.execute.v1" {
            // Dashboard's envelope validates the operation and the Scope before dispatch.
            let stages = self.stages.clone();
            let directory_selection = request["params"]["operation"] == "admin.persona.select"
                && request["params"]["input"]["directory"].is_string();
            let revision = if terminal && !directory_selection {
                Err(denied())
            } else {
                self.config().map(|config| config.revision)
            };
            crate::dashboard_protocol::execute(
                &request["params"],
                hello,
                &stages,
                || revision.map(|revision| u64::try_from(revision).expect("validated revision")),
                |operation, input| {
                    self.operation(operation, input, &request["requestId"], hello, &Value::Null)
                },
            )
            .map(|result| success(&result, &request["requestId"]))
        } else {
            self.operation(
                method,
                &request["params"],
                &request["requestId"],
                hello,
                &request["credential"],
            )
        };
        // Embedded clients bypass ipc_server. Check the entire escaped JSON-RPC
        // response here, including the caller's actual id, before returning it.
        if method == "admin.persona.export"
            && let Ok(value) = &result
        {
            let response = json!({"jsonrpc":"2.0","id":request["id"],"result":value});
            if memnive_protocol::frame::encode_frame(&response).is_err() {
                return Err(RpcError::new(
                    "PAYLOAD_TOO_LARGE",
                    -32000,
                    "Persona template exceeds the 8 MiB IPC frame limit",
                ));
            }
        }
        result
            .inspect_err(|error| self.log_error(method, error))
            .map_err(RpcError::from)
    }

    fn release(&mut self, connection_id: &str) {
        self.connections.remove(connection_id);
    }
}

pub(super) fn handles(method: &str) -> bool {
    use methods::Route;
    match methods::route(method) {
        Some(Route::Local | Route::Upstream | Route::Both) => true,
        Some(Route::Envelope) | None => false,
    }
}

fn wakes_lanes(method: &str, value: &Value) -> bool {
    match method {
        "memory.capture" => value.get("id").is_some(),
        "memory.forget" | "admin.knowledge.rebuild" | "admin.knowledge.rejudge" => {
            value["mode"] == "execute"
        }
        "admin.config.init" | "admin.config.reset" => value["status"] == "applied",
        "admin.data.purge" => value["status"] == "purged",
        _ => methods::always_wakes_lanes(method),
    }
}

fn success(value: &Value, request_id: &Value) -> Value {
    json!({"ok": true, "value": value, "requestId": request_id})
}

pub(super) fn validate_input(method: &str, input: &Value) -> DispatchResult<()> {
    if methods::uses_memory_read_validation(method) {
        memory::validate(method, input)?;
    } else if methods::uses_memory_command_or_session_validation(method) {
        memory::validate_command_or_session(method, input)?;
    } else if maintenance::handles(method) {
        maintenance::input(method, input)?;
    } else if !operation_input(method, input) {
        return Err(invalid("Invalid method parameters"));
    }
    Ok(())
}

fn integer<T: TryFrom<i64>>(value: &Value) -> DispatchResult<Option<T>> {
    memnive_protocol::contract::optional_integer(value).map_err(invalid)
}

fn invalid(message: &'static str) -> DispatchError {
    DispatchError::new("INVALID_ARGUMENT", -32602, message)
}

fn conflict(message: &'static str) -> DispatchError {
    DispatchError::new("CONFLICT", -32003, message)
}

fn denied() -> DispatchError {
    DispatchError::new(
        "SCOPE_DENIED",
        -32001,
        "Scope is outside this connection's grant",
    )
}

fn not_found() -> DispatchError {
    DispatchError::new("NOT_FOUND", -32002, "Scope not found")
}

fn reason(mut error: DispatchError, reason: &'static str) -> DispatchError {
    error.reason = Some(reason);
    error
}

impl From<InvalidEnvironment> for DispatchError {
    fn from(error: InvalidEnvironment) -> Self {
        let mut result = reason(
            DispatchError::new("FAILED_PRECONDITION", -32002, error.to_string()),
            InvalidEnvironment::REASON,
        );
        result.values = Some(Box::new(json!({"variableName": error.variable_name()})));
        result
    }
}

fn storage_error(kind: &str) -> DispatchError {
    let mut error = reason(
        DispatchError::new("STORAGE_UNAVAILABLE", -32004, "Database is unavailable"),
        "DATABASE_USAGE_UNAVAILABLE",
    );
    error.values = Some(Box::new(json!({"kind": kind})));
    error
}

impl From<Error> for DispatchError {
    fn from(error: Error) -> Self {
        match error {
            Error::Invalid(_) => invalid("Invalid core argument"),
            Error::UnknownScope => not_found(),
            Error::ScopeConflict | Error::Conflict => {
                conflict("Core operation conflicts with existing data")
            }
            Error::Cancelled => DispatchError::new("CANCELLED", -32004, "Operation cancelled"),
            Error::InvalidCursor => reason(invalid("Invalid cursor"), "INVALID_CURSOR"),
            Error::CursorExpired => reason(invalid("Cursor expired"), "CURSOR_EXPIRED"),
            Error::KnownAtMismatch => reason(invalid("Record time differs"), "KNOWN_AT_MISMATCH"),
            Error::InUse
            | Error::SchemaMismatch
            | Error::NewerDatabase
            | Error::NotCoreDatabase
            | Error::StaleWal
            | Error::Corrupt(_)
            | Error::SymbolicLink
            | Error::SqliteUnsupported(_) => storage_error(super::storage::error_kind(&error)),
            _ => DispatchError::internal_with_cause(error),
        }
    }
}

#[cfg(test)]
mod tests;
