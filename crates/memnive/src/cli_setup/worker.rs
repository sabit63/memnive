//! Worker requests and shutdown coordination shared by setup, updates and CLI administration.
use super::{Error, Result};
use crate::{cli_admin, cli_worker};
use memnive::{
    host_setup,
    ipc::{WorkerEndpoint, WorkerIpcClient},
    platform::{PlatformPaths, WorkerLease},
};
use memnive_protocol::methods::waits_without_deadline;
use serde_json::{Value, json};
use std::{io, path::Path, time::Duration};
use uuid::Uuid;

fn request_timeout(method: &str) -> Option<Duration> {
    if waits_without_deadline(method) {
        None
    } else {
        Some(Duration::from_secs(120))
    }
}

pub(crate) async fn request(
    home: &Path,
    method: &str,
    input: Value,
    credential: Option<(&str, &str)>,
) -> Result<Value> {
    if !memnive_protocol::contract::operation_input(method, &input) {
        return Err(Error::usage("Invalid command arguments."));
    }
    let mut client = cli_worker::connect_admin(home).await?;
    if matches!(
        method,
        "admin.integration.add" | "admin.integration.update" | "admin.integration.remove"
    ) {
        check_integration_home(&mut client, &PlatformPaths::for_home(home)?).await?;
    }
    request_on(&mut client, method, input, credential).await
}

pub(crate) async fn check_integration_home(
    client: &mut WorkerIpcClient,
    paths: &PlatformPaths,
) -> Result<()> {
    let result = request_on(
        client,
        "admin.worker.status",
        json!({"expectedHome":paths.home}),
        None,
    )
    .await;
    confirmed_home(result, paths)
}

fn confirmed_home(result: Result<Value>, paths: &PlatformPaths) -> Result<()> {
    if let Err(error) = result {
        // Workers from 0.2.1 and earlier reject expectedHome, but only ever use
        // the data directory in their own home.
        if !paths.separate_data()
            && error
                .issues
                .first()
                .is_some_and(|issue| issue["code"] == "INVALID_ARGUMENT")
        {
            return Ok(());
        }
        return Err(Error::state(format!(
            "The running Worker could not confirm the Agent home {}. Stop any service that uses Memnive, run memnive worker stop --yes (with the same --home, if you use one), then retry.",
            paths.home.display()
        )));
    }
    Ok(())
}

pub(crate) async fn request_on(
    client: &mut WorkerIpcClient,
    method: &str,
    input: Value,
    credential: Option<(&str, &str)>,
) -> Result<Value> {
    let id = Uuid::now_v7().to_string();
    let pending = client.request_with_credential(method, input, &id, credential);
    let reply = match request_timeout(method) {
        Some(timeout) => tokio::time::timeout(timeout, pending)
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "Worker request timed out."))??,
        None => pending.await?,
    };
    request_result(method, &reply)
}

pub(super) fn request_result(method: &str, reply: &Value) -> Result<Value> {
    let (value, issues, status) = cli_admin::interpret_reply(method, reply)
        .ok_or_else(|| io::Error::other("Invalid Worker response."))?;
    if status != 0 && !(method == "admin.provider.test" && status == 1) {
        return Err(Error {
            message: issues
                .first()
                .and_then(|issue| issue["message"].as_str())
                .unwrap_or("The command prerequisites are not satisfied.")
                .into(),
            status,
            issues,
            data: Box::new(value),
        });
    }
    Ok(value)
}

pub(super) async fn embedded_request(
    client: &mut memnive::WorkerConnection,
    method: &'static str,
    params: Value,
) -> Result<Value> {
    let reply = client.request(json!({"jsonrpc":"2.0","id":1,"requestId":Uuid::now_v7(),"method":method,"params":params})).await?;
    request_result(method, &reply.value)
}

pub(super) async fn embedded_admin(worker: &memnive::Worker) -> Result<memnive::WorkerConnection> {
    let mut client = worker.connect().await?;
    let hello = client
        .request(
            json!({"jsonrpc":"2.0","id":1,"requestId":Uuid::now_v7(),"method":"system.hello",
        "params":{"protocolVersion":1,"connectionKind":"global-admin","client":{"kind":"cli"}}}),
        )
        .await?;
    if hello.value["result"]["connectionKind"] != "global-admin" {
        return Err(io::Error::other("Worker hello rejected.").into());
    }
    Ok(client)
}

pub(super) async fn install_global_scope(home: &Path) -> Result<()> {
    match memnive::Worker::start_initialized(home, None).await {
        Ok(worker) => {
            let result = async {
                let mut client = embedded_admin(&worker).await?;
                ensure_global(&mut async |method, input| {
                    embedded_request(&mut client, method, input).await
                })
                .await
            }
            .await;
            let shutdown = worker.shutdown().await;
            result?;
            Ok(shutdown?)
        }
        Err(memnive::RuntimeError::Io(error))
            if matches!(
                error.kind(),
                io::ErrorKind::AlreadyExists | io::ErrorKind::WouldBlock
            ) =>
        {
            let mut client = cli_worker::connect_admin(home).await?;
            ensure_global(&mut async |method, input| {
                request_on(&mut client, method, input, None).await
            })
            .await
        }
        Err(error) => Err(error.into()),
    }
}

pub(super) async fn ensure_global(
    worker: &mut impl AsyncFnMut(&'static str, Value) -> Result<Value>,
) -> Result<()> {
    if !list_scopes(worker)
        .await?
        .iter()
        .any(|scope| scope["name"] == "global")
        && let Err(error) = worker("admin.scope.create", json!({"name":"global"})).await
        && !list_scopes(worker)
            .await?
            .iter()
            .any(|scope| scope["name"] == "global")
    {
        return Err(error);
    }
    Ok(())
}

pub(crate) async fn scopes(home: &Path) -> Result<Vec<Value>> {
    list_scopes(&mut async |method, input| request(home, method, input, None).await).await
}

pub(crate) async fn list_scopes(
    worker: &mut impl AsyncFnMut(&'static str, Value) -> Result<Value>,
) -> Result<Vec<Value>> {
    let mut scopes = Vec::new();
    let mut input = json!({});
    loop {
        let page = worker("admin.scope.list", input).await?;
        scopes.extend(
            page["items"]
                .as_array()
                .expect("validated Scope list")
                .iter()
                .cloned(),
        );
        let Some(cursor) = page.get("nextCursor") else {
            return Ok(scopes);
        };
        input = json!({"cursor":cursor});
    }
}

pub(crate) async fn existing_admin(home: &Path) -> Result<Option<WorkerIpcClient>> {
    existing_admin_at(&PlatformPaths::for_home(home)?).await
}

async fn existing_admin_at(paths: &PlatformPaths) -> Result<Option<WorkerIpcClient>> {
    let endpoint = WorkerEndpoint::for_paths(paths);
    let mut client = match WorkerIpcClient::connect(&endpoint).await {
        Ok(c) => c,
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) =>
        {
            return Ok(None);
        }
        Err(e) => return Err(e.into()),
    };
    let reply = tokio::time::timeout(
        Duration::from_secs(5),
        client.request(
            "system.hello",
            json!({"protocolVersion":1,"connectionKind":"global-admin","client":{"kind":"cli"}}),
            &Uuid::now_v7().to_string(),
        ),
    )
    .await
    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "Worker hello timed out."))??;
    if reply.get("error").is_some() || reply["result"]["connectionKind"] != "global-admin" {
        return Err(io::Error::other("Worker hello rejected.").into());
    }
    Ok(Some(client))
}

/// Quiesce the authenticated Worker and hold its ownership throughout runtime changes.
pub(crate) async fn stopped_worker(home: &Path) -> Result<(WorkerLease, bool)> {
    let paths = PlatformPaths::for_home(home)?;
    stopped_worker_at(&paths).await
}

pub(super) async fn stopped_worker_at(paths: &PlatformPaths) -> Result<(WorkerLease, bool)> {
    let was_running = stop_worker_at(paths).await?;
    Ok((acquire_worker_lease(paths).await?, was_running))
}

pub(crate) async fn stop_worker(home: &Path) -> Result<bool> {
    stop_worker_at(&PlatformPaths::for_home(home)?).await
}

async fn stop_worker_at(paths: &PlatformPaths) -> Result<bool> {
    // Stop only an authenticated Worker; never infer a kill target from a lock PID.
    let existing = existing_admin_at(paths).await?;
    let was_running = existing.is_some();
    if let Some(mut client) = existing {
        let status = worker_status_reply(&mut client).await?;
        let (status, _, code) = cli_admin::interpret_reply("admin.worker.status", &status)
            .ok_or_else(|| io::Error::other("Invalid Worker status."))?;
        if code != 0 {
            return Err(io::Error::other("Worker status failed.").into());
        }
        let (pid, process) = worker_process(&status)?;
        let stopped = tokio::time::timeout(
            Duration::from_secs(30),
            client.request("admin.worker.stop", json!({}), &Uuid::now_v7().to_string()),
        )
        .await;
        let ok = stopped
            .as_ref()
            .is_ok_and(|r| r.as_ref().is_ok_and(|r| r["result"]["ok"] == true));
        drop(client);
        if !ok && !process.exited()? {
            // The stopping Worker may already have closed its listener; wait
            // for that process below instead of asking it again.
            if let Some(mut client) = existing_admin_at(paths).await? {
                let status = worker_status_reply(&mut client).await?;
                let (status, _, code) = cli_admin::interpret_reply("admin.worker.status", &status)
                    .ok_or_else(|| io::Error::other("Invalid Worker status."))?;
                if code != 0 || status["processId"] != pid || process.exited()? {
                    return Err(io::Error::other("Worker identity changed.").into());
                }
                let reply = tokio::time::timeout(
                    Duration::from_secs(30),
                    client.request(
                        "admin.worker.stop",
                        json!({"force":true}),
                        &Uuid::now_v7().to_string(),
                    ),
                )
                .await
                .map_err(|_| {
                    io::Error::new(io::ErrorKind::TimedOut, "Worker shutdown timed out.")
                })??;
                if reply["result"]["ok"] != true {
                    return Err(io::Error::other("Worker shutdown failed.").into());
                }
            }
        }
        wait_for_worker_exit(
            &process,
            tokio::time::Instant::now() + Duration::from_secs(30),
        )
        .await?;
    }
    Ok(was_running)
}

pub(crate) async fn worker_status_reply(client: &mut WorkerIpcClient) -> io::Result<Value> {
    tokio::time::timeout(
        Duration::from_secs(5),
        client.request(
            "admin.worker.status",
            json!({}),
            &Uuid::now_v7().to_string(),
        ),
    )
    .await
    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "Worker status timed out."))?
}

pub(crate) fn worker_process(status: &Value) -> io::Result<(u32, host_setup::WorkerExit)> {
    let pid = status["processId"]
        .as_u64()
        .and_then(|pid| u32::try_from(pid).ok())
        .ok_or_else(|| io::Error::other("Worker identity unavailable."))?;
    Ok((pid, host_setup::WorkerExit::capture(pid)?))
}

pub(crate) async fn wait_for_worker_exit(
    process: &host_setup::WorkerExit,
    deadline: tokio::time::Instant,
) -> io::Result<()> {
    while !process.exited()? {
        if tokio::time::Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Worker process did not exit.",
            ));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Ok(())
}

pub(crate) async fn acquire_worker_lease(paths: &PlatformPaths) -> io::Result<WorkerLease> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        match WorkerLease::acquire(paths) {
            Ok(lease) => return Ok(lease),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::AlreadyExists | io::ErrorKind::WouldBlock
                ) && tokio::time::Instant::now() < deadline =>
            {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            Err(e) => return Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn data_home_worker_only_checks_the_home_on_request() {
        let home = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        host_setup::bootstrap(home.path()).unwrap();
        let worker = memnive::Worker::start_initialized(home.path(), None)
            .await
            .unwrap();
        let mut client = embedded_admin(&worker).await.unwrap();
        let mut request =
            async |input| embedded_request(&mut client, "admin.worker.status", input).await;
        let mismatch = request(json!({"expectedHome":other.path()}))
            .await
            .unwrap_err();
        assert_eq!(mismatch.issues[0]["code"], "FAILED_PRECONDITION");
        assert_eq!(request(json!({})).await.unwrap()["state"], "ready");
        assert_eq!(
            request(json!({"expectedHome":home.path()})).await.unwrap()["state"],
            "ready"
        );
        // An unknown property is refused the way 0.2.1 refuses expectedHome.
        let unknown = request(json!({"unknown":true})).await;
        let mut paths = PlatformPaths::for_home(home.path()).unwrap();
        confirmed_home(unknown, &paths).unwrap();
        assert!(confirmed_home(Err(mismatch), &paths).is_err());
        paths.home = other.path().into();
        let unknown = request(json!({"unknown":true})).await;
        assert!(confirmed_home(unknown, &paths).is_err());
        #[cfg(unix)]
        {
            let alias = other.path().join("alias");
            std::os::unix::fs::symlink(home.path(), &alias).unwrap();
            assert_eq!(
                request(json!({"expectedHome":alias})).await.unwrap()["state"],
                "ready"
            );
        }
        worker.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn persona_restore_cli_receives_refusal_preview_and_archive_path() {
        let home = tempfile::tempdir().unwrap();
        host_setup::bootstrap(home.path()).unwrap();
        let worker = memnive::Worker::start_initialized(home.path(), None)
            .await
            .unwrap();
        let mut client = embedded_admin(&worker).await.unwrap();
        let mut request = async |method, input| embedded_request(&mut client, method, input).await;
        let seed = json!({"name":"mira","profile":"Local","beliefs":[]});
        request(
            "admin.persona.create",
            json!({"personaId":"mira","seedJson":seed.to_string(),"dryRun":false}),
        )
        .await
        .unwrap();
        let backup = request(
            "admin.backup.create",
            json!({"kind":"manual","format":"database"}),
        )
        .await
        .unwrap();
        let id = &backup["backupId"];
        let preview = json!({"backupId":id,"dryRun":true});
        let refused = request("admin.backup.restore", preview.clone())
            .await
            .unwrap_err();
        assert!(
            refused.message.contains("--discard-personas"),
            "{refused:?}"
        );
        let plan = request("admin.persona.discard", preview).await.unwrap();
        assert_eq!(plan["discardPersonas"], json!(["mira"]));
        let result = request(
            "admin.persona.discard",
            json!({"backupId":id,"confirmedBackupId":id, "confirmedPersonaIds":plan["discardPersonas"], "expectedConfigRevision":plan["configRevision"]}),
        )
        .await
        .unwrap();
        assert_eq!(result["status"], "restored");
        assert!(
            Path::new(result["archivePath"].as_str().unwrap())
                .join("personas/mira/persona.db")
                .is_file()
        );
        drop(client);
        worker.shutdown().await.unwrap();
    }

    #[test]
    fn long_admin_operations_wait_until_completion() {
        for method in [
            "admin.history.scan",
            "admin.history.import",
            "admin.provider.test",
            "admin.data.import",
            "admin.data.export",
            "admin.data.purge",
            "admin.backup.create",
            "admin.backup.restore",
            "admin.persona.fork",
            "admin.persona.discard",
            "admin.scope.delete",
            "admin.scope.delete.preview",
        ] {
            assert_eq!(request_timeout(method), None, "{method}");
        }
        assert_eq!(
            request_timeout("admin.scope.list"),
            Some(Duration::from_secs(120))
        );
    }
}
