//! Review and remove owned Agent registrations, runtime files and optional user data.
use super::{
    Error, Result, check_integration_recorded_paths, confirm, finish_with_warnings,
    friendly_locators,
    install::{agent_label, integration_warning},
    integration_error,
    worker::stopped_worker_at,
};
use crate::{
    cli_admin,
    cli_args::{Agent, Confirm, Uninstall},
    cli_release, cli_ui,
};
use memnive::host_setup;
use serde_json::{Value, json};
use std::{io, path::Path};

pub(crate) async fn run_uninstall(home: &Path, options: Uninstall, handoff: Option<String>) -> u8 {
    let mode = Confirm {
        yes: options.yes,
        json: options.json,
    };
    let mut warnings = Vec::new();
    let result = match cli_ui::start(
        if handoff.is_some() {
            "__uninstall"
        } else {
            "uninstall"
        },
        mode,
    ) {
        Ok(()) => uninstall(home, options, mode, handoff, &mut warnings).await,
        Err(error) => Err(error),
    };
    finish_with_warnings("uninstall", mode, result, warnings)
}

fn uninstall_review(
    home: &Path,
    plan: &host_setup::UninstallFiles,
    records: &[Value],
    data_line: Option<String>,
    tui: bool,
) -> Result<()> {
    let mut lines = Vec::new();
    for agent in Agent::ALL {
        let entries = records
            .iter()
            .filter(|record| record["adapterId"] == agent.name());
        let parts = [
            ("mcp", "MCP server"),
            ("hook", "hooks"),
            ("instructions", "instructions"),
            ("permissions", "permissions"),
            ("skills", "skills"),
        ]
        .into_iter()
        .filter_map(|(key, label)| {
            entries
                .clone()
                .any(|record| {
                    record["components"]
                        .as_array()
                        .is_some_and(|components| components.iter().any(|name| name == key))
                        && (key != "permissions"
                            || !record["managed"][key]["managedContentSha256"].is_null())
                })
                .then_some(label)
        })
        .collect::<Vec<_>>();
        if !parts.is_empty() {
            lines.push(format!("{}: remove {}", agent.label(), parts.join(", ")));
        }
    }
    for directory in &plan.codex_directories {
        lines.push(format!(
            "Codex project settings: remove from {}",
            cli_ui::short_path(home, &directory.join(".codex/config.toml"))
        ));
    }
    for path in &plan.removals {
        if path != &plan.root {
            let label = if plan.shortcut_files().contains(path) {
                "Dashboard shortcut"
            } else {
                "Command"
            };
            lines.push(format!(
                "{label}: remove {}",
                cli_ui::short_path(home, path)
            ));
        }
    }
    if let Some(directory) = &plan.user_path {
        lines.push(format!(
            "PATH: remove {}",
            cli_ui::short_path(home, directory)
        ));
    }
    if lines.is_empty() {
        lines.push("No Agent integrations or installed commands to remove.".into());
    }
    lines.extend(data_line);
    if tui {
        return cli_ui::note_lines("Uninstall plan", &lines);
    }
    println!("Uninstall plan:");
    for line in lines {
        println!("  {}", cli_admin::text(&line));
    }
    Ok(())
}

async fn uninstall(
    home: &Path,
    mut options: Uninstall,
    mode: Confirm,
    handoff: Option<String>,
    warnings: &mut Vec<Value>,
) -> Result<Value> {
    let tui = cli_ui::interactive(mode);
    let executable = std::env::current_exe()?;
    let environment = memnive::process_environment::read()?;
    let installer_env = memnive::release::installer_environment()?;
    let mut plan = host_setup::UninstallFiles::plan(home, &installer_env, options.purge)?;
    if handoff.is_some_and(|review| review != plan.review_sha256()) {
        return Err(io::Error::other(
            "Uninstall ownership changed after confirmation; nothing was removed.",
        )
        .into());
    }
    plan.confirmed_paths()?;
    let records = host_setup::integrations(home)?;
    let mut mismatches = records
        .iter()
        .filter_map(|record| check_integration_recorded_paths(home, record, &environment).err());
    if let Some(mut error) = mismatches.next() {
        for other in mismatches {
            error.issues.extend(other.issues);
        }
        return Err(error);
    }
    let root = cli_ui::short_path(home, &plan.root);
    let choose_data = mode.interactive() && !options.purge && !options.dry_run;
    if !mode.json {
        let data_line = if choose_data {
            None
        } else if options.purge {
            Some(format!("Data: delete {root} (no backup)"))
        } else {
            Some(format!("Data: keep {root}"))
        };
        uninstall_review(home, &plan, &records, data_line, tui)?;
    }
    if options.dry_run {
        let mut display_records = json!(records);
        friendly_locators(&mut display_records);
        let mut data = json!({"outcome":"planned","remove":plan.removals,"integrations":display_records,"codexProjectSettings":plan.codex_directories.iter().map(|d| d.join(".codex/config.toml")).collect::<Vec<_>>(),"retained":plan.retained});
        if let Some(directory) = &plan.user_path {
            data["userPath"] = json!(directory);
        }
        return Ok(data);
    }
    if choose_data {
        #[derive(Clone, PartialEq, Eq)]
        enum Choice {
            Cancel,
            Keep,
            Delete,
        }
        match cli_ui::select(
            "Uninstall Memnive?",
            &[
                (Choice::Cancel, "Cancel".into(), String::new()),
                (
                    Choice::Keep,
                    format!("Uninstall and keep data in {root}"),
                    String::new(),
                ),
                (
                    Choice::Delete,
                    "Uninstall and delete all data".into(),
                    String::new(),
                ),
            ],
            Some(Choice::Cancel),
        )? {
            Choice::Cancel => return Ok(json!({"outcome":"cancelled"})),
            Choice::Keep => {}
            Choice::Delete => {
                options.purge = true;
                let purge = host_setup::UninstallFiles::plan(home, &installer_env, true)?;
                if !plan.same_location(&purge) {
                    return Err(Error::state(
                        "The data directory changed during review. Nothing was removed.",
                    ));
                }
                plan = purge;
            }
        }
    }
    if (options.purge || !mode.interactive())
        && !confirm(
            mode,
            &format!(
                "Uninstall Memnive and permanently delete {root}? There is no backup and this cannot be undone."
            ),
            false,
        )?
    {
        return Ok(json!({"outcome":"cancelled"}));
    }
    let mut locked = plan
        .lock()
        .map_err(|error| cli_release::lock_runtime_error(error, Error::from))?;
    #[cfg(windows)]
    if plan.contains_executable(&executable) {
        let result_file = host_setup::uninstall_handoff::start(
            &executable,
            memnive::release::explicit_home().then_some(home),
            options.purge,
            &plan,
        )
        .await?;
        return Ok(json!({"outcome":"handed_off","resultFile":result_file}));
    }
    let paths = plan.confirmed_paths()?;
    let (mut lease, _) = stopped_worker_at(&paths).await?;
    plan.verify_worker(&lease)?;
    if host_setup::integrations(home)? != records {
        return Err(Error::state(
            "Agent integrations changed during review. Nothing was removed.",
        ));
    }
    locked.stage(&executable, options.purge)?;
    // After staging, a failed terminal write must not skip deleting the staged files.
    for record in &records {
        let mut failures = Vec::<Error>::new();
        // Remove components separately so an edited skill or unavailable CLI
        // does not keep other managed files in place.
        let components = record["components"].as_array().unwrap();
        let steps = ["hook", "instructions", "permissions", "skills"]
            .into_iter()
            .filter(|name| components.iter().any(|component| component == name))
            .map(Some)
            .chain([None]);
        for component in steps {
            let error = match locked
                .remove_integration(&environment, &record["integrationId"], component)
                .await
            {
                Ok(reply) if reply["ok"] == true => continue,
                Ok(reply) => integration_error(&reply),
                Err(error) => error.into(),
            };
            let report = match component {
                Some(_) => !error.issues.is_empty(),
                None => {
                    error.issues.is_empty()
                        || !failures
                            .iter()
                            .any(|failure| failure.issues == error.issues)
                }
            };
            if report {
                failures.push(error);
            }
        }
        for error in failures {
            let issue = error.issues.first();
            let remediation = issue
                .filter(|issue| issue["details"]["recordedPath"].is_string())
                .and_then(|issue| issue["message"].as_str())
                .unwrap_or_else(|| {
                    if record["adapterId"] == "claude-code" {
                        "Run claude mcp remove memnive --scope user to remove the remaining MCP entry."
                    } else {
                        "Remove any remaining Memnive blocks manually."
                    }
                });
            let message = if tui {
                format!(
                    "{} integration cleanup failed; uninstall will continue. {remediation}",
                    agent_label(record["adapterId"].as_str().unwrap())
                )
            } else {
                format!(
                    "Agent integration cleanup failed ({}); uninstall will continue. {remediation}",
                    record["integrationId"]
                )
            };
            let _ = integration_warning(home, mode, warnings, &message, issue);
        }
    }
    cleanup_codex_directories(home, &plan.codex_directories, options.purge, mode, warnings);
    let removed = locked.delete();
    let released = lease.release();
    removed?;
    #[cfg(windows)]
    if let Some(directory) = &plan.user_path
        && let Err(error) = memnive::user_path::remove(directory)
    {
        warnings.push(json!({"severity":"warning","code":"PATH_UPDATE_FAILED","category":"FAILED_PRECONDITION",
            "message": format!("Could not update the user PATH: {error}")}));
    }
    released?;
    if options.purge {
        remove_purged_dir(&plan.verified_root()?.join("run"), &paths)?;
        remove_purged_dir(plan.verified_root()?, &paths)?;
        plan.purge_location(&paths)?;
    }
    locked.remove_empty_runtime_dirs();
    if !mode.json {
        let mut summary = "Memnive uninstalled.".to_owned();
        let mut details = Vec::new();
        if options.purge {
            summary = format!("{summary} All data in {root} was deleted.");
        } else if paths.separate_data() {
            details.push(format!(
                "Data kept in {root}. Its location remains recorded in your home directory."
            ));
        } else {
            details.push(format!(
                "Data kept in {root}. Delete that folder to remove it."
            ));
        }
        if !records.is_empty() {
            details
                .push("Restart running Agent sessions to stop their Memnive MCP servers.".into());
        }
        if tui {
            cli_ui::success(&summary)?;
            for line in details {
                cli_ui::info(&line)?;
            }
        } else {
            println!("{}", cli_admin::text(&summary));
            for line in details {
                println!("{}", cli_admin::text(&line));
            }
        }
    }
    Ok(json!({"outcome":"applied","retained":plan.retained}))
}

fn cleanup_codex_directories(
    home: &Path,
    directories: &[std::path::PathBuf],
    purge: bool,
    mode: Confirm,
    warnings: &mut Vec<Value>,
) {
    let mut warn = |code: &str, message: String| {
        let issue = json!({"code":code,"category":"FAILED_PRECONDITION","message":message});
        let _ = integration_warning(home, mode, warnings, &message, Some(&issue));
    };
    let mut removed = Vec::new();
    for directory in directories {
        match host_setup::remove_memory_settings(directory) {
            Ok(()) => removed.push(directory.clone()),
            Err(error) => {
                let path = directory.join(".codex/config.toml");
                let display = if cli_ui::interactive(mode) {
                    cli_ui::short_path(home, &path)
                } else {
                    path.display().to_string()
                };
                warn(
                    "CODEX_PROJECT_CLEANUP_FAILED",
                    format!(
                        "Codex project settings cleanup failed ({display}): {error} (uninstall will continue)."
                    ),
                );
            }
        }
    }
    // Failed directories stay recorded for the next uninstall.
    if !purge
        && let Err(error) = memnive::platform::directories::CodexDirectoryStore::for_home(home)
            .and_then(|store| store.forget(&removed))
    {
        warn(
            "CODEX_DIRECTORY_FORGET_FAILED",
            format!(
                "Codex project settings record could not be updated: {error} (uninstall will continue)."
            ),
        );
    }
}

fn remove_purged_dir(directory: &Path, paths: &memnive::platform::PlatformPaths) -> Result<()> {
    std::fs::remove_dir(directory).map_err(|error| {
        if paths.separate_data() {
            Error::state(format!(
                "Memnive data was deleted, but {} could not be removed ({error}). Remove any remaining files there and delete the recorded location file (location.v1.json) manually before reinstalling.",
                directory.display()
            ))
        } else {
            Error::state(format!(
                "Memnive data was deleted, but {} could not be removed ({error}). Remove any remaining files there manually.",
                directory.display()
            ))
        }
    })
}

#[test]
fn remove_purged_dir_reports_location_file_when_separate_data_stays_non_empty() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let data = temp.path().join("data");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&data).unwrap();
    let (paths, _) = memnive::platform::PlatformPaths::for_install(&home, Some(&data)).unwrap();
    std::fs::write(data.join("leftover"), b"x").unwrap();
    let error = remove_purged_dir(&data, &paths).unwrap_err();
    let message = error.issues[0]["message"].as_str().unwrap();
    assert!(message.contains("location.v1.json"));
    assert!(message.contains("could not be removed"));
}

#[test]
fn codex_cleanup_collects_both_warnings_only_for_json() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    host_setup::bootstrap(home).unwrap();
    let project = home.join("project");
    std::fs::create_dir_all(project.join(".codex/config.toml")).unwrap();
    std::fs::create_dir(home.join(".memnive/codex-directories.v1.json")).unwrap();
    let project = project.canonicalize().unwrap();
    for json in [true, false] {
        let mut warnings = Vec::new();
        cleanup_codex_directories(
            home,
            std::slice::from_ref(&project),
            false,
            Confirm { yes: true, json },
            &mut warnings,
        );
        if json {
            assert_eq!(warnings.len(), 2);
            assert!(warnings.iter().all(|issue| issue["severity"] == "warning"));
            assert_eq!(warnings[0]["code"], "CODEX_PROJECT_CLEANUP_FAILED");
            assert_eq!(warnings[1]["code"], "CODEX_DIRECTORY_FORGET_FAILED");
        } else {
            assert!(warnings.is_empty());
        }
    }
}
