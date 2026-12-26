//! Private child protocol. Stdin carries request data and EOF, stdout carries JSON lines.
mod upload;
use super::{
    JoinError, ServeError, Store, SwitchError, WorkerSettings, acquire, drain, finish_switch,
    launch, offline::TransferError, stopped_worker,
};
use memnive::{
    Download, TransferProgress, capture::Switch, encoding::sha256_hex, platform::PlatformPaths,
};
use serde_json::{Value, json};
use std::{
    io::{self, Write},
    path::Path,
};
use tokio::sync::oneshot;

struct Failure(&'static str);
type Result<T> = std::result::Result<T, Failure>;
const CHANGED: Failure = Failure("PLAN_CHANGED");
const CANCEL: Failure = Failure("CANCELLED");
const PERSONAS_PRESENT: Failure = Failure("PERSONAS_PRESENT");

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        match error.kind() {
            io::ErrorKind::StorageFull => Self("NO_SPACE"),
            _ => Self("FAILED"),
        }
    }
}
impl From<crate::cli_setup::Error> for Failure {
    fn from(error: crate::cli_setup::Error) -> Self {
        Self(if error.status == 75 { "BUSY" } else { "FAILED" })
    }
}

fn upstream(error: &io::Error) -> Failure {
    upstream_kind(error.kind())
}

fn upstream_kind(kind: io::ErrorKind) -> Failure {
    Failure(match kind {
        io::ErrorKind::Unsupported => "UPSTREAM_INCOMPATIBLE",
        io::ErrorKind::PermissionDenied => "UPSTREAM_REJECTED",
        _ => "UPSTREAM_UNREACHABLE",
    })
}

pub(crate) async fn run(
    home: &Path,
    operation: &str,
    port: Option<u16>,
    expected: Option<&str>,
) -> u8 {
    let input = if operation == "join" || (operation == "memories" && expected.is_some()) {
        let mut line = String::new();
        if !matches!(io::stdin().read_line(&mut line), Ok(n) if n > 0) {
            let _ = writeln!(io::stdout(), "{}", json!({"failure":"CANCELLED"}));
            return 1;
        }
        Some(serde_json::from_str::<Value>(&line).unwrap_or_default())
    } else {
        None
    };
    let cancel = memnive_core::Cancel::new();
    let flag = cancel.clone();
    let (tx, mut eof) = oneshot::channel();
    // Tokio waits for blocking stdin reads on shutdown, but the parent waits for our exit.
    std::thread::spawn(move || {
        let _ = io::copy(&mut io::stdin().lock(), &mut io::sink());
        flag.cancel();
        let _ = tx.send(());
    });
    let outcome = execute(home, operation, port, expected, &mut eof, cancel, input).await;
    let (status, body) = match outcome {
        Ok(body) => (0, body),
        Err(Failure("PLAN_CHANGED")) if expected.is_none() => (1, json!({"failure":"FAILED"})),
        Err(Failure(code)) => (1, json!({"failure":code})),
    };
    let _ = writeln!(io::stdout(), "{body}");
    status
}

fn fingerprint(
    operation: &str,
    destination: &str,
    database: Option<uuid::Uuid>,
    snapshot: &Switch,
) -> String {
    let decision = sha256_hex(json!([operation, database, snapshot.discard_digest()]).to_string());
    format!("{destination}.{decision}")
}

async fn execute(
    home: &Path,
    operation: &str,
    port: Option<u16>,
    expected: Option<&str>,
    eof: &mut oneshot::Receiver<()>,
    cancel: memnive_core::Cancel,
    input: Option<Value>,
) -> Result<Value> {
    let online = matches!(operation, "online" | "memories" | "database");
    let leave = operation == "leave";
    let (paths, _runtime, _remote) =
        acquire(home, online || matches!(operation, "serve" | "join"))?;
    if expected.is_some() {
        Store::recover_switch(&paths)?;
        memnive::Download::cleanup(&paths)?;
    }
    let (settings, destination) = WorkerSettings::destination(&paths)?;
    if expected.is_some_and(|key| !key.starts_with(&destination)) {
        return Err(CHANGED);
    }
    if operation == "join" {
        let input = input.ok_or(CANCEL)?;
        if expected != Some(destination.as_str())
            || settings
                .as_ref()
                .is_some_and(|s| s.is_server() || s.registration().is_some())
        {
            return Err(CHANGED);
        }
        let host = input["host"]
            .as_str()
            .ok_or(Failure("UPSTREAM_UNREACHABLE"))?;
        let code = input["code"].as_str().ok_or(Failure("CODE_REJECTED"))?;
        let mut sent = false;
        let result = super::join(
            &paths,
            host.into(),
            port.ok_or(Failure("UPSTREAM_UNREACHABLE"))?,
            code,
            || {
                if cancel.is_cancelled() {
                    return Err(io::ErrorKind::Interrupted.into());
                }
                progress(TransferProgress::Switching);
                sent = true;
                Ok(())
            },
        )
        .await;
        if !sent && cancel.is_cancelled() {
            return Err(CANCEL);
        }
        result.map_err(|error| match error {
            JoinError::Register(e) if sent && e.kind() == io::ErrorKind::PermissionDenied => {
                Failure("CODE_REJECTED")
            }
            JoinError::Register(e) if e.kind() == io::ErrorKind::Unsupported => {
                Failure("UPSTREAM_INCOMPATIBLE")
            }
            JoinError::Register(_) => Failure("UPSTREAM_UNREACHABLE"),
            JoinError::Save(e) => e.into(),
        })?;
        return Ok(json!({"mode":"offline"}));
    }
    if matches!(operation, "serve" | "unserve") {
        let current = settings.as_ref().and_then(WorkerSettings::listen_port);
        let registered = settings.as_ref().and_then(WorkerSettings::registration);
        let (("serve", Some(listen), None, None) | ("unserve", None, Some(listen), None)) =
            (operation, port, current, registered)
        else {
            return Err(CHANGED);
        };
        let key = format!("{destination}.{operation}.{listen}");
        let Some(expected) = expected else {
            if let Some(port) = port {
                paths.check_serve()?;
                super::check_port(port).map_err(|_| Failure("PORT_UNAVAILABLE"))?;
            }
            let devices = WorkerSettings::device_count(&paths)?;
            return Ok(json!({"plan":{"port":listen,"devices":devices},"expected":key}));
        };
        if expected != key {
            return Err(CHANGED);
        }
        let previous = settings.clone();
        // Give the stdin reader time to observe a parent that already exited.
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        if eof.try_recv().is_ok() {
            return Err(CANCEL);
        }
        return super::serve(&paths, settings, port, Some((&destination, eof)))
            .await
            .map_err(|error| match error {
                ServeError::Changed => CHANGED,
                ServeError::PersonaInspection(_) => Failure("FAILED"),
                ServeError::Port(..) => Failure("PORT_UNAVAILABLE"),
                ServeError::Cancelled => CANCEL,
                ServeError::Failed(_)
                    if WorkerSettings::read(&paths).is_ok_and(|current| current != previous) =>
                {
                    Failure("WORKER_NOT_STARTED")
                }
                ServeError::Failed(_) => Failure("FAILED"),
            });
    }
    let old = settings
        .filter(|s| s.registration().is_some() && (leave || s.is_client() != online))
        .ok_or(CHANGED)?;
    if operation == "download" {
        return download(&paths, &old, &destination, expected, cancel, eof).await;
    }
    let store = if leave {
        Store::upstream(&paths, &old)?
    } else {
        Store::for_home(home)?
    };
    let mut snapshot = tokio::select! {
        biased;
        _ = &mut *eof => return Err(CANCEL),
        result = snapshot(&paths, &old, &store, operation, expected.is_none()) => result?,
    };
    let mut plan = json!({"pending":snapshot.pending});
    let database = if online {
        if expected.is_some() && !snapshot.pending.empty() {
            return Err(Failure("PENDING"));
        }
        if expected.is_none()
            && let Some(kept) = Store::upstream_pending(&paths, &old)?
        {
            plan["kept"] = json!(kept);
        }
        let allowed = |upload: &memnive::DatabaseUpload| {
            upload.completed || upload.check_destination().is_ok()
        };
        if operation != "online" {
            let database = tokio::select! {
                biased;
                _ = &mut *eof => return Err(CANCEL),
                result = memnive::DatabaseUpload::plan(&paths, &old, cancel.clone()) => result.map_err(transfer_error)?,
            };
            plan["databaseAllowed"] = json!(allowed(&database));
            let key = fingerprint(
                operation,
                &destination,
                Some(database.database()),
                &snapshot,
            );
            if expected.is_none()
                && (!snapshot.pending.empty()
                    || (operation == "database" && plan["databaseAllowed"] == false))
            {
                return Ok(json!({"plan":plan,"expected":key}));
            }
            return upload::Request {
                memories: operation == "memories",
                paths: &paths,
                old: &old,
                expected,
                key,
                plan,
                cancel,
                input,
            }
            .run(&store, &snapshot, database)
            .await;
        }
        let database = tokio::select! {
            biased;
            _ = &mut *eof => return Err(CANCEL),
            result = old.preview_online(&paths) => result.map_err(|e|upstream(&e))?,
        };
        if expected.is_some() {
            snapshot.require_empty();
        } else {
            // Handing over the database is only an option, so its checks cannot fail the plan.
            let upload = tokio::select! {
                biased;
                _ = &mut *eof => return Err(CANCEL),
                result = memnive::DatabaseUpload::plan(&paths, &old, cancel.clone()) => result,
            };
            plan["databaseAllowed"] = json!(upload.is_ok_and(|upload| allowed(&upload)));
        }
        Some(database)
    } else {
        None
    };
    let key = fingerprint(operation, &destination, database, &snapshot);
    let Some(expected) = expected else {
        return Ok(json!({"plan":plan,"expected":key}));
    };
    if expected != key {
        return Err(CHANGED);
    }
    if eof.try_recv().is_ok() {
        return Err(CANCEL);
    }
    let stopped = if leave && !old.is_client() {
        None
    } else {
        Some(stopped_worker(home).await?)
    };
    let check = async {
        let next = if online {
            let next = old.online(&paths).await.map_err(|e| upstream(&e))?;
            if next.upstream_database_id() != database {
                return Err(CHANGED);
            }
            Some(next)
        } else {
            (!leave).then(|| old.offline())
        };
        // A fast leave can reach this point before the stdin reader has run.
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        Ok(next)
    };
    let next = tokio::select! {
        biased;
        _ = eof => Err(CANCEL),
        result = check => result,
    };
    let next = match next {
        Ok(next) => next,
        Err(error) => {
            if let Some((lease, true)) = stopped {
                launch(&paths, lease).await?;
            }
            return Err(error);
        }
    };
    let lease = stopped.map(|(lease, _)| lease);
    // From the commit point through restart, cancellation must not interrupt cleanup.
    progress(TransferProgress::Switching);
    let changed = store.change_destination(&old, next.as_ref(), &snapshot, leave);
    let failure = match changed.as_ref().err().map(io::Error::kind) {
        Some(io::ErrorKind::InvalidInput) if leave => CHANGED,
        Some(io::ErrorKind::WouldBlock) if online => Failure("PENDING"),
        _ => Failure("FAILED"),
    };
    finish_switch(&paths, next.as_ref(), lease, changed)
        .await
        .map_err(|error| match error {
            SwitchError::NotStarted(_) => Failure("WORKER_NOT_STARTED"),
            SwitchError::Failed(_) => failure,
        })
}

async fn snapshot(
    paths: &PlatformPaths,
    old: &WorkerSettings,
    store: &Store,
    operation: &str,
    planning: bool,
) -> Result<Switch> {
    match operation {
        "leave" => {
            if planning && old.is_client() {
                drop(drain(&paths.home, store).await?);
            }
            Ok(store.prepare_leave()?)
        }
        // A server that is down would hold up the drain, and going offline keeps the rest.
        "offline" if planning => Ok(store.prepare_switch()?),
        _ => Ok(drain(&paths.home, store).await?),
    }
}

pub(super) fn progress(stage: TransferProgress) {
    let _ = writeln!(io::stdout(), "{}", json!({"progress": stage}));
}

fn transfer_error(error: io::Error) -> Failure {
    if let Some(kind) = Download::upstream_kind(&error) {
        return match kind {
            io::ErrorKind::StorageFull => Failure("UPSTREAM_NO_SPACE"),
            io::ErrorKind::InvalidInput => CHANGED,
            _ => upstream_kind(kind),
        };
    }
    error.into()
}

impl From<TransferError> for Failure {
    fn from(error: TransferError) -> Self {
        match error {
            TransferError::Pending(_) => Self("PENDING"),
            TransferError::Interrupted(e) | TransferError::Current(e) => transfer_error(e),
            TransferError::Switch(SwitchError::NotStarted(_), _) => Self("WORKER_NOT_STARTED"),
            TransferError::Switch(_, Some(io::ErrorKind::WouldBlock)) => Self("PENDING"),
            TransferError::Switch(_, Some(io::ErrorKind::StorageFull)) => Self("NO_SPACE"),
            TransferError::Switch(_, _) => Self("FAILED"),
            TransferError::Failed(e) => e.into(),
        }
    }
}

async fn download(
    paths: &PlatformPaths,
    old: &WorkerSettings,
    destination: &str,
    expected: Option<&str>,
    cancel: memnive_core::Cancel,
    eof: &mut oneshot::Receiver<()>,
) -> Result<Value> {
    Download::check_home(paths).map_err(|_| PERSONAS_PRESENT)?;
    let store = Store::upstream(paths, old)?;
    let snapshot = tokio::select! {
        biased;
        _ = eof => return Err(CANCEL),
        result = drain(&paths.home, &store) => result?,
    };
    if expected.is_some() && !snapshot.pending.empty() {
        return Err(Failure("PENDING"));
    }
    let mut download = Download::preview(paths, old, cancel.clone())
        .await
        .map_err(|e| {
            if cancel.is_cancelled() {
                CANCEL
            } else if e.kind() == io::ErrorKind::WouldBlock {
                if paths.has_personas() {
                    PERSONAS_PRESENT
                } else {
                    Failure("LOCAL_PENDING")
                }
            } else {
                transfer_error(e)
            }
        })?;
    let key = fingerprint(
        "download",
        destination,
        Some(download.database()),
        &snapshot,
    );
    let count = download.unuploaded;
    let Some(expected) = expected else {
        return Ok(
            json!({"plan":{"pending":snapshot.pending,"unuploaded":count},"expected":format!("{key}.{count}")}),
        );
    };
    let Some((planned, limit)) = expected.rsplit_once('.') else {
        return Err(CHANGED);
    };
    if planned != key || count > limit.parse().map_err(|_| CHANGED)? {
        return Err(CHANGED);
    }
    download.set_progress(progress);
    let result = super::offline::transfer(paths, &mut download, &store, &snapshot).await;
    if cancel.is_cancelled() && WorkerSettings::read(paths)?.as_ref() == Some(old) {
        return Err(CANCEL);
    }
    let result = result.map_err(|error| match error {
        TransferError::Interrupted(_)
        | TransferError::Switch(_, Some(io::ErrorKind::WouldBlock))
            if paths.has_personas() =>
        {
            PERSONAS_PRESENT
        }
        _ => Failure::from(error),
    });
    if !matches!(result, Err(Failure("UPSTREAM_UNREACHABLE"))) || !download.resumable() {
        download.discard().await;
    }
    result
}
