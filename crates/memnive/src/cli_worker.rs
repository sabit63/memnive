use super::cli_args::WorkerProcess;
use memnive::{
    Worker,
    ipc::{
        WorkerEndpoint, WorkerIpcClient,
        launcher::{self, ConnectError, LaunchError, LaunchMode, worker_ready_timeout},
    },
    mcp::{ConnectionOptions, McpServer},
    platform::WorkerLease,
};
use std::{io, path::Path, time::Duration};
use tokio::time::{Instant, sleep, timeout_at};

const DEFAULT_IDLE: Duration = Duration::from_secs(30);
pub(super) use memnive::ipc::CONNECT_TIMEOUT;

pub(super) async fn run(
    home: &Path,
    args: WorkerProcess,
) -> Result<(), Box<dyn std::error::Error>> {
    let timeout = Some(
        args.idle_timeout_ms
            .map_or(DEFAULT_IDLE, Duration::from_millis),
    );
    if !memnive::host_setup::initialized(home)? {
        return Err(Box::new(memnive::host_setup::NotInitialized));
    }
    // A launched Worker would otherwise keep the launching agent's project folder as its working directory, which Windows then cannot delete or rename.
    std::env::set_current_dir(home)?;
    let signal = super::shutdown_signal()?;
    let mut worker = start_owner(home, timeout).await?;
    if let Err(error) = worker.listen().await {
        worker.shutdown().await?;
        return Err(error.into());
    }
    tokio::select! { _ = signal => {}, _ = worker.wait_until_stopped() => {} }
    worker.shutdown().await?;
    Ok(())
}
/// A launched Worker can lose the ownership lock to a Worker that is still
/// stopping. It waits for that Worker to exit and takes over, unless another
/// Worker starts serving first; the launcher keeps waiting either way.
async fn start_owner(home: &Path, timeout: Option<Duration>) -> memnive::Result<Worker> {
    let deadline = Instant::now() + CONNECT_TIMEOUT;
    let endpoint = WorkerEndpoint::for_home(home)?;
    loop {
        match Worker::start_initialized(home, timeout).await {
            Err(memnive::RuntimeError::Io(error))
                if matches!(
                    error.kind(),
                    io::ErrorKind::AlreadyExists | io::ErrorKind::WouldBlock
                ) && Instant::now() < deadline =>
            {
                // A busy Windows pipe can keep the probe waiting, and a pipe
                // that is busy belongs to a Worker that is serving.
                match timeout_at(deadline, WorkerIpcClient::connect(&endpoint)).await {
                    Ok(Err(_)) => {}
                    Ok(Ok(_)) | Err(_) => return Err(error.into()),
                }
                sleep(Duration::from_millis(50)).await;
            }
            result => return result,
        }
    }
}
fn with_cli_help(server: McpServer) -> McpServer {
    server.with_help(|path| crate::cli_args::help_text(path).ok())
}

/// Connect MCP, starting the Worker once if its endpoint is missing.
pub async fn connect(
    home: &Path,
    options: ConnectionOptions,
    host: Option<memnive::hook::Host>,
) -> io::Result<McpServer> {
    connect_on_demand(
        || McpServer::connect_for_host(home, options.clone(), host),
        launch(home, LaunchMode::OnDemand),
    )
    .await
    .map(with_cli_help)
}

pub(super) async fn connect_for_tools(
    home: &Path,
    options: ConnectionOptions,
    source: Option<&str>,
) -> io::Result<McpServer> {
    connect_on_demand(
        || McpServer::connect_for_tools(home, options.clone(), source),
        async {
            // Report lock denial here, before a detached Worker loses its stderr.
            #[cfg(unix)]
            WorkerLease::check_access(&memnive::platform::PlatformPaths::for_home(home)?)?;
            launch(home, LaunchMode::OnDemand).await
        },
    )
    .await
    .map(with_cli_help)
}

async fn connect_on_demand<T, F: Future<Output = io::Result<T>>>(
    connect: impl Fn() -> F,
    start: impl Future<Output = io::Result<Option<u32>>>,
) -> io::Result<T> {
    let deadline = Instant::now() + CONNECT_TIMEOUT;
    let mut start = Some(start);
    loop {
        // After a launch, keep waiting: the winning Worker may still be
        // validating a large database under the same owner lock.
        let result = timeout_at(deadline, connect())
            .await
            .map_err(|_| worker_ready_timeout())?;
        match result {
            Ok(server) => return Ok(server),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                ) =>
            {
                if let Some(launch) = start.take() {
                    timeout_at(deadline, launch)
                        .await
                        .map_err(|_| worker_ready_timeout())??;
                }
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::UnexpectedEof
                        | io::ErrorKind::ConnectionReset
                        | io::ErrorKind::BrokenPipe
                ) => {}
            Err(error) => return Err(error),
        }
        if Instant::now() >= deadline {
            return Err(worker_ready_timeout());
        }
        sleep(Duration::from_millis(25)).await;
    }
}
/// Check initialization before touching Worker ownership or launching a process.
pub(super) fn require_initialized(home: &Path) -> io::Result<()> {
    if !memnive::host_setup::initialized(home)? {
        return Err(io::Error::other(memnive::host_setup::NotInitialized));
    }
    Ok(())
}

pub async fn connect_admin(home: &Path) -> io::Result<WorkerIpcClient> {
    connect_kind(&WorkerEndpoint::for_home(home)?, "global-admin", true).await
}
pub async fn connect_system(home: &Path) -> io::Result<WorkerIpcClient> {
    connect_kind(&WorkerEndpoint::for_home(home)?, "system-read", true).await
}

/// Start the replacement while the lease still excludes competing Workers.
pub(super) async fn launch_owned_admin(
    home: &Path,
    endpoint: &WorkerEndpoint,
    mut lease: WorkerLease,
) -> io::Result<(WorkerIpcClient, Option<u32>)> {
    let pid = timeout_at(
        Instant::now() + CONNECT_TIMEOUT,
        launch(home, LaunchMode::Restart),
    )
    .await
    .map_err(|_| worker_ready_timeout())??;
    // The new process can now acquire ownership in start_owner.
    lease.release()?;
    let client = connect_kind(endpoint, "global-admin", false).await?;
    Ok((client, pid))
}

async fn connect_kind(
    endpoint: &WorkerEndpoint,
    kind: &str,
    launch_if_missing: bool,
) -> io::Result<WorkerIpcClient> {
    connect_wait(
        endpoint,
        serde_json::json!({"protocolVersion":1,"connectionKind":kind,"client":{"kind":"cli"}}),
        launch_if_missing,
    )
    .await
}
pub async fn connect_hello(home: &Path, hello: serde_json::Value) -> io::Result<WorkerIpcClient> {
    connect_wait(&WorkerEndpoint::for_home(home)?, hello, true).await
}

fn launch_error(error: LaunchError) -> io::Error {
    match error {
        LaunchError::NotInitialized => io::Error::other(memnive::host_setup::NotInitialized),
        LaunchError::Io(error) => error,
    }
}

async fn launch(home: &Path, mode: LaunchMode) -> io::Result<Option<u32>> {
    launcher::launch(&std::env::current_exe()?, home, mode)
        .await
        .map_err(launch_error)
}

#[cfg(unix)]
pub(super) fn launch_detached(home: &Path, args: WorkerProcess) -> io::Result<()> {
    launcher::launch_detached(&std::env::current_exe()?, home, args.idle_timeout_ms)
}

pub(super) async fn connect_wait(
    endpoint: &WorkerEndpoint,
    hello: serde_json::Value,
    launch_if_missing: bool,
) -> io::Result<WorkerIpcClient> {
    launcher::connect_hello_wait(
        &std::env::current_exe()?,
        endpoint,
        &hello,
        launch_if_missing,
    )
    .await
    .map_err(connect_error)
}

fn connect_error(error: ConnectError) -> io::Error {
    match error {
        ConnectError::Io(error) => error,
        ConnectError::Launch(error) => launch_error(error),
        ConnectError::Application(_) => {
            io::Error::new(io::ErrorKind::PermissionDenied, "Worker hello rejected")
        }
    }
}

#[tokio::test]
async fn on_demand_launch_waits_for_the_endpoint_without_relaunching() {
    use std::{cell::Cell, future::ready};

    let attempts = Cell::new(0);
    let launched = Cell::new(false);
    let connect = || {
        let attempt = attempts.get();
        attempts.set(attempt + 1);
        assert_eq!(launched.get(), attempt > 0);
        ready(match attempt {
            0 => Err(io::ErrorKind::NotFound.into()),
            1 => Err(io::ErrorKind::ConnectionRefused.into()),
            _ => Ok(()),
        })
    };
    connect_on_demand(connect, async {
        assert!(!launched.replace(true));
        Ok(None)
    })
    .await
    .unwrap();
    assert_eq!(attempts.get(), 3);
}

#[test]
fn rejected_hello_is_not_an_os_access_denial() {
    let error = connect_error(ConnectError::Application(serde_json::json!({})));
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    let error = super::cli_setup::Error::from(error);
    assert_eq!(error.status, 70);
    assert_eq!(error.message, "Worker hello rejected");
}

#[cfg(unix)]
#[test]
fn permission_denied_while_spawning_is_not_worker_access_denied() {
    let error = connect_error(ConnectError::Launch(LaunchError::Io(
        io::Error::from_raw_os_error(libc::EPERM),
    )));
    assert_eq!(super::cli_setup::Error::from(error).status, 70);
}
