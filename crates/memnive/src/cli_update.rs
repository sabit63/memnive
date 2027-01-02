use super::{
    cli_admin,
    cli_args::{Change, Update},
    cli_release::{self, Runtime, require_recovered, runtime_error},
    cli_setup::{self, Error, Result},
};
use memnive::{
    encoding::sha256_hex,
    release::{
        self, Paths, Receipt, ReleaseSource, compare_versions, normalize_version, update_check,
    },
};
use serde_json::{Value, json};
use std::{
    cmp::Ordering,
    env,
    fmt::Write as _,
    fs, io,
    path::Path,
    process::{ExitStatus, Stdio},
};
use tokio::process::{Child, Command};
use uuid::Uuid;

const INSTALLER: &str = if cfg!(windows) {
    "install.ps1"
} else {
    "install.sh"
};
const CHECKSUMS: &str = "SHA256SUMS";

fn require_target_support(paths: &memnive::platform::PlatformPaths, target: &str) -> Result<()> {
    if paths.separate_data() && compare_versions(target, "0.2.1").is_le() {
        return Err(Error::state(
            "Update blocked because Memnive 0.2.1 and earlier ignore --data-home and would use the wrong data directory.",
        ));
    }
    if compare_versions(target, "0.2.4").is_le()
        && memnive::host_setup::has_work_boundary_setting(paths)?
    {
        return Err(Error::state(
            "Memnive 0.2.4 and earlier cannot read personaWorkBoundary in config.json. Run memnive persona work-boundary off <ID> for each affected persona before updating or rolling back. If the key remains, stop the Worker, back up config.json and remove the key. Backup bundles created with the work boundary enabled cannot be restored on those versions.",
        ));
    }
    if compare_versions(target, "0.2.4").is_le()
        && memnive::host_setup::has_learning_direction_data(paths)?
    {
        return Err(Error::state(
            "Memnive 0.2.4 and earlier cannot read instanceId in persona creation receipts or learning_direction in seeds. Clearing the active direction leaves these fields in place. Keep Memnive 0.2.5 or later, or restore a compatible backup before rolling back. Backup bundles containing these fields cannot be restored on older versions.",
        ));
    }
    Ok(())
}

pub(super) fn require_standalone(home: &Path, target: Option<&str>) -> Result<()> {
    let paths = memnive::platform::PlatformPaths::for_home(home)?;
    if let Some(version) = target {
        require_target_support(&paths, version)?;
    }
    let _remote_lock = if paths.root.join("remote.lock").try_exists()? {
        Some(
            memnive::WorkerSettings::lock_remote(&paths)
                .map_err(|e| cli_release::lock_runtime_error(e, Error::from))?,
        )
    } else {
        None
    };
    memnive::capture::Store::recover_switch(&paths)?;
    if let Some(settings) = memnive::WorkerSettings::read(&paths)? {
        if settings.is_server() {
            return Err(Error::state(
                "Before downgrading, run memnive remote serve --off.",
            ));
        }
        if settings.is_client() {
            return Err(Error::state(
                "Before downgrading, run memnive remote offline or memnive remote leave.",
            ));
        }
    }
    if target.is_some_and(|version| compare_versions(version, "0.2.0").is_lt())
        && let Some(remedy) = memnive::host_setup::downgrade_blocker(&paths)?
    {
        return Err(Error::state(format!(
            "Downgrade blocked because v0.1.1 cannot read these settings. {remedy}"
        )));
    }
    Ok(())
}

pub(super) async fn run(home: &Path, args: Update) -> u8 {
    if args.rollback {
        return cli_release::run(home, Runtime::Rollback(args.change)).await;
    }
    if args.recover {
        return cli_release::run(home, Runtime::Recover(args.change)).await;
    }
    let mode = args.change.confirm;
    let report = match execute(home, &args).await {
        Ok(report) => report,
        Err(error) => return cli_setup::finish("update", mode, Err(error)),
    };
    if mode.json {
        cli_admin::output(
            "update",
            &Uuid::now_v7().to_string(),
            &report.data,
            &report.issues,
            true,
            if report.status == 0 { "ok" } else { "error" },
        );
    } else {
        if args.check || report.data["outcome"] == "unchanged" && !report.ran_installer {
            println!(
                "Memnive update: {}\nInstalled version: {}\nRequested version: {}\nUpdate available: {}",
                report.data["outcome"].as_str().unwrap_or_default(),
                report.data["currentVersion"].as_str().unwrap_or_default(),
                report.data["targetVersion"].as_str().unwrap_or_default(),
                report.data["updateAvailable"]
            );
        }
        for issue in &report.issues {
            if let Some(message) = issue["message"].as_str() {
                eprintln!("memnive update: {}", cli_admin::text(message));
            }
        }
    }
    report.status
}

struct Report {
    data: Value,
    issues: Vec<Value>,
    status: u8,
    ran_installer: bool,
    install_command: String,
}

fn refresh_requested(change: Change) -> bool {
    !change.dry_run && env::var_os("MEMNIVE_NO_INSTALL_REFRESH").is_none_or(|value| value != "1")
}

async fn execute(home: &Path, args: &Update) -> Result<Report> {
    let paths = Paths::new(home, &release::installer_environment()?)
        .map_err(|e| runtime_error(&e, None))?;
    let runtime_error = |error| runtime_error(&error, Some(&paths));
    require_recovered(&paths)?;
    let before = paths
        .load()
        .map_err(runtime_error)?
        .ok_or_else(|| {
            Error::state("This command was not installed by a release installer. Reinstall from your checkout with install.sh --local (Windows: install.ps1 -Local).")
        })?;
    let current = &before.current;
    if !release::valid_version(&current.version) {
        return Err(integrity_error("The installed release version is invalid."));
    }
    let mut report = Report {
        data: json!({
            "outcome": "checked",
            "currentVersion": current.version,
            "targetVersion": null,
            "updateAvailable": true,
            "installedVersion": null,
            "installer": null,
            "refresh": null,
        }),
        issues: vec![],
        status: 0,
        ran_installer: false,
        install_command: cli_release::install_command(
            &paths.shim,
            release::explicit_home().then_some(home),
            false,
        ),
    };
    if let Some(directory) = &args.local {
        let checkout = match directory {
            Some(path) => std::path::absolute(path)?,
            None => paths
                .local_checkout(current)
                .map_err(runtime_error)?
                .ok_or_else(|| {
                    Error::state(
                        "No checkout recorded for this runtime. Run memnive update --local <DIR>.",
                    )
                })?,
        };
        if ![INSTALLER, "package.json", "crates/memnive/Cargo.toml"]
            .iter()
            .all(|name| checkout.join(name).is_file())
        {
            return Err(Error::state(format!(
                "No Memnive checkout at {}. Run memnive update --local <DIR>.",
                checkout.display()
            )));
        }
        return apply_installer(&paths, &before, args.change, &checkout, None, report).await;
    }

    let source = ReleaseSource::new(&before.repository).map_err(Error::state)?;
    let version = if let Some(version) = &args.version {
        normalize_version(version)
            .ok_or_else(|| Error::usage("Invalid release version; use X.Y.Z or vX.Y.Z."))?
            .to_owned()
    } else {
        update_check::latest(home, &source).await.ok_or_else(|| {
            Error::from(io::Error::other(
                format!("Could not resolve the latest public release for {}. Check your network connection and retry. Specify a version with memnive update <version> to skip the latest-version lookup.", before.repository),
            ))
        })?
    };
    let order = compare_versions(&version, &current.version);
    let unchanged = order == Ordering::Equal
        && paths
            .local_checkout(current)
            .map_err(runtime_error)?
            .is_none();
    report.data["targetVersion"] = json!(version);
    report.data["updateAvailable"] = json!(!unchanged && order != Ordering::Less);
    if unchanged {
        report.data["outcome"] = json!("unchanged");
    }
    if args.check {
        return Ok(report);
    }
    if unchanged {
        if refresh_requested(args.change) {
            refresh(&paths, current, args.change.confirm.json, &mut report).await;
        }
        return Ok(report);
    }
    if order == Ordering::Less {
        require_standalone(home, Some(&version))?;
    } else {
        // A local build can carry the same version as a release without this support.
        require_target_support(&memnive::platform::PlatformPaths::for_home(home)?, &version)?;
    }
    if automatic_downgrade(order, args.version.as_deref()) {
        return Err(integrity_error(&format!(
            "The latest release ({version}) is older than the installed release ({}). Specify a version with memnive update <version> to downgrade.",
            current.version
        )));
    }

    let stage = download_installer(&source, &version).await?;
    apply_installer(
        &paths,
        &before,
        args.change,
        stage.path(),
        Some((&source, &version)),
        report,
    )
    .await
}

async fn apply_installer(
    paths: &Paths,
    before: &Receipt,
    change: Change,
    directory: &Path,
    release: Option<(&ReleaseSource<'_>, &str)>,
    mut report: Report,
) -> Result<Report> {
    let current = &before.current;
    let json_mode = change.confirm.json;
    let target = release.map(|(_, version)| version);
    let Some((status, installer, requested_version)) =
        run_installer(paths, before, change, directory, release, &mut report).await?
    else {
        return Ok(report);
    };
    let outcome = installer["data"]["outcome"].as_str();
    if !status.success() {
        report.status = status
            .code()
            .and_then(|code| u8::try_from(code).ok())
            .unwrap_or(70);
        report.data["outcome"] = json!("error");
        if json_mode {
            let child = child_issues(&installer);
            if child.is_empty() {
                report.issues.push(json!({"severity":"error","code":"INSTALLER_FAILED","category":"FAILED_PRECONDITION","message":format!("The release installer failed ({status}).")}));
            }
            report.issues.extend(child);
        }
    } else {
        report.issues.extend(child_issues(&installer));
        if json_mode
            && !matches!(
                outcome,
                Some("applied" | "planned" | "unchanged" | "cancelled")
            )
        {
            report.data["installer"] = installer;
            report.installer_error("The release installer returned an invalid result.");
            return Ok(report);
        }
        report.data["outcome"] = json!(outcome);
        if target.is_none() {
            report.data["targetVersion"] = json!(
                installer["data"]["receipt"]["current"]["version"]
                    .as_str()
                    .unwrap_or(&requested_version)
            );
            report.data["updateAvailable"] = json!(outcome != Some("unchanged"));
        }
    }
    if !change.dry_run && (!status.success() || !json_mode || outcome == Some("applied")) {
        let applied_id = installer["data"]["receipt"]["current"]["releaseId"].as_str();
        if status.success() && outcome == Some("applied") {
            report.data["installedVersion"] = json!(
                installer["data"]["receipt"]["current"]["version"]
                    .as_str()
                    .or(target)
            );
        }
        let refresh_enabled = status.success() && refresh_requested(change);
        match paths.load() {
            // In text mode the installer's stdout goes directly to the terminal.
            // A new current slot for the requested version signals activation.
            Ok(Some(after))
                if after.repository == before.repository
                    && after.current.version == requested_version
                    && after.current.release_id != current.release_id
                    && applied_id.is_none_or(|id| id == after.current.release_id) =>
            {
                let root = memnive::platform::PlatformPaths::for_home(&paths.home)?.root;
                report.activation_warnings(&root, status.success());
                if refresh_enabled {
                    refresh(paths, &after.current, json_mode, &mut report).await;
                }
            }
            _ if !refresh_enabled => {}
            // A local rebuild can leave the same slot active (unchanged or
            // repaired). In text mode cancellation exits with 130.
            Ok(Some(after))
                if target.is_none()
                    && !json_mode
                    && after.repository == before.repository
                    && after.current.version == requested_version
                    && after.current.release_id == current.release_id =>
            {
                refresh(paths, &after.current, false, &mut report).await;
            }
            Ok(_) if outcome.is_none() => {}
            Ok(_) => report.refresh_failed("The active runtime changed."),
            Err(error) => report.refresh_failed(&error.to_string()),
        }
    }
    report.data["installer"] = installer;
    Ok(report)
}

async fn download_installer(
    source: &ReleaseSource<'_>,
    version: &str,
) -> Result<tempfile::TempDir> {
    let stage = Paths::update_stage()?;
    for file in [INSTALLER, CHECKSUMS] {
        source.fetch(version, file, stage.path()).await?;
    }
    let script = stage.path().join(INSTALLER);
    let sums = fs::read_to_string(stage.path().join(CHECKSUMS)).map_err(|error| {
        if error.kind() == io::ErrorKind::InvalidData {
            integrity_error("SHA256SUMS must be UTF-8.")
        } else {
            error.into()
        }
    })?;
    verify_checksum(&fs::read(&script)?, &sums)?;
    Ok(stage)
}

fn checkout_version(directory: &Path) -> Result<String> {
    let invalid = || {
        integrity_error(
            "Cannot read a valid workspace.package.version from the checkout's Cargo.toml.",
        )
    };
    let manifest = fs::read_to_string(directory.join("Cargo.toml")).map_err(|_| invalid())?;
    let document = toml_edit::Document::parse(&manifest).map_err(|_| invalid())?;
    let version = document
        .get("workspace")
        .and_then(|workspace| workspace.get("package"))
        .and_then(|package| package.get("version"))
        .and_then(toml_edit::Item::as_str)
        .filter(|version| release::valid_version(version))
        .ok_or_else(invalid)?;
    // Cargo also rejects overflows and leading zeros in numeric identifiers.
    let mut parts = version.splitn(2, '-');
    let core = parts.next().ok_or_else(invalid)?;
    let leading_zero = |id: &str| id.len() > 1 && id.starts_with('0');
    if core
        .split('.')
        .any(|n| leading_zero(n) || n.parse::<u64>().is_err())
        || parts.next().is_some_and(|pre| {
            pre.split('.').any(|id| {
                id.is_empty() || leading_zero(id) && id.bytes().all(|b| b.is_ascii_digit())
            })
        })
    {
        return Err(invalid());
    }
    Ok(version.to_owned())
}

impl Report {
    fn activation_warnings(&mut self, root: &Path, installer_succeeded: bool) {
        if root.join("mcp.token").is_file() {
            self.issues.push(json!({
                "severity": "warning",
                "code": "MCP_HTTP_RESTART_REQUIRED",
                "category": "FAILED_PRECONDITION",
                "message": "If `serve --http` is running, restart it to use the updated binary and Worker."
            }));
        }
        if !installer_succeeded {
            self.issues.push(json!({
                "severity": "warning",
                "code": "INTEGRATION_REFRESH_SKIPPED",
                "category": "FAILED_PRECONDITION",
                "message": format!("Integration refresh was skipped. Run `{}` if needed.", self.install_command),
                "remediationCommand": self.install_command
            }));
        }
    }

    fn refresh_failed(&mut self, reason: &str) {
        self.issues.push(json!({
            "severity": "warning",
            "code": "INSTALL_REFRESH_FAILED",
            "category": "FAILED_PRECONDITION",
            "message": format!("Agent integration refresh failed. {reason} Run {} manually.", self.install_command),
            "remediationCommand": self.install_command
        }));
    }

    fn installer_error(&mut self, reason: &str) {
        self.status = 70;
        self.data["outcome"] = json!("error");
        self.issues.push(
            json!({"severity":"error","code":"INSTALLER_FAILED","category":"FAILED_PRECONDITION",
            "message":format!("{reason} Verify the installed version before retrying.")}),
        );
    }
}

async fn run_installer(
    paths: &Paths,
    before: &Receipt,
    change: Change,
    directory: &Path,
    release: Option<(&ReleaseSource<'_>, &str)>,
    report: &mut Report,
) -> Result<Option<(ExitStatus, Value, String)>> {
    require_recovered(paths)?;
    if paths
        .load()
        .map_err(|error| runtime_error(&error, Some(paths)))?
        .is_none_or(|receipt| {
            receipt.repository != before.repository
                || receipt.current.release_id != before.current.release_id
                || receipt.current.version != before.current.version
        })
    {
        return Err(Error::state(
            "Runtime receipt changed during review; retry the command.",
        ));
    }
    // The Worker mode may have changed while downloading.
    let local_version;
    let version = if let Some((_, version)) = release {
        version
    } else {
        local_version = checkout_version(directory)?;
        &local_version
    };
    let worker_paths;
    let mut rollback = None;
    if compare_versions(version, &before.current.version).is_lt() {
        require_standalone(&paths.home, Some(version))?;
        if !change.dry_run {
            worker_paths = memnive::platform::PlatformPaths::for_home(&paths.home)?;
            rollback = memnive::WorkerSettings::rotate_for_downgrade(&worker_paths)?;
        }
    } else {
        require_target_support(
            &memnive::platform::PlatformPaths::for_home(&paths.home)?,
            version,
        )?;
    }
    let configure = |command: &mut Command| {
        installer_args(
            command,
            release,
            &directory.join(INSTALLER),
            &paths.home,
            change,
        );
        command.current_dir(directory);
        child_stdio(command, change.confirm.json);
        Ok::<_, io::Error>(())
    };
    #[cfg(windows)]
    let child = release::spawn_powershell_file(configure);
    #[cfg(not(windows))]
    let child = {
        let mut command = Command::new("/bin/sh");
        configure(&mut command).and_then(|()| command.spawn())
    };
    let child = match child {
        Ok(child) => child,
        Err(error) => {
            let mut cause = Error::from(error);
            if let Some(undo) = rollback
                && let Err(error) = restore_unapplied(paths, before, undo)
            {
                let _ = write!(
                    cause.message,
                    " Could not restore the database identity: {error}"
                );
            }
            return Err(cause);
        }
    };
    // A lost wait or interrupted installer is ambiguous. Never undo on drop.
    report.ran_installer = true;
    let (status, installer) = match wait_for_child(child, change.confirm.json).await {
        Ok(result) => result,
        Err(error) => {
            report.installer_error(&format!(
                "Could not wait for the release installer: {error}."
            ));
            return Ok(None);
        }
    };
    let outcome = installer["data"]["outcome"].as_str();
    if let Some(undo) = rollback
        && status.code().is_some()
        && outcome != Some("applied")
        && (!status.success()
            || !change.confirm.json
            || matches!(outcome, Some("cancelled" | "unchanged" | "planned")))
        && let Err(error) = restore_unapplied(paths, before, undo)
    {
        report.issues.push(json!({"severity":"warning","code":"DATABASE_ID_RESTORE_FAILED","category":"FAILED_PRECONDITION",
            "message":format!("Could not restore the previous database identity: {error}")}));
    }
    Ok(Some((status, installer, version.to_owned())))
}

fn restore_unapplied(
    paths: &Paths,
    before: &Receipt,
    undo: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    let _lock = paths.lock()?;
    if paths.pending()?.is_some() {
        return Err(io::Error::other("Runtime recovery is pending."));
    }
    if let Some(after) = paths.load()?
        && serde_json::to_value(after)? == serde_json::to_value(before)?
    {
        undo()?;
    }
    Ok(())
}

async fn refresh(paths: &Paths, slot: &release::Slot, json_mode: bool, report: &mut Report) {
    let result = async {
        let executable = paths.verified_executable(slot)?;
        let mut command = Command::new(executable);
        command
            .args(["install", "--refresh", "--home"])
            .arg(&paths.home)
            .current_dir(&paths.home);
        if json_mode {
            command.arg("--json");
        }
        child_stdio(&mut command, json_mode);
        wait_for_child(command.spawn()?, json_mode).await
    }
    .await;
    match result {
        Ok((status, data)) => {
            if !status.success() || json_mode && data["outcome"] != "ok" {
                report.refresh_failed(&format!("Refresh returned {status} or an invalid result."));
            } else if json_mode {
                report.issues.extend(child_issues(&data));
            }
            report.data["refresh"] = data;
        }
        Err(error) => report.refresh_failed(&error.to_string()),
    }
}

fn child_issues(value: &Value) -> Vec<Value> {
    value["issues"].as_array().cloned().unwrap_or_default()
}

fn child_stdio(command: &mut Command, json_mode: bool) {
    command.stdin(Stdio::inherit()).stderr(Stdio::inherit());
    command.stdout(if json_mode {
        Stdio::piped()
    } else {
        Stdio::inherit()
    });
}

async fn wait_for_child(mut child: Child, json_mode: bool) -> io::Result<(ExitStatus, Value)> {
    if json_mode {
        let output = child.wait_with_output().await?;
        let data = serde_json::from_slice(&output.stdout).unwrap_or(Value::Null);
        Ok((output.status, data))
    } else {
        let status = child.wait().await?;
        Ok((status, Value::Null))
    }
}

fn installer_args(
    command: &mut Command,
    release: Option<(&ReleaseSource<'_>, &str)>,
    script: &Path,
    home: &Path,
    change: Change,
) {
    let flags = if cfg!(windows) {
        ["-Version", "-HomeDirectory", "-Yes", "-DryRun", "-Json"]
    } else {
        ["--version", "--home", "--yes", "--dry-run", "--json"]
    };
    let [version_flag, home_flag, yes, dry_run, json] = flags;
    if !change.confirm.json && refresh_requested(change) {
        // Older release installers can ignore this hint without parsing a new flag.
        command.env(cli_release::UPDATE_WILL_REFRESH, "1");
    } else {
        command.env_remove(cli_release::UPDATE_WILL_REFRESH);
    }
    command.arg(script);
    if let Some((_, version)) = release {
        command.args([version_flag, version]);
    } else {
        command.arg(if cfg!(windows) { "-Local" } else { "--local" });
    }
    if release::explicit_home() {
        command.arg(home_flag).arg(home);
    }
    if let Some(directory) =
        release.and_then(|(source, version)| source.local_release_directory(version))
    {
        command
            .arg(if cfg!(windows) {
                "-ReleaseDirectory"
            } else {
                "--release-directory"
            })
            .arg(directory);
    }
    for (enabled, flag) in [
        (change.confirm.yes, yes),
        (change.dry_run, dry_run),
        (change.confirm.json, json),
    ] {
        if enabled {
            command.arg(flag);
        }
    }
}

fn automatic_downgrade(order: Ordering, explicit_version: Option<&str>) -> bool {
    order == Ordering::Less && explicit_version.is_none()
}

fn integrity_error(message: &str) -> Error {
    Error {
        status: 78,
        ..Error::usage(message)
    }
}

fn verify_checksum(script: &[u8], sums: &str) -> Result<()> {
    let mut hashes = sums.lines().filter_map(|line| {
        let mut fields = line.split_ascii_whitespace();
        let hash = fields.next()?;
        (fields.next() == Some(INSTALLER)).then_some(hash)
    });
    let expected = hashes
        .next()
        .filter(|_| hashes.next().is_none())
        .ok_or_else(|| {
            integrity_error(&format!(
                "Missing or duplicate checksum in SHA256SUMS for {INSTALLER}."
            ))
        })?;
    if sha256_hex(script) != expected {
        return Err(integrity_error(&format!(
            "Checksum failed for {INSTALLER}."
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report() -> Report {
        Report {
            data: json!({}),
            issues: vec![],
            status: 0,
            ran_installer: false,
            install_command: "memnive install".into(),
        }
    }

    #[tokio::test]
    async fn local_dry_run_json_reports_the_checkout_version_without_a_receipt() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths::new(home.path(), &Default::default()).unwrap();
        let before = cli_release::tests::receipt(&paths, &"1".repeat(64), "0.2.5");
        fs::create_dir_all(&paths.data).unwrap();
        fs::write(&paths.receipt, serde_json::to_vec(&before).unwrap()).unwrap();
        let checkout = tempfile::tempdir().unwrap();
        fs::write(
            checkout.path().join("Cargo.toml"),
            "[workspace.package]\nversion = '0.2.6'\n",
        )
        .unwrap();
        fs::write(
            checkout.path().join(INSTALLER),
            r#"echo '{"data":{"outcome":"planned","source":"local"}}'"#,
        )
        .unwrap();
        let change = Change {
            dry_run: true,
            confirm: crate::cli_args::Confirm {
                json: true,
                yes: false,
            },
        };
        let result = apply_installer(&paths, &before, change, checkout.path(), None, report())
            .await
            .unwrap();
        assert_eq!(result.status, 0, "{:?}", result.issues);
        assert_eq!(result.data["outcome"], "planned");
        assert_eq!(result.data["targetVersion"], "0.2.6");
    }

    #[test]
    fn activation_warnings_separate_http_restart_from_skipped_refresh() {
        let root = tempfile::tempdir().unwrap();
        for token in [false, true] {
            if token {
                fs::write(root.path().join("mcp.token"), "unused").unwrap();
            }
            for success in [false, true] {
                let mut report = report();
                report.activation_warnings(root.path(), success);
                let issue = |code: &str| report.issues.iter().find(|issue| issue["code"] == code);
                let restart = issue("MCP_HTTP_RESTART_REQUIRED");
                assert_eq!(restart.is_some(), token);
                if let Some(restart) = restart {
                    assert!(!restart["message"].as_str().unwrap().contains("refresh"));
                }
                assert_eq!(issue("INTEGRATION_REFRESH_SKIPPED").is_some(), !success);
            }
        }
    }

    #[test]
    fn refresh_warnings_use_the_selected_home() {
        let root = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        let (home, shim, command) = (
            Path::new("/home/Pat's files"),
            Path::new("/home/Pat's files/.local/bin/memnive"),
            r"'/home/Pat'\''s files/.local/bin/memnive' install --home '/home/Pat'\''s files'",
        );
        #[cfg(windows)]
        let (home, shim, command) = (
            Path::new(r"C:\Users\Pat's files"),
            Path::new(r"C:\Users\Pat's files\AppData\Local\Memnive\bin\memnive.cmd"),
            r"& 'C:\Users\Pat''s files\AppData\Local\Memnive\bin\memnive.cmd' install --home 'C:\Users\Pat''s files'",
        );
        for (explicit_home, expected) in [(None, "memnive install"), (Some(home), command)] {
            let mut report = report();
            report.install_command = cli_release::install_command(shim, explicit_home, false);
            report.refresh_failed("Refresh failed.");
            report.activation_warnings(root.path(), false);
            for code in ["INSTALL_REFRESH_FAILED", "INTEGRATION_REFRESH_SKIPPED"] {
                let issue = report
                    .issues
                    .iter()
                    .find(|issue| issue["code"] == code)
                    .unwrap();
                assert_eq!(issue["remediationCommand"], expected);
                assert!(issue["message"].as_str().unwrap().contains(expected));
            }
        }
    }

    #[test]
    fn remote_modes_require_standalone_before_downgrade() {
        let home = tempfile::tempdir().unwrap();
        let paths = memnive::platform::PlatformPaths::for_home(home.path()).unwrap();
        require_standalone(home.path(), Some("0.1.1")).unwrap();
        memnive::WorkerSettings::replace(
            &paths,
            Some(&memnive::WorkerSettings::serve(9999).unwrap()),
        )
        .unwrap();
        assert!(
            require_standalone(home.path(), Some("0.1.1"))
                .unwrap_err()
                .message
                .contains("remote serve --off")
        );
        std::fs::write(paths.root.join("worker.v1.json"),json!({"schemaVersion":1,"upstream":{"host":"localhost","port":1,"registrationId":Uuid::now_v7(),"token":"a".repeat(64)}}).to_string()).unwrap();
        assert!(
            require_standalone(home.path(), Some("0.1.1"))
                .unwrap_err()
                .message
                .contains("remote leave")
        );
        let registered = memnive::WorkerSettings::read(&paths).unwrap().unwrap();
        memnive::WorkerSettings::replace(&paths, Some(&registered.offline())).unwrap();
        require_standalone(home.path(), Some("0.1.1")).unwrap();
    }

    #[test]
    fn work_boundary_requires_a_target_newer_than_0_2_4() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        memnive::host_setup::bootstrap(home).unwrap();
        let file = home.join(".memnive/config.json");
        require_standalone(home, Some("0.2.4")).unwrap();
        for entries in [json!({"mira":true}), json!({"mira":false}), json!({})] {
            let bytes = serde_json::to_vec(&json!({
                "schemaVersion":1, "revision":1, "personaWorkBoundary":entries
            }))
            .unwrap();
            fs::write(&file, &bytes).unwrap();
            for target in ["0.1.1", "0.2.0", "0.2.1", "0.2.2", "0.2.3", "0.2.4"] {
                let error = require_standalone(home, Some(target)).unwrap_err();
                assert_eq!(error.status, 78);
                assert!(
                    error
                        .message
                        .contains("memnive persona work-boundary off <ID>")
                );
                assert!(error.message.contains("Backup bundles"));
            }
            require_standalone(home, Some("0.2.5")).unwrap();
            assert_eq!(fs::read(&file).unwrap(), bytes);
        }
    }

    #[test]
    fn downgrade_rejects_fields_unknown_to_v0_1_1_without_changing_them() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        memnive::host_setup::bootstrap(home).unwrap();
        let root = home.join(".memnive");
        let config = root.join("config.json");
        let original = fs::read(&config).unwrap();
        let check = |path: &Path, value: &Value, guidance: &str| {
            let bytes = serde_json::to_vec(value).unwrap();
            fs::write(path, &bytes).unwrap();
            for target in ["0.2.0", "0.2.1"] {
                require_standalone(home, Some(target)).unwrap();
            }
            let error = require_standalone(home, Some("0.1.1")).unwrap_err();
            assert_eq!(error.status, 78);
            assert!(error.message.contains(guidance), "{}", error.message);
            assert_eq!(fs::read(path).unwrap(), bytes);
        };
        for (field, value, guidance) in [
            ("personaId", json!("mira"), "memnive persona off"),
            (
                "personaLearning",
                json!({"mira":true}),
                "persona learning off",
            ),
            ("personaEmbedding", json!({}), "persona embedding off"),
            (
                "scopePermissions",
                json!({Uuid::new_v4().to_string():{
                    "logOf":Uuid::new_v4(), "captureEpoch":Uuid::new_v4()
                }}),
                "memnive worker stop",
            ),
        ] {
            check(
                &config,
                &json!({"schemaVersion":1,"revision":1,field:value}),
                guidance,
            );
        }
        fs::write(config, original).unwrap();
        let dirs = memnive::platform::directories::DirectoryStore::for_home(home).unwrap();
        let revision = dirs.upsert(None, home, false, &Default::default()).unwrap();
        require_standalone(home, Some("0.1.1")).unwrap();
        let revision = dirs
            .set_codex_enabled(Some(&revision), home, false)
            .unwrap();
        assert!(
            require_standalone(home, Some("0.1.1"))
                .unwrap_err()
                .message
                .contains("codexEnabled")
        );
        dirs.upsert(Some(&revision), home, false, &Default::default())
            .unwrap();

        let catalog = root.join("integrations.v1.json");
        tempfile::NamedTempFile::new_in(&root)
            .unwrap()
            .persist(&catalog)
            .unwrap();
        #[cfg(windows)]
        crate::test_private::protect(&catalog);
        let mut inventory = json!({"schemaVersion":1,"records":[{
            "integrationId":Uuid::now_v7(),"adapterId":"codex","adapterApiVersion":1,
            "adapterVersion":"1.3.0","host":"codex","hostVersion":"1","target":"user",
            "components":["mcp"],"createdAt":"2026-11-12T00:00:00Z",
            "managed":{"mcp":{"locator":"user:.codex/config.toml","path":home.join(".codex/config.toml"),
                "fileExisted":false,"managedContentSha256":"0".repeat(64)}}
        }]});
        fs::write(&catalog, inventory.to_string()).unwrap();
        require_standalone(home, Some("0.1.1")).unwrap();
        let mut selected = inventory.clone();
        selected["records"][0]["personaSelection"] = json!({"mode":"inherit"});
        check(&catalog, &selected, "memnive connect remove");

        let mut skills = inventory.clone();
        skills["records"][0]["components"] = json!(["mcp", "skills"]);
        skills["records"][0]["managed"]["skills"] = json!({
            "locator":"user:.agents/skills","path":home.join(".agents/skills"),
            "files":{"memnive-create-persona/references/persona-inputs.md":"0".repeat(64)}
        });
        check(&catalog, &skills, "--remove-component skills");

        let gemini = &mut inventory["records"][0];
        gemini["adapterId"] = json!("gemini");
        gemini["host"] = json!("gemini");
        gemini["components"] = json!(["mcp", "hook"]);
        gemini["managed"]["mcp"]["locator"] = json!("user:.gemini/settings.json");
        gemini["managed"]["hook"] = gemini["managed"]["mcp"].clone();
        check(&catalog, &inventory, "--remove-component hook");
    }

    #[test]
    fn installer_requires_one_matching_checksum() {
        let script = b"test installer";
        let hash = sha256_hex(script);
        let sums = format!("{hash}  {INSTALLER}\r\n{hash}  another-file\r\n");
        verify_checksum(script, &sums).unwrap();
        for rejected in [
            format!("{hash}  another-file\n"),
            format!("{sums}{hash}  {INSTALLER}\n"),
            format!("{}  {INSTALLER}\n", "0".repeat(64)),
        ] {
            assert_eq!(
                verify_checksum(script, &rejected).unwrap_err().status,
                78,
                "{rejected}"
            );
        }
    }
}
