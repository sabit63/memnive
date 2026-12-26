//! The interactive CLI uses stderr; JSON and redirected output keep their contracts.
use super::{
    cli_admin,
    cli_args::Confirm,
    cli_setup::{Error, Result},
};
use serde_json::Value;
use std::{
    io::{self, IsTerminal},
    path::{Path, PathBuf},
};

pub(super) fn enabled() -> bool {
    io::stdin().is_terminal()
        && io::stdout().is_terminal()
        && io::stderr().is_terminal()
        && match std::env::var("TERM") {
            Ok(term) => term != "dumb",
            Err(_) => cfg!(windows),
        }
}

pub(super) fn interactive(confirm: Confirm) -> bool {
    !confirm.json && !confirm.yes && enabled()
}

fn answer<T>(result: io::Result<T>) -> Result<T> {
    result.map_err(|error| {
        if error.kind() == io::ErrorKind::Interrupted {
            Error::cancelled()
        } else {
            error.into()
        }
    })
}

/// Shows a spinner on stderr until dropped, so early returns also erase it.
pub(super) struct Spinner(cliclack::ProgressBar);

impl Spinner {
    pub(super) fn start(message: &str) -> Self {
        let spinner = cliclack::spinner();
        spinner.start(message);
        Self(spinner)
    }
}

impl Drop for Spinner {
    fn drop(&mut self) {
        self.0.clear();
    }
}

pub(super) fn start(command: &str, confirm: Confirm) -> Result<()> {
    if interactive(confirm) {
        cliclack::intro(format!("Memnive — {}", cli_admin::text(command)))?;
    }
    Ok(())
}

pub(super) fn input(prompt: &str, fallback: Option<&str>) -> Result<String> {
    let mut input = cliclack::input(cli_admin::text(prompt)).required(false);
    if let Some(default) = fallback {
        input = input
            .default_input(default)
            .placeholder(&cli_admin::text(default));
    }
    answer(input.interact())
}

pub(super) fn select<T: Clone + Eq>(
    prompt: &str,
    items: &[(T, String, String)],
    initial: Option<T>,
) -> Result<T> {
    if items.is_empty() {
        return Err(Error::state("No choices available."));
    }
    if !enabled() {
        for (index, (_, label, hint)) in items.iter().enumerate() {
            eprintln!(
                "  {}. {} {}",
                index + 1,
                cli_admin::text(label),
                cli_admin::text(hint)
            );
        }
        let choices = (1..=items.len()).map(|i| i.to_string()).collect::<Vec<_>>();
        let default = initial
            .as_ref()
            .and_then(|value| items.iter().position(|i| &i.0 == value))
            .map(|i| (i + 1).to_string());
        let selected = super::cli_setup::ask(
            prompt,
            default.as_deref(),
            &choices.iter().map(String::as_str).collect::<Vec<_>>(),
        )?;
        return Ok(
            items[selected.parse::<usize>().expect("validated selection") - 1]
                .0
                .clone(),
        );
    }
    let mut select = cliclack::select(cli_admin::text(prompt)).max_rows(7);
    for (value, label, hint) in items {
        select = select.item(value.clone(), cli_admin::text(label), cli_admin::text(hint));
    }
    if items.len() > 7 {
        select = select.filter_mode();
    }
    if let Some(initial) = initial {
        select = select.initial_value(initial);
    }
    answer(select.interact())
}

pub(super) fn multiselect<T: Clone + Eq>(
    prompt: &str,
    items: &[(T, String, String)],
    initial: Vec<T>,
    required: bool,
) -> Result<Vec<T>> {
    let mut select = cliclack::multiselect(cli_admin::text(prompt))
        .initial_values(initial)
        .required(required)
        .max_rows(7);
    for (value, label, hint) in items {
        select = select.item(value.clone(), cli_admin::text(label), cli_admin::text(hint));
    }
    if items.len() > 7 {
        select = select.filter_mode();
    }
    answer(select.interact())
}

pub(super) fn confirm(prompt: &str, default: bool) -> Result<bool> {
    answer(
        cliclack::confirm(cli_admin::text(prompt))
            .initial_value(default)
            .interact(),
    )
}

pub(super) fn shell_quote(value: &str) -> String {
    #[cfg(unix)]
    let value = value.replace('\'', "'\\''");
    #[cfg(windows)]
    let value = value.replace('\'', "''");
    format!("'{value}'")
}

/// Display only: accept both the supplied home and its real filesystem path.
pub(super) fn short_path(home: &Path, path: &Path) -> String {
    let canonical = home.canonicalize().ok();
    let relative = path.strip_prefix(home).ok().or_else(|| {
        canonical
            .as_deref()
            .and_then(|home| path.strip_prefix(home).ok())
    });
    match relative {
        Some(relative) if relative.as_os_str().is_empty() => "~".into(),
        Some(relative) => Path::new("~")
            .join(relative.components().collect::<PathBuf>())
            .display()
            .to_string(),
        None => path.display().to_string(),
    }
}

pub(super) fn success(message: &str) -> Result<()> {
    for line in message.lines() {
        cliclack::log::success(cli_admin::text(line))?;
    }
    Ok(())
}

pub(super) fn info(message: &str) -> Result<()> {
    for line in message.lines() {
        cliclack::log::info(cli_admin::text(line))?;
    }
    Ok(())
}

pub(super) fn remark(message: &str) -> Result<()> {
    for line in message.lines() {
        cliclack::log::remark(cli_admin::text(line))?;
    }
    Ok(())
}

pub(super) fn warning(message: &str) -> Result<()> {
    for line in message.lines() {
        cliclack::log::warning(cli_admin::text(line))?;
    }
    Ok(())
}

pub(super) fn note_lines(title: &str, lines: &[String]) -> Result<()> {
    let content = lines
        .iter()
        .flat_map(|line| line.lines())
        .map(cli_admin::text)
        .collect::<Vec<_>>()
        .join("\n");
    if enabled() {
        cliclack::note(cli_admin::text(title), content)?;
    } else {
        eprintln!("{}:\n{content}", cli_admin::text(title));
    }
    Ok(())
}

pub(super) const CANCELLED_UNCHANGED: &str = "Cancelled. Nothing was changed.";

pub(super) fn cancellation(command: &str) -> &'static str {
    if matches!(command, "init" | "uninit" | "uninstall") {
        CANCELLED_UNCHANGED
    } else {
        "Cancelled. Completed steps are retained."
    }
}

pub(super) fn note(title: &str, data: &Value) -> Result<()> {
    let content = cli_admin::format_data(data, "");
    if enabled() {
        cliclack::note(cli_admin::text(title), content)?;
    } else {
        eprintln!("{}:\n{content}", cli_admin::text(title));
    }
    Ok(())
}

pub(super) fn finish(command: &str, data: &Value, issues: &[Value], failed: bool) {
    if data["outcome"] == "cancelled" {
        let _ = cliclack::outro_cancel(CANCELLED_UNCHANGED);
        return;
    }
    // These commands show their own summary when they succeed; failures and a
    // Windows uninstall hand-off still need the data (files, result file).
    let summarized = matches!(command, "install" | "init" | "uninit" | "uninstall")
        && !failed
        && data["outcome"] != "handed_off";
    if !data.is_null() && !summarized {
        let mut summary = data.clone();
        if let Some(fields) = summary.as_object_mut() {
            fields.remove("nextSteps");
        }
        let _ = note(if failed { "Result" } else { "Settings" }, &summary);
    }
    if !issues.is_empty() {
        let _ = note("Issues", &Value::Array(issues.to_vec()));
    }
    if failed
        && issues
            .first()
            .is_some_and(|issue| issue["code"] == super::cli_setup::WORKER_ACCESS_DENIED)
    {
        let _ = cliclack::outro_cancel("Could not complete.");
        return;
    }
    if !failed {
        let outro = match (command, data["outcome"].as_str()) {
            ("install" | "init" | "uninstall", Some("planned")) => Some("Preview only."),
            ("uninstall", Some("handed_off")) => {
                Some("Uninstall continues in the background. Check the result file above.")
            }
            ("init" | "uninstall", _) => Some("Done."),
            _ => None,
        };
        if let Some(message) = outro {
            let _ = cliclack::outro(message);
            return;
        }
    }
    let next = data["nextSteps"][0].as_str().unwrap_or(if failed {
        "memnive status --diagnose"
    } else {
        match command {
            "install" => "cd <directory> && memnive init",
            "uninit" => "Run memnive init here to use memories again.",
            "provider add" => "memnive provider ls",
            _ => "memnive status",
        }
    });
    let message = format!(
        "{} Next: {}",
        if failed {
            "Could not complete."
        } else if data["outcome"] == "planned" || data["activation"] == "planned" {
            "Preview only."
        } else {
            "Done."
        },
        cli_admin::text(next)
    );
    if failed {
        let _ = cliclack::outro_cancel(message);
    } else {
        let _ = cliclack::outro(message);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interrupted_prompts_cancel_and_invalid_ui_state_is_reported() {
        let status = |kind| answer::<()>(Err(io::Error::from(kind))).unwrap_err().status;
        assert_eq!(status(io::ErrorKind::Interrupted), 130);
        assert_eq!(status(io::ErrorKind::InvalidInput), 78);
        assert_eq!(status(io::ErrorKind::InvalidData), 78);
    }

    #[test]
    fn paths_under_home_are_shortened_without_touching_other_paths() {
        let home = tempfile::tempdir().unwrap();
        assert_eq!(short_path(home.path(), home.path()), "~");
        assert_eq!(
            short_path(home.path(), &home.path().join(".codex/config.toml")),
            Path::new("~")
                .join(".codex")
                .join("config.toml")
                .display()
                .to_string()
        );
        let outside = home.path().with_extension("outside").join("config.toml");
        assert_eq!(
            short_path(home.path(), &outside),
            outside.display().to_string()
        );
    }

    #[cfg(unix)]
    #[test]
    fn canonical_and_noncanonical_home_paths_use_the_same_short_name() {
        let temp = tempfile::tempdir().unwrap();
        let real = temp.path().join("real");
        let alias = temp.path().join("alias");
        std::fs::create_dir(&real).unwrap();
        std::os::unix::fs::symlink(&real, &alias).unwrap();
        let suffix = Path::new(".claude/settings.json");
        let expected = Path::new("~").join(suffix).display().to_string();
        assert_eq!(short_path(&alias, &alias.join(suffix)), expected);
        assert_eq!(
            short_path(&alias, &real.canonicalize().unwrap().join(suffix)),
            expected
        );
    }
}
