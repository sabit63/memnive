mod transfer;
#[cfg(feature = "cli")]
pub mod upload;
use super::{
    APP, Environment, HANDSHAKE, REQUEST, SILENCE, Settings, Stream, compatible, config::Upstream,
    encode, invalid, negotiate, read, send,
};
use crate::{
    error::{DispatchError, DispatchResult},
    platform::{
        PlatformPaths,
        persona::{self, PersonaSelection},
    },
    scope_host::Metadata,
    worker::WorkerResponse,
};
use memnive_protocol::{
    contract,
    error::RpcError,
    frame::MAX_JSON_PAYLOAD_BYTES,
    methods::{self, RelayWrite, Route},
    relay::{Admission, Handshake, Hello, Operation, Reply},
    session,
};
use serde_json::{Value, json};
use std::{
    io,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::AsyncWriteExt,
    net::TcpStream,
    time::{Instant, timeout},
};
use uuid::Uuid;

pub(super) async fn dial(host: &str, port: u16) -> io::Result<TcpStream> {
    let stream = timeout(Duration::from_secs(2), TcpStream::connect((host, port))).await??;
    super::configure(&stream)?;
    Ok(stream)
}

pub(super) async fn register(
    host: String,
    port: u16,
    code: String,
    environment: Environment,
    before_send: impl FnOnce() -> io::Result<()>,
) -> io::Result<Upstream> {
    timeout(HANDSHAKE, async {
        let stream = dial(&host, port).await?;
        register_on(stream, host, port, code, environment, before_send).await
    })
    .await?
}

pub(super) async fn register_on(
    mut stream: impl Stream,
    host: String,
    port: u16,
    code: String,
    environment: Environment,
    before_send: impl FnOnce() -> io::Result<()>,
) -> io::Result<Upstream> {
    let peer = negotiate(&mut stream).await?;
    if !compatible(&peer) {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            format!(
                "Incompatible Workers (client {APP}, server {}).",
                peer.application
            ),
        ));
    }
    before_send()?;
    send(&mut stream, &Handshake::Register { code, environment }).await?;
    match read(&mut stream, 4096).await? {
        Admission::Registered {
            registration_id,
            token,
            database_id,
        } if super::config::digest(&token)
            && Uuid::parse_str(&registration_id)
                .is_ok_and(|id| id.get_version_num() == 7 && id.to_string() == registration_id) =>
        {
            Ok(Upstream {
                host,
                port,
                database_id: Some(database_id.parse().map_err(|_| invalid())?),
                registration_id,
                token,
            })
        }
        _ => Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Worker registration failed. Request a new code.",
        )),
    }
}

struct State {
    // One failed dial must not invalidate other healthy connections.
    generation: Option<String>,
    offline: Option<String>,
    failed: Option<(Instant, Value)>,
}

pub(in crate::worker) struct Client {
    #[cfg(test)]
    pub(super) transport: Option<(crate::worker::WorkerClient, Arc<super::Registry>)>,
    #[cfg(test)]
    pub(super) offset: Mutex<Option<i32>>,
    #[cfg(test)]
    pub(super) capture_stream: Mutex<Option<Box<dyn super::Stream>>>,
    pub(super) context: tokio::sync::Mutex<super::capture::ContextChannel>,
    pub(super) upstream: Upstream,
    pub(super) refresh: std::sync::OnceLock<std::sync::mpsc::Sender<super::capture::Refresh>>,
    home: std::path::PathBuf,
    pub(super) environment: Environment,
    state: Mutex<State>,
    pub(in crate::worker) stopping: tokio::sync::watch::Sender<bool>,
    history: Arc<tokio::sync::Mutex<()>>,
}

impl Client {
    async fn terminal_hello(&self, request: &Value) -> DispatchResult<Value> {
        let params = &request["params"];
        // Check the original adapter before turning inheritance into an explicit ID.
        let mut wire = request.clone();
        if crate::host::Host::persona_mcp(params)
            && params
                .get("personaSelection")
                .is_none_or(|s| s["mode"] == "inherit")
            && let Some(project) = params["projectPath"].as_str()
            && std::path::Path::new(project).is_absolute()
        {
            let home = self.home.clone();
            let project = std::path::PathBuf::from(project);
            let selection = tokio::task::spawn_blocking(move || -> io::Result<_> {
                let paths = PlatformPaths::for_home(&home)?;
                let selection =
                    persona::remote_selection(&paths, &project, &PersonaSelection::Inherit)?;
                if matches!(selection, PersonaSelection::Explicit(_))
                    && !persona::directory_enabled(&home, &project).unwrap_or(false)
                {
                    return Ok(PersonaSelection::Disabled);
                }
                Ok(selection)
            })
            .await
            .map_err(DispatchError::internal_with_cause)?
            .map_err(DispatchError::internal_with_cause)?;
            if selection != PersonaSelection::Inherit {
                wire["params"]["personaSelection"] = json!(selection);
            }
        }
        Ok(wire)
    }

    pub(super) async fn connect(&self) -> io::Result<Box<dyn Stream>> {
        #[cfg(test)]
        if let Some((worker, registry)) = &self.transport {
            let (local, peer) = tokio::io::duplex(65536);
            tokio::spawn(super::server::serve(peer, worker.clone(), registry.clone()));
            return Ok(Box::new(local));
        }
        Ok(Box::new(
            dial(&self.upstream.host, self.upstream.port).await?,
        ))
    }

    pub(in crate::worker) fn new(
        settings: Settings,
        environment: Environment,
        home: std::path::PathBuf,
    ) -> Self {
        Self {
            home,
            #[cfg(test)]
            transport: None,
            #[cfg(test)]
            offset: Default::default(),
            #[cfg(test)]
            capture_stream: Default::default(),
            refresh: Default::default(),
            context: Default::default(),
            upstream: settings.upstream.expect("client settings"),
            environment,
            history: Default::default(),
            stopping: tokio::sync::watch::channel(false).0,
            state: Mutex::new(State {
                generation: None,
                offline: None,
                failed: None,
            }),
        }
    }
}

pub(in crate::worker) struct Link {
    client: Arc<Client>,
    stream: Option<Box<dyn Stream>>,
    generation: Option<String>,
    status: Value,
    external: Option<String>,
    hello: Option<Hello>,
    #[cfg(test)]
    pub(super) transfer_socket: Option<Box<dyn Stream>>,
    idle: Idle,
    writing: bool,
    import: Option<transfer::Progress>,
}

enum Idle {
    Monitor,
    LocalAdmin,
    TemporaryMcp,
    TemporaryDashboard,
}

fn temporary() -> String {
    Uuid::new_v4().simple().to_string()
}

pub(in crate::worker) fn status(state: &str) -> Value {
    json!({"state":state,"clientVersion":APP})
}

pub(in crate::worker) fn failure(status: &Value) -> DispatchError {
    let (kind, message) = match status["state"].as_str() {
        Some("incompatible") => (
            "RelayIncompatible",
            "The Worker relay versions or contracts differ.",
        ),
        Some("rejected") => (
            "RelayRejected",
            "Worker authentication failed. Register the device again.",
        ),
        _ => ("UpstreamUnavailable", "The upstream Worker is unavailable."),
    };
    let mut e = DispatchError::new("STORAGE_UNAVAILABLE", -32004, message);
    e.retryable = kind == "UpstreamUnavailable";
    e.reason = Some("DATABASE_USAGE_UNAVAILABLE");
    let mut values = status.clone();
    values["kind"] = json!(kind);
    e.values = Some(Box::new(values));
    e
}

fn transfer_failure(error: &io::Error) -> DispatchError {
    let kind = super::snapshot::Download::upstream_kind(error).unwrap_or_else(|| error.kind());
    failure(&status(match kind {
        io::ErrorKind::Unsupported => "incompatible",
        io::ErrorKind::PermissionDenied => "rejected",
        _ => "unreachable",
    }))
}

pub(in crate::worker) fn local(request: &Value) -> bool {
    let (method, input) = operation(request);
    methods::route(method) == Some(Route::Local)
        || (method == "admin.worker.logs" && input.get("work").is_none())
}

pub(super) fn operation(request: &Value) -> (&str, &Value) {
    let method = request["method"].as_str().unwrap_or_default();
    if methods::route(method) == Some(Route::Envelope) {
        (
            request["params"]["operation"].as_str().unwrap_or_default(),
            &request["params"]["input"],
        )
    } else {
        (method, &request["params"])
    }
}

impl Link {
    pub(in crate::worker) fn new(client: Arc<Client>) -> Self {
        Self {
            client,
            stream: None,
            generation: None,
            status: status("unchecked"),
            external: None,
            hello: None,
            #[cfg(test)]
            transfer_socket: None,
            idle: Idle::Monitor,
            writing: false,
            import: None,
        }
    }

    #[cfg(test)]
    pub(super) fn set_test_hello(&mut self, hello: Hello) {
        self.hello = Some(hello);
    }

    #[cfg(test)]
    pub(super) fn attach(&mut self, stream: impl Stream + 'static) {
        self.stream = Some(Box::new(stream));
    }

    pub(super) async fn verify(
        settings: Settings,
        environment: Environment,
        home: std::path::PathBuf,
    ) -> io::Result<()> {
        Self::admin(Arc::new(Client::new(settings, environment, home)))
            .await
            .map(|_| ())
    }

    async fn admin(client: Arc<Client>) -> io::Result<Self> {
        let mut link = Self::new(client);
        let request = json!({"jsonrpc":"2.0","id":1,"requestId":Uuid::now_v7(),"method":"system.hello",
            "params":{"protocolVersion":1,"connectionKind":"global-admin","client":{"kind":"cli"}}});
        let reply = timeout(HANDSHAKE, link.hello(request, None))
            .await??
            .filter(|_| link.stream.is_some())
            .ok_or_else(|| match link.status["state"].as_str() {
                Some("incompatible") => {
                    super::snapshot::channel::upstream_error(io::ErrorKind::Unsupported, invalid())
                }
                Some("rejected") => super::snapshot::channel::upstream_error(
                    io::ErrorKind::PermissionDenied,
                    invalid(),
                ),
                _ => invalid(),
            })?;
        link.generation = reply.value["result"]["generation"]
            .as_str()
            .map(str::to_owned);
        Ok(link)
    }

    async fn hello(
        &mut self,
        mut wire: Value,
        host: Option<&Metadata>,
    ) -> io::Result<Option<WorkerResponse>> {
        let upstream = &self.client.upstream;
        let mut stream: Box<dyn Stream> = match self.stream.take() {
            Some(stream) => stream,
            None => self.client.connect().await?,
        };
        let peer = negotiate(stream.as_mut()).await?;
        self.status["serverVersion"] = json!(peer.application);
        if !compatible(&peer) {
            self.status["state"] = json!("incompatible");
            return Ok(None);
        }
        send(
            &mut stream,
            &Handshake::Authenticate {
                registration_id: upstream.registration_id.clone(),
                token: upstream.token.clone(),
                environment: self.client.environment.clone(),
            },
        )
        .await?;
        if !matches!(read(&mut stream, 4096).await?, Admission::Accepted { .. }) {
            self.status["state"] = json!("rejected");
            return Ok(None);
        }
        self.external = wire["params"]
            .as_object_mut()
            .expect("validated hello")
            .remove("externalSessionId")
            .and_then(|id| id.as_str().map(str::to_owned));
        let hello = Hello {
            request: wire,
            path: host.and_then(|m| m.path.clone()),
            remote: host.and_then(|m| m.remote.clone()),
        };
        let request = &hello.request;
        let reply = exchange(&mut stream, request, &encode(&hello)?).await?;
        if reply.value["id"] != request["id"] {
            return Err(invalid());
        }
        if !reply.closed
            && session::valid_hello_output(&reply.value["result"])
            && reply.value["result"]["connectionKind"] == request["params"]["connectionKind"]
        {
            self.stream = Some(stream);
            self.hello = Some(hello);
            self.status["state"] = json!("connected");
        } else if !reply.closed
            || !memnive_protocol::contract::error_response().is_valid(&reply.value)
        {
            return Err(invalid());
        }
        Ok(Some(reply))
    }

    pub(in crate::worker) async fn disconnected(&mut self) {
        use tokio::io::AsyncReadExt;
        match (&mut self.stream, &self.idle) {
            (Some(stream), Idle::Monitor) => {
                let _ = stream.read_u8().await;
            }
            (_, Idle::TemporaryMcp) => {
                // A temporary hello must not pin an idle MCP session offline forever.
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            // Local status and stop can share an IPC session after upstream EOF.
            _ => std::future::pending().await,
        }
    }

    pub(in crate::worker) fn broken(&self) -> bool {
        self.stream.is_none() && self.status["state"] == "connected"
    }

    pub(in crate::worker) fn close_after_reply(&self, request: &Value) -> bool {
        self.broken()
            || (matches!(self.idle, Idle::TemporaryDashboard)
                && request["method"] != "system.hello")
    }

    pub(in crate::worker) fn reset_progress(&mut self) {
        self.writing = false;
        self.import = None;
    }

    pub(in crate::worker) fn interrupted(&self, request: &Value) -> Option<WorkerResponse> {
        (self.writing || self.import.is_some()).then(|| self.connection_failure(request, true))
    }

    fn connection_failure(&self, request: &Value, closed: bool) -> WorkerResponse {
        let mut status = self.status.clone();
        status["state"] = json!("unreachable");
        let mut error = failure(&status);
        if self.writing {
            error.retryable = false;
            error.message = if self.import.is_some() {
                "The upstream connection failed during import. The last batch's outcome is unknown. Check before retrying."
            } else {
                "The upstream connection failed during the write. The outcome is unknown. Check before retrying."
            }.into();
            error.values.as_mut().expect("relay failure")["kind"] = json!("RelayWriteUnknown");
        }
        let mut reply = error_reply(request, error, closed);
        if let Some(progress) = &self.import {
            progress.annotate(&mut reply);
        }
        reply
    }

    pub(super) async fn forward(
        &mut self,
        request: &Value,
        method: &str,
    ) -> Option<WorkerResponse> {
        let envelope = method == "dashboard.admin.execute.v1";
        let (method, original) = operation(request);
        let persona_enabled = if let Some(hello) = &self.hello
            && crate::host::Host::persona_mcp(&hello.request["params"])
            && let Some(project) = hello.request["params"]["projectPath"].as_str()
            && std::path::Path::new(project).is_absolute()
        {
            let home = self.client.home.clone();
            let project = std::path::PathBuf::from(project);
            tokio::task::spawn_blocking(move || {
                crate::platform::persona::directory_enabled(&home, &project).unwrap_or(false)
            })
            .await
            .unwrap_or(false)
        } else {
            false
        };
        let mut frame = Operation {
            persona_enabled,
            request: request.clone(),
            time_zone: None,
        };
        if let Some(object) = frame.request.as_object_mut() {
            object.remove("credential");
        }
        let params = &mut frame.request["params"];
        if envelope
            && (crate::dashboard_protocol::validate_envelope(params).is_err()
                || !crate::dashboard_protocol::is_admin_operation(method))
        {
            return Some(error_reply(
                request,
                DispatchError::new(
                    "INVALID_ARGUMENT",
                    -32602,
                    "Invalid Dashboard operation input",
                ),
                false,
            ));
        }
        let input = if envelope {
            &mut params["input"]
        } else {
            params
        };
        if method == "memory.remember" && input["sourceTag"] == "" {
            input
                .as_object_mut()
                .expect("sourceTag field")
                .remove("sourceTag");
        }
        if methods::transfer(method) {
            return Some(self.transfer(request).await);
        }
        if let Err(error) = crate::worker::dispatcher::validate_input(method, input) {
            return Some(error_reply(request, error, false));
        }
        if !persona_enabled
            && matches!(
                method,
                "persona.http-context"
                    | "persona.http-turn"
                    | "persona.direction.show"
                    | "persona.direction.update"
            )
        {
            return Some(error_reply(
                request,
                DispatchError::new(
                    "SCOPE_DENIED",
                    -32001,
                    "Persona access is disabled for this connection",
                ),
                false,
            ));
        }
        if matches!(method, "admin.scope.create" | "admin.scope.update")
            && let Err(error) = prepare_scope(input)
        {
            return Some(error_reply(request, error, false));
        }
        let requires_zone = methods::relay_requires_time_zone(method);
        if requires_zone
            || (method == "persona.direction.update" && input.get("statement").is_some())
            || (matches!(method, "memory.find" | "memory.search")
                && original.get("sourceTag").is_some())
        {
            let client = self.client.clone();
            let external = self.external.clone();
            let protected = tokio::task::spawn_blocking(move || {
                let capture = matches!(
                    frame.request["method"].as_str(),
                    Some("memory.capture" | "persona.http-turn")
                );
                if requires_zone {
                    frame.time_zone = Some(client.time_zone().map_err(|message| {
                        DispatchError::new("FAILED_PRECONDITION", -32002, message)
                    })?);
                }
                // Capture is already masked and fingerprinted before local IPC.
                if !capture {
                    let input = &mut frame.request["params"];
                    crate::worker::dispatcher::protect(&client.home, input, external.as_deref())?;
                }
                Ok(frame)
            })
            .await
            .unwrap_or_else(|_| Err(DispatchError::internal()));
            frame = match protected {
                Ok(frame) => frame,
                Err(error) => return Some(error_reply(request, error, false)),
            };
        }
        // Redaction and path resolution can grow an otherwise valid request.
        let Ok(bytes) = encode(&frame) else {
            let error = DispatchError::new(
                "PAYLOAD_TOO_LARGE",
                -32000,
                "Request exceeds the relay frame limit",
            );
            return Some(error_reply(request, error, false));
        };
        // Cancellation drops the socket along with the future. A late reply can
        // never be mistaken for the next operation on an embedded connection.
        let mut stream = self.stream.take().expect("live relay");
        self.writing = writes(method, original);
        let result = exchange(&mut stream, request, &bytes).await;
        let mut reply = match result {
            Ok(reply) if valid_response(request, method, &reply.value) => reply,
            _ => {
                if methods::diagnostic(method) {
                    return None;
                }
                return Some(self.connection_failure(request, true));
            }
        };
        if !reply.closed {
            self.stream = Some(stream);
        }
        if methods::diagnostic(method) && reply.value["result"]["ok"] == true {
            let home = self.client.home.clone();
            let local =
                tokio::task::spawn_blocking(move || super::local_state(&home, "ready")).await;
            let Ok(Ok(local)) = local else {
                return Some(error_reply(
                    request,
                    DispatchError::internal(),
                    reply.closed,
                ));
            };
            let data = &mut reply.value["result"]["value"];
            data["local"] = local;
            data["upstream"] = self.status.clone();
        }
        Some(reply)
    }

    pub(in crate::worker) async fn refresh_after_scope_change(
        &mut self,
        request: &Value,
        reply: &WorkerResponse,
        stopping: &mut tokio::sync::watch::Receiver<bool>,
    ) {
        let result = if request["method"] == "dashboard.admin.execute.v1" {
            &reply.value["result"]["result"]
        } else {
            &reply.value["result"]
        };
        if methods::changes_scope(operation(request).0)
            && result["ok"] == true
            && let Some(refresh) = self.client.refresh.get()
        {
            let (done, wait) = tokio::sync::oneshot::channel();
            let _ = refresh.send(Some(done));
            tokio::select! {
                _ = stopping.wait_for(|stop| *stop) => (),
                _ = timeout(HANDSHAKE, wait) => (),
            }
        }
    }

    // A Dashboard write uses global-admin, whose Dashboard grant does not
    // include inventory. Use the Worker's own admin session for that check.
    async fn selection_inventory(&mut self, request: &Value) -> Option<Value> {
        let (method, input) = operation(request);
        let params = &self.hello.as_ref()?.request["params"];
        if method != "admin.persona.select"
            || !input["directory"].is_string()
            || !input["personaId"].is_string()
            || params["connectionKind"] != "global-admin"
            || self.stream.is_none()
            || !contract::operation_input(method, input)
        {
            return None;
        }
        let method = "admin.persona.inventory";
        let query =
            json!({"jsonrpc":"2.0","id":1,"requestId":Uuid::now_v7(),"method":method,"params":{}});
        let mut reply = match (
            params["client"]["kind"].as_str()?,
            request["method"].as_str()?,
        ) {
            ("cli", "admin.persona.select") => self.forward(&query, method).await?,
            ("dashboard", "dashboard.admin.execute.v1") => {
                let mut admin = Self::admin(self.client.clone()).await.ok()?;
                admin.forward(&query, method).await?
            }
            _ => return None,
        };
        (!reply.closed && reply.value["result"]["ok"] == true)
            .then(|| reply.value["result"]["value"].take())
    }

    pub(in crate::worker) async fn prepare(
        &mut self,
        request: &Value,
        host: Option<&Metadata>,
    ) -> DispatchResult<super::Context> {
        if let Some(generation) = &self.generation {
            if local(request) {
                let persona_inventory = self.selection_inventory(request).await;
                return Ok(super::Context::Terminal {
                    hello: None,
                    persona_inventory,
                    status: self.status.clone(),
                    stale: false,
                });
            }
            let method = request["method"].as_str().unwrap_or_default();
            let remote = (methods::relay_enabled(method)
                || methods::route(method) == Some(Route::Envelope))
                && session::valid_request(request)
                && (request.get("credential").is_none()
                    || (matches!(
                        method,
                        "admin.provider.add" | "admin.provider.test" | "admin.provider.update"
                    ) && self
                        .hello
                        .as_ref()
                        .is_some_and(|h| h.request["params"]["client"]["kind"] == "cli")));
            let connected = self.status["state"] == "connected";
            let lost = connected
                && self
                    .stream
                    .as_mut()
                    .is_none_or(|stream| stream.disconnected());
            let stale = {
                let state = self.client.state.lock().expect("relay state");
                state.generation.as_ref() != Some(generation)
                    && state.offline.as_ref() != Some(generation)
            };
            if !stale
                && remote
                && connected
                && !lost
                && let Some(mut reply) = self.forward(request, method).await
            {
                if !reply.closed && operation(request).0 == "admin.persona.inventory" {
                    let result = if method == "dashboard.admin.execute.v1" {
                        &mut reply.value["result"]["result"]
                    } else {
                        &mut reply.value["result"]
                    };
                    if result["ok"] == true {
                        return Ok(super::Context::Terminal {
                            hello: None,
                            persona_inventory: Some(result["value"].take()),
                            status: self.status.clone(),
                            stale: false,
                        });
                    }
                }
                return Ok(super::Context::Reply(reply));
            }
            if lost {
                self.stream = None;
            }
            let mut status = self.status.clone();
            let fallback = !stale && remote && methods::diagnostic(method) && self.broken();
            if fallback {
                status["state"] = json!("unreachable");
            }
            return Ok(super::Context::Terminal {
                hello: None,
                persona_inventory: None,
                status,
                stale: stale || (lost && !fallback),
            });
        }
        let params = &request["params"];
        if request["method"] != "system.hello"
            || !session::valid_request(request)
            || !session::valid_hello_input(params)
            || request.get("credential").is_some()
        {
            return Ok(super::Context::Local);
        }
        // Resolve before dialing, even when a recent failure skips the dial.
        let wire = self.client.terminal_hello(request).await?;
        let explicit = params["personaSelection"]["mode"] == "explicit";
        let hook = params["client"]["kind"] == "hook";
        let cached = self
            .client
            .state
            .lock()
            .expect("relay state")
            .failed
            .clone()
            .filter(|(when, _)| when.elapsed() < Duration::from_millis(500));
        let mut attempted = false;
        let mut response = None;
        if let Some((_, status)) = cached {
            self.status = status;
        } else if !hook {
            attempted = true;
            self.status = status("unreachable");
            response = timeout(HANDSHAKE, async {
                let directory_id =
                    !explicit && wire["params"]["personaSelection"]["mode"] == "explicit";
                let reply = self.hello(wire, host).await?;
                // A missing directory persona must leave work scopes usable.
                if directory_id
                    && reply.as_ref().is_some_and(|r| {
                        r.closed && r.value["error"]["data"]["code"] == "NOT_FOUND"
                    })
                {
                    let mut retry = request.clone();
                    retry["params"]["personaSelection"] = json!(PersonaSelection::Disabled);
                    return self.hello(retry, host).await;
                }
                Ok(reply)
            })
            .await
            .ok()
            .and_then(Result::ok)
            .flatten();
        }
        let response = match response {
            Some(reply) if reply.closed && params["connectionKind"] == "scoped" => {
                return Ok(super::Context::Reply(reply));
            }
            Some(reply) if reply.closed => {
                // A failed hello can be specific to this connection kind.
                attempted = false;
                None
            }
            other => other,
        };
        let mut state = self.client.state.lock().expect("relay state");
        if params["connectionKind"] == "global-admin" {
            self.idle = Idle::LocalAdmin;
        }
        let hello = if let Some(reply) = response {
            if (state.failed.is_some()
                || state.generation.as_deref() != reply.value["result"]["generation"].as_str())
                && let Some(refresh) = self.client.refresh.get()
            {
                let _ = refresh.send(None);
            }
            state.failed = None;
            state.offline = None;
            state.generation = Some(
                reply.value["result"]["generation"]
                    .as_str()
                    .expect("validated generation")
                    .to_owned(),
            );
            reply.value["result"].clone()
        } else {
            if attempted {
                state.failed = Some((Instant::now(), self.status.clone()));
            }
            // Only the upstream can validate an explicitly requested persona.
            if explicit
                || (params["client"]["kind"] == "dashboard" && params.get("scopeId").is_some())
            {
                return Err(failure(&self.status));
            }
            if params["client"]["kind"] == "mcp" {
                self.idle = Idle::TemporaryMcp;
            } else if params["client"]["kind"] == "dashboard" {
                self.idle = Idle::TemporaryDashboard;
            }
            let generation = state.offline.get_or_insert_with(temporary);
            json!({
                "connectionId":Uuid::now_v7(), "connectionKind":params["connectionKind"],
                "generation":generation, "protocolVersion":1,
                "capabilities":{"fts":"unavailable","vector":"unavailable"}
            })
        };
        self.generation = hello["generation"].as_str().map(str::to_owned);
        Ok(super::Context::Terminal {
            hello: Some(hello),
            persona_inventory: None,
            status: self.status.clone(),
            stale: false,
        })
    }
}

fn prepare_scope(input: &mut Value) -> DispatchResult<()> {
    for key in ["aliases", "expectedAliases"] {
        if let Some(aliases) = input.get_mut(key).and_then(Value::as_array_mut) {
            for alias in aliases {
                if alias["kind"] == "gitRemote" {
                    let value = alias["value"].as_str().expect("validated alias value");
                    let normalized =
                        crate::scope_host::normalize_git_alias(value).ok_or_else(|| {
                            DispatchError::new(
                                "INVALID_ARGUMENT",
                                -32602,
                                "Invalid Git remote alias",
                            )
                        })?;
                    alias["value"] = Value::String(normalized);
                }
            }
        }
    }
    for key in ["paths", "expectedPaths"] {
        if let Some(paths) = input.get_mut(key).and_then(Value::as_array_mut) {
            for path in paths {
                if let Some(resolved) = path
                    .as_str()
                    .and_then(|p| std::path::Path::new(p).canonicalize().ok())
                    && let Some(text) = resolved.to_str()
                {
                    *path = json!(text);
                }
            }
        }
    }
    Ok(())
}

async fn exchange(
    stream: &mut (impl tokio::io::AsyncWrite + tokio::io::AsyncRead + Unpin),
    request: &Value,
    frame: &[u8],
) -> io::Result<WorkerResponse> {
    let long = methods::waits_without_deadline(operation(request).0);
    let deadline = Instant::now() + REQUEST;
    tokio::time::timeout_at(deadline, stream.write_all(frame)).await??;
    loop {
        let until = if long {
            Instant::now() + SILENCE
        } else {
            deadline
        };
        match tokio::time::timeout_at(until, read(stream, MAX_JSON_PAYLOAD_BYTES)).await?? {
            Reply::Alive if long => {}
            Reply::Alive => return Err(invalid()),
            Reply::Response { value, closed } => return Ok(WorkerResponse { value, closed }),
        }
    }
}

impl Client {
    pub(super) fn time_zone(&self) -> Result<String, &'static str> {
        #[cfg(test)]
        if let Some(seconds) = *self.offset.lock().unwrap() {
            return fixed_zone(seconds);
        }
        time_zone()
    }
}

pub(in crate::worker) fn time_zone() -> Result<String, &'static str> {
    [
        std::env::var("TZ").ok(),
        iana_time_zone::get_timezone().ok(),
    ]
    .into_iter()
    .flatten()
    .find_map(|zone| zone.trim_start_matches(':').parse::<chrono_tz::Tz>().ok())
    .map_or_else(
        || fixed_zone(chrono::Local::now().offset().local_minus_utc()),
        |zone| Ok(zone.to_string()),
    )
}

fn fixed_zone(seconds: i32) -> Result<String, &'static str> {
    const MESSAGE: &str =
        "Cannot determine the local time zone. Set TZ to an IANA name and restart the Worker.";
    if seconds == 0 {
        return Ok("UTC".into());
    }
    if seconds % 3600 != 0 {
        return Err(MESSAGE);
    }
    // IANA Etc/GMT names use POSIX signs, west of UTC is positive.
    format!("Etc/GMT{:+}", -(seconds / 3600))
        .parse::<chrono_tz::Tz>()
        .map(|zone| zone.to_string())
        .map_err(|_| MESSAGE)
}

fn error_reply(request: &Value, error: DispatchError, closed: bool) -> WorkerResponse {
    WorkerResponse {
        closed,
        value: RpcError::from(error).response(&request["id"], Some(&request["requestId"])),
    }
}

fn writes(method: &str, input: &Value) -> bool {
    match methods::relay_write(method) {
        RelayWrite::Never => false,
        RelayWrite::Always => true,
        RelayWrite::Execute => input["mode"] == "execute",
        RelayWrite::Apply => input["mode"] == "apply",
        RelayWrite::UnlessDryRun => input["dryRun"] != true,
    }
}

fn valid_response(request: &Value, method: &str, value: &Value) -> bool {
    if value["jsonrpc"] != "2.0" || value["id"] != request["id"] {
        return false;
    }
    if value.get("error").is_some() {
        return contract::error_response().is_valid(value)
            && value["error"]["data"]["requestId"] == request["requestId"];
    }
    let result = if request["method"] == "dashboard.admin.execute.v1" {
        let envelope = &value["result"];
        if envelope["operation"] != method
            || !crate::contract_validation::dashboard::Contract::AdminResponse.valid(envelope)
        {
            return false;
        }
        &envelope["result"]
    } else {
        &value["result"]
    };
    result["requestId"] == request["requestId"]
        && contract::core_result().is_valid(result)
        && (result["ok"] == false || contract::operation_output(method, &result["value"]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transfer_handshake_preserves_non_retryable_failures() {
        for (kind, expected, retryable) in [
            (io::ErrorKind::Unsupported, "RelayIncompatible", false),
            (io::ErrorKind::PermissionDenied, "RelayRejected", false),
            (io::ErrorKind::NotConnected, "UpstreamUnavailable", true),
        ] {
            let error = crate::worker::relay::snapshot::channel::upstream_error(kind, invalid());
            let failure = transfer_failure(&error);
            assert_eq!(failure.values.unwrap()["kind"], expected);
            assert_eq!(failure.retryable, retryable);
        }
    }

    #[test]
    fn uncertain_writes_follow_execution_mode_and_dry_run() {
        for method in [
            "memory.forget",
            "admin.knowledge.rebuild",
            "admin.knowledge.rejudge",
        ] {
            assert!(!writes(method, &json!({"mode":"preview"})));
            assert!(writes(method, &json!({"mode":"execute"})));
        }
        assert!(!writes("admin.provider.select", &json!({"mode":"preview"})));
        assert!(writes("admin.provider.select", &json!({"mode":"apply"})));
        for method in [
            "admin.config.init",
            "admin.config.reset",
            "admin.data.purge",
            "admin.backup.restore",
        ] {
            assert!(!writes(method, &json!({"dryRun":true})));
            assert!(writes(method, &json!({"dryRun":false})));
            assert!(writes(method, &json!({})));
        }
        assert!(writes("memory.remember", &json!({})));
        assert!(!writes("session.get", &json!({})));
    }
}
