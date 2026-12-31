//! Change Worker ownership and destination under the same lease used by restart.
pub(super) mod dashboard;
mod offline;
mod online;
use crate::{
    cli_args::{Confirm, Remote},
    cli_release,
    cli_setup::{self, Error, Result},
    cli_worker,
};
use memnive::{
    WorkerSettings,
    capture::{Pending, Store, Switch},
    ipc::WorkerEndpoint,
    platform::{PlatformPaths, WorkerLease, persona},
    release,
};
use serde_json::{Value, json};
use std::{
    io::{self, IsTerminal, Write},
    path::Path,
};

pub(super) async fn run(home: &Path, action: Remote) -> u8 {
    let (command, json) = match &action {
        Remote::Serve { output, .. } => ("remote serve", output.json),
        Remote::Code(output) => ("remote code", output.json),
        Remote::Devices(output) => ("remote devices", output.json),
        Remote::Revoke { output, .. } => ("remote revoke", output.json),
        Remote::Join { online, .. } => ("remote join", online.confirm.json),
        Remote::Online(args) => ("remote online", args.confirm.json),
        Remote::Offline(args) => ("remote offline", args.confirm.json),
        Remote::Leave { confirm, .. } => ("remote leave", confirm.json),
    };
    let mode = Confirm { yes: true, json };
    let warnings = if matches!(
        &action,
        Remote::Leave {
            discard_pending: true,
            ..
        }
    ) {
        vec![
            json!({"severity":"warning","code":"DISCARD_PENDING","message":"Captures and persona conversations may already have reached the previous Worker. Pending forget requests and persona cancellations will be discarded."}),
        ]
    } else {
        Vec::new()
    };
    cli_setup::finish_with_warnings(command, mode, execute(home, action).await, warnings)
}

async fn admin(home: &Path, method: &str, input: Value) -> Result<Value> {
    if !memnive_protocol::contract::operation_input(method, &input) {
        return Err(Error::usage("Invalid device ID."));
    }
    let mut client = cli_setup::existing_admin(home)
        .await?
        .ok_or_else(|| Error::state("Start a server with memnive remote serve --port <PORT>."))?;
    cli_setup::request_on(&mut client, method, input, None).await
}

/// Also stops a Worker that a Hook starts before the lease is taken: it would
/// keep the lease, and nothing is lost because the queue outlives it.
async fn stopped_worker(home: &Path) -> Result<(WorkerLease, bool)> {
    use tokio::time::{Duration, Instant, sleep};
    let paths = PlatformPaths::for_home(home)?;
    let mut was_running = cli_setup::stop_worker(home).await?;
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        match WorkerLease::acquire(&paths) {
            Ok(lease) => return Ok((lease, was_running)),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::AlreadyExists | io::ErrorKind::WouldBlock
                ) && Instant::now() < deadline =>
            {
                sleep(Duration::from_millis(50)).await;
                // It may still be starting or exiting. Only the lease decides.
                was_running |= cli_setup::stop_worker(home).await.unwrap_or(false);
            }
            Err(e) => return Err(e.into()),
        }
    }
}

async fn launch(paths: &PlatformPaths, lease: WorkerLease) -> Result<()> {
    // A Hook may start the Worker first. Either one reads the settings after taking the lease.
    cli_worker::launch_owned_admin(&paths.home, &WorkerEndpoint::for_paths(paths), lease).await?;
    Ok(())
}

fn review(confirm: Confirm, prompt: &str) -> Result<()> {
    if !confirm.interactive() && !confirm.yes {
        return Err(Error::usage("Use --yes to confirm the change."));
    }
    if !cli_setup::confirm(confirm, prompt, false)? {
        return Err(Error::cancelled());
    }
    Ok(())
}

fn remaining(p: Pending) -> String {
    format!(
        "{} pending captures and {} pending forget requests",
        p.captures, p.forgets
    )
}

async fn drain(home: &Path, store: &Store) -> Result<Switch> {
    use tokio::time::{Duration, Instant, sleep};
    let initial = store.prepare_switch()?;
    if initial.pending.empty() {
        return Ok(initial);
    }
    drop(initial);
    let _client = cli_worker::connect_admin(home).await.ok();
    let stall_timeout =
        memnive::process_environment::internal_test_timeout("MEMNIVE_INTERNAL_DRAIN_TIMEOUT_MS")
            .unwrap_or(Duration::from_secs(5));
    let mut previous = u64::MAX;
    let mut changed = Instant::now();
    loop {
        let pending = store.pending()?;
        let count = pending.captures + pending.forgets;
        if count < previous {
            changed = Instant::now();
            previous = count;
        }
        if count == 0 || changed.elapsed() >= stall_timeout {
            return Ok(store.prepare_switch()?);
        }
        sleep(Duration::from_millis(100)).await;
    }
}

fn lock_runtime(home: &Path, require_recovered: bool) -> Result<Option<WorkerLease>> {
    let runtime = match release::Paths::new(home, &release::installer_environment()?) {
        Ok(runtime) => runtime,
        // The release installer refuses these locations, so it left nothing to recover.
        Err(e) if e.kind() == io::ErrorKind::InvalidInput => return Ok(None),
        Err(e) => return Err(cli_release::runtime_error(&e, None)),
    };
    // A first install holds the lock before writing a journal or receipt.
    if !runtime.receipt.try_exists()?
        && !runtime.journal.try_exists()?
        && !runtime.data.join("run").try_exists()?
    {
        return Ok(None);
    }
    let lock = cli_release::lock_runtime(&runtime)?;
    if require_recovered {
        cli_release::require_recovered(&runtime)?;
    }
    Ok(Some(lock))
}

fn acquire(
    home: &Path,
    require_recovered: bool,
) -> Result<(PlatformPaths, Option<WorkerLease>, std::fs::File)> {
    cli_worker::require_initialized(home)?;
    let runtime = lock_runtime(home, require_recovered)?;
    let paths = PlatformPaths::for_home(home)?;
    let remote = WorkerSettings::lock_remote(&paths)
        .map_err(|e| cli_release::lock_runtime_error(e, Error::from))?;
    Ok((paths, runtime, remote))
}

enum JoinError {
    Register(io::Error),
    Save(io::Error),
}

async fn join(
    paths: &PlatformPaths,
    host: String,
    port: u16,
    code: &str,
    before_send: impl FnOnce() -> io::Result<()>,
) -> std::result::Result<WorkerSettings, JoinError> {
    let settings =
        WorkerSettings::join_with(paths, host, port, code.trim().to_owned(), before_send)
            .await
            .map_err(JoinError::Register)?;
    WorkerSettings::replace(paths, Some(&settings)).map_err(JoinError::Save)?;
    Ok(settings)
}

async fn execute(home: &Path, action: Remote) -> Result<Value> {
    // Device listing never launches a missing server. Check its lock before
    // the runtime and remote locks can mask a denial in a read-only home.
    #[cfg(unix)]
    if matches!(action, Remote::Devices(_)) && memnive::host_setup::initialized(home)? {
        let paths = PlatformPaths::for_home(home)?;
        if matches!(paths.worker_endpoint.try_exists(), Ok(false)) {
            WorkerLease::check_access(&paths)?;
        }
    }
    let (paths, _runtime, _remote) = acquire(
        home,
        matches!(
            &action,
            Remote::Serve { port: Some(_), .. } | Remote::Join { .. } | Remote::Online(_)
        ),
    )?;
    Store::recover_switch(&paths)?;
    memnive::Download::cleanup(&paths)?;
    let old = WorkerSettings::read(&paths)?;
    let registered = old.as_ref().filter(|s| s.registration().is_some());
    let require_registration =
        || registered.ok_or_else(|| Error::state("No upstream Worker is configured."));
    match action {
        Remote::Code(_) => admin(home, "admin.remote.code", json!({})).await,
        Remote::Devices(_) => admin(home, "admin.remote.devices", json!({})).await,
        Remote::Revoke { id, .. } => {
            admin(home, "admin.remote.revoke", json!({"registrationId":id})).await
        }
        Remote::Serve { port, .. } => {
            if registered.is_some() {
                return Err(Error::state("Run memnive remote leave first."));
            }
            serve(&paths, old, port.map(std::num::NonZeroU16::get), None)
                .await
                .map_err(|error| match error {
                    ServeError::Changed => {
                        Error::state("Worker settings changed. Retry the command.")
                    }
                    ServeError::Port(port, e) => {
                        Error::state(format!("Cannot listen on port {port}: {e}"))
                    }
                    ServeError::PersonaInspection(e) => Error::state(e.to_string()),
                    ServeError::Cancelled => Error::cancelled(),
                    ServeError::Failed(e) => e,
                })
        }
        Remote::Join {
            host,
            port,
            code_stdin,
            online,
        } => {
            if old.as_ref().is_some_and(WorkerSettings::is_server) {
                return Err(Error::state("Run memnive remote serve --off first."));
            }
            if let Some(settings) = registered {
                return Err(Error::state(if settings.is_client() {
                    "Already registered and online. Run memnive remote leave first to use another upstream Worker."
                } else {
                    "Already registered. Run memnive remote online, or memnive remote leave first to use another upstream Worker."
                }));
            }
            if !code_stdin && (online.confirm.json || !io::stdin().is_terminal()) {
                return Err(Error::usage(
                    "Use --code-stdin to read a registration code.",
                ));
            }
            online::validate(&online)?;
            review(
                online.confirm,
                "Register this terminal with the upstream Worker?",
            )?;
            if !code_stdin {
                eprint!("Registration code: ");
                io::stderr().flush()?;
            }
            let mut code = String::new();
            io::stdin().read_line(&mut code)?;
            let settings = join(&paths, host, port.get(), &code, || Ok(()))
                .await
                .map_err(|error| match error {
                    JoinError::Register(e) => {
                        Error::state(format!("Cannot register with the upstream Worker: {e}"))
                    }
                    JoinError::Save(e) => e.into(),
                })?;
            eprintln!("Registered. If this stops before going online, run memnive remote online.");
            online::run(&paths, &settings, online).await
        }
        Remote::Online(args) => {
            let settings = require_registration()?;
            if settings.is_client() {
                return Err(Error::state("Already online."));
            }
            online::validate(&args)?;
            online::run(&paths, settings, args).await
        }
        Remote::Offline(args) => offline::run(&paths, require_registration()?, args).await,
        Remote::Leave {
            discard_pending,
            confirm,
        } => {
            let settings = require_registration()?;
            let store = Store::upstream(&paths, settings)?;
            if settings.is_client() {
                drop(drain(home, &store).await?);
            }
            let snapshot = store.prepare_leave()?;
            let count = remaining(snapshot.pending);
            if !snapshot.pending.empty() && !discard_pending {
                return Err(Error::state(format!(
                    "Cannot leave with {count}. Retry or use --discard-pending."
                )));
            }
            review(
                confirm,
                &format!(
                    "Remove the registration and discard {count}, including pending persona conversations and cancellations? The local database will be kept."
                ),
            )?;
            switch(&paths, settings, None, &store, &snapshot, discard_pending).await
        }
    }
}

async fn switch(
    paths: &PlatformPaths,
    old: &WorkerSettings,
    next: Option<&WorkerSettings>,
    store: &Store,
    snapshot: &Switch,
    discard: bool,
) -> Result<Value> {
    let lease = if !old.is_client() && next.is_none() {
        None
    } else {
        Some(stopped_worker(&paths.home).await?.0)
    };
    switch_stopped(paths, old, next, store, snapshot, discard, lease).await
}

async fn switch_stopped(
    paths: &PlatformPaths,
    old: &WorkerSettings,
    next: Option<&WorkerSettings>,
    store: &Store,
    snapshot: &Switch,
    discard: bool,
    lease: Option<WorkerLease>,
) -> Result<Value> {
    let changed = store.change_destination(old, next, snapshot, discard);
    finish_switch(paths, next, lease, changed)
        .await
        .map_err(SwitchError::into_cli)
}

enum SwitchError {
    Failed(Error),
    NotStarted(Error),
}

impl SwitchError {
    fn into_cli(self) -> Error {
        match self {
            Self::Failed(error) | Self::NotStarted(error) => error,
        }
    }
}

async fn prune_on_leave(paths: &PlatformPaths, lease: &mut Option<WorkerLease>) -> Result<()> {
    let (stopped, restart) = match lease.take() {
        Some(stopped) => (stopped, true),
        // Leaving from offline normally keeps the local Worker as it was.
        None if persona::has_missing_directory_selections(paths)? => {
            stopped_worker(&paths.home).await?
        }
        None => return Ok(()),
    };
    let result = persona::remove_missing_directory_selections(paths, &stopped);
    *lease = restart.then_some(stopped);
    result.map_err(Into::into)
}

async fn finish_switch(
    paths: &PlatformPaths,
    next: Option<&WorkerSettings>,
    mut lease: Option<WorkerLease>,
    changed: io::Result<Pending>,
) -> std::result::Result<Value, SwitchError> {
    let mode = match next {
        None => "standalone",
        Some(s) if s.is_client() => "online",
        Some(_) => "offline",
    };
    let committed = WorkerSettings::read(paths).map(|actual| actual.as_ref() == next);
    // Offline pins can be used again on reconnect. Only leave ends the registration.
    if matches!(committed, Ok(true))
        && next.is_none()
        && let Err(e) = prune_on_leave(paths, &mut lease).await
    {
        let _ = writeln!(
            io::stderr(),
            "Could not remove missing directory persona selections: {}",
            e.message
        );
    }
    // Going offline leaves no registration that could resume a partial download.
    if let Err(e) = memnive::Download::cleanup(paths) {
        let _ = writeln!(io::stderr(), "Could not remove partial downloads: {e}");
    }
    let started = match lease {
        Some(lease) => launch(paths, lease).await,
        None => Ok(()),
    };
    if !committed.map_err(|e| SwitchError::Failed(e.into()))? {
        started.map_err(SwitchError::Failed)?;
        return Err(SwitchError::Failed(Error::state(
            changed.err().map_or_else(
                || "Worker settings changed. Retry the command.".into(),
                |e| e.to_string(),
            ),
        )));
    }
    started.map_err(|e| {
        SwitchError::NotStarted(Error::state(format!(
            "Switched to {mode}, but the Worker did not start: {}",
            e.message
        )))
    })?;
    let counts = changed.map_err(|e| {
        SwitchError::Failed(Error::state(format!(
            "Switched to {mode}, but finalizing the change failed: {e}"
        )))
    })?;
    Ok(if next.is_none() {
        json!({"mode":mode,"discardedCaptures":counts.captures,"discardedForgets":counts.forgets})
    } else {
        json!({"mode":mode,"pendingCaptures":counts.captures,"pendingForgets":counts.forgets})
    })
}

enum ServeError {
    Changed,
    Port(u16, io::Error),
    PersonaInspection(io::Error),
    Cancelled,
    Failed(Error),
}

impl From<Error> for ServeError {
    fn from(error: Error) -> Self {
        Self::Failed(error)
    }
}

impl From<io::Error> for ServeError {
    fn from(error: io::Error) -> Self {
        Self::Failed(error.into())
    }
}

fn check_port(port: u16) -> io::Result<()> {
    std::net::TcpListener::bind((std::net::Ipv4Addr::UNSPECIFIED, port)).map(drop)
}

async fn serve(
    paths: &PlatformPaths,
    old: Option<WorkerSettings>,
    port: Option<u16>,
    dashboard: Option<(&str, &mut tokio::sync::oneshot::Receiver<()>)>,
) -> std::result::Result<Value, ServeError> {
    let home = &paths.home;
    let next = port.map(WorkerSettings::serve).transpose()?;
    if port.is_some() {
        paths.check_serve().map_err(ServeError::PersonaInspection)?;
    }
    let mode = if port.is_some() {
        "server"
    } else {
        "standalone"
    };
    let (lease, running) = stopped_worker(home).await?;
    let change = (|| -> std::result::Result<(), ServeError> {
        if let Some((destination, _)) = &dashboard {
            if WorkerSettings::destination(paths)?.1 != *destination {
                return Err(ServeError::Changed);
            }
        } else if WorkerSettings::read(paths)? != old {
            return Err(ServeError::Changed);
        }
        // The launched Worker reports only that it did not become ready.
        if let Some(port) = port {
            paths.check_serve().map_err(ServeError::PersonaInspection)?;
            Store::refuse_pending_forgets(paths)?;
            check_port(port).map_err(|e| ServeError::Port(port, e))?;
        }
        if let Some((_, eof)) = dashboard {
            if eof.try_recv().is_ok() {
                return Err(ServeError::Cancelled);
            }
            dashboard::progress(memnive::TransferProgress::Switching);
        }
        if let Err(error) = WorkerSettings::replace(paths, next.as_ref()) {
            // The settings file may already have changed before replacement reports failure.
            let _ = WorkerSettings::replace(paths, old.as_ref());
            return Err(error.into());
        }

        Ok(())
    })();
    if let Err(error) = change {
        if running {
            launch(paths, lease).await?;
        }
        return Err(error);
    }
    if let Err(error) = launch(paths, lease).await {
        let (lease, _) = stopped_worker(home).await?;
        if WorkerSettings::read(paths)? != next {
            return Err(Error::state(
                "Worker settings changed during restart. Check the current Worker mode.",
            )
            .into());
        }
        WorkerSettings::replace(paths, old.as_ref())?;

        if running {
            launch(paths, lease).await?;
        }
        return Err(error.into());
    }
    Ok(json!({"mode":mode}))
}
