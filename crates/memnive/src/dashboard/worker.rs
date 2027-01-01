//! Dashboard IPC and opaque-ID staging. Requests can start the local Worker when its IPC endpoint is missing.
use crate::{
    contract_validation::dashboard::Contract,
    ipc::{
        WorkerEndpoint, WorkerIpcClient,
        launcher::{self, ConnectError, LaunchError},
    },
    platform::PlatformPaths,
};
use memnive_protocol::methods;
pub use memnive_protocol::methods::{abandonable, can_replay};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering};
use std::{collections::HashMap, fs::File, io, io::Seek, path::PathBuf, sync::Arc, time::Duration};
use tokio::sync::Mutex;
use uuid::Uuid;

#[path = "remote.rs"]
mod remote;
#[path = "requests.rs"]
mod requests;
pub use requests::{
    BODY_LIMIT, Endpoint, REQUEST_LIMIT, Route, admin_request, read_request, session,
    system_request, version_request,
};

/// How long an HTTP or Desktop Dashboard request may wait for the Worker.
pub fn admin_timeout(operation: &str, default: Duration) -> Option<Duration> {
    if methods::waits_without_deadline(operation) {
        None
    } else {
        Some(default)
    }
}

#[derive(Debug)]
pub struct Failure {
    pub status: u16,
    pub message: &'static str,
    worker_code: Option<String>,
    worker_reason: Option<String>,
    worker_values: Option<Box<Value>>,
}

impl Failure {
    pub fn new(status: u16, message: &'static str) -> Self {
        Self {
            status,
            message,
            worker_code: None,
            worker_reason: None,
            worker_values: None,
        }
    }

    fn unavailable(read_only: bool) -> Self {
        Self {
            status: 503,
            message: if read_only {
                "Worker connection unavailable. Refresh to reconnect."
            } else {
                "Worker connection was lost. Refresh and verify the result before retrying."
            },
            worker_code: None,
            worker_reason: None,
            worker_values: None,
        }
    }
    pub(crate) fn stage_io(error: &io::Error) -> Self {
        // An invalid ID names no stage.
        if matches!(
            error.kind(),
            io::ErrorKind::NotFound | io::ErrorKind::InvalidInput
        ) {
            Self::new(404, "Stage not found")
        } else {
            Self::internal()
        }
    }

    fn internal() -> Self {
        Self::new(500, "dashboard request failed")
    }
    fn application(error: &Value) -> Self {
        if error["data"]["values"]["kind"] == "RelayWriteUnknown" {
            return Self::new(
                500,
                "The write outcome is unknown. Check the result before retrying.",
            );
        }
        let status = match error["data"]["code"].as_str() {
            Some("CONFLICT") => 409,
            Some("WORKER_UNAVAILABLE") => 503,
            Some("INVALID_ARGUMENT") => 400,
            Some("SCOPE_DENIED") => 403,
            Some("NOT_FOUND") => 404,
            _ => 500,
        };
        Self::new(status, "dashboard request failed").with_worker_metadata(error)
    }

    fn with_worker_metadata(mut self, error: &Value) -> Self {
        // The Dashboard boundary exposes only validated Worker codes and reasons,
        // and values only in the shapes its error contract lists.
        let data = &error["data"];
        self.worker_code = data
            .get("code")
            .filter(|code| Contract::WorkerCode.valid(code))
            .and_then(Value::as_str)
            .map(str::to_owned);
        self.worker_reason = data
            .get("reason")
            .filter(|reason| Contract::valid_worker_reason(reason))
            .and_then(Value::as_str)
            .map(str::to_owned);
        self.worker_values = data
            .get("values")
            .filter(|values| Contract::valid_worker_values(values))
            .cloned()
            .map(Box::new);
        self
    }

    pub fn body(&self) -> Value {
        let mut body =
            json!({"schemaVersion":1,"error":{"code":self.status,"message":self.message}});
        if let Some(code) = &self.worker_code {
            body["error"]["workerCode"] = json!(code);
        }
        if let Some(reason) = &self.worker_reason {
            body["error"]["workerReason"] = json!(reason);
        }
        if let Some(values) = &self.worker_values {
            body["error"]["workerValues"] = (**values).clone();
        }
        debug_assert!(Contract::Error.valid(&body));
        body
    }
}

struct Dispatch<'a> {
    read_only: bool,
    sent: Option<&'a AtomicBool>,
}

pub struct SystemConnection {
    pub paths: PlatformPaths,
    pub(crate) reconnect_interval: Duration,
    endpoint: WorkerEndpoint,
    pub(crate) stages: crate::dashboard_staging::OwnedStages,
    executable: PathBuf,
    remote: remote::Remote,
    clients: Mutex<HashMap<String, Arc<Mutex<Option<WorkerIpcClient>>>>>,
}
impl SystemConnection {
    /// Keep the connection pool for this Dashboard's lifetime.
    pub fn new(paths: PlatformPaths, executable: PathBuf) -> Self {
        Self {
            endpoint: WorkerEndpoint::for_paths(&paths),
            reconnect_interval: Duration::from_secs(5),
            stages: crate::dashboard_staging::OwnedStages::new(
                paths.root.join("run").join("dashboard"),
            ),
            paths,
            remote: remote::Remote::default(),
            clients: Mutex::new(HashMap::new()),
            executable,
        }
    }

    pub async fn connect(paths: PlatformPaths, executable: PathBuf) -> io::Result<Self> {
        let system = Self::new(paths, executable);
        let client = system.open(&system_hello()).await.map_err(startup_error)?;
        system
            .clients
            .lock()
            .await
            .insert("system-read".into(), Arc::new(Mutex::new(Some(client))));
        Ok(system)
    }

    /// Hold a separate connection without restarting a deliberately stopped Worker.
    pub async fn keep_worker_alive(&self) -> ! {
        let mut client: Option<WorkerIpcClient> = None;
        loop {
            if client.as_mut().is_none_or(WorkerIpcClient::is_closed) {
                client = WorkerIpcClient::connect(&self.endpoint).await.ok();
            }
            tokio::time::sleep(self.reconnect_interval).await;
        }
    }

    async fn open(&self, hello: &Value) -> Result<WorkerIpcClient, ConnectError> {
        launcher::connect_hello_wait(&self.executable, &self.endpoint, hello, true).await
    }

    pub async fn request(
        &self,
        destination: &str,
        operation: &str,
        input: Value,
    ) -> Result<Value, Failure> {
        // Reuse the generated operation schema for direct Desktop callers too.
        if !Contract::SystemRequest.valid_operation(operation) {
            return Err(Failure::new(400, "dashboard request failed"));
        }
        self.request_on(
            destination,
            operation,
            input,
            system_hello(),
            Dispatch {
                read_only: can_replay(operation),
                sent: None,
            },
        )
        .await
    }
    pub async fn admin(&self, destination: &str, input: Value) -> Result<Value, Failure> {
        self.admin_tracked(destination, input, None).await
    }

    /// The Desktop host can abandon a pending write until its frame has been sent.
    pub async fn admin_tracked(
        &self,
        destination: &str,
        input: Value,
        sent: Option<&AtomicBool>,
    ) -> Result<Value, Failure> {
        let invalid = || Failure::new(400, "invalid dashboard request");
        let operation = admin_request(&input).ok_or_else(invalid)?;
        let scope = input.get("scopeId");
        let grants = |kind| methods::permission(operation, kind, "dashboard").allowed;
        let kind = if scope.is_some() && grants("scoped") {
            "scoped"
        } else if scope.is_none() && grants("system-read") {
            "system-read"
        } else if scope.is_none() && grants("global-admin") {
            "global-admin"
        } else {
            return Err(invalid());
        };
        let dispatch = Dispatch {
            read_only: methods::can_replay(operation),
            sent,
        };
        let mut hello =
            json!({"protocolVersion":1,"connectionKind":kind,"client":{"kind":"dashboard"}});
        if let Some(scope) = scope {
            hello["scopeId"] = scope.clone();
        }
        let result = if methods::waits_without_deadline(operation) {
            // This slot belongs to the request. Completion and cancellation both close its stream.
            self.exchange(
                destination,
                "dashboard.admin.execute.v1",
                input,
                &hello,
                dispatch,
                &mut None,
            )
            .await
        } else {
            self.request_on(
                destination,
                "dashboard.admin.execute.v1",
                input,
                hello,
                dispatch,
            )
            .await
        }?;
        if let Some(id) = result["transfer"]["stageId"].as_str() {
            self.stages.track(id);
        }
        Ok(result)
    }
    pub async fn read(
        &self,
        destination: &str,
        operation: &str,
        input: Value,
        scope_id: Option<&str>,
    ) -> Result<Value, Failure> {
        if !Contract::ReadRequest.valid_operation(operation) {
            return Err(Failure::new(400, "invalid dashboard request"));
        }
        let mut hello = system_hello();
        if let Some(scope) = scope_id {
            hello["connectionKind"] = json!("scoped");
            hello["scopeId"] = json!(scope);
        }
        self.request_on(
            destination,
            operation,
            input,
            hello,
            Dispatch {
                read_only: can_replay(operation),
                sent: None,
            },
        )
        .await
    }
    pub(crate) fn staging(&self) -> &crate::dashboard_staging::Store {
        &self.stages.store
    }
    /// Discards pending downloads when the Dashboard exits.
    pub fn close_stages(&self) {
        self.stages.close();
    }
    /// Removes a stage. One that was already downloaded or removed is not found.
    pub fn remove_stage(&self, id: &str) -> Result<(), Failure> {
        self.check_stage_owner(id)?;
        self.staging()
            .remove(id)
            .map_err(|error| Failure::stage_io(&error))?;
        self.stages.forget(id);
        Ok(())
    }
    /// Dashboards share the staging directory. Each one serves, saves and
    /// removes only its own stages.
    fn check_stage_owner(&self, id: &str) -> Result<(), Failure> {
        if self.stages.owns(id) {
            Ok(())
        } else {
            Err(Failure::stage_io(&io::ErrorKind::NotFound.into()))
        }
    }
    #[cfg(feature = "dashboard-http")]
    pub(crate) async fn open_stage(&self, id: &str) -> Result<File, Failure> {
        self.check_stage_owner(id)?;
        let store = self.staging().clone();
        let id = id.to_owned();
        tokio::task::spawn_blocking(move || store.open(&id))
            .await
            .map_err(|_| Failure::internal())?
            .map_err(|error| Failure::stage_io(&error))
    }
    /// Takes the stage for one download. Of concurrent downloads, only one takes it.
    #[cfg(feature = "dashboard-http")]
    pub(crate) fn consume_stage(&self, id: &str) -> Result<(), Failure> {
        self.check_stage_owner(id)?;
        self.staging()
            .unlink(id)
            .map_err(|error| Failure::stage_io(&error))?;
        self.stages.forget(id);
        Ok(())
    }
    /// Opens the verified stage at byte zero for streaming into the native save dialog's file.
    /// The stage stays until [`Self::remove_stage`], so that a failed save can be repeated.
    pub async fn export_file(&self, transfer: &Value) -> Result<File, Failure> {
        let invalid = || Failure::new(400, "Export integrity verification failed");
        if transfer["kind"] != "download" {
            return Err(invalid());
        }
        let store = self.staging().clone();
        let id = transfer["stageId"].as_str().ok_or_else(invalid)?;
        self.check_stage_owner(id)?;
        let stage_id = id.to_owned();
        let (file, size, hash) = tokio::task::spawn_blocking(move || {
            let mut file = store.open(&stage_id)?;
            let (size, hash) = crate::dashboard_staging::fingerprint(&file)?;
            file.rewind()?;
            Ok::<_, io::Error>((file, size, hash))
        })
        .await
        .map_err(|_| Failure::internal())?
        .map_err(|error| Failure::stage_io(&error))?;
        if transfer["sizeBytes"].as_u64() != Some(size) || transfer["sha256"] != hash {
            return Err(invalid());
        }
        Ok(file)
    }
    async fn request_on(
        &self,
        destination: &str,
        operation: &str,
        input: Value,
        hello: Value,
        dispatch: Dispatch<'_>,
    ) -> Result<Value, Failure> {
        let kind = hello["connectionKind"].as_str().unwrap();
        let client = {
            let mut clients = self.clients.lock().await;
            // Failed or cancelled requests leave empty slots. Keep slots shared
            // by active or queued requests so reconnects remain coalesced.
            clients.retain(|_, client| {
                Arc::strong_count(client) > 1
                    || client.try_lock().map_or(true, |slot| slot.is_some())
            });
            // Only the local pool key changes. All three connections use the
            // same system-read hello and permissions. Keep status off both
            // ordinary queues so a heartbeat avoids client-side IPC queuing
            // behind slow searches (Worker-side single-threaded dispatch still
            // applies to synchronous local reads).
            let key = if operation == "system.status" {
                "system-health".to_owned()
            } else if kind == "system-read" && dispatch.read_only {
                // Each active or queued request owns one Arc beyond the map's.
                let load = |key: &str| clients.get(key).map_or(1, Arc::strong_count);
                if load("system-read-extra") < load(kind) {
                    "system-read-extra".to_owned()
                } else {
                    kind.to_owned()
                }
            } else if let Some(scope) = hello["scopeId"].as_str() {
                format!("{kind}:{scope}")
            } else {
                kind.to_owned()
            };
            if !clients.contains_key(&key)
                && key.contains(':')
                && clients.keys().filter(|k| k.contains(':')).count() >= 16
            {
                let idle = clients
                    .iter()
                    .find_map(|(key, client)| {
                        (key.contains(':')
                            && Arc::strong_count(client) == 1
                            && client.try_lock().is_ok())
                        .then(|| key.clone())
                    })
                    .ok_or_else(|| Failure::new(429, "Dashboard is busy. Try again."))?;
                clients.remove(&idle);
            }
            clients
                .entry(key)
                .or_insert_with(|| Arc::new(Mutex::new(None)))
                .clone()
        };
        let mut slot = client.lock().await;
        self.exchange(destination, operation, input, &hello, dispatch, &mut slot)
            .await
    }

    async fn exchange(
        &self,
        destination: &str,
        operation: &str,
        input: Value,
        hello: &Value,
        Dispatch { read_only, sent }: Dispatch<'_>,
        slot: &mut Option<WorkerIpcClient>,
    ) -> Result<Value, Failure> {
        self.check_destination(destination)?;
        let request_id = Uuid::now_v7().to_string();
        for attempt in 0..if read_only { 2 } else { 1 } {
            // Taking the client makes cancellation close it. A late response
            // cannot be mistaken for a subsequent request after a timeout.
            let client = match slot.take() {
                Some(mut client) => {
                    if client.is_closed() {
                        self.open(hello).await
                    } else {
                        Ok(client)
                    }
                }
                None => self.open(hello).await,
            };
            // Opening or reconnecting may have crossed a CLI restart.
            self.check_destination(destination)?;
            let mut client = match client {
                Ok(client) => client,
                Err(ConnectError::Io(error))
                    if read_only && attempt == 0 && reconnectable(&error) =>
                {
                    continue;
                }
                Err(ConnectError::Application(error))
                    if read_only && attempt == 0 && transition(&error) =>
                {
                    continue;
                }
                Err(error) => return Err(connection_failure(&error)),
            };
            match client
                .request_tracked(operation, input.clone(), &request_id, None, || {
                    if let Some(sent) = sent {
                        sent.store(true, Ordering::Release);
                    }
                })
                .await
            {
                Ok(reply) => {
                    if let Some(error) = reply.get("error") {
                        if transition(error) {
                            if read_only && attempt == 0 {
                                continue;
                            }
                            return Err(Failure::unavailable(read_only).with_worker_metadata(error));
                        }
                        *slot = Some(client);
                        return Err(Failure::application(error));
                    }
                    *slot = Some(client);
                    return reply.get("result").cloned().ok_or_else(Failure::internal);
                }
                Err(error) if reconnectable(&error) => {
                    if read_only && attempt == 0 {
                        continue;
                    }
                    return Err(Failure::unavailable(read_only));
                }
                Err(_) => return Err(Failure::internal()),
            }
        }
        Err(Failure::unavailable(read_only))
    }
}

fn system_hello() -> Value {
    json!({"protocolVersion":1,"connectionKind":"system-read","client":{"kind":"dashboard"}})
}

const NOT_INITIALIZED: &str = "Memnive has not been initialized. Run memnive install first.";

fn startup_error(error: ConnectError) -> io::Error {
    match error {
        ConnectError::Io(error) | ConnectError::Launch(LaunchError::Io(error))
            if crate::platform::WorkerAccessDenied::from_io(&error).is_some() =>
        {
            error
        }
        error => {
            let failure = connection_failure(&error);
            let mut message = failure.message.to_owned();
            for detail in [failure.worker_code, failure.worker_reason]
                .into_iter()
                .flatten()
            {
                message.push(' ');
                message.push_str(&detail);
            }
            io::Error::other(message)
        }
    }
}

fn connection_failure(error: &ConnectError) -> Failure {
    match error {
        ConnectError::Application(error) if error["data"]["code"] == "WORKER_UNAVAILABLE" => {
            Failure::unavailable(true).with_worker_metadata(error)
        }
        ConnectError::Application(error) => Failure::application(error),
        ConnectError::Launch(LaunchError::NotInitialized) => Failure::new(503, NOT_INITIALIZED),
        ConnectError::Launch(LaunchError::Io(_)) => Failure::new(
            503,
            "Could not start the Worker. Check the Memnive installation.",
        ),
        _ => Failure::unavailable(true),
    }
}

fn transition(error: &Value) -> bool {
    error["data"]["code"] == "WORKER_UNAVAILABLE"
        && error["data"]["reason"] == "WORKER_TRANSITION_IN_PROGRESS"
}
fn reconnectable(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound
            | io::ErrorKind::ConnectionRefused
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::BrokenPipe
            | io::ErrorKind::UnexpectedEof
            | io::ErrorKind::NotConnected
            | io::ErrorKind::WriteZero
    )
}

#[cfg(test)]
#[path = "worker_transport_tests.rs"]
mod transport_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn native_export_verifies_a_large_stage_and_returns_its_bytes_from_the_start() {
        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        paths.prepare_run_directory().unwrap();
        let client = SystemConnection::new(paths, home.path().join("memnive"));
        let store = client.staging();
        let (id, path) = store.reserve().unwrap();
        let bytes = 8 * 1024 * 1024 + 1;
        let file = crate::platform::open_private_file(&path, true).unwrap();
        file.set_len(bytes).unwrap();
        drop(file);
        client.stages.track(&id);
        let descriptor = store.download(&id).unwrap();
        let mut invalid = descriptor.clone();
        invalid["sha256"] = json!("0".repeat(64));
        assert_eq!(client.export_file(&invalid).await.unwrap_err().status, 400);
        assert!(path.is_file());
        // The stage outlives a read, so that a save that failed can be repeated.
        for _ in 0..2 {
            let mut download = client.export_file(&descriptor).await.unwrap();
            assert_eq!(io::copy(&mut download, &mut io::sink()).unwrap(), bytes);
        }
        client.remove_stage(&id).unwrap();
        assert_eq!(
            client.export_file(&descriptor).await.unwrap_err().status,
            404
        );
    }

    #[tokio::test]
    async fn dashboard_operation_schemas_reject_arbitrary_direct_requests_before_transport() {
        let home = tempfile::tempdir().unwrap();
        let desktop = SystemConnection::new(
            PlatformPaths::for_home(home.path()).unwrap(),
            home.path().join("memnive"),
        );
        for operation in [
            "admin.data.purge",
            "system.integrity",
            "system.status\n",
            "",
        ] {
            assert_eq!(
                desktop
                    .request("", operation, Value::Null)
                    .await
                    .unwrap_err()
                    .status,
                400
            );
        }
        for operation in [
            "memory.export",
            "memory.remember",
            "system.status",
            "memory.search\n",
            "",
        ] {
            assert_eq!(
                desktop
                    .read("", operation, Value::Null, None)
                    .await
                    .unwrap_err()
                    .status,
                400
            );
        }
    }

    #[test]
    fn stage_removal_forgets_missing_files_and_reports_failed_ones() {
        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        paths.prepare_run_directory().unwrap();
        let client = SystemConnection::new(paths, PathBuf::new());
        let (id, path) = client.staging().reserve().unwrap();
        client.stages.track(&id);
        // The file can be gone already, as after the Worker's cleanup.
        client.remove_stage(&id).unwrap();
        assert_eq!(client.remove_stage(&id).unwrap_err().status, 404);
        assert_eq!(client.remove_stage("invalid").unwrap_err().status, 404);
        client.stages.track(&id);
        std::fs::create_dir(&path).unwrap();
        assert_eq!(client.remove_stage(&id).unwrap_err().status, 500);
        assert_eq!(
            Failure::stage_io(&io::ErrorKind::PermissionDenied.into()).status,
            500
        );
    }

    #[tokio::test]
    async fn another_dashboards_stage_is_neither_removed_nor_exported() {
        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        paths.prepare_run_directory().unwrap();
        let issuer = SystemConnection::new(paths.clone(), PathBuf::new());
        let other = SystemConnection::new(paths, PathBuf::new());
        let (id, path) = issuer.staging().reserve().unwrap();
        crate::platform::open_private_file(&path, true).unwrap();
        issuer.stages.track(&id);
        let descriptor = issuer.staging().download(&id).unwrap();

        assert_eq!(other.remove_stage(&id).unwrap_err().status, 404);
        assert_eq!(
            other.export_file(&descriptor).await.unwrap_err().status,
            404
        );
        assert!(path.is_file());
        // The refusals left the stage to the Dashboard that issued it.
        issuer.export_file(&descriptor).await.unwrap();
        issuer.remove_stage(&id).unwrap();
        assert!(!path.exists());
    }

    #[cfg(feature = "dashboard-http")]
    #[test]
    fn stage_consumption_reports_missing_and_failed_files() {
        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        paths.prepare_run_directory().unwrap();
        let client = SystemConnection::new(paths, PathBuf::new());
        let (id, path) = client.staging().reserve().unwrap();
        client.stages.track(&id);
        assert_eq!(client.consume_stage(&id).unwrap_err().status, 404);
        assert_eq!(client.consume_stage("invalid").unwrap_err().status, 404);
        std::fs::create_dir(&path).unwrap();
        assert_eq!(client.consume_stage(&id).unwrap_err().status, 500);
        // Another Dashboard's stage is as good as missing.
        client.stages.forget(&id);
        assert_eq!(client.consume_stage(&id).unwrap_err().status, 404);
    }

    #[test]
    fn unknown_relay_write_is_not_a_worker_refusal() {
        let failure = Failure::application(&json!({"data":{
            "code":"STORAGE_UNAVAILABLE","reason":"DATABASE_USAGE_UNAVAILABLE",
            "values":{"kind":"RelayWriteUnknown"}
        }}));
        assert_eq!(failure.status, 500);
        assert_eq!(
            failure.body(),
            json!({"schemaVersion":1,"error":{
                "code":500,"message":"The write outcome is unknown. Check the result before retrying."
            }})
        );
    }

    #[test]
    fn application_errors_expose_only_validated_worker_codes() {
        for (code, status) in [
            ("CONFLICT", 409),
            ("WORKER_UNAVAILABLE", 503),
            ("INVALID_ARGUMENT", 400),
            ("SCOPE_DENIED", 403),
            ("NOT_FOUND", 404),
            ("UNSUPPORTED", 500),
            ("DB_BUSY", 500),
            ("CANCELLED", 500),
            ("FUTURE_CODE_123", 500),
        ] {
            let failure = Failure::application(&json!({
                "code": -32001,
                "message": "secret-canary remote message /private/path credential=secret",
                "data": {
                    "code": code,
                    "reason": "secret-canary free text",
                    "payload": {"path": "/private/secret-canary", "credential": "secret-canary"},
                    "details": {"raw": "secret-canary"}
                }
            }));
            assert_eq!(failure.status, status);
            assert_eq!(
                failure.body(),
                json!({"schemaVersion":1,"error":{
                    "code":status,"message":"dashboard request failed","workerCode":code
                }})
            );
        }
    }

    #[test]
    fn admin_error_exposes_only_known_worker_reasons() {
        for (reason, expected) in [
            (json!("PROVIDER_IN_USE"), Some("PROVIDER_IN_USE")),
            (json!("PERSONA_BUSY"), Some("PERSONA_BUSY")),
            (
                json!("PERSONA_ARCHIVAL_PENDING"),
                Some("PERSONA_ARCHIVAL_PENDING"),
            ),
            (json!("FUTURE_REASON_123"), None),
            (json!(403), None),
        ] {
            let body = Failure::application(&json!({
                "code": -32003, "message": "secret-canary /private/path",
                "data":{"code":"CONFLICT", "reason":reason, "values":{"path":"/private/path"}}
            }))
            .body();
            let mut safe = json!({"schemaVersion":1,"error":{
                "code":409,"message":"dashboard request failed","workerCode":"CONFLICT"
            }});
            if let Some(reason) = expected {
                safe["error"]["workerReason"] = json!(reason);
            }
            assert!(Contract::Error.valid(&body), "{body}");
            assert_eq!(body, safe, "{reason}");
        }
    }

    #[test]
    fn admin_error_values_reach_the_browser_only_in_contracted_shapes() {
        let failed = |values: Value| {
            Failure::application(&json!({
                "data": {
                    "code": "FAILED_PRECONDITION",
                    "reason": "PROVIDER_CHECK_FAILED",
                    "values": values
                }
            }))
            .body()
        };
        let bare = json!({"schemaVersion":1,"error":{
            "code":500,"message":"dashboard request failed",
            "workerCode":"FAILED_PRECONDITION","workerReason":"PROVIDER_CHECK_FAILED"
        }});
        let mut kept = bare.clone();
        kept["error"]["workerValues"] = json!({"failureCode":"AUTHENTICATION_FAILED"});
        let body = failed(json!({"failureCode":"AUTHENTICATION_FAILED"}));
        assert!(Contract::Error.valid(&body), "{body}");
        assert_eq!(body, kept);
        for values in [
            json!({"failureCode":"secret-canary /private/path"}),
            json!({"failureCode":"TIMEOUT","path":"/private/path"}),
            json!({"path":"/private/path"}),
            json!({}),
            json!("TIMEOUT"),
        ] {
            assert_eq!(failed(values.clone()), bare, "{values}");
        }
    }

    #[test]
    fn application_errors_omit_missing_or_malformed_worker_codes() {
        for code in [
            json!(403),
            json!("scope_denied"),
            json!("SCOPE_DENIED\n"),
            json!("/private/credential"),
        ] {
            let failure = Failure::application(&json!({"data":{"code":code}}));
            assert_eq!(
                failure.body(),
                json!({"schemaVersion":1,"error":{"code":500,"message":"dashboard request failed"}})
            );
        }
        assert_eq!(
            Failure::application(&json!({})).body(),
            Failure::internal().body()
        );
    }

    #[test]
    fn local_failures_omit_worker_codes() {
        for failure in [
            Failure::internal(),
            Failure::unavailable(true),
            Failure::unavailable(false),
        ] {
            assert_eq!(
                failure.body(),
                json!({"schemaVersion":1,"error":{"code":failure.status,"message":failure.message}})
            );
        }
    }
}
