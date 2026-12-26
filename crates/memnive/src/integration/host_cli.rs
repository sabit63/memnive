//! Agent CLI commands, subprocess lifetime and host version checks.
#[cfg(windows)]
use super::process_tree;
use super::{Change, Error, Files, Result, adapters, cancelled, claude_config_dir, same_content};
use regex::Regex;
use serde_json::json;
#[cfg(windows)]
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use tokio::sync::watch;

/// Executable names Claude Code installs under. Windows process creation adds
/// only `.exe`, so npm's `claude.cmd` shim is named explicitly.
const CLAUDE_EXECUTABLES: &[&str] = if cfg!(windows) {
    &["claude.exe", "claude.cmd"]
} else {
    &["claude"]
};
/// The Windows directory, only as an absolute path. A relative one would
/// resolve against the working directory.
#[cfg(windows)]
fn system_root() -> Option<PathBuf> {
    std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .filter(|root| root.is_absolute())
}
/// Resolve the executable and restrict the PATH seen by its child processes.
pub(crate) fn command_from_path(
    path: &str,
    candidates: &[&str],
) -> Option<tokio::process::Command> {
    let executable = crate::platform::find_program(path.as_ref(), candidates)?;
    let mut command = tokio::process::Command::new(executable);
    command.env_clear().env(
        "PATH",
        crate::platform::absolute_path_entries(path.as_ref()),
    );
    Some(command)
}

fn host_command(files: &Files, name: &str, candidates: &[&str]) -> Result<tokio::process::Command> {
    let path = files
        .variable("PATH")
        .ok_or_else(|| Error::io(format!("{name} CLI PATH is unavailable")))?;
    let mut command = command_from_path(path, candidates)
        .ok_or_else(|| Error::io(format!("{name} CLI was not found in the configured PATH")))?;
    command
        .env("HOME", &files.home)
        // npm's claude.cmd starts node by bare name, and cmd.exe looks in the
        // working directory before PATH.
        .current_dir(&files.home)
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        // Windows programs find the profile through USERPROFILE, not HOME, so
        // Claude Code would otherwise write to the real profile. The node that
        // runs npm's shim also aborts in its CSPRNG setup without SystemRoot.
        command.env("USERPROFILE", &files.home);
        crate::platform::skip_working_directory_lookup(&mut command);
        if let Some(root) = system_root() {
            command.env("SystemRoot", root);
        }
        for name in ["TEMP", "TMP"] {
            if let Some(value) = files
                .variable(name)
                .filter(|value| Path::new(value).is_absolute())
            {
                command.env(name, value);
            }
        }
    }
    Ok(command)
}
pub(super) fn claude_command(files: &Files) -> Result<tokio::process::Command> {
    let mut command = host_command(files, "Claude", CLAUDE_EXECUTABLES)?;
    if let Some(config) =
        claude_config_dir(&files.environment, std::env::current_dir()).map_err(Error::io)?
    {
        command.env("CLAUDE_CONFIG_DIR", config);
    }
    Ok(command)
}
pub(super) async fn claude_output(
    files: &Files,
    args: &[&str],
    seconds: u64,
    signal: Option<&watch::Receiver<bool>>,
) -> Result<std::process::Output> {
    let mut command = claude_command(files)?;
    command.args(args);
    agent_output(command, "Claude", seconds, signal).await
}

async fn agent_output(
    command: tokio::process::Command,
    agent: &str,
    seconds: u64,
    signal: Option<&watch::Receiver<bool>>,
) -> Result<std::process::Output> {
    let Some(signal) = signal else {
        return wait_for_output(command, agent, seconds).await;
    };
    let mut signal = signal.clone();
    cancelled(&signal)?;
    tokio::select! {
        result = wait_for_output(command, agent, seconds) => result,
        _ = signal.changed() => Err(Error::io("Integration operation cancelled")),
    }
}

async fn wait_for_output(
    mut command: tokio::process::Command,
    agent: &str,
    seconds: u64,
) -> Result<std::process::Output> {
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    // Created suspended, so that it is in its Job Object before it can start
    // anything; see process_tree. The Worker has no console, so suppress a
    // console window as well.
    #[cfg(windows)]
    command.creation_flags(0x0800_0000 | 0x0000_0004);
    let mut child = command.spawn().map_err(Error::io)?;
    // Dropping the tree, on an error, a timeout or a cancellation or when this
    // future is dropped, ends every process the CLI started. After an exit
    // whose output has closed, it is released instead.
    #[cfg(windows)]
    let mut tree = Some(process_tree::ProcessTree::start(&child).map_err(Error::io)?);
    let mut stdout = child.stdout.take().expect("stdout is piped");
    let mut stderr = child.stderr.take().expect("stderr is piped");
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let deadline = tokio::time::sleep(std::time::Duration::from_secs(seconds));
    tokio::pin!(deadline);
    let status = {
        // The pipes are read while waiting, so the CLI never blocks on a full one.
        let reading = async {
            use tokio::io::AsyncReadExt;
            let (read_out, read_err) =
                tokio::join!(stdout.read_to_end(&mut out), stderr.read_to_end(&mut err));
            read_out.and(read_err).map(drop)
        };
        tokio::pin!(reading);
        let mut read = false;
        let status = loop {
            tokio::select! {
                result = &mut reading, if !read => {
                    read = true;
                    result.map_err(Error::io)?;
                }
                status = child.wait() => break status.map_err(Error::io)?,
                () = &mut deadline => return Err(Error::io(format!("{agent} CLI timed out"))),
            }
        };
        if !read {
            // The CLI has exited, and its output normally ends with it. If a
            // process it started still holds the pipes, end the tree so they
            // close (Windows), or stop waiting (elsewhere). What the CLI wrote
            // is kept.
            // Only the Windows tree release below reads `read` from here.
            #[cfg_attr(
                not(windows),
                allow(
                    unused_assignments,
                    reason = "only Windows checks whether pipe reading completed before releasing the process tree"
                )
            )]
            if let Ok(result) =
                tokio::time::timeout(std::time::Duration::from_millis(500), &mut reading).await
            {
                result.map_err(Error::io)?;
                read = true;
            } else {
                #[cfg(windows)]
                drop(tree.take());
                if let Ok(result) =
                    tokio::time::timeout(std::time::Duration::from_secs(2), &mut reading).await
                {
                    result.map_err(Error::io)?;
                }
            }
        }
        // An exit with its output closed, whatever its code: a helper the CLI
        // deliberately left running, which may be writing Claude Code's
        // files, is not ended.
        #[cfg(windows)]
        if read && let Some(tree) = tree.take() {
            tree.release();
        }
        status
    };
    Ok(std::process::Output {
        status,
        stdout: out,
        stderr: err,
    })
}

/// Compare up to four numeric components. A missing component counts as zero,
/// and the suffix on a Codex version does not affect compatibility.
fn version(version: &str) -> Option<[u64; 4]> {
    static VERSION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^[0-9]+(?:\.[0-9]+){0,3}(?:[-+][A-Za-z0-9.-]+)?$")
            .expect("valid host version pattern")
    });
    if !VERSION.is_match(version) {
        return None;
    }
    let mut parts = [0; 4];
    let numbers = version.split(['-', '+']).next()?;
    for (part, number) in parts.iter_mut().zip(numbers.split('.')) {
        *part = number.parse().ok()?;
    }
    Some(parts)
}

pub(super) async fn codex_version(files: &Files, signal: &watch::Receiver<bool>) -> Result<String> {
    const MINIMUM: &str = "0.154.0";
    let mut command =
        crate::providers::codex_app_server::command(&files.environment).map_err(Error::io)?;
    command.arg("--version").kill_on_drop(true);
    #[cfg(windows)]
    {
        crate::platform::skip_working_directory_lookup(&mut command);
    }
    let output = agent_output(command, "Codex", 10, Some(signal)).await?;
    cancelled(signal)?;
    if !output.status.success() {
        return Err(Error::new(
            "AGENT_HOST_VERSION_UNSUPPORTED",
            "Codex CLI version detection is unavailable.",
        ));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    static VERSION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?m)\bcodex(?:-cli)?\s+([0-9]+(?:\.[0-9]+){0,3}(?:[-+][A-Za-z0-9.-]+)?)")
            .expect("valid Codex version pattern")
    });
    let host_version = VERSION
        .captures(&text)
        .map(|c| c[1].to_owned())
        .ok_or_else(|| {
            Error::new(
                "AGENT_HOST_VERSION_UNSUPPORTED",
                "The detected agent host version is unsupported.",
            )
        })?;
    let current = version(&host_version).ok_or_else(|| {
        Error::with(
            "AGENT_HOST_VERSION_UNSUPPORTED",
            "The detected agent host version is unsupported.",
            json!({"hostVersion":host_version}),
        )
    })?;
    if current < version(MINIMUM).expect("valid minimum Codex version") {
        return Err(Error::with(
            "AGENT_HOST_VERSION_UNSUPPORTED",
            "The detected agent host version is below the adapter minimum.",
            json!({"hostVersion":host_version,"minimumHostVersion":MINIMUM}),
        ));
    }
    Ok(host_version)
}

pub(super) async fn agy_version(files: &Files, signal: &watch::Receiver<bool>) -> Result<String> {
    const MINIMUM: &str = "1.5.22";
    let candidates: &[&str] = if cfg!(windows) {
        &["agy.exe", "agy.cmd"]
    } else {
        &["agy"]
    };
    let output = async {
        let mut command = host_command(files, "Antigravity", candidates)?;
        command.arg("--version");
        agent_output(command, "Antigravity", 10, Some(signal)).await
    }
    .await
    .map_err(|error| {
        Error::with(
            "AGENT_HOST_VERSION_UNSUPPORTED",
            "Antigravity CLI version detection failed.",
            json!({"cause":error.message,"minimumHostVersion":MINIMUM}),
        )
    })?;
    let text = String::from_utf8_lossy(&output.stdout);
    let detected = text.trim();
    if output.status.success()
        && detected.split('.').count() == 3
        && detected.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        && let Some(parts) = version(detected)
    {
        if parts >= version(MINIMUM).expect("valid minimum Antigravity CLI version") {
            return Ok(detected.into());
        }
        return Err(Error::with(
            "AGENT_HOST_VERSION_UNSUPPORTED",
            "Antigravity CLI is below the adapter minimum.",
            json!({"hostVersion":detected,"minimumHostVersion":MINIMUM}),
        ));
    }
    Err(Error::with(
        "AGENT_HOST_VERSION_UNSUPPORTED",
        "The Antigravity CLI version output is unsupported.",
        json!({"minimumHostVersion":MINIMUM}),
    ))
}

pub(super) async fn claude_version(
    files: &Files,
    signal: &watch::Receiver<bool>,
) -> Result<String> {
    const MINIMUM: &str = "2.1.163";
    let output = claude_output(files, &["--version"], 10, Some(signal))
        .await
        .map_err(|e| {
            Error::with(
                "AGENT_HOST_VERSION_UNSUPPORTED",
                "Claude Code version detection failed.",
                json!({"cause":e.message,"minimumHostVersion":MINIMUM}),
            )
        })?;
    let text = String::from_utf8_lossy(&output.stdout);
    static VERSION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(\d+(?:\.\d+){1,3})\s+\(Claude Code\)").expect("valid Claude version pattern")
    });
    let detected = VERSION
        .captures(&text)
        .filter(|_| output.status.success())
        .map(|c| c[1].to_owned());
    if let Some(detected) = detected {
        let minimum = version(MINIMUM).expect("valid minimum Claude Code version");
        if version(&detected).is_some_and(|current| current >= minimum) {
            return Ok(detected);
        }
        return Err(Error::with(
            "AGENT_HOST_VERSION_UNSUPPORTED",
            "Claude Code is below the adapter minimum.",
            json!({"hostVersion":detected,"minimumHostVersion":MINIMUM}),
        ));
    }
    Err(Error::with(
        "AGENT_HOST_VERSION_UNSUPPORTED",
        "The Claude Code version output is unsupported.",
        json!({"minimumHostVersion":MINIMUM}),
    ))
}

pub(super) async fn change_mcp(
    files: &Files,
    change: &Change,
    signal: Option<&watch::Receiver<bool>>,
) -> Result<()> {
    let current = files.read(adapters::CLAUDE_MCP)?;
    if same_content(
        adapters::CLAUDE_MCP,
        current.as_deref(),
        change.replacement.as_deref(),
    )? {
        return Ok(());
    }
    if !same_content(
        adapters::CLAUDE_MCP,
        current.as_deref(),
        change.expected.as_deref(),
    )? {
        return Err(Error::modified("", adapters::CLAUDE_MCP, "mcp"));
    }
    // Claude add-json cannot replace a user entry. Read back both operations,
    // including on cancellation, so a failed registration can restore the old entry.
    if let (Some(previous), Some(next)) = (&change.expected, &change.replacement) {
        apply_mcp(files, None, signal).await?;
        if let Err(error) = apply_mcp(files, Some(next), signal).await {
            if files.read(adapters::CLAUDE_MCP)?.is_none() {
                apply_mcp(files, Some(previous), None).await?;
            }
            return Err(error);
        }
        return Ok(());
    }
    apply_mcp(files, change.replacement.as_deref(), signal).await
}

async fn apply_mcp(
    files: &Files,
    entry: Option<&str>,
    signal: Option<&watch::Receiver<bool>>,
) -> Result<()> {
    let args = if let Some(entry) = entry {
        vec!["mcp", "add-json", "--scope", "user", "memnive", entry]
    } else {
        vec!["mcp", "remove", "memnive", "--scope", "user"]
    };
    let result = claude_output(files, &args, 20, signal).await;
    // Even timeout, cancellation, spawn errors, and non-zero exits require a
    // readback. The subprocess can have committed before it was interrupted.
    let actual = files.read(adapters::CLAUDE_MCP)?;
    if same_content(adapters::CLAUDE_MCP, actual.as_deref(), entry)? {
        return Ok(());
    }
    Err(Error::with(
        "INTEGRATION_APPLY_FAILED",
        "Claude MCP state does not match the requested change.",
        // CLI diagnostics can echo user configuration or credentials. Persist only
        // the exit status; readback above is authoritative even on failure.
        json!({
            "exitCode":result.ok().and_then(|output| output.status.code()),
            "remediation":"Check the entry with claude mcp get memnive, then retry the command."
        }),
    ))
}

#[cfg(test)]
mod tests {
    use super::version;

    #[test]
    fn host_versions_compare_numeric_components_and_ignore_suffixes() {
        assert_eq!(version("0.154"), Some([0, 154, 0, 0]));
        assert_eq!(version("0.154.0-beta.2"), version("0.154"));
        assert_eq!(version("2.1.163.4+build"), Some([2, 1, 163, 4]));
        assert!(version("2.10").unwrap() > version("2.1.163").unwrap());
        for invalid in ["", "1..0", "1.2.3.4.5", "18446744073709551616"] {
            assert_eq!(version(invalid), None, "{invalid}");
        }
    }
}
