//! Start the local Worker on demand and wait for the client's own handshake.
use super::{CONNECT_TIMEOUT, WorkerEndpoint, WorkerIpcClient};
use serde_json::Value;
#[cfg(unix)]
use std::process::Stdio;
use std::{ffi::OsString, io, path::Path, time::Duration};
#[cfg(unix)]
use tokio::process::Command;
use tokio::sync::Mutex;
use uuid::Uuid;

#[cfg(windows)]
mod detached;

static LAUNCH_LOCK: Mutex<()> = Mutex::const_new(());

#[derive(Debug)]
pub enum LaunchError {
    NotInitialized,
    Io(io::Error),
}
impl From<io::Error> for LaunchError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Starts a Worker that is not a child of this process. On Unix, a child
/// that exits sends this process SIGCHLD, and a signal during a terminal
/// prompt cancels the prompt. The Worker is therefore started by a separate
/// launcher process (`__launch-worker`) that exits at once.
pub async fn launch(
    executable: &Path,
    home: &Path,
    mode: LaunchMode,
) -> Result<Option<u32>, LaunchError> {
    if !crate::keys::MemoryKeyStore::for_home(home)?.base_keys_present()? {
        return Err(LaunchError::NotInitialized);
    }
    // A detached Worker cannot report a lock denial to the waiting CLI.
    #[cfg(unix)]
    if matches!(mode, LaunchMode::CliOnDemand) {
        use crate::platform::{PlatformPaths, WorkerLease};
        WorkerLease::check_access(&PlatformPaths::for_home(home)?)?;
    }
    spawn(executable, home, mode).await.map_err(LaunchError::Io)
}

async fn spawn(
    executable: &Path,
    home: &Path,
    #[cfg(unix)] mode: LaunchMode,
    #[cfg(windows)] _: LaunchMode,
) -> io::Result<Option<u32>> {
    let mut args: Vec<OsString> = vec!["--home".into(), home.into()];
    if std::env::var("NODE_ENV").as_deref() == Ok("test")
        && let Ok(value) = std::env::var("MEMNIVE_INTERNAL_IDLE_TIMEOUT_MS")
        && let Ok(milliseconds) = value.parse::<u64>()
        && milliseconds <= 60_000
    {
        args.push("--idle-timeout-ms".into());
        args.push(milliseconds.to_string().into());
    }
    #[cfg(unix)]
    {
        // Wait for the launcher here, so that its SIGCHLD arrives before any
        // prompt. It exits once the Worker process has been started, and
        // reports a failure on stderr. A caller that gives up drops this
        // future, which kills the launcher.
        let mut launcher = Command::new(executable);
        if matches!(mode, LaunchMode::Restart) {
            // A terminal interrupt must not kill the launcher while the CLI
            // is finishing a restart that has already sent stop.
            launcher.process_group(0);
        }
        let output = launcher
            .arg("__launch-worker")
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?
            .wait_with_output()
            .await?;
        if !output.status.success() {
            let reason = String::from_utf8_lossy(&output.stderr);
            return Err(io::Error::other(format!(
                "The memory worker could not be started ({}): {}",
                output.status,
                reason.trim()
            )));
        }
        let pid = std::str::from_utf8(&output.stdout)
            .ok()
            .and_then(|line| line.strip_suffix('\n'))
            .and_then(|line| line.parse::<u32>().ok())
            .filter(|&pid| pid != 0)
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "Invalid Worker launcher PID")
            })?;
        Ok(Some(pid))
    }
    #[cfg(windows)]
    {
        args.insert(0, "__worker".into());
        drop(detached::spawn(executable, &args)?);
        Ok(None)
    }
}

pub enum LaunchMode {
    OnDemand,
    CliOnDemand,
    Restart,
}

/// `__launch-worker`: starts `__worker` with these arguments in a new session
/// and returns without waiting for it. The launcher process then exits, so
/// the Worker is not a child of the process that asked for it.
#[cfg(unix)]
pub fn launch_detached(
    executable: &Path,
    home: &Path,
    idle_timeout_ms: Option<u64>,
) -> io::Result<()> {
    use std::{io::Write, os::unix::process::CommandExt};
    let mut command = std::process::Command::new(executable);
    command
        .arg("__worker")
        .arg("--home")
        .arg(home)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(timeout) = idle_timeout_ms {
        command.arg("--idle-timeout-ms").arg(timeout.to_string());
    }
    // SAFETY: setsid is async-signal-safe; this hook does not allocate or
    // acquire locks between fork and exec. The daemon outlives the MCP host.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            }
        });
    }
    // Not waited for: the launcher exits at once, and init adopts the Worker.
    let worker = command.spawn()?;
    writeln!(io::stdout().lock(), "{}", worker.id())
}

#[derive(Debug)]
pub enum ConnectError {
    Io(io::Error),
    Application(Value),
    Launch(LaunchError),
}

impl From<io::Error> for ConnectError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl ConnectError {
    fn worker_missing(&self) -> bool {
        matches!(self, Self::Io(error) if matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused))
    }

    fn transient(&self) -> bool {
        match self {
            Self::Io(error) => matches!(
                error.kind(),
                io::ErrorKind::WouldBlock
                    | io::ErrorKind::UnexpectedEof
                    | io::ErrorKind::ConnectionReset
                    | io::ErrorKind::BrokenPipe
            ),
            Self::Application(error) => matches!(
                error["data"]["reason"].as_str(),
                Some("WORKER_STOPPING" | "WORKER_STOPPED")
            ),
            Self::Launch(_) => false,
        }
    }
}

pub fn worker_ready_timeout() -> io::Error {
    io::Error::new(
        io::ErrorKind::TimedOut,
        "The memory worker did not become ready.",
    )
}

/// Wait for a hello on the requested connection. Only one caller in this
/// process starts a missing Worker at a time. An explicit restart waits for
/// the replacement it already launched.
pub async fn connect_hello_wait(
    executable: &Path,
    endpoint: &WorkerEndpoint,
    hello: &Value,
    launch_if_missing: bool,
) -> Result<WorkerIpcClient, ConnectError> {
    let kind = hello["connectionKind"]
        .as_str()
        .ok_or_else(|| io::Error::other("Invalid connection kind"))?;
    let connect = || async {
        let mut client = WorkerIpcClient::connect(endpoint).await?;
        let reply = client
            .request("system.hello", hello.clone(), &Uuid::now_v7().to_string())
            .await?;
        if let Some(error) = reply.get("error") {
            return Err(ConnectError::Application(error.clone()));
        }
        validate_hello(hello, kind, &reply["result"])?;
        Ok(client)
    };
    let missing = match endpoint {
        WorkerEndpoint::LocalDefault { home, .. } if launch_if_missing => {
            let mode = match hello["client"]["kind"].as_str() {
                Some("cli" | "dashboard") => LaunchMode::CliOnDemand,
                _ => LaunchMode::OnDemand,
            };
            MissingWorker::Launch(launch(executable, home, mode))
        }
        WorkerEndpoint::LocalDefault { .. } => MissingWorker::Wait,
        WorkerEndpoint::LocalAddress(_) => MissingWorker::Fail,
    };
    tokio::time::timeout(CONNECT_TIMEOUT, wait(connect, missing))
        .await
        .map_err(|_| worker_ready_timeout())?
}

fn validate_hello(hello: &Value, kind: &str, result: &Value) -> io::Result<()> {
    if result["protocolVersion"] != 1
        || result["connectionKind"] != kind
        || (hello["client"]["kind"] == "dashboard"
            && (result["scopeId"] != hello["scopeId"]
                || !result["connectionId"].as_str().is_some_and(|id| {
                    Uuid::parse_str(id).is_ok_and(|id| id.get_version_num() == 7)
                })))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid Worker hello",
        ));
    }
    Ok(())
}

enum MissingWorker<L> {
    Launch(L),
    Wait,
    Fail,
}

async fn wait<T, C, L>(
    connect: impl Fn() -> C,
    mut missing: MissingWorker<L>,
) -> Result<T, ConnectError>
where
    C: Future<Output = Result<T, ConnectError>>,
    L: Future<Output = Result<Option<u32>, LaunchError>>,
{
    let mut guard = None;
    loop {
        match connect().await {
            Err(error) if error.worker_missing() => match missing {
                MissingWorker::Fail => return Err(error),
                MissingWorker::Wait => {}
                MissingWorker::Launch(_) if guard.is_none() => {
                    guard = Some(LAUNCH_LOCK.lock().await);
                    // Another request may have started the Worker while we waited.
                    continue;
                }
                MissingWorker::Launch(start) => {
                    start.await.map_err(ConnectError::Launch)?;
                    missing = MissingWorker::Wait;
                }
            },
            Err(error) if error.transient() => {}
            result => return result,
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn missing() -> ConnectError {
        ConnectError::Io(io::ErrorKind::ConnectionRefused.into())
    }

    #[test]
    fn worker_hello_retries_only_stopping_and_stopped_rejections() {
        for (reason, expected) in [
            ("WORKER_STOPPING", true),
            ("WORKER_STOPPED", true),
            ("WORKER_RESTARTING", false),
        ] {
            let error = ConnectError::Application(serde_json::json!({"data": {"reason": reason}}));
            assert_eq!(error.transient(), expected, "{reason}");
        }
    }

    #[test]
    fn dashboard_validates_the_protocol_version_scope_and_connection_id() {
        let scope = Uuid::new_v4().to_string();
        let hello = serde_json::json!({"connectionKind":"scoped","scopeId":scope,"client":{"kind":"dashboard"}});
        let valid = serde_json::json!({"protocolVersion":1,"connectionKind":"scoped","scopeId":scope,"connectionId":Uuid::now_v7()});
        validate_hello(&hello, "scoped", &valid).unwrap();
        for (key, value) in [
            ("protocolVersion", serde_json::json!(2)),
            ("connectionKind", serde_json::json!("system-read")),
            ("scopeId", serde_json::json!(Uuid::new_v4())),
            ("connectionId", serde_json::json!(Uuid::new_v4())),
        ] {
            let mut reply = valid.clone();
            reply[key] = value;
            let error = validate_hello(&hello, "scoped", &reply).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        }
    }

    #[tokio::test]
    async fn missing_executable_returns_the_launch_error_for_an_initialized_home() {
        let home = tempfile::tempdir().unwrap();
        crate::keys::MemoryKeyStore::for_home(home.path())
            .unwrap()
            .ensure_base_keys()
            .unwrap();
        let executable = home.path().join("missing-memnive");
        let result = launch(&executable, home.path(), LaunchMode::OnDemand).await;
        assert!(
            matches!(result, Err(LaunchError::Io(error)) if error.kind() == io::ErrorKind::NotFound)
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn hook_launch_does_not_probe_the_worker_lock() {
        let home = tempfile::tempdir().unwrap();
        crate::keys::MemoryKeyStore::for_home(home.path())
            .unwrap()
            .ensure_base_keys()
            .unwrap();
        let endpoint = WorkerEndpoint::for_home(home.path()).unwrap();
        let hello = serde_json::json!({"connectionKind":"scoped","client":{"kind":"hook"}});
        let result = connect_hello_wait(
            &home.path().join("missing-memnive"),
            &endpoint,
            &hello,
            true,
        )
        .await;
        assert!(
            matches!(result, Err(ConnectError::Launch(LaunchError::Io(error))) if error.kind() == io::ErrorKind::NotFound)
        );
        assert!(!home.path().join(".memnive/run").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cli_launch_releases_its_probe_and_still_launches_under_contention() {
        use crate::platform::{PlatformPaths, WorkerLease};

        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        let executable = home.path().join("missing-memnive");
        let launch_cli = || launch(&executable, home.path(), LaunchMode::CliOnDemand);
        assert!(matches!(
            launch_cli().await,
            Err(LaunchError::NotInitialized)
        ));
        assert!(!paths.root.exists());
        crate::keys::MemoryKeyStore::for_home(home.path())
            .unwrap()
            .ensure_base_keys()
            .unwrap();
        // Reaching the missing executable proves that the probe allowed spawn.
        let expect_spawn = async || {
            assert!(matches!(launch_cli().await,
                Err(LaunchError::Io(error)) if error.kind() == io::ErrorKind::NotFound));
        };
        expect_spawn().await;
        assert!(!paths.worker_lock.exists());
        let _owner = WorkerLease::acquire(&paths).unwrap();
        expect_spawn().await;
        assert!(paths.worker_lock.exists());
    }

    #[tokio::test]
    async fn concurrent_recovery_launches_once_and_rearms_after_another_stop() {
        let running = Cell::new(false);
        let launches = Cell::new(0);
        let connect = || std::future::ready(running.get().then_some(()).ok_or_else(missing));
        let launch = || async {
            launches.set(launches.get() + 1);
            tokio::task::yield_now().await;
            running.set(true);
            Ok(None)
        };
        let (first, second) = tokio::join!(
            wait(connect, MissingWorker::Launch(launch())),
            wait(connect, MissingWorker::Launch(launch()))
        );
        first.unwrap();
        second.unwrap();
        assert_eq!(launches.get(), 1);
        running.set(false);
        wait(connect, MissingWorker::Launch(launch()))
            .await
            .unwrap();
        assert_eq!(launches.get(), 2);
    }

    #[tokio::test]
    async fn wait_for_an_existing_launch_can_connect_while_the_lock_is_held() {
        let _guard = LAUNCH_LOCK.lock().await;
        let first = Cell::new(true);
        let connect = || {
            std::future::ready(if first.replace(false) {
                Err(missing())
            } else {
                Ok(())
            })
        };
        let waiting = wait(connect, MissingWorker::<std::future::Pending<_>>::Wait);
        tokio::time::timeout(Duration::from_secs(2), waiting)
            .await
            .expect("wait-only caller blocked on the launch lock")
            .unwrap();
    }

    #[tokio::test]
    async fn failed_or_cancelled_launch_allows_an_immediate_retry() {
        let connect = || std::future::ready(Err::<(), _>(missing()));
        let (started, ready) = tokio::sync::oneshot::channel();
        let mut attempt = Box::pin(wait(
            connect,
            MissingWorker::Launch(async {
                started.send(()).unwrap();
                std::future::pending().await
            }),
        ));
        tokio::select! {
            _ = &mut attempt => panic!("cancelled launcher finished"),
            _ = ready => {}
        }
        drop(attempt);
        for _ in 0..2 {
            let failed = wait(
                connect,
                MissingWorker::Launch(async { Err(LaunchError::NotInitialized) }),
            )
            .await;
            assert!(matches!(
                failed,
                Err(ConnectError::Launch(LaunchError::NotInitialized))
            ));
        }
    }
}
