//! Ordered MCP adapter. Storage is owned by the existing Worker; the
//! adapter has no SQLite handle and uses only host-supplied grants.
pub(crate) mod contracts;
mod cursor;
mod forgetting;
#[cfg(feature = "mcp-http")]
mod http;
#[cfg(feature = "mcp-http")]
pub use http::HttpServer;
mod markdown;
mod reads;
mod reference;
mod status;
mod stdio;
#[cfg(test)]
mod tests;
mod tools;
mod writes;
pub use stdio::serve;
pub use tools::{HOOKLESS_TOOLS, MEMORY_TOOLS};

use crate::ipc::{WorkerEndpoint, WorkerIpcClient};
use memnive_protocol::{
    access::{MemoryAccess, PersonaSelection},
    contract,
};
use rmcp::model::{ClientJsonRpcMessage, ClientNotification, ClientRequest, JsonRpcMessage};
use serde_json::{Value, json};
use std::{
    io,
    path::{Path, PathBuf},
};
use uuid::Uuid;

pub const PROTOCOL_VERSION: &str = "2025-11-25";
pub const IMPLEMENTATION_VERSION: &str = env!("CARGO_PKG_VERSION");
fn supported_version(version: &str) -> bool {
    matches!(version, PROTOCOL_VERSION | "2025-06-18")
}

/// A host that serves conversations from several projects through one MCP
/// process. It names the conversation in each tool call's `_meta`, and its
/// hook records that conversation's directory under `capture_source`.
#[derive(Clone, Copy)]
pub struct ConversationSource {
    pub capture_source: &'static str,
    pub meta_key: &'static str,
}

impl ConversationSource {
    fn hookless_agy(self, store: &crate::capture::Store) -> bool {
        if self.capture_source != crate::hook::Host::Agy.source()
            || !matches!(store.has_session_directories(), Ok(false))
        {
            return false;
        }
        let catalog = store.paths().root.join("integrations.v1.json");
        crate::integration::catalog::read(&catalog).is_ok_and(|records| {
            !records.iter().any(|record| {
                record["adapterId"] == "agy" && record["managed"].get("hook").is_some()
            })
        })
    }
}

/// The host determines access: at launch, or per conversation for a
/// [`ConversationSource`]. Tool arguments never determine access.
#[derive(Clone)]
pub struct ConnectionOptions {
    pub conversations: Option<ConversationSource>,
    pub persona: PersonaSelection,
    pub has_hooks: bool,
    pub project_path: PathBuf,
    pub connection: String,
    pub session: Option<String>,
    pub access: MemoryAccess,
    pub admin: bool,
}

/// Listener restrictions applied on top of the Worker's live grants.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HttpPolicy {
    #[default]
    Standard,
    NoForget,
    ReadOnly,
}

pub struct McpServer {
    help: fn(&[String]) -> Option<String>,
    http: Option<HttpPolicy>,
    tool_source: Option<String>,
    /// MCP launch time, shared by all Worker connections.
    launched_at: chrono::DateTime<chrono::Utc>,
    /// Cutoff for recent reads in the selected conversation.
    connected_at: chrono::DateTime<chrono::Utc>,
    client: Option<Connection>,
    endpoint: WorkerEndpoint,
    conversations: Option<ConversationSource>,
    launch_hello: Value,
    home: PathBuf,
    hello: Value,
    accepted: bool,
    initialized: bool,
    admin: bool,
}
impl McpServer {
    /// Supply the host binary's CLI help without passing local settings to the client.
    #[must_use]
    pub fn with_help(mut self, help: fn(&[String]) -> Option<String>) -> Self {
        self.help = help;
        self
    }

    /// Connects to a running Worker. This does not create keys, scopes or a Worker.
    pub async fn connect(home: &Path, options: ConnectionOptions) -> io::Result<Self> {
        Self::connect_for_host(home, options, None).await
    }

    /// Keep the host identity separate from the user-chosen connection namespace.
    pub async fn connect_for_host(
        home: &Path,
        options: ConnectionOptions,
        host: Option<crate::hook::Host>,
    ) -> io::Result<Self> {
        Self::connect_adapter(home, options, host, None).await
    }

    /// Connect a hookless tool runner with its own capture source and directory selection.
    pub async fn connect_for_tools(
        home: &Path,
        options: ConnectionOptions,
        source: Option<&str>,
    ) -> io::Result<Self> {
        if options.has_hooks || options.admin || options.conversations.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Expected a scoped hookless tool connection",
            ));
        }
        let source = source.unwrap_or("cli");
        crate::capture::validate_tool_source(source)
            .map_err(|message| io::Error::new(io::ErrorKind::InvalidInput, message))?;
        Self::connect_adapter(home, options, None, Some(source)).await
    }

    async fn connect_adapter(
        home: &Path,
        options: ConnectionOptions,
        host: Option<crate::hook::Host>,
        tool_source: Option<&str>,
    ) -> io::Result<Self> {
        let launched_at = chrono::Utc::now();
        options.access.validate().map_err(io::Error::other)?;
        let path = options
            .project_path
            .to_str()
            .filter(|_| options.project_path.is_absolute())
            .ok_or_else(|| io::Error::other("MCP project path must be absolute UTF-8"))?;
        let endpoint = WorkerEndpoint::for_home(home)?;
        let mut hello = json!({"protocolVersion":1,"connectionKind":"scoped","client":{"kind":"mcp","adapterId":format!("personal:{}",options.connection)},"projectPath":path,"memoryAccess":options.access});
        if tool_source.is_some() {
            hello["client"]["adapterId"] = json!(crate::host::TOOL_ADAPTER);
        } else if let Some(host) = host.filter(|_| options.has_hooks && !options.admin) {
            hello["client"]["adapterId"] = json!(host.source());
        }
        // Omission keeps inherited connections compatible with relay v3.
        if !options.admin && options.persona != PersonaSelection::Inherit {
            hello["personaSelection"] = json!(options.persona);
        }
        // A one-shot tool process has no transport session. Inventing one
        // would give each retry of remember a different conversation key.
        if tool_source.is_none() {
            hello["externalSessionId"] = options
                .session
                .unwrap_or_else(|| Uuid::now_v7().to_string())
                .into();
        }
        let client = connect_worker(&endpoint, &hello)
            .await
            .map_err(ConnectError::into_io)?;
        // Validate the static contract before accepting any tool calls.
        contract::core_result();
        contract::core_error();
        Ok(Self {
            help: |_| None,
            http: None,
            tool_source: tool_source.map(str::to_owned),
            launched_at,
            connected_at: launched_at,
            client: Some(client),
            endpoint,
            conversations: options.conversations,
            launch_hello: hello.clone(),
            home: home.to_path_buf(),
            hello,
            accepted: false,
            initialized: false,
            admin: options.admin,
        })
    }

    fn persona_mcp(&self) -> bool {
        crate::hook::Host::persona_mcp(&self.hello)
    }

    fn hookless(&self) -> bool {
        self.http.is_some() || self.tool_source.is_some()
    }

    fn select_conversation(&mut self, meta: &Value) {
        let Some(source) = self.conversations else {
            return;
        };
        self.connected_at = self.launched_at;
        let mut hello = self.launch_hello.clone();
        // The Worker rejects a hello whose session identity is empty.
        let session = meta[source.meta_key].as_str().filter(|id| !id.is_empty());
        if let Some(session) = session {
            hello["externalSessionId"] = session.into();
        }
        let directory = crate::capture::Store::for_home(&self.home).and_then(|store| {
            let record = session.map_or(Ok(None), |session| {
                store.session_directory(source.capture_source, session)
            })?;
            Ok((store, record))
        });
        match directory {
            Ok((store, None)) if source.hookless_agy(&store) => {}
            Ok((_, Some(record))) if Path::new(&record.directory).is_absolute() => {
                if let Some(start) = chrono::DateTime::from_timestamp_millis(record.started_at) {
                    self.connected_at = self.launched_at.max(start);
                }
                let directory = record.directory;
                let path = Path::new(&directory);
                let access = crate::directory_settings::resolve_memnive(&self.home, path)
                    .ok()
                    .flatten()
                    .map(|resolved| resolved.settings.access)
                    .filter(|access| access.validate().is_ok())
                    .unwrap_or_default();
                hello["projectPath"] = directory.into();
                hello["memoryAccess"] = json!(access);
            }
            _ => {
                // Missing and evicted mappings cannot authorize the launch project's grants.
                hello["client"]["adapterId"] = json!("personal:directory");
                hello
                    .as_object_mut()
                    .expect("launch hello")
                    .remove("personaSelection");
                hello["memoryAccess"] = json!(MemoryAccess::default());
            }
        }
        if hello != self.hello {
            self.hello = hello;
            self.client = None;
        }
    }

    async fn reconnect(
        &mut self,
        request: &str,
        timeout: std::time::Duration,
    ) -> Result<Connection, Value> {
        tokio::time::timeout(timeout, connect_worker(&self.endpoint, &self.hello))
            .await
            .map_err(|_| unavailable_result(request))?
            .map_err(|error| error.into_tool_error(request))
    }

    /// Process one message on the ordered Worker connection.
    pub async fn receive(&mut self, mut value: Value) -> Option<Value> {
        // rmcp rejects `arguments: null`, which some clients send to mean none.
        if value["method"] == "tools/call"
            && let Some(params) = value.get_mut("params").and_then(Value::as_object_mut)
            && params.get("arguments").is_some_and(Value::is_null)
        {
            params.remove("arguments");
        }
        let request = match serde_json::from_value::<ClientJsonRpcMessage>(value.clone()) {
            Ok(JsonRpcMessage::Request(request)) => request,
            Ok(JsonRpcMessage::Notification(notification)) => {
                if matches!(
                    notification.notification,
                    ClientNotification::InitializedNotification(_)
                ) {
                    self.initialized = self.accepted;
                }
                return None;
            }
            Ok(_) => return None,
            Err(_) => return invalid_request(&value),
        };
        let id = value["id"].clone();
        let method = request.request.method();
        if matches!(request.request, ClientRequest::CustomRequest(_))
            && matches!(
                method,
                "initialize"
                    | "tools/list"
                    | "tools/call"
                    | "resources/list"
                    | "resources/templates/list"
                    | "resources/read"
            )
        {
            return Some(rpc_error(&id, -32602, "Invalid request parameters"));
        }
        let params = &value["params"];
        let result = match method {
            "ping" => json!({}),
            "initialize" => {
                let version = match params["protocolVersion"].as_str() {
                    Some(offered) if supported_version(offered) => offered,
                    Some(_) => PROTOCOL_VERSION,
                    None => {
                        return Some(rpc_error(&id, -32602, "protocolVersion must be a string"));
                    }
                };
                self.accepted = true;
                let instructions = self.instructions();
                #[cfg(feature = "cli")]
                let instructions = crate::release::update_check::notice(&self.home)
                    .map_or(std::borrow::Cow::Borrowed(instructions), |notice| {
                        std::borrow::Cow::Owned(format!("{instructions}\n{notice}"))
                    });
                json!({"protocolVersion":version,"capabilities":{"tools":{"listChanged":false}},"serverInfo":{"name":"memnive","version":IMPLEMENTATION_VERSION},"instructions":instructions})
            }
            "tools/list"
            | "tools/call"
            | "resources/list"
            | "resources/templates/list"
            | "resources/read" => {
                if !self.initialized {
                    return Some(rpc_error(
                        &id,
                        -32600,
                        "The MCP session has not been initialized",
                    ));
                }
                match method {
                    "tools/list" => self.list_tools(),
                    "tools/call" => {
                        let name = params["name"].as_str().unwrap_or("");
                        if !self.known_tool(name) {
                            return Some(rpc_error(&id, -32602, "Unknown tool"));
                        }
                        let arguments = params
                            .get("arguments")
                            .cloned()
                            .unwrap_or_else(|| json!({}));
                        self.select_conversation(&params["_meta"]);
                        self.call_tool(name, arguments).await
                    }
                    "resources/list" => json!({"resources":[]}),
                    "resources/templates/list" => json!({"resourceTemplates":[]}),
                    _ => {
                        return Some(rpc_error(
                            &id,
                            -32600,
                            "Use memory_read to retrieve memories",
                        ));
                    }
                }
            }
            _ => return Some(rpc_error(&id, -32601, "Method not found")),
        };
        Some(json!({"jsonrpc":"2.0","id":id,"result":result}))
    }
}

/// A structured rejection of system.hello, retained inside the transport error.
#[derive(Debug)]
pub struct WorkerRejection(Value);

impl WorkerRejection {
    pub fn cui_error(&self) -> Value {
        tools::cui_error(self.0.clone())
    }
}

impl std::fmt::Display for WorkerRejection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let error = &self.0["error"];
        write!(
            f,
            "{}: {}",
            error["code"].as_str().expect("validated Worker code"),
            error["message"].as_str().expect("validated Worker message")
        )
    }
}

impl std::error::Error for WorkerRejection {}

enum ConnectError {
    Transport(io::Error),
    Rejected(Value),
}

impl ConnectError {
    fn into_io(self) -> io::Error {
        match self {
            Self::Transport(error) => error,
            Self::Rejected(reply) => {
                let id = reply["id"].as_str().expect("validated reply ID");
                let failure = worker_error(&reply, id).unwrap_or_else(|| unavailable_result(id));
                io::Error::new(
                    if transitioning(&failure) {
                        io::ErrorKind::WouldBlock
                    } else {
                        io::ErrorKind::Other
                    },
                    WorkerRejection(failure),
                )
            }
        }
    }

    fn into_tool_error(self, request: &str) -> Value {
        match self {
            Self::Transport(_) => unavailable_result(request),
            Self::Rejected(reply) => {
                let mut failure =
                    worker_error(&reply, request).unwrap_or_else(|| unavailable_result(request));
                let detail = &mut failure["error"];
                detail["message"] = format!(
                    "{}\n\nRetryable: {}",
                    detail["message"]
                        .as_str()
                        .expect("validated Worker message"),
                    detail["retryable"]
                )
                .into();
                failure
            }
        }
    }
}

async fn connect_worker(
    endpoint: &WorkerEndpoint,
    hello: &Value,
) -> Result<Connection, ConnectError> {
    let transport = WorkerIpcClient::connect(endpoint);
    #[cfg(test)]
    let transport = tests::reconnect::transport(transport);
    let transport_error = |error| ConnectError::Transport(safe_transport_error(&error));
    let mut client = transport.await.map_err(transport_error)?;
    let reply = client
        .request("system.hello", hello.clone(), &Uuid::now_v7().to_string())
        .await
        .map_err(transport_error)?;
    if reply.get("error").is_some() {
        return Err(ConnectError::Rejected(reply));
    }
    if !memnive_protocol::session::valid_hello_output(&reply["result"])
        || reply["result"]["connectionKind"] != "scoped"
    {
        return Err(ConnectError::Transport(unavailable()));
    }
    Ok(Connection {
        client,
        generation: reply["result"]["generation"]
            .as_str()
            .expect("validated Worker generation")
            .to_owned(),
        session: None,
    })
}

struct Connection {
    client: WorkerIpcClient,
    generation: String,
    session: Option<Value>,
}

fn transitioning(result: &Value) -> bool {
    result["error"]["code"] == "WORKER_UNAVAILABLE"
        && result["error"]["retryable"] == true
        && matches!(
            result["error"]["reason"].as_str(),
            Some("WORKER_STOPPING" | "WORKER_STOPPED" | "WORKER_TRANSITION_IN_PROGRESS")
        )
}
fn unavailable_result(request_id: &str) -> Value {
    failure(
        request_id,
        "WORKER_UNAVAILABLE",
        "The memory worker is unavailable.",
        true,
    )
}
fn unavailable() -> io::Error {
    io::Error::other("The memory worker is unavailable.")
}
fn safe_transport_error(error: &io::Error) -> io::Error {
    use crate::platform::WorkerAccessDenied;
    // Preserve the transport category for launch/reconnect decisions without
    // exposing endpoint paths or raw OS messages through the MCP adapter.
    let safe = io::Error::new(error.kind(), "The memory worker is unavailable.");
    if let Some(WorkerAccessDenied::Connect(_)) = WorkerAccessDenied::from_io(error) {
        io::Error::new(error.kind(), WorkerAccessDenied::Connect(safe))
    } else {
        safe
    }
}
// A reply is owed only to a request whose ID can be echoed. MCP error
// responses carry a string or integer ID, never null, so anything else is
// dropped as before instead of answered in a shape strict clients reject.
fn invalid_request(value: &Value) -> Option<Value> {
    let object = value.as_object()?;
    if !object.get("method").is_some_and(Value::is_string) {
        return None;
    }
    let id = object.get("id")?;
    (id.is_string() || id.is_i64() || id.is_u64()).then(|| rpc_error(id, -32600, "Invalid Request"))
}
fn rpc_error(id: &Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}
fn failure(id: &str, code: &str, message: &str, retryable: bool) -> Value {
    json!({"ok":false,"requestId":id,"error":{"code":code,"message":message,"retryable":retryable}})
}
fn worker_error(reply: &Value, id: &str) -> Option<Value> {
    let source = &reply["error"];
    let mut error = json!({"code":source["data"]["code"],"retryable":source["data"]["retryable"],"message":source["message"]});
    if let Some(reason) = source["data"].get("reason") {
        error["reason"] = reason.clone();
        if error["code"] == "SCOPE_DENIED"
            && reason == "WORKING_DIRECTORY_UNVERIFIED"
            && let Some(message) = source["message"].as_str()
        {
            error["message"] =
                format!("{message} Run memnive init in the directory to use memories.").into();
        }
    }
    let values = &source["data"]["values"];
    match values["kind"].as_str() {
        Some("ForgettingAccepted") => {
            error["details"] = json!({"kind":"ForgettingAccepted","ids":values["ids"]});
        }
        Some(
            kind @ ("UpstreamUnavailable"
            | "RelayIncompatible"
            | "RelayRejected"
            | "RelayWriteUnknown"),
        ) => {
            error["details"] = json!({"kind":kind});
        }
        _ => {}
    }
    contract::core_error()
        .is_valid(&error)
        .then(|| json!({"ok":false,"requestId":id,"error":error}))
}
#[cfg(test)]
#[test]
fn directory_reason_restores_mcp_guidance() {
    let reply = json!({"error":{"message":"The working directory could not be verified.","data":{"code":"SCOPE_DENIED","reason":"WORKING_DIRECTORY_UNVERIFIED","retryable":false}}});
    let result = worker_error(&reply, "request").unwrap();
    assert_eq!(
        result["error"]["message"],
        "The working directory could not be verified. Run memnive init in the directory to use memories."
    );
    assert_eq!(result["error"]["reason"], "WORKING_DIRECTORY_UNVERIFIED");
}

#[cfg(test)]
#[path = "../../tests/mcp_peer.rs"]
pub(crate) mod mcp_peer;
