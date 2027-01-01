use super::{
    cli_admin::text,
    cli_args::{Change, RuntimeRelease},
    cli_setup::{self, Error, Result},
    cli_ui,
};
use memnive::platform::WorkerLease;
use memnive::release::{self, Journal, Paths, Receipt, Slot};
use serde_json::{Value, json};
use std::fmt::Write as _;
use std::{ffi::OsStr, io, path::Path, process::Stdio, time::Duration};
use tokio::process::Command;

pub(super) const UPDATE_WILL_REFRESH: &str = "MEMNIVE_UPDATE_WILL_REFRESH";

pub(super) fn runtime_error(e: &io::Error, paths: Option<&Paths>) -> Error {
    let recovery = if paths.is_some_and(|paths| paths.journal.is_file()) {
        "Run memnive update --recover --yes after resolving the reported error."
    } else {
        "Reinstall the runtime using the release installer."
    };
    Error {
        message: e.to_string(),
        status: if matches!(
            e.kind(),
            io::ErrorKind::WouldBlock | io::ErrorKind::AlreadyExists
        ) {
            75
        } else if matches!(
            e.kind(),
            io::ErrorKind::InvalidData | io::ErrorKind::InvalidInput
        ) {
            78
        } else {
            70
        },
        issues: vec![],
        data: Box::new(json!({"recovery": recovery})),
    }
}

pub(super) fn lock_runtime(paths: &Paths) -> Result<WorkerLease> {
    paths
        .lock()
        .map_err(|error| lock_runtime_error(error, |error| runtime_error(&error, Some(paths))))
}

pub(super) fn lock_runtime_error(
    error: io::Error,
    otherwise: impl FnOnce(io::Error) -> Error,
) -> Error {
    if matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::AlreadyExists
    ) {
        Error {
            status: 75,
            ..Error::state(
                "A runtime update, uninstall or remote mode change is in progress. Retry when it finishes.",
            )
        }
    } else {
        otherwise(error)
    }
}

pub(super) enum Runtime {
    Install(RuntimeRelease),
    Rollback(Change),
    Recover(Change),
}

pub(super) async fn run(home: &Path, action: Runtime) -> u8 {
    let (command, mode, intro) = match &action {
        Runtime::Install(args) => ("__install-runtime", args.change.confirm, None),
        Runtime::Rollback(change) => ("update", change.confirm, Some("update --rollback")),
        Runtime::Recover(change) => ("update", change.confirm, Some("update --recover")),
    };
    if let Some(intro) = intro
        && let Err(error) = cli_ui::start(intro, mode)
    {
        return cli_setup::finish(command, mode, Err(error));
    }
    let mut warnings = Vec::new();
    let result = execute(home, &action, &mut warnings).await;
    #[cfg(windows)]
    let mut result = result;
    #[cfg(windows)]
    if let Runtime::Install(args) = &action
        && !args.change.dry_run
        // Tests and alternate homes must leave the real user's PATH alone.
        && !release::explicit_home()
        && let Ok(data) = &mut result
        && data["outcome"] != "cancelled"
        && let Some(command) = data["receipt"]["shim"].as_str()
        && let Some(directory) = Path::new(command).parent()
    {
        match memnive::user_path::add(directory) {
            Ok(()) => data["onUserPath"] = json!(true),
            Err(error) => warnings.push(json!({"severity":"warning","code":"PATH_UPDATE_FAILED","category":"FAILED_PRECONDITION",
                "message": format!("Could not update the user PATH: {error}")})),
        }
    }
    if !mode.json
        && matches!(action, Runtime::Install(_))
        && let Ok(data) = &result
        && let Some(summary) = installation_summary(
            data,
            &std::env::var_os("PATH").unwrap_or_default(),
            release::explicit_home().then_some(home),
        )
    {
        print!("{summary}");
        for warning in &warnings {
            if let Some(message) = warning["message"].as_str() {
                eprintln!("Warning: {}", text(message));
            }
        }
        return if data["outcome"] == "cancelled" {
            130
        } else {
            0
        };
    }
    cli_setup::finish_with_warnings(command, mode, result, warnings)
}
fn quote(value: &str) -> String {
    super::cli_ui::shell_quote(&text(value))
}
fn installation_summary(
    data: &Value,
    search_path: &OsStr,
    explicit_home: Option<&Path>,
) -> Option<String> {
    let outcome = data["outcome"].as_str()?;
    if outcome == "cancelled" {
        return Some("Installation cancelled.\n".into());
    }
    let command = Path::new(
        data["command"]
            .as_str()
            .or(data["receipt"]["shim"].as_str())?,
    );
    let version = data["version"]
        .as_str()
        .or(data["receipt"]["current"]["version"].as_str())?;
    let memory = Path::new(data["preservedData"].as_str()?);
    let mut summary = format!(
        "Memnive {}: {}\nCommand: {}\nMemory directory: {}\n",
        text(version),
        text(outcome),
        text(&command.to_string_lossy()),
        text(&memory.to_string_lossy())
    );
    if outcome == "planned" {
        summary
            .push_str("Dry-run: run the installer again with --yes (PowerShell: -Yes) to apply.\n");
        return Some(summary);
    }
    let bin = command.parent()?;
    let directories: Vec<_> = std::env::split_paths(search_path).collect();
    if !directories
        .iter()
        .any(|d| d == bin || d.canonicalize().ok() == bin.canonicalize().ok())
    {
        if data["onUserPath"] == true {
            writeln!(
                summary,
                "\n{} is on your user PATH, but this terminal hasn't picked it up yet. Open a new terminal or run:\n  $env:Path = {} + $env:Path",
                text(&bin.to_string_lossy()),
                quote(&format!("{};", bin.display()))
            )
            .expect("writing into a String cannot fail");
        } else {
            writeln!(
                summary,
                "\n{} is not on this terminal's PATH. Add it:",
                text(&bin.to_string_lossy())
            )
            .expect("writing into a String cannot fail");
            #[cfg(unix)]
            writeln!(
                summary,
                "  export PATH={}:\"$PATH\"\n  Save this line in your shell profile for new terminals.",
                quote(&bin.to_string_lossy())
            )
            .expect("writing into a String cannot fail");
            #[cfg(windows)]
            writeln!(summary, "  [Environment]::SetEnvironmentVariable('Path', {} + ';' + [Environment]::GetEnvironmentVariable('Path', 'User'), 'User')\n  Open a new terminal after changing PATH.", quote(&bin.to_string_lossy())).expect("writing into a String cannot fail");
        }
    }
    #[cfg(unix)]
    let names = ["memnive"];
    #[cfg(windows)]
    let names = [
        "memnive.exe",
        "memnive.cmd",
        "memnive.bat",
        "memnive.com",
        "memnive.ps1",
    ];
    let winner = directories
        .iter()
        .flat_map(|d| names.iter().map(move |name| d.join(name)))
        .find(|p| {
            let Ok(meta) = p.metadata() else {
                return false;
            };
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if meta.permissions().mode() & 0o111 == 0 {
                    return false;
                }
            }
            meta.is_file()
        });
    let shadowed = winner.as_ref().is_some_and(|winner| {
        winner != command && winner.canonicalize().ok() != command.canonicalize().ok()
    });
    if let Some(winner) = winner.filter(|_| shadowed) {
        writeln!(summary, "\nAnother memnive runs first on PATH: {}\nPut {} first on PATH to use this installation.", text(&winner.to_string_lossy()), text(&bin.to_string_lossy())).expect("writing into a String cannot fail");
    }
    if std::env::var_os(UPDATE_WILL_REFRESH).is_none_or(|value| value != "1") {
        let next = install_command(command, explicit_home, shadowed);
        writeln!(summary, "\nNext: {next}").expect("writing into a String cannot fail");
    }
    Some(summary)
}

pub(super) fn install_command(
    command: &Path,
    explicit_home: Option<&Path>,
    shadowed: bool,
) -> String {
    // The bare name works once PATH finds this installation, as the lines above
    // ask. An alternate home is not put on PATH, so name it in full.
    let next = if explicit_home.is_some() || shadowed {
        #[cfg(windows)]
        let prefix = "& ";
        #[cfg(unix)]
        let prefix = "";
        format!("{prefix}{}", quote(&command.to_string_lossy()))
    } else {
        "memnive".into()
    };
    let home = if let Some(home) = explicit_home {
        format!(" --home {}", quote(&home.to_string_lossy()))
    } else {
        String::new()
    };
    format!("{next} install{home}")
}
async fn start(paths: &Paths, slot: &Slot) -> io::Result<()> {
    let mut command = Command::new(paths.verified_executable(slot)?);
    command.args(["worker", "start", "--yes", "--json"]);
    command.arg("--home").arg(&paths.home);
    let output = tokio::time::timeout(
        Duration::from_secs(60),
        command
            .env("HOME", &paths.home)
            .env("USERPROFILE", &paths.home)
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "Worker startup timed out."))??;
    let value: Value = serde_json::from_slice(&output.stdout)
        .map_err(|_| io::Error::other("Updated Worker returned an invalid startup result."))?;
    if !output.status.success() || value["outcome"] == "error" {
        return Err(io::Error::other("Updated Worker failed to start."));
    }
    Ok(())
}
fn prepare_recovery(paths: &Paths, reviewed: &Journal) -> Result<WorkerLease> {
    let lock = lock_runtime(paths)?;
    let runtime_error = |error| runtime_error(&error, Some(paths));
    let pending = paths.pending().map_err(runtime_error)?;
    if serde_json::to_value(pending).map_err(io::Error::other)?
        != serde_json::to_value(reviewed).map_err(io::Error::other)?
    {
        return Err(Error::state(
            "Recovery state changed. Run memnive update --recover again to review and confirm.",
        ));
    }
    paths.verify_restore(reviewed).map_err(runtime_error)?;
    if let Some(before) = &reviewed.before
        && release::compare_versions(&before.current.version, &reviewed.after.current.version)
            .is_lt()
    {
        super::cli_update::require_standalone(&paths.home, Some(&before.current.version))?;
        memnive::WorkerSettings::invalidate_database_id(
            &memnive::platform::PlatformPaths::for_home(&paths.home)?,
        )?;
    }
    Ok(lock)
}

async fn restore(paths: &Paths, journal: &Journal, was_running: bool) -> Result<()> {
    let runtime_error = |error| runtime_error(&error, Some(paths));
    let previous = journal.restore_slot();
    let (mut lease, _) = cli_setup::stopped_worker(&paths.home).await?;
    let restored = paths.restore(journal);
    lease.release().map_err(runtime_error)?;
    restored.map_err(runtime_error)?;
    if was_running && let Some(slot) = previous {
        start(paths, slot).await.map_err(runtime_error)?;
    }
    paths.finish().map_err(runtime_error)?;
    Ok(())
}

fn with_cleanup_error(
    error: io::Error,
    cleanup: std::result::Result<(), (&str, io::Error)>,
) -> io::Error {
    match cleanup {
        Ok(()) => error,
        Err((step, cause)) => {
            io::Error::new(error.kind(), format!("{error}. Failed to {step}: {cause}"))
        }
    }
}

async fn restart_after_publish(
    journal: &Journal,
    was_running: bool,
    start_worker: impl AsyncFnOnce(&Slot) -> io::Result<()>,
    restore_runtime: impl AsyncFnOnce(bool) -> Result<()>,
) -> Result<()> {
    if was_running && let Err(error) = start_worker(&journal.after.current).await {
        restore_runtime(was_running).await?;
        return Err(runtime_error(&error, None));
    }
    Ok(())
}
pub(super) fn require_recovered(paths: &Paths) -> Result<()> {
    let runtime_error = |error| runtime_error(&error, Some(paths));
    if paths.pending().map_err(runtime_error)?.is_some() {
        return Err(Error::state(
            "Runtime update is incomplete; run memnive update --recover --yes first.",
        ));
    }
    Ok(())
}

fn install_repository<'a>(
    recorded: Option<&'a str>,
    requested: Option<&'a str>,
) -> Result<&'a str> {
    if let Some(repository) = requested {
        if !release::valid_repository(repository) {
            return Err(Error::usage("Invalid --repository; use owner/name."));
        }
        if recorded.is_some_and(|recorded| recorded != repository) {
            return Err(Error::usage(
                "--repository does not match the repository in the runtime receipt.",
            ));
        }
    }
    recorded.or(requested).ok_or_else(|| {
        Error::usage("--repository <owner/name> is required for the initial runtime installation.")
    })
}

fn update_shortcut(
    paths: &Paths,
    env: &std::collections::BTreeMap<String, String>,
    release_id: &str,
    warnings: &mut Vec<Value>,
) {
    let result = paths.executable(release_id).and_then(|executable| {
        memnive::shortcut::Shortcut::new(&paths.home, env)?
            .retarget(&executable.with_file_name(release::desktop_executable()))
    });
    if let Err(error) = result {
        warnings.push(json!({"severity":"warning","code":"SHORTCUT_UPDATE_FAILED","category":"FAILED_PRECONDITION",
            "message": format!("Could not update the Dashboard shortcut: {error}")}));
    }
}

async fn execute(home: &Path, command: &Runtime, warnings: &mut Vec<Value>) -> Result<Value> {
    let env = release::installer_environment()?;
    let paths = Paths::new(home, &env).map_err(|error| runtime_error(&error, None))?;
    let runtime_error = |error| runtime_error(&error, Some(&paths));
    let memory = memnive::platform::PlatformPaths::for_home(home)?.root;
    let (action, release, change) = match command {
        Runtime::Install(args) => ("install", Some(args), &args.change),
        Runtime::Rollback(change) => ("rollback", None, change),
        Runtime::Recover(change) => ("recover", None, change),
    };
    if action == "recover" {
        let Some(journal) = paths.pending().map_err(runtime_error)? else {
            return Ok(json!({"outcome":"unchanged","recoveryRequired":false}));
        };
        if change.dry_run {
            return Ok(
                json!({"outcome":"planned","restore":journal.before,"preservedData":memory}),
            );
        }
        if !cli_setup::confirm(
            change.confirm,
            "Recover the interrupted runtime update by restoring its previous version?",
            false,
        )? {
            return Ok(json!({"outcome":"cancelled"}));
        }
        let _lock = prepare_recovery(&paths, &journal)?;
        restore(&paths, &journal, journal.was_running).await?;
        let receipt = paths.load().map_err(runtime_error)?;
        if let Some(active) = &receipt {
            update_shortcut(&paths, &env, &active.current.release_id, warnings);
        }
        return Ok(json!({"outcome":"recovered","receipt":receipt}));
    }
    require_recovered(&paths)?;
    let before = paths.load().map_err(runtime_error)?;
    if matches!(command, Runtime::Rollback(_)) {
        let previous = before
            .as_ref()
            .and_then(|receipt| receipt.previous.as_ref());
        super::cli_update::require_standalone(home, previous.map(|slot| slot.version.as_str()))?;
    }
    let install = release
        .map(|args| {
            if args
                .local_checkout
                .as_ref()
                .is_some_and(|path| !path.is_absolute() || path.to_str().is_none())
            {
                return Err(Error::usage(
                    "--local-checkout requires an absolute UTF-8 path.",
                ));
            }
            install_repository(
                before.as_ref().map(|receipt| receipt.repository.as_str()),
                args.repository.as_deref(),
            )
            .map(|repository| (args.release.as_path(), repository))
        })
        .transpose()?;
    // Keep a live connection while checking/staging the release so an idle Worker
    // cannot exit before we capture whether it must be restarted.
    let mut worker_connection = cli_setup::existing_admin(&paths.home).await?;
    let reviewed_command = paths.snapshot().map_err(runtime_error)?;
    let mut prior = paths.assert_command(&before).map_err(runtime_error)?;
    if worker_connection.is_some() && prior.is_none() {
        return Err(Error::state(
            "Stop the Worker before installing a runtime without an owned previous command.",
        ));
    }
    let damaged = if let Some(slot) = &prior
        && let Err(error) = paths.verify_slot(slot)
    {
        if install.is_none() {
            return Err(runtime_error(error));
        }
        prior = None;
        true
    } else {
        false
    };
    let (planned, repository) = if let Some((directory, repository)) = install {
        let verified = release::verify(directory).map_err(runtime_error)?;
        let slot = Slot {
            release_id: verified.id.clone(),
            version: verified.manifest.version,
            command: paths.command(&verified.id).map_err(runtime_error)?,
        };
        (slot, repository)
    } else {
        let unavailable = || Error::state("No previous runtime is available.");
        let receipt = before.as_ref().ok_or_else(unavailable)?;
        let slot = receipt.previous.clone().ok_or_else(unavailable)?;
        paths.verify_slot(&slot).map_err(runtime_error)?;
        (slot, receipt.repository.as_str())
    };
    let same_slot = before
        .as_ref()
        .filter(|r| r.current.release_id == planned.release_id);
    let unchanged = same_slot.filter(|_| !damaged);
    if damaged && same_slot.is_none() && !change.confirm.json {
        eprintln!("The installed runtime is damaged and cannot be used for rollback.");
    }
    let unchanged_result =
        |receipt: &Receipt| json!({"outcome":"unchanged","receipt":receipt,"preservedData":memory});
    if change.dry_run {
        if let Some(receipt) = unchanged {
            return Ok(unchanged_result(receipt));
        }
        return Ok(
            json!({"outcome":"planned","operation":action,"version":planned.version,"command":paths.shim,"preservedData":memory}),
        );
    }
    if unchanged.is_none()
        && !cli_setup::confirm(
            change.confirm,
            "Stop the Worker and activate this verified runtime, preserving settings and data?",
            false,
        )?
    {
        return Ok(json!({"outcome":"cancelled"}));
    }
    let _lock = lock_runtime(&paths)?;
    let memory = memnive::platform::PlatformPaths::for_home(home)?.root;
    if install.is_some() {
        paths.check_data_root(&memory).map_err(runtime_error)?;
    }
    if paths
        .load()
        .map_err(runtime_error)?
        .map(|r| serde_json::to_value(r).unwrap())
        != before.as_ref().map(|r| serde_json::to_value(r).unwrap())
    {
        return Err(Error::state(
            "Runtime receipt changed during review; retry the command.",
        ));
    }
    let command_before = paths.snapshot().map_err(runtime_error)?;
    if command_before != reviewed_command {
        return Err(Error::state(
            "Installed command changed during review; retry the command.",
        ));
    }
    let mut record_source = |receipt: &Receipt| {
        if let Some(args) = release
            && let Err(error) =
                paths.record_checkout(&receipt.current, args.local_checkout.as_deref())
        {
            warnings.push(json!({"severity":"warning","code":"LOCAL_INSTALL_RECORD_FAILED","category":"FAILED_PRECONDITION",
                "message":format!("Could not save the installation source ({error}). Specify the checkout with memnive update --local <DIR>.")}));
        }
    };
    if let Some(receipt) = unchanged {
        record_source(receipt);
        paths.clean_install(receipt);
        return Ok(unchanged_result(receipt));
    }
    // An in-place repair must release the running Worker's executable on Windows.
    let repair_lease = if let Some(receipt) = same_slot {
        let connected = worker_connection.take().is_some();
        let (lease, was_running) = cli_setup::stopped_worker(&paths.home).await?;
        Some((lease, was_running || connected, receipt))
    } else {
        None
    };
    let current = if let Some((directory, _)) = install {
        paths
            .stage_reviewed(directory, &planned.release_id)
            .await
            .map_err(runtime_error)?
            .ok_or_else(|| Error::state("The release changed after confirmation. Run the command again to review the new release."))?
    } else {
        paths.probe_slot(&planned).await.map_err(runtime_error)?;
        planned
    };
    if let Some((mut lease, was_running, receipt)) = repair_lease {
        lease.release().map_err(runtime_error)?;
        if was_running {
            start(&paths, &current).await.map_err(runtime_error)?;
        }
        record_source(receipt);
        paths.clean_install(receipt);
        return Ok(
            json!({"outcome":"applied","receipt":receipt,"workerRestarted":was_running,"preservedData":memory}),
        );
    }
    let after = Receipt {
        schema_version: 2,
        target: release::target(),
        repository: repository.to_owned(),
        runtime: paths.versions.clone(),
        shim: paths.shim.clone(),
        current,
        previous: prior,
    };
    let journal = Journal {
        schema_version: 2,
        before,
        command_before,
        after,
        was_running: worker_connection.is_some(),
    };
    let requires_standalone = matches!(command, Runtime::Rollback(_))
        || journal.before.as_ref().is_some_and(|old| {
            release::compare_versions(&journal.after.current.version, &old.current.version).is_lt()
        });
    if requires_standalone {
        super::cli_update::require_standalone(home, Some(&journal.after.current.version))?;
    }
    // Persist before shutdown: interruption immediately after stop must also
    // retain the old Worker state, even when no command has been published.
    paths.begin(&journal).map_err(runtime_error)?;
    drop(worker_connection);
    let (mut lease, was_running) = cli_setup::stopped_worker(&paths.home).await?;
    let was_running = was_running || journal.was_running;
    // A command run with --home can use another installer lock for the same Worker home.
    let ready = if requires_standalone {
        super::cli_update::require_standalone(home, Some(&journal.after.current.version))
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e.message))
            .and_then(|()| {
                memnive::WorkerSettings::invalidate_database_id(
                    &memnive::platform::PlatformPaths::for_home(home)?,
                )
            })
    } else {
        Ok(())
    };
    if let Err(publish_error) = ready.and_then(|()| paths.publish(&journal, &mut |_| Ok(()))) {
        let restore = paths.pending().and_then(|pending| {
            if pending.is_some() {
                paths.restore(&journal)
            } else {
                Ok(())
            }
        });
        let released = lease.release();
        let can_restart = restore.is_ok() && released.is_ok();
        let error = with_cleanup_error(
            publish_error,
            restore.map_err(|e| ("restore previous runtime", e)),
        );
        let error = with_cleanup_error(error, released.map_err(|e| ("release Worker lease", e)));
        if !can_restart {
            return Err(runtime_error(error));
        }
        let cleanup = async {
            if was_running && let Some(slot) = journal.restore_slot() {
                start(&paths, slot)
                    .await
                    .map_err(|e| ("restart previous Worker", e))?;
            }
            if paths.pending().map_err(|e| ("read journal", e))?.is_some() {
                paths.finish().map_err(|e| ("remove journal", e))?;
            }
            Ok(())
        }
        .await;
        return Err(runtime_error(with_cleanup_error(error, cleanup)));
    }
    lease.release().map_err(runtime_error)?;
    restart_after_publish(
        &journal,
        was_running,
        async |slot| start(&paths, slot).await,
        async |restart| {
            paths.verify_restore(&journal).map_err(runtime_error)?;
            restore(&paths, &journal, restart).await
        },
    )
    .await?;
    paths.finish().map_err(runtime_error)?;
    record_source(&journal.after);
    update_shortcut(&paths, &env, &journal.after.current.release_id, warnings);
    if action == "install" {
        paths.clean_install(&journal.after);
    }
    Ok(
        json!({"outcome":"applied","receipt":journal.after,"workerRestarted":was_running,"preservedData":memory}),
    )
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn receipt(paths: &Paths, id: &str, version: &str) -> Receipt {
        Receipt {
            schema_version: 2,
            target: release::target(),
            repository: "synthetic/memnive".into(),
            runtime: paths.versions.clone(),
            shim: paths.shim.clone(),
            current: Slot {
                release_id: id.into(),
                version: version.into(),
                command: paths.command(id).unwrap(),
            },
            previous: None,
        }
    }

    #[test]
    fn recovery_rejects_a_replaced_journal_and_preserves_database_id_on_validation_failure() {
        use std::fs;
        let home = tempfile::tempdir().unwrap();
        let paths = Paths::new(home.path(), &Default::default()).unwrap();
        memnive::host_setup::bootstrap(home.path()).unwrap();
        let id = home.path().join(".memnive/worker-database-id.v1.json");
        let old = serde_json::to_vec(&uuid::Uuid::new_v4()).unwrap();
        fs::write(&id, &old).unwrap();
        #[cfg(windows)]
        crate::test_private::protect(&id);
        let lock = paths.lock().unwrap();
        let before = receipt(&paths, &"1".repeat(64), "0.2.5");
        let dir = paths.versions.join(&before.current.release_id);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(release::MANIFEST), "corrupt").unwrap();
        let mut journal = Journal {
            schema_version: 2,
            command_before: Some(before.current.command.clone()),
            before: Some(before),
            after: receipt(&paths, &"2".repeat(64), "0.2.6"),
            was_running: false,
        };
        fs::create_dir_all(paths.shim.parent().unwrap()).unwrap();
        let release::CommandFile::File(command) = &journal.after.current.command;
        fs::write(&paths.shim, command).unwrap();
        paths.begin(&journal).unwrap();
        let reviewed = paths.pending().unwrap().unwrap();
        paths.finish().unwrap();
        journal.was_running = true;
        paths.begin(&journal).unwrap();
        drop(lock);
        let check = |reviewed: &Journal, expected: &str| {
            let error = prepare_recovery(&paths, reviewed).err().unwrap();
            assert!(error.message.contains(expected), "{}", error.message);
            assert_eq!(fs::read(&id).unwrap(), old);
            assert!(paths.journal.exists());
        };
        check(&reviewed, "Recovery state changed");
        check(&journal, "manifest is invalid");
        fs::write(&paths.shim, "other").unwrap();
        check(&journal, "Command ownership changed");
    }

    #[test]
    fn runtime_switch_retargets_existing_dashboard_shortcut() {
        let home = tempfile::tempdir().unwrap();
        let env = std::collections::BTreeMap::new();
        let paths = Paths::new(home.path(), &env).unwrap();
        let id = "2".repeat(64);
        let current = paths
            .executable(&id)
            .unwrap()
            .with_file_name(release::desktop_executable());
        std::fs::create_dir_all(current.parent().unwrap()).unwrap();
        let previous = home.path().join(release::desktop_executable());
        std::fs::write(&previous, b"previous").unwrap();
        let shortcut = memnive::shortcut::Shortcut::new(home.path(), &env).unwrap();
        let mut warnings = Vec::new();
        update_shortcut(&paths, &env, &id, &mut warnings);
        assert!(warnings.is_empty());
        assert_eq!(
            shortcut.install(&previous).unwrap(),
            memnive::shortcut::Action::Create
        );
        update_shortcut(&paths, &env, &id, &mut warnings);
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0]["code"], "SHORTCUT_UPDATE_FAILED");
        assert_eq!(
            shortcut.plan(&previous).unwrap(),
            memnive::shortcut::Action::Retain
        );
        std::fs::write(&current, b"current").unwrap();
        warnings.clear();
        update_shortcut(&paths, &env, &id, &mut warnings);
        assert!(warnings.is_empty());
        assert_eq!(
            shortcut.plan(&current).unwrap(),
            memnive::shortcut::Action::Retain
        );
    }

    #[test]
    fn cleanup_errors_preserve_publish_cause_and_exit_status() {
        let error = with_cleanup_error(
            io::Error::new(io::ErrorKind::InvalidData, "publish failed"),
            Err((
                "restore previous runtime",
                io::Error::other("cleanup failed"),
            )),
        );
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        let report = runtime_error(&error, None);
        assert_eq!(report.status, 78);
        assert!(report.message.contains("publish failed"));
        assert!(report.message.contains("cleanup failed"));
    }

    #[test]
    fn runtime_install_repository_is_required_and_pinned() {
        for valid in ["owner/repo", "Owner_1/Some.Name-2"] {
            assert_eq!(install_repository(None, Some(valid)).unwrap(), valid);
            assert_eq!(install_repository(Some(valid), None).unwrap(), valid);
            assert_eq!(install_repository(Some(valid), Some(valid)).unwrap(), valid);
        }
        for invalid in [
            "",
            "owner",
            "owner/",
            "/repo",
            "https://github.com/owner/repo",
            "owner/repo/extra",
            "owner/repo?x",
            "owner/repo\n",
            "所有/repo",
        ] {
            assert_eq!(
                install_repository(None, Some(invalid)).unwrap_err().status,
                64,
                "{invalid:?}"
            );
        }
        assert_eq!(install_repository(None, None).unwrap_err().status, 64);
        assert_eq!(
            install_repository(Some("owner/repo"), Some("other/repo"))
                .unwrap_err()
                .status,
            64
        );
    }

    #[test]
    fn installation_summary_checks_path_without_running_other_commands() {
        let home = tempfile::tempdir().unwrap();
        let bin = home.path().join("bin");
        let other = home.path().join("other");
        std::fs::create_dir(&bin).unwrap();
        std::fs::create_dir(&other).unwrap();
        let name = if cfg!(windows) {
            "memnive.cmd"
        } else {
            "memnive"
        };
        let command = bin.join(name);
        for path in [&command, &other.join(name)] {
            std::fs::write(path, "synthetic executable; never run").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
            }
        }
        let mut data = json!({"outcome":"applied","receipt":{"shim":command,"current":{"version":"0.1.0"}},"preservedData":other.join(".memnive")});
        let summary = |data: &Value, path: &OsStr| installation_summary(data, path, None).unwrap();
        let full = cli_ui::shell_quote(&command.to_string_lossy());
        let missing = summary(&data, OsStr::new(""));
        assert!(missing.contains("not on this terminal's PATH"));
        assert!(missing.contains("Next: memnive install\n"));
        let alternate = installation_summary(&data, OsStr::new(""), Some(home.path())).unwrap();
        assert!(alternate.contains(&format!(
            "{full} install --home {}",
            quote(&home.path().to_string_lossy())
        )));
        data["onUserPath"] = json!(true);
        let added = summary(&data, OsStr::new(""));
        assert!(added.contains("Open a new terminal or run:"));
        assert!(added.contains(&format!("$env:Path = '{};' + $env:Path", bin.display())));
        assert!(added.contains("Next: memnive install\n"));
        let shadowed = summary(&data, &std::env::join_paths([&other, &bin]).unwrap());
        assert!(shadowed.contains("Another memnive runs first"));
        assert!(shadowed.contains(&format!("{full} install\n")));
        let correct = summary(&data, bin.as_os_str());
        assert!(!correct.contains("not on this terminal's PATH"));
        assert!(!correct.contains("Another memnive"));
        assert!(correct.contains("Next: memnive install\n"));
        data["outcome"] = json!("planned");
        let planned = summary(&data, OsStr::new(""));
        assert!(planned.contains("Dry-run:"));
        assert!(!planned.contains("Next:"));
        assert!(!planned.contains("not on this terminal's PATH"));
        data["preservedData"] = json!("unsafe\n\u{001b}[31m/.memnive");
        let escaped = summary(&data, OsStr::new(""));
        assert!(escaped.contains("unsafe\\n\\u001b[31m/.memnive"));
        assert!(!escaped.contains('\u{001b}'));
    }
}
