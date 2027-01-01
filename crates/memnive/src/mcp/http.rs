//! Stateful Streamable HTTP with a single JSON response per request.
use super::{HttpPolicy, McpServer};
use crate::{
    http::{self, digest, header},
    platform,
};
use http_body_util::Full;
use hyper::{
    Request, Response,
    body::{Bytes, Incoming},
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use memnive_protocol::frame::MAX_JSON_PAYLOAD_BYTES;
use serde_json::Value;
use sha2::{Sha256, digest::CtOutput};
use std::{
    collections::HashMap,
    convert::Infallible,
    io::{self, Read, Write},
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{net::TcpListener, sync::Mutex as AsyncMutex, task::JoinSet, time::Instant};

// Each session holds one of the Worker's 64 shared connections.
const SESSION_LIMIT: usize = 16;
const IDLE: Duration = Duration::from_secs(15 * 60);
const TIMEOUT: Duration = Duration::from_secs(30);
const SESSION_ID: &str = "mcp-session-id";
const VERSION: &str = "mcp-protocol-version";
type Reply = Response<Full<Bytes>>;
type Token = CtOutput<Sha256>;

pub struct HttpServer {
    listener: TcpListener,
    policy: HttpPolicy,
    token: ListenerToken,
}

impl HttpServer {
    pub async fn bind(home: &Path, port: u16) -> io::Result<Self> {
        Self::bind_with_options(home, port, None, HttpPolicy::Standard).await
    }

    /// Bind using a private token file and a fixed policy for every session.
    pub async fn bind_with_options(
        home: &Path,
        port: u16,
        token_file: Option<&Path>,
        policy: HttpPolicy,
    ) -> io::Result<Self> {
        let token = listener_token(home, token_file)?;
        let listener = TcpListener::bind(("127.0.0.1", port)).await?;
        Ok(Self {
            listener,
            policy,
            token,
        })
    }

    pub fn address(&self) -> io::Result<SocketAddr> {
        self.listener.local_addr()
    }

    pub fn token_path(&self) -> &Path {
        &self.token.path
    }

    /// Startup notices for the token actually loaded, without its contents.
    pub fn token_notices(&self) -> impl Iterator<Item = &'static str> {
        self.token.notices(self.policy)
    }

    pub async fn serve<F>(mut self, connect: impl Fn() -> F + Send + Sync + 'static)
    where
        F: Future<Output = io::Result<McpServer>> + Send + 'static,
    {
        let state = Arc::new(State {
            token: self.token.digest,
            policy: self.policy,
            connect,
            sessions: Mutex::default(),
        });
        let mut connections = JoinSet::new();
        let mut retry_at = Instant::now();
        let mut sweep = tokio::time::interval(Duration::from_secs(60));
        loop {
            tokio::select! {
                _ = sweep.tick() => state.prune(),
                _ = connections.join_next(), if !connections.is_empty() => {},
                (socket, _) = http::accept_with_retry(&mut self.listener, &mut retry_at), if connections.len() < http::CONNECTION_LIMIT => {
                    connections.spawn(state.clone().serve_connection(socket));
                }
            }
        }
    }
}

struct ListenerToken {
    path: PathBuf,
    digest: Token,
    shared_default: bool,
    short: bool,
}

impl ListenerToken {
    fn notices(&self, policy: HttpPolicy) -> impl Iterator<Item = &'static str> {
        let shared = self.shared_default.then_some(match policy {
            HttpPolicy::Standard => "HTTP listeners using the default token in this Memnive home share mcp.token.",
            _ => "Warning: The default mcp.token is shared across listeners. This listener's restrictions do not isolate permissions if another listener uses the same token. Use a separate --token-file.",
        });
        let weak = self.short.then_some(
            "Warning: The MCP Bearer token has fewer than 16 characters excluding padding. Use a new --token-file to generate a random token."
        );
        shared.into_iter().chain(weak)
    }
}

fn listener_token(home: &Path, token_file: Option<&Path>) -> io::Result<ListenerToken> {
    let root = platform::PlatformPaths::for_home(home)?.root;
    platform::validate_private_directory(&root)?;
    let default_token_path = root.join("mcp.token");
    let token_path = match token_file {
        Some(path) => std::path::absolute(path)?,
        None => default_token_path.clone(),
    };
    let parent = token_path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Expected a token file path"))?;
    let (digest, short) = load_token(parent, &token_path).map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("MCP token file {}: {error}", token_path.display()),
        )
    })?;
    let shared_default = token_path == default_token_path
        || (token_path.file_name() == default_token_path.file_name()
            && platform::same_directory(parent, &root));
    Ok(ListenerToken {
        path: token_path,
        digest,
        shared_default,
        short,
    })
}

fn load_token(parent: &Path, path: &Path) -> io::Result<(Token, bool)> {
    platform::validate_private_directory(parent)?;
    let file = match platform::read_private_file(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let mut temporary = tempfile::NamedTempFile::new_in(platform::long_path(parent)?)?;
            platform::open_private_file(temporary.path(), false)?;
            writeln!(temporary, "{}", http::random_token()?)?;
            temporary.as_file().sync_all()?;
            if let Err(error) = temporary.persist_noclobber(platform::long_path(path)?)
                && error.error.kind() != io::ErrorKind::AlreadyExists
            {
                return Err(error.error);
            }
            #[cfg(unix)]
            std::fs::File::open(parent)?.sync_all()?;
            platform::read_private_file(path)?
        }
        result => result?,
    };
    const MAX_TOKEN: usize = 8192;
    let mut text = String::new();
    file.take((MAX_TOKEN + 3) as u64)
        .read_to_string(&mut text)?;
    let token = text
        .strip_suffix("\r\n")
        .or_else(|| text.strip_suffix('\n'))
        .unwrap_or(&text);
    // RFC 6750 b64token permits padding only at the end.
    let data = token.trim_end_matches('=');
    if data.is_empty()
        || token.len() > MAX_TOKEN
        || !data
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~+/".contains(&b))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "expected a single Bearer token",
        ));
    }
    Ok((digest(token), data.len() < 16))
}

struct State<C> {
    token: Token,
    policy: HttpPolicy,
    connect: C,
    sessions: Mutex<HashMap<String, Arc<AsyncMutex<Session>>>>,
}

struct Session {
    server: Option<McpServer>,
    used: Instant,
}

impl<C, F> State<C>
where
    C: Fn() -> F,
    F: Future<Output = io::Result<McpServer>>,
{
    async fn serve_connection(
        self: Arc<Self>,
        socket: impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    ) {
        let socket = http::WriteTimeout::new(socket, TIMEOUT);
        let service = service_fn(move |request| {
            let state = self.clone();
            async move { Ok::<_, Infallible>(state.handle(request).await) }
        });
        let _ = http::http1(TIMEOUT)
            .serve_connection(TokioIo::new(socket), service)
            .await;
    }

    fn prune(&self) {
        self.sessions
            .lock()
            .expect("session table poisoned")
            .retain(|_, slot| {
                Arc::get_mut(slot).is_none_or(|slot| {
                    let session = slot.get_mut();
                    session.server.is_some() && session.used.elapsed() < IDLE
                })
            });
    }

    fn reserve(&self, id: &str) -> Option<Arc<AsyncMutex<Session>>> {
        let mut sessions = self.sessions.lock().expect("session table poisoned");
        if sessions.len() >= SESSION_LIMIT {
            // A request with a reference is running or queued. Never evict it.
            let oldest = sessions
                .iter_mut()
                .filter_map(|(id, slot)| Some((id, Arc::get_mut(slot)?.get_mut().used)))
                .min_by_key(|(_, used)| *used)?
                .0
                .clone();
            sessions.remove(&oldest);
        }
        let slot = Arc::new(AsyncMutex::new(Session {
            server: None,
            used: Instant::now(),
        }));
        sessions.insert(id.to_owned(), slot.clone());
        Some(slot)
    }

    async fn initialize(&self, message: Value) -> Reply {
        let Ok(id) = http::random_token() else {
            return empty(500);
        };
        let Some(slot) = self.reserve(&id) else {
            return empty(503);
        };
        let Ok(mut server) = (self.connect)().await else {
            return empty(503);
        };
        if !self.policy.accepts(&server) {
            return empty(503);
        }
        server.http = Some(self.policy);
        let Some(response) = server.receive(message).await else {
            return empty(400);
        };
        let mut reply = json(&response);
        if server.accepted {
            *slot.lock().await = Session {
                server: Some(server),
                used: Instant::now(),
            };
            reply.headers_mut().insert(SESSION_ID, id.parse().unwrap());
        }
        reply
    }

    async fn handle(&self, request: Request<Incoming>) -> Reply {
        let headers = request.headers();
        if headers.contains_key("origin") {
            return empty(403);
        }
        if request.uri().path() != "/mcp" {
            return empty(404);
        }
        let authorized = header(headers, "authorization")
            .and_then(|value| value.split_once(' '))
            .is_some_and(|(scheme, token)| {
                scheme.eq_ignore_ascii_case("Bearer")
                    && digest(token.trim_start_matches(' ')) == self.token
            });
        if !authorized {
            return Response::builder()
                .status(401)
                .header("www-authenticate", "Bearer realm=\"memnive\"")
                .body(Full::default())
                .unwrap();
        }
        if headers.contains_key(VERSION)
            && !header(headers, VERSION).is_some_and(super::supported_version)
        {
            return empty(400);
        }
        let delete = match request.method().as_str() {
            "POST" => false,
            "DELETE" => true,
            _ => {
                return Response::builder()
                    .status(405)
                    .header("allow", "POST, DELETE")
                    .body(Full::default())
                    .unwrap();
            }
        };
        let id = header(headers, SESSION_ID).map(str::to_owned);
        if headers.contains_key(SESSION_ID) && id.as_deref().is_none_or(str::is_empty) {
            return empty(400);
        }
        let message = if delete {
            None
        } else {
            match read_message(request).await {
                Ok(message) => Some(message),
                Err(status) => return empty(status),
            }
        };
        self.prune();
        let initialize = message
            .as_ref()
            .is_some_and(|m| m["method"] == "initialize");
        let Some(id) = id else {
            let Some(message) = message.filter(|m| initialize && m.get("id").is_some()) else {
                return empty(400);
            };
            return self.initialize(message).await;
        };
        let slot = self
            .sessions
            .lock()
            .expect("session table poisoned")
            .get(&id)
            .cloned();
        let Some(slot) = slot else { return empty(404) };
        let mut session = slot.lock_owned().await;
        if initialize {
            return empty(400);
        }
        let Some(mut server) = session.server.take() else {
            return empty(404);
        };
        let Some(message) = message else {
            return empty(200);
        };
        // EOF drops hyper's service future. Finish the ordered IPC exchange
        // under the session lock even when nobody will read its response.
        tokio::spawn(async move {
            server.discard_closed_connection();
            if server.open("http").await.is_err() {
                return empty(404);
            }
            let result = server.receive(message).await;
            if server.client.is_some() {
                session.server = Some(server);
                session.used = Instant::now();
            }
            result.as_ref().map_or_else(|| empty(202), json)
        })
        .await
        .unwrap_or_else(|_| empty(500))
    }
}

async fn read_message(request: Request<Incoming>) -> Result<Value, u16> {
    let mime = header(request.headers(), "content-type").and_then(|value| value.split(';').next());
    if !mime.is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/json")) {
        return Err(415);
    }
    let message = http::json_body(request, MAX_JSON_PAYLOAD_BYTES, TIMEOUT)
        .await
        .map_err(|(status, _)| status)?;
    let id = message.get("id");
    let response =
        id.is_some() && (message.get("result").is_some() || message["error"].is_object());
    if message["jsonrpc"] != "2.0"
        || id.is_some_and(|id| !(id.is_string() || id.is_i64() || id.is_u64()))
        || !(message["method"].is_string() || response)
    {
        return Err(400);
    }
    Ok(message)
}

fn empty(status: u16) -> Reply {
    Response::builder()
        .status(status)
        .body(Full::default())
        .unwrap()
}

fn json(value: &Value) -> Reply {
    Response::builder()
        .header("content-type", "application/json")
        .body(Full::new(Bytes::from(value.to_string())))
        .unwrap()
}

#[cfg(test)]
mod tests;
