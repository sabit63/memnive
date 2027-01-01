//! Loopback HTTP boundary for the embedded UI, session token and heartbeat.
//! Administrative dispatch and staged transfers use the shared Worker. No SQLite is
//! opened here, and starting this server does not install signal handlers.
mod security;
use crate::{
    contract_validation::dashboard::Contract,
    dashboard_client::{self as worker, BODY_LIMIT, Endpoint, Route},
    http,
};

use futures_util::TryStreamExt;
use http_body_util::{BodyExt, Full, StreamBody, combinators::BoxBody};
use hyper::{
    Request, Response,
    body::{Bytes, Frame, Incoming},
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use std::{
    convert::Infallible,
    io::{self, Seek},
    net::SocketAddr,
    sync::Arc,
    time::Duration,
};
use tokio::{
    net::TcpListener,
    sync::{Semaphore, watch},
    task::JoinHandle,
    task::JoinSet,
    time::Instant,
};
use tokio_util::io::ReaderStream;

type Reply = Response<BoxBody<Bytes, io::Error>>;

fn full(bytes: Bytes) -> BoxBody<Bytes, io::Error> {
    Full::new(bytes).map_err(|never| match never {}).boxed()
}

#[derive(Clone, Debug)]
pub struct DashboardOptions {
    pub port: u16,
    pub idle_timeout: Duration,
    pub request_timeout: Duration,
    pub max_body_bytes: usize,
}
impl Default for DashboardOptions {
    fn default() -> Self {
        Self {
            port: 0,
            idle_timeout: Duration::from_secs(300),
            request_timeout: Duration::from_secs(30),
            max_body_bytes: BODY_LIMIT,
        }
    }
}

#[derive(Clone, Copy)]
struct Idle {
    deadline: Instant,
    active_long: usize,
}

struct LongRequest(watch::Sender<Idle>, Duration);

impl LongRequest {
    fn begin(state: &State) -> Self {
        state.idle.send_modify(|idle| idle.active_long += 1);
        Self(state.idle.clone(), state.options.idle_timeout)
    }
}

impl Drop for LongRequest {
    fn drop(&mut self) {
        self.0.send_modify(|idle| {
            idle.active_long -= 1;
            idle.deadline = Instant::now() + self.1;
        });
    }
}

/// Counts one write that must not be left half done until its task ends.
struct ProtectedWrite(watch::Sender<usize>);

impl ProtectedWrite {
    fn begin(state: &State) -> Self {
        state.protected_writes.send_modify(|count| *count += 1);
        Self(state.protected_writes.clone())
    }
}

impl Drop for ProtectedWrite {
    fn drop(&mut self) {
        self.0.send_modify(|count| *count -= 1);
    }
}

struct State {
    port: u16,
    auth: security::BrowserAuth,
    csrf: String,
    options: DashboardOptions,
    idle: watch::Sender<Idle>,
    worker: Option<worker::SystemConnection>,
    requests: Semaphore,
    stopped: watch::Receiver<bool>,
    /// How many writes that must not be left half done are running.
    protected_writes: watch::Sender<usize>,
}

pub struct DashboardServer {
    address: SocketAddr,
    launch_token: String,
    stop: watch::Sender<bool>,
    protected_writes: watch::Sender<usize>,
    task: Option<JoinHandle<()>>,
}
impl DashboardServer {
    /// Bind only IPv4 loopback. Port zero asks the OS for an available port.
    pub async fn start(options: DashboardOptions) -> io::Result<Self> {
        Self::start_inner(options, None, None).await
    }
    /// Connect to the local Worker, starting it on demand for an initialized home.
    pub async fn connect_worker(
        options: DashboardOptions,
        paths: crate::platform::PlatformPaths,
    ) -> io::Result<Self> {
        Self::start_inner(options, Some(paths), None).await
    }
    /// Override the reconnect interval for a single integration-test server.
    #[doc(hidden)]
    pub async fn connect_worker_with_interval(
        options: DashboardOptions,
        paths: crate::platform::PlatformPaths,
        interval: Duration,
    ) -> io::Result<Self> {
        Self::start_inner(options, Some(paths), Some(interval)).await
    }
    async fn start_inner(
        options: DashboardOptions,
        paths: Option<crate::platform::PlatformPaths>,
        reconnect_interval: Option<Duration>,
    ) -> io::Result<Self> {
        if options.idle_timeout.is_zero()
            || reconnect_interval
                .is_some_and(|d| d.is_zero() || Instant::now().checked_add(d).is_none())
            || options.request_timeout.is_zero()
            || Instant::now().checked_add(options.idle_timeout).is_none()
            || Instant::now()
                .checked_add(options.request_timeout)
                .is_none()
            || !(1..=BODY_LIMIT).contains(&options.max_body_bytes)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid dashboard options",
            ));
        }
        let worker = match paths {
            // Cold startup uses the same readiness deadline as the CLI.
            Some(paths) => {
                let mut worker =
                    worker::SystemConnection::connect(paths, std::env::current_exe()?).await?;
                if let Some(interval) = reconnect_interval {
                    worker.reconnect_interval = interval;
                }
                Some(worker)
            }
            None => None,
        };
        if let Some(worker) = &worker {
            worker.staging().initialize()?;
        }
        let listener = TcpListener::bind(("127.0.0.1", options.port)).await?;
        let address = listener.local_addr()?;
        let launch_token = http::random_token()?;
        let (idle, ticks) = watch::channel(Idle {
            deadline: Instant::now() + options.idle_timeout,
            active_long: 0,
        });
        let (stop, stopped) = watch::channel(false);
        let state = Arc::new(State {
            port: address.port(),
            auth: security::BrowserAuth::new(address.port(), &launch_token),
            csrf: http::random_token()?,
            options,
            idle,
            worker,
            requests: Semaphore::new(worker::REQUEST_LIMIT),
            stopped: stopped.clone(),
            protected_writes: watch::Sender::new(0),
        });
        let protected_writes = state.protected_writes.clone();
        let task = tokio::spawn(listen(listener, state, stop.clone(), stopped, ticks));
        Ok(Self {
            address,
            launch_token,
            stop,
            protected_writes,
            task: Some(task),
        })
    }
    pub fn address(&self) -> SocketAddr {
        self.address
    }
    pub fn url(&self) -> String {
        format!("http://{}/", self.address)
    }
    /// The browser must visit this URL once to establish its HttpOnly session.
    pub fn launch_url(&self) -> String {
        format!("{}?token={}", self.url(), self.launch_token)
    }
    pub async fn wait_until_closed(&mut self) -> io::Result<()> {
        if let Some(task) = self.task.as_mut() {
            let result = task.await;
            self.task.take();
            result.map_err(io::Error::other)?;
        }
        Ok(())
    }
    /// Whether a write that must not be left half done is running. Stopping
    /// the server waits for it.
    pub fn has_protected_writes(&self) -> bool {
        *self.protected_writes.borrow() > 0
    }
    /// Stops accepting requests, then waits for the protected writes to end.
    pub async fn shutdown(&mut self) -> io::Result<()> {
        let _ = self.stop.send(true);
        self.wait_until_closed().await
    }
}
impl Drop for DashboardServer {
    fn drop(&mut self) {
        let _ = self.stop.send(true);
    }
}

async fn listen(
    mut listener: TcpListener,
    state: Arc<State>,
    stop: watch::Sender<bool>,
    mut stopped: watch::Receiver<bool>,
    mut ticks: watch::Receiver<Idle>,
) {
    let keep_alive = async {
        if let Some(worker) = &state.worker {
            worker.keep_worker_alive().await;
        }
        std::future::pending::<()>().await;
    };
    tokio::pin!(keep_alive);
    let mut connections = JoinSet::new();
    let mut retry_at = Instant::now();
    loop {
        let idle = *ticks.borrow_and_update();
        tokio::select! {
            biased;
            _ = stopped.changed() => break,
            _ = &mut keep_alive => {},
            _ = ticks.changed() => {},
            _ = tokio::time::sleep_until(idle.deadline), if idle.active_long == 0 => {
                // A request can begin between polling changed() and the timer.
                let current = ticks.borrow();
                if current.active_long == 0 && current.deadline <= Instant::now() {
                    break;
                }
            },
            _ = connections.join_next(), if !connections.is_empty() => {},
            (socket, _) = http::accept_with_retry(&mut listener, &mut retry_at), if connections.len() < http::CONNECTION_LIMIT => {
                let state = state.clone();
                let mut stopped = stopped.clone();
                connections.spawn(async move {
                    let timeout = state.options.request_timeout;
                    let socket = http::WriteTimeout::new(socket, timeout);
                    let connection = http::http1(timeout).serve_connection(TokioIo::new(socket), service_fn(move |request| {
                        let state = state.clone();
                        async move { Ok::<_, Infallible>(handle(request, state).await) }
                    }));
                    tokio::pin!(connection);
                    tokio::select! {
                        biased;
                        _ = stopped.changed() => {
                            connection.as_mut().graceful_shutdown();
                            // Bound shutdown even with a partial request or a peer
                            // that never reads its response. A protected write runs
                            // in its own task and outlives this connection.
                            let _ = tokio::time::timeout(Duration::from_secs(1), &mut connection).await;
                        },
                        _ = &mut connection => {},
                    }
                });
            },
        }
    }
    drop(listener);
    let _ = stop.send(true);
    while connections.join_next().await.is_some() {}
    // No request is left to start a write. Those under way run to their end.
    let mut writes = state.protected_writes.subscribe();
    let _ = writes.wait_for(|count| *count == 0).await;
}

async fn handle(request: Request<Incoming>, state: Arc<State>) -> Reply {
    let target = request.uri().to_string();
    if target.len() > 4096 {
        return plain_error(414, "request target is invalid");
    }
    let header_bytes: usize = request
        .headers()
        .iter()
        .map(|(name, value)| name.as_str().len() + value.len())
        .sum();
    if header_bytes > http::HEADER_LIMIT {
        return plain_error(431, "request headers are too large");
    }
    let Some(path) = security::safe_path(&target) else {
        return state.text(400, "request path is invalid");
    };
    let method = request.method().as_str();
    let api = path == "/api" || path.starts_with("/api/");
    if api && !state.auth.accepts(request.headers()) {
        return state.text(
            401,
            "Restart memnive dashboard --http and open the printed URL.",
        );
    }
    if !security::valid_origin(
        request.headers(),
        state.port,
        matches!(method, "POST" | "DELETE"),
    ) {
        return state.text(403, "forbidden");
    }
    if path == "/"
        && method == "GET"
        && let Some(token) = request
            .uri()
            .query()
            .and_then(|query| query.strip_prefix("token="))
    {
        let Ok(cookie) = state.auth.redeem(token) else {
            return state.text(500, "could not initialize dashboard session");
        };
        let redirect = state.response_builder(303, None, 0);
        // Only the browser that redeems the launch token learns the secret.
        let redirect = match cookie {
            Some(cookie) => redirect
                .header("location", format!("/#k={}", state.csrf))
                .header("set-cookie", cookie),
            None => redirect.header("location", "/"),
        };
        return redirect.body(full(Bytes::new())).unwrap();
    }
    let stage = path.strip_prefix("/api/dashboard/stage/");
    // The browser's download manager cannot send the header. Its GET needs the
    // stage's random UUID instead, which only a reply to a request with the
    // secret discloses and which the first download uses up.
    let download = method == "GET" && stage.is_some();
    if api && !download && !security::valid_csrf(request.headers(), &state.csrf) {
        return state.text(403, "csrf required");
    }
    if let Some(id) = stage
        && matches!(method, "HEAD" | "GET")
    {
        return state
            .stage(id, method == "HEAD", request.uri().query())
            .await;
    }
    if let Some(endpoint) = Endpoint::parse(method, &path) {
        if matches!(endpoint, Endpoint::Session) {
            return state.api("", endpoint, Value::Null).await;
        }
        if !matches!(
            http::header(request.headers(), "content-type"),
            Some("application/json" | "application/json; charset=utf-8")
        ) {
            return state.text(415, "application/json required");
        }
        let destination = http::header(request.headers(), "x-memnive-destination")
            .unwrap_or_default()
            .to_owned();
        let body = match http::json_body(
            request,
            state.options.max_body_bytes,
            state.options.request_timeout,
        )
        .await
        {
            Ok(body) => body,
            Err((status, message)) => return state.text(status, message),
        };
        return state.api(&destination, endpoint, body).await;
    }
    if method != "GET" && method != "HEAD" {
        return state.text(405, "method not allowed");
    }
    if let Some(asset) = crate::dashboard_assets::get(&path) {
        let mut reply = state.response(
            200,
            Bytes::from_static(asset.bytes),
            Some(asset.content_type),
            method == "HEAD",
        );
        reply
            .headers_mut()
            .insert("cache-control", asset.cache_control().parse().unwrap());
        reply
    } else {
        state.text(404, "not found")
    }
}

fn plain_error(status: u16, body: &'static str) -> Reply {
    Response::builder()
        .status(status)
        .header("content-type", "text/plain; charset=utf-8")
        .header("content-length", body.len())
        .body(full(Bytes::from_static(body.as_bytes())))
        .unwrap()
}

impl State {
    async fn stage(&self, id: &str, head: bool, query: Option<&str>) -> Reply {
        let Some(worker) = &self.worker else {
            return self.text(503, "worker unavailable");
        };
        let mut file = match worker.open_stage(id).await {
            Ok(file) => file,
            Err(error) => return self.text(error.status, error.message),
        };
        // Only a stage that can be served keeps an idle server running.
        let active = LongRequest::begin(self);
        let expected = query.and_then(|value| value.strip_prefix("sha256="));
        let verify = head || expected.is_some();
        let measured = tokio::task::spawn_blocking(move || {
            let (size, digest) = if verify {
                let (size, hash) = crate::dashboard_staging::fingerprint(&file)?;
                file.rewind()?;
                (size, Some(hash))
            } else {
                (file.metadata()?.len(), None)
            };
            Ok::<_, io::Error>((file, size, digest))
        })
        .await;
        let (file, size, digest) = match measured {
            Ok(Ok(stage)) => stage,
            Ok(Err(error)) => {
                let failure = worker::Failure::stage_io(&error);
                return self.text(failure.status, failure.message);
            }
            Err(_) => return self.text(500, "dashboard request failed"),
        };
        if expected.is_some() && expected != digest.as_deref() {
            return self.text(409, "export integrity verification failed");
        }
        let mut reply = self.response_builder(200, Some("application/octet-stream"), size);
        if let Some(digest) = digest {
            reply = reply.header("etag", format!("\"{digest}\""));
        }
        if head {
            return reply.body(full(Bytes::new())).unwrap();
        }
        // Concurrent GETs may both have opened the file. Only the one that consumes
        // the stage name can start sending its body.
        if let Err(error) = worker.consume_stage(id) {
            return self.text(error.status, error.message);
        }
        let stream = ReaderStream::with_capacity(tokio::fs::File::from_std(file), 64 * 1024);
        reply
            .body(
                StreamBody::new(stream.map_ok(move |bytes| {
                    let _guard = &active;
                    Frame::data(bytes)
                }))
                .boxed(),
            )
            .unwrap()
    }
    async fn api(
        self: &Arc<Self>,
        destination: &str,
        endpoint: Endpoint<'_>,
        body: Value,
    ) -> Reply {
        let Some(route) = endpoint.validate(&body) else {
            let message = match endpoint {
                Endpoint::RemoveStage(_) => "invalid stage request",
                Endpoint::Heartbeat => "invalid heartbeat",
                _ => "invalid dashboard request",
            };
            return self.text(400, message);
        };
        let timeout = self.options.request_timeout;
        match route {
            Route::Session => match worker::session(&self.csrf, self.worker.as_ref()) {
                Ok(body) => self.json(200, &body, Contract::Session),
                Err(error) => self.text(error.status, error.message),
            },
            Route::Remote(body) => {
                let Some(worker) = &self.worker else {
                    return self.text(503, "worker unavailable");
                };
                match worker.remote(body, LongRequest::begin(self)).await {
                    Ok(state) => self.json(200, &state, Contract::RemoteState),
                    Err(error) => self.json(error.status, &error.body(), Contract::Error),
                }
            }
            Route::Heartbeat => {
                self.idle
                    .send_modify(|idle| idle.deadline = Instant::now() + self.options.idle_timeout);
                let mut reply = self.response(204, Bytes::new(), None, false);
                reply.headers_mut().remove("content-length");
                reply
            }
            Route::RemoveStage(id) => {
                match self.worker.as_ref().map(|worker| worker.remove_stage(id)) {
                    Some(Ok(())) => self.json(200, &body, Contract::Version),
                    Some(Err(error)) => self.text(error.status, error.message),
                    None => self.text(503, "worker unavailable"),
                }
            }
            Route::System { operation, input } => {
                self.forward(Some(timeout), async |worker| {
                    worker.request(destination, operation, input.clone()).await
                })
                .await
            }
            Route::Read {
                operation,
                input,
                scope,
            } => {
                self.forward(Some(timeout), async |worker| {
                    worker
                        .read(destination, operation, input.clone(), scope)
                        .await
                })
                .await
            }
            Route::Admin(operation) => {
                let duration = worker::admin_timeout(operation, timeout);
                if duration.is_none() && !worker::abandonable(operation, &body["input"]) {
                    return self.protected_write(destination, body).await;
                }
                self.forward(duration, async |worker| {
                    worker.admin(destination, body).await
                })
                .await
            }
        }
    }

    /// Runs a write that must not be left half done in a task of its own. A
    /// page that goes away only stops waiting for the answer: the connection
    /// to the Worker stays open, so the Worker is not asked to cancel.
    async fn protected_write(self: &Arc<Self>, destination: &str, body: Value) -> Reply {
        if *self.stopped.borrow() {
            return self.text(503, "server shutting down");
        }
        // Counted before the task starts, so that a stop cannot miss it.
        let write = ProtectedWrite::begin(self);
        let state = Arc::clone(self);
        let destination = destination.to_owned();
        let task = tokio::spawn(async move {
            let _write = write;
            state
                .forward(None, async |worker| worker.admin(&destination, body).await)
                .await
        });
        match task.await {
            Ok(reply) => reply,
            Err(_) => self.text(500, "dashboard request failed"),
        }
    }

    async fn forward(
        &self,
        duration: Option<Duration>,
        send: impl AsyncFnOnce(&worker::SystemConnection) -> Result<Value, worker::Failure>,
    ) -> Reply {
        let Some(worker) = &self.worker else {
            return self.text(503, "worker unavailable");
        };
        let Ok(_permit) = self.requests.try_acquire() else {
            return self.text(429, "dashboard is busy");
        };
        let _guard = worker.wait_for_switch().await;
        let request = send(worker);
        let result = if let Some(duration) = duration {
            tokio::time::timeout(duration, request).await
        } else {
            let _active = LongRequest::begin(self);
            Ok(request.await)
        };
        match result {
            Ok(Ok(result)) => self.json(200, &json!({"schemaVersion":1,"result":result}), Contract::Response),
            Ok(Err(error)) => self.json(error.status, &error.body(), Contract::Error),
            Err(_) => self.json(
                504,
                &json!({"schemaVersion":1,"error":{"code":504,"message":"Request timed out. Refresh and verify the result before retrying."}}),
                Contract::Error,
            ),
        }
    }

    fn text(&self, status: u16, body: &'static str) -> Reply {
        self.response(
            status,
            Bytes::from_static(body.as_bytes()),
            Some("text/plain; charset=utf-8"),
            false,
        )
    }
    fn json(&self, status: u16, body: &Value, contract: Contract) -> Reply {
        if !contract.valid(body) {
            return self.text(500, "invalid dashboard response");
        }
        self.response(
            status,
            Bytes::from(body.to_string()),
            Some("application/json; charset=utf-8"),
            false,
        )
    }
    fn response(
        &self,
        status: u16,
        bytes: Bytes,
        content_type: Option<&str>,
        head_only: bool,
    ) -> Reply {
        self.response_builder(status, content_type, bytes.len() as u64)
            .body(full(if head_only { Bytes::new() } else { bytes }))
            .unwrap()
    }
    fn response_builder(
        &self,
        status: u16,
        content_type: Option<&str>,
        size: u64,
    ) -> hyper::http::response::Builder {
        let mut response = Response::builder()
            .status(status)
            .header("content-security-policy", format!("default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' data:; font-src 'self'; connect-src http://127.0.0.1:{}; base-uri 'none'; form-action 'none'; object-src 'none'; frame-ancestors 'none'", self.port))
            .header("cache-control", "no-store")
            .header("x-content-type-options", "nosniff")
            .header("referrer-policy", "no-referrer")
            .header("permissions-policy", "camera=(), microphone=(), geolocation=()")
            .header("content-length", size);
        if let Some(content_type) = content_type {
            response = response.header("content-type", content_type);
        }
        response
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> State {
        let (idle, _) = watch::channel(Idle {
            deadline: Instant::now(),
            active_long: 0,
        });
        State {
            port: 0,
            auth: security::BrowserAuth::new(0, "launch"),
            csrf: "csrf".into(),
            options: DashboardOptions::default(),
            idle,
            worker: None,
            requests: Semaphore::new(1),
            stopped: watch::channel(false).1,
            protected_writes: watch::Sender::new(0),
        }
    }

    #[tokio::test]
    async fn browser_launch_redeems_once_and_all_api_routes_require_its_cookie() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        async fn exchange(state: &Arc<State>, method: &str, path: &str, headers: &str) -> String {
            let (mut browser, socket) = tokio::io::duplex(128 * 1024);
            let server = http::http1(Duration::from_secs(2));
            let connection = server.serve_connection(
                TokioIo::new(socket),
                service_fn(|request| {
                    let state = Arc::clone(state);
                    async move { Ok::<_, Infallible>(handle(request, state).await) }
                }),
            );
            let request = async {
                let request = format!(
                    "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:0\r\n{headers}Connection: close\r\n\r\n"
                );
                browser.write_all(request.as_bytes()).await.unwrap();
                let mut response = String::new();
                browser.read_to_string(&mut response).await.unwrap();
                response
            };
            let (served, response) = tokio::join!(connection, request);
            served.unwrap();
            response
        }

        let state = Arc::new(state());
        for (method, path) in [
            ("GET", "/api/session"),
            ("POST", "/api/heartbeat"),
            ("POST", "/api/dashboard/admin"),
            ("POST", "/api/dashboard/system"),
            ("POST", "/api/dashboard/read"),
            ("GET", "/api/dashboard/stage/id"),
            ("HEAD", "/api/dashboard/stage/id"),
            ("DELETE", "/api/dashboard/stage/id"),
            ("GET", "/api/unknown"),
        ] {
            assert!(
                exchange(&state, method, path, "")
                    .await
                    .starts_with("HTTP/1.1 401"),
                "{method} {path}"
            );
        }
        assert!(
            exchange(&state, "GET", "/", "")
                .await
                .starts_with("HTTP/1.1 200")
        );
        let wrong = exchange(&state, "GET", "/?token=wrong", "").await;
        assert!(!wrong.contains("set-cookie:"));
        assert!(
            exchange(
                &state,
                "GET",
                "/?token=launch",
                "Origin: http://example.com\r\n"
            )
            .await
            .starts_with("HTTP/1.1 403")
        );
        let (first, second) = tokio::join!(
            exchange(&state, "GET", "/?token=launch", ""),
            exchange(&state, "GET", "/?token=launch", "")
        );
        let (redeemed, replayed) = if first.contains("set-cookie:") {
            (first, second)
        } else {
            (second, first)
        };
        for (redirect, location) in [(&wrong, "/"), (&redeemed, "/#k=csrf"), (&replayed, "/")] {
            assert!(redirect.starts_with("HTTP/1.1 303"));
            assert!(redirect.contains(&format!("\r\nlocation: {location}\r\n")));
            assert!(redirect.contains("\r\nreferrer-policy: no-referrer\r\n"));
            assert!(redirect.contains("\r\ncache-control: no-store\r\n"));
        }
        assert!(!replayed.contains("set-cookie:"));
        assert!(
            exchange(&state, "GET", "/api/session", "")
                .await
                .starts_with("HTTP/1.1 401")
        );
        let cookie = redeemed
            .lines()
            .find_map(|line| line.strip_prefix("set-cookie: "))
            .unwrap();
        let (pair, attributes) = cookie.split_once("; ").unwrap();
        assert_eq!(attributes, "Path=/api; HttpOnly; SameSite=Strict");
        let (name, value) = pair.split_once('=').unwrap();
        assert_eq!(value.len(), 43);
        let with_cookie = async |cookie: &str| {
            let headers = format!("Cookie: {cookie}\r\nX-Memnive-CSRF: csrf\r\n");
            exchange(&state, "GET", "/api/session", &headers).await
        };
        for invalid in [
            format!("{name}=launch"),
            format!("{name}=wrong"),
            format!("{name}=wrong; {name}=launch"),
            format!("{name}x={value}"),
        ] {
            assert!(
                with_cookie(&invalid).await.starts_with("HTTP/1.1 401"),
                "{invalid}"
            );
        }
        // Another loopback server's cookie of the same name does not lock the
        // browser out, in either order.
        for shadowed in [
            format!("{name}=wrong; {pair}"),
            format!("{pair}; {name}=wrong"),
            format!("{pair}; {pair}"),
        ] {
            assert!(
                with_cookie(&shadowed).await.starts_with("HTTP/1.1 200"),
                "{shadowed}"
            );
        }
        // The cookie alone, which another port can capture, opens nothing.
        for (method, path) in [
            ("GET", "/api/session"),
            ("HEAD", "/api/dashboard/stage/id"),
            ("GET", "/api/unknown"),
        ] {
            for csrf in [
                "",
                "X-Memnive-CSRF: wrong\r\n",
                "X-Memnive-CSRF: csrf\r\nX-Memnive-CSRF: csrf\r\n",
            ] {
                let refused =
                    exchange(&state, method, path, &format!("Cookie: {pair}\r\n{csrf}")).await;
                assert!(refused.starts_with("HTTP/1.1 403"), "{method} {path}");
                assert!(!refused.contains("csrfToken"));
            }
        }
        let session = exchange(
            &state,
            "GET",
            "/api/session",
            &format!("Cookie: ignored=value; {pair}\r\nX-Memnive-CSRF: csrf\r\n"),
        )
        .await;
        assert!(session.starts_with("HTTP/1.1 200"));
        let body: Value = serde_json::from_str(session.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(
            body,
            json!({
                "schemaVersion": 1,
                "csrfToken": "csrf",
                "destination": crate::encoding::sha256_hex([]),
                "applicationVersion": env!("CARGO_PKG_VERSION"),
            })
        );
    }

    #[tokio::test]
    async fn large_stage_download_verifies_each_file_and_streams_multiple_frames() {
        use std::io::Read;

        let home = tempfile::tempdir().unwrap();
        let paths = crate::platform::PlatformPaths::for_home(home.path()).unwrap();
        paths.prepare_run_directory().unwrap();
        let worker = worker::SystemConnection::new(paths, home.path().join("memnive"));
        let store = worker.staging();
        let (id, path) = store.reserve().unwrap();
        let bytes = 8 * 1024 * 1024 + 1;
        io::copy(
            &mut io::repeat(b'q').take(bytes),
            &mut crate::platform::open_private_file(&path, true).unwrap(),
        )
        .unwrap();
        worker.stages.track(&id);
        let transfer = store.download(&id).unwrap();
        assert_eq!(transfer["sizeBytes"], bytes);
        let digest = transfer["sha256"].as_str().unwrap();
        let state = State {
            worker: Some(worker),
            ..state()
        };
        let head = state.stage(&id, true, None).await;
        assert_eq!(head.headers()["etag"], format!("\"{digest}\""));
        assert_eq!(head.headers()["content-length"], bytes.to_string());
        assert!(head.into_body().frame().await.is_none());
        assert_eq!(
            state
                .stage(&id, false, Some("sha256=incorrect"))
                .await
                .status(),
            409
        );

        let mut body = state
            .stage(&id, false, Some(&format!("sha256={digest}")))
            .await
            .into_body();
        assert_eq!(state.idle.borrow().active_long, 1);
        let mut received = 0;
        while let Some(frame) = body.frame().await {
            assert_eq!(state.idle.borrow().active_long, 1);
            let chunk = frame.unwrap().into_data().unwrap();
            assert!(chunk.len() as u64 <= 64 * 1024);
            assert!(chunk.iter().all(|byte| *byte == b'q'));
            received += chunk.len() as u64;
        }
        assert_eq!(received, bytes);
        drop(body);
        assert_eq!(state.idle.borrow().active_long, 0);
        assert!(!path.exists());
        assert_eq!(state.stage(&id, true, None).await.status(), 404);
        std::fs::create_dir(&path).unwrap();
        state.worker.as_ref().unwrap().stages.track(&id);
        assert_eq!(state.stage(&id, true, None).await.status(), 500);
    }

    #[tokio::test]
    async fn refused_stage_downloads_do_not_extend_the_idle_deadline() {
        let home = tempfile::tempdir().unwrap();
        let paths = crate::platform::PlatformPaths::for_home(home.path()).unwrap();
        paths.prepare_run_directory().unwrap();
        let worker = worker::SystemConnection::new(paths, home.path().join("memnive"));
        let new_stage = || {
            let (id, path) = worker.staging().reserve().unwrap();
            crate::platform::open_private_file(&path, true).unwrap();
            (id, path)
        };
        let (foreign, foreign_path) = new_stage();
        let (missing, missing_path) = new_stage();
        worker.stages.track(&missing);
        std::fs::remove_file(missing_path).unwrap();
        let (owned, _) = new_stage();
        worker.stages.track(&owned);
        let state = State {
            worker: Some(worker),
            ..state()
        };
        let deadline = state.idle.borrow().deadline;
        for id in ["invalid", &foreign, &missing] {
            for head in [true, false] {
                assert_eq!(state.stage(id, head, None).await.status(), 404, "{id}");
                let idle = state.idle.borrow();
                assert_eq!((idle.deadline, idle.active_long), (deadline, 0), "{id}");
            }
        }
        assert!(foreign_path.exists());
        drop(state.stage(&owned, false, None).await);
        assert!(state.idle.borrow().deadline > deadline);
    }

    #[test]
    fn concurrent_long_requests_hold_the_idle_timer_until_the_last_request_drops() {
        let state = state();
        let first = LongRequest::begin(&state);
        let second = LongRequest::begin(&state);
        drop(first);
        assert_eq!(state.idle.borrow().active_long, 1);
        let before = Instant::now();
        drop(second);
        let idle = state.idle.borrow();
        assert_eq!(idle.active_long, 0);
        assert!(idle.deadline >= before + state.options.idle_timeout);
    }

    #[tokio::test]
    async fn stale_destination_refuses_writes_before_worker_start() {
        use crate::{WorkerSettings, platform::PlatformPaths};
        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        crate::keys::MemoryKeyStore::for_home(home.path())
            .unwrap()
            .ensure_base_keys()
            .unwrap();
        let online:WorkerSettings=serde_json::from_value(json!({
            "schemaVersion":1,"upstream":{"host":"localhost","port":1,"registrationId":uuid::Uuid::now_v7(),"token":"a".repeat(64)}
        })).unwrap();
        WorkerSettings::replace(&paths, Some(&online.offline())).unwrap();
        let state = Arc::new(State {
            worker: Some(worker::SystemConnection::new(
                paths.clone(),
                home.path().join("missing"),
            )),
            ..state()
        });
        let original = state.worker.as_ref().unwrap().destination().unwrap();
        let create = json!({"schemaVersion":1,"operation":"admin.scope.create","expectedConfigRevision":0,"input":{"name":"stale"}});
        assert_eq!(
            state
                .api("", Endpoint::Admin, create.clone())
                .await
                .status(),
            412
        );
        for settings in [online.clone(), online.offline()] {
            WorkerSettings::replace(&paths, Some(&settings)).unwrap();
            assert_eq!(
                state
                    .api(&original, Endpoint::Admin, create.clone())
                    .await
                    .status(),
                412
            );
        }
        std::fs::write(paths.root.join("worker.v1.json"), "{").unwrap();
        assert_eq!(
            state.api("", Endpoint::Session, Value::Null).await.status(),
            500
        );
        assert_eq!(
            state
                .api(
                    "",
                    Endpoint::Remote,
                    json!({"schemaVersion":1,"action":"status"})
                )
                .await
                .status(),
            500
        );
    }

    #[tokio::test]
    async fn dashboard_http_admission_preserves_status_and_opaque_operation_inputs() {
        let state = Arc::new(state());
        for input in [Value::Null, json!([]), json!({})] {
            assert_eq!(
                state
                    .api(
                        "",
                        Endpoint::Read,
                        json!({"schemaVersion":1,"operation":"memory.search","input":input})
                    )
                    .await
                    .status(),
                503
            );
            assert_eq!(
                state
                    .api(
                        "",
                        Endpoint::System,
                        json!({"schemaVersion":1,"operation":"system.status","input":input})
                    )
                    .await
                    .status(),
                503
            );
            assert_eq!(
                state
                    .api(
                        "",
                        Endpoint::Admin,
                        json!({"schemaVersion":1,"operation":"admin.scope.list","input":input}),
                    )
                    .await
                    .status(),
                503
            );
        }
        assert_eq!(
            state
                .api(
                    "",
                    Endpoint::System,
                    json!({"schemaVersion":1.0,"operation":"system.status","input":{}})
                )
                .await
                .status(),
            503
        );
        // The Worker, rather than HTTP admission, owns optional-field errors.
        assert_eq!(state.api("", Endpoint::Admin, json!({"schemaVersion":1,"operation":"admin.scope.list","input":{},"expectedConfigRevision":-1})).await.status(), 503);
        for body in [
            Value::Null,
            json!({}),
            json!({"schemaVersion":1,"operation":"system.status"}),
            json!({"schemaVersion":1,"operation":"system.status","input":{},"extra":true}),
        ] {
            assert_eq!(
                state.api("", Endpoint::System, body.clone()).await.status(),
                400,
                "{body}"
            );
            assert_eq!(
                state.api("", Endpoint::Read, body.clone()).await.status(),
                400,
                "{body}"
            );
            assert_eq!(
                state.api("", Endpoint::Admin, body.clone()).await.status(),
                400,
                "{body}"
            );
        }
        assert!(Contract::Version.valid(&json!({"schemaVersion":1.0})));
        assert!(!Contract::Version.valid(&json!({"schemaVersion":1,"extra":true})));
    }
}
