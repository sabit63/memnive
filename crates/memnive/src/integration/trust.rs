use super::{Change, Error, Files, Result, checked, components, components_for_update, toml};
use super::{adapters, agent::Agent, mcp_config};
use crate::{platform::persona::PersonaSelection, providers::codex_app_server::Session};
use regex::Regex;
use serde_json::{Value, json};
use std::{collections::BTreeSet, path::Path, sync::LazyLock, time::Duration};
use tokio::sync::watch;
const EVENTS: [&str; 4] = ["userPromptSubmit", "stop", "preToolUse", "postToolUse"];

async fn list(
    session: &mut Session,
    command: &str,
    source: &Path,
    canonical_source: &Path,
    cwd: &Path,
) -> Result<Vec<Value>> {
    let response = session
        .request("hooks/list", &json!({"cwds":[cwd.display().to_string()]}))
        .await
        .map_err(|e| Error::io(format!("Codex RPC: {e:?}")))?
        .ok_or_else(|| Error::io("Codex returned no Hook definitions"))?;
    let data = response["data"]
        .as_array()
        .filter(|a| a.len() == 1)
        .ok_or_else(|| Error::io("Invalid Codex Hook response"))?;
    let entry = &data[0];
    if !entry["errors"].as_array().is_some_and(Vec::is_empty) {
        return Err(Error::io("Codex could not load Hook definitions."));
    }
    let source_text = source.to_string_lossy();
    let canonical_text = canonical_source.to_string_lossy();
    let canonical_text = canonical_text
        .strip_prefix(r"\\?\")
        .unwrap_or(&canonical_text);
    if entry["warnings"].as_array().is_some_and(|warnings| {
        warnings.iter().any(|w| {
            w.as_str().is_some_and(|w| {
                w.contains("loading hooks from both")
                    && (w.contains(source_text.as_ref()) || w.contains(canonical_text))
            })
        })
    }) {
        return Err(Error::io(
            "Codex still loads Hook definitions from both JSON and TOML in this layer.",
        ));
    }
    let mut selected = Vec::new();
    static HASH: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^sha256:[a-f0-9]{64}$").expect("valid Hook hash pattern"));
    for hook in entry["hooks"]
        .as_array()
        .ok_or_else(|| Error::io("Invalid Codex Hook response"))?
    {
        if hook["handlerType"] != "command" || hook["command"] != command {
            continue;
        }
        let Some(source_path) = hook["sourcePath"].as_str() else {
            continue;
        };
        if !std::fs::canonicalize(source_path).is_ok_and(|path| path == canonical_source) {
            continue;
        }
        let strings = [
            "key",
            "eventName",
            "sourcePath",
            "handlerType",
            "currentHash",
            "trustStatus",
        ];
        if strings.iter().any(|k| !hook[*k].is_string())
            || hook["key"].as_str() == Some("")
            || !hook["enabled"].is_boolean()
            || !hook["isManaged"].is_boolean()
            || hook.get("command").is_some_and(|v| !v.is_string())
            || !HASH.is_match(hook["currentHash"].as_str().unwrap())
            || !matches!(
                hook["trustStatus"].as_str(),
                Some("managed" | "untrusted" | "trusted" | "modified")
            )
        {
            return Err(Error::io("Invalid Codex Hook response"));
        }
        selected.push(hook.clone());
    }
    if selected.len() != EVENTS.len()
        || selected
            .iter()
            .map(|h| h["key"].as_str().unwrap())
            .collect::<BTreeSet<_>>()
            .len()
            != EVENTS.len()
        || EVENTS
            .iter()
            .any(|event| selected.iter().filter(|h| h["eventName"] == *event).count() != 1)
        || selected
            .iter()
            .any(|h| h["enabled"] != true || h["isManaged"] != false)
    {
        return Err(Error::io(
            "Expected one enabled, non-managed Memnive Hook per capture event.",
        ));
    }
    Ok(selected)
}
pub(super) async fn hooks(
    files: &Files,
    record: &Value,
    snapshots: &super::Snapshots,
    applied: &mut Vec<super::Applied>,
    changes: &mut Vec<Change>,
    signal: watch::Receiver<bool>,
    before_trust_write: impl FnOnce(&BTreeSet<String>) -> Result<()>,
) -> Result<BTreeSet<String>> {
    let id = record["integrationId"].as_str().unwrap();
    let command = super::mcp_config::hook_command(
        format!("memnive __hook --connection {id}"),
        &super::mcp_config::selection(record)?,
    );
    let locator = "user:.codex/config.toml";
    let source = files.path(record["managed"]["hook"]["locator"].as_str().unwrap())?;
    let canonical_source = std::fs::canonicalize(&source).map_err(Error::io)?;
    let config = files.path(locator)?;
    let before = changes
        .iter()
        .rev()
        .find(|c| c.locator == locator)
        .map_or(snapshots.contents[locator].as_deref(), |change| {
            change.replacement.as_deref()
        })
        .ok_or_else(|| Error::io("Codex user config is missing"))?
        .to_owned();
    let cwd = config.parent().unwrap();
    let mut environment = files.environment.clone();
    super::set_variable(&mut environment, "CODEX_HOME", cwd.display().to_string());
    let mut session = Session::start(cwd, &environment, Some(signal), Duration::from_secs(15))
        .await
        .map_err(|e| Error::io(format!("Codex RPC: {e:?}")))?;
    let result = async {
        let hooks = list(&mut session, &command, &source, &canonical_source, cwd).await?;
        let mut hashes = hooks
            .iter()
            .map(|hook| hook["currentHash"].as_str().unwrap().to_owned())
            .collect::<BTreeSet<_>>();
        let pending = hooks
            .iter()
            .filter(|h| h["trustStatus"] != "trusted")
            .cloned()
            .collect::<Vec<_>>();
        let previous = record["managed"]["hook"]["trustedHashes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str);
        let replacing = changes
            .iter()
            .any(|file| file.component == "hook" && file.action == "update");
        let obsolete = if replacing {
            previous
                .filter(|hash| !hashes.contains(*hash))
                .map(str::to_owned)
                .collect::<Vec<_>>()
        } else {
            hashes.extend(previous.map(str::to_owned));
            Vec::new()
        };
        let mut content = before.clone();
        if !obsolete.is_empty() {
            content = toml::untrust(&content, &obsolete)?;
        }
        if !pending.is_empty() {
            content = toml::trust(&content, &pending)?;
        }
        if content == before {
            return Ok(hashes);
        }
        let expected = snapshots.expected(locator, applied, changes);
        let (target, current) = files.snapshot(locator)?;
        if &target != expected || current.as_deref() != Some(&before) {
            return Err(Error::modified(id, locator, "hook"));
        }
        before_trust_write(&hashes)?;
        let target = files.write_checked(
            locator,
            &target,
            Some(&before),
            Some(&content),
            snapshots.targets[locator].state.as_ref(),
        )?;
        applied.push(super::Applied {
            index: changes.len(),
            target,
        });
        changes.push(Change {
            component: "hook".into(),
            locator: locator.into(),
            action: "update".into(),
            expected: Some(before),
            replacement: Some(content.clone()),
            managed: String::new(),
        });
        let verified = list(&mut session, &command, &source, &canonical_source, cwd).await?;
        if verified.iter().any(|h| {
            h["trustStatus"] != "trusted"
                || !hooks.iter().any(|original| {
                    original["key"] == h["key"] && original["currentHash"] == h["currentHash"]
                })
        }) {
            return Err(Error::io("Codex Hook trust verification failed."));
        }
        Ok(hashes)
    }
    .await;
    session.close().await;
    let hashes = result?;
    let updating_skills = changes.iter().any(|file| file.component == "skills");
    checked(
        files,
        record,
        &components_for_update(components(record), updating_skills),
    )?;
    Ok(hashes)
}
pub(super) async fn test_mcp(
    files: &Files,
    record: &Value,
    signal: &watch::Receiver<bool>,
) -> Result<()> {
    #[cfg(not(windows))]
    let mut command =
        crate::providers::codex_app_server::unix_command("memnive", &files.environment)
            .map_err(Error::io)?;
    #[cfg(windows)]
    let mut command = {
        let mut command = tokio::process::Command::new(files.serve_program());
        command.env_clear().envs(&files.environment);
        command
    };
    let agent = adapters::agent(record["adapterId"].as_str().unwrap_or_default())?;
    let selection = mcp_config::selection(record)?;
    if agent == Agent::Codex {
        command
            .arg(mcp_config::SERVE)
            .env(mcp_config::MCP_HOST, agent.name());
        match &selection {
            PersonaSelection::Inherit => {}
            PersonaSelection::Disabled => {
                command.env("MEMNIVE_PERSONA", "");
            }
            PersonaSelection::Explicit(id) => {
                command.env("MEMNIVE_PERSONA", id);
            }
        }
    } else {
        if agent == Agent::ClaudeCode {
            command.args(mcp_config::CLAUDE_ARGS);
            if files
                .variable("CLAUDE_PROJECT_DIR")
                .is_none_or(str::is_empty)
            {
                command.env(
                    "CLAUDE_PROJECT_DIR",
                    std::path::absolute(&files.home).map_err(Error::io)?,
                );
            }
        } else {
            command.args(agent.json_mcp().expect("directory MCP adapter").args);
        }
        command.args(mcp_config::persona_args(&selection));
    }
    let timeout = Duration::from_secs(if cfg!(windows) { 180 } else { 30 });
    let mut session = Session::spawn(command, Some(signal.clone()), timeout, true)
        .await
        .map_err(|e| Error::io(format!("MCP: {e:?}")))?;
    let result=async{
        let result=session.request("initialize",&json!({"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"memnive-integration-test","version":"1"}})).await.map_err(|e|Error::io(format!("MCP: {e:?}")))?.ok_or_else(||Error::io("Memnive MCP returned an invalid JSON-RPC result."))?;
        if result["serverInfo"]["name"]!="memnive"{return Err(Error::io("Memnive MCP returned unexpected server information."));}
        session.notify("notifications/initialized").await.map_err(|e|Error::io(format!("MCP: {e:?}")))?;
        let tools=session.request("tools/list",&json!({})).await.map_err(|e|Error::io(format!("MCP: {e:?}")))?.ok_or_else(||Error::io("Memnive MCP returned an invalid JSON-RPC result."))?;
        if !tools["tools"].as_array().is_some_and(|tools| {
            tools.len() == 3
                && ["memory_read", "memory_write", "memory_forget"]
                    .iter()
                    .all(|name| tools.iter().any(|tool| tool["name"] == *name))
        }) {
            return Err(Error::io("Memnive MCP returned an unexpected tool list."));
        }
        let status=session.request("tools/call",&json!({"name":"memory_read","arguments":{"action":"session"}})).await.map_err(|e|Error::io(format!("MCP: {e:?}")))?.ok_or_else(||Error::io("Memnive MCP returned an invalid JSON-RPC result."))?;
        if !valid_mcp_memory_status(&status) {
            return Err(Error::io("Memnive MCP returned an invalid memory status."));
        }
        Ok(())
    }.await;
    session.close().await;
    result
}

pub(crate) fn valid_mcp_memory_status(status: &Value) -> bool {
    status["isError"] != true
        && status["content"]
            .as_array()
            .and_then(|content| content.first())
            .is_some_and(|first| {
                first["type"] == "text"
                    && first["text"].as_str().is_some_and(|text| !text.is_empty())
            })
}

#[cfg(test)]
mod tests {
    use super::super::host_cli::codex_version;
    use super::{json, valid_mcp_memory_status};

    #[cfg(unix)]
    #[tokio::test]
    async fn host_probes_require_absolute_path_entries() {
        use std::os::unix::fs::PermissionsExt;
        let bin = tempfile::tempdir().unwrap();
        let mut files = super::Files {
            home: bin.path().to_owned(),
            environment: [
                (
                    "PATH".into(),
                    format!(".:{}:relative:", bin.path().display()),
                ),
                ("EXPECTED_PATH".into(), bin.path().display().to_string()),
            ]
            .into(),
        };
        let program = bin.path().join("codex");
        std::fs::write(
            &program,
            "#!/bin/sh\n[ \"$PATH\" = \"$EXPECTED_PATH\" ] && echo 'codex-cli 1.2.3'\n",
        )
        .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
        let (_stop, signal) = tokio::sync::watch::channel(false);
        assert_eq!(codex_version(&files, &signal).await.unwrap(), "1.2.3");
        files
            .environment
            .insert("PATH".into(), ".:relative:".into());
        let record = json!({"integrationId":"test"});
        for (result, name) in [
            (codex_version(&files, &signal).await.map(drop), "codex"),
            (super::test_mcp(&files, &record, &signal).await, "memnive"),
        ] {
            let error = result.unwrap_err();
            assert_eq!(
                error.details["cause"],
                format!("{name} is not in an absolute PATH entry")
            );
        }
    }

    #[tokio::test]
    async fn detect_version_observes_shutdown_while_codex_is_running() {
        use super::super::Files;
        use std::{collections::BTreeMap, fs, time::Duration};
        use tokio::sync::watch;
        let bin = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let program = bin.path().join("codex");
            fs::write(&program, "#!/bin/sh\nexec /bin/sleep 10\n").unwrap();
            fs::set_permissions(program, fs::Permissions::from_mode(0o700)).unwrap();
        }
        #[cfg(windows)]
        fs::write(
            bin.path().join("codex.cmd"),
            "@echo off\r\n:wait\r\ngoto wait\r\n",
        )
        .unwrap();
        let files = Files {
            home: bin.path().into(),
            environment: BTreeMap::from([("PATH".into(), bin.path().display().to_string())]),
        };
        let (stop, signal) = watch::channel(false);
        let error = tokio::time::timeout(Duration::from_secs(2), async {
            // Poll detection first so its child has started before sending shutdown.
            let (result, ()) = tokio::join!(
                biased;
                codex_version(&files, &signal),
                async { stop.send(true).unwrap(); }
            );
            result.unwrap_err()
        })
        .await
        .expect("cancellation must wake the version check before its timeout");
        assert_eq!(error.details["cause"], "Integration operation cancelled");
    }

    #[test]
    fn memory_status_requires_a_successful_text_content_block() {
        for result in [
            json!({"isError":true,"content":[{"type":"text","text":"Error"}]}),
            json!({"isError":false,"content":[]}),
            json!({"content":{"0":{"type":"text","text":"Connection status"}}}),
            json!({"content":[{"type":"image","text":"First"},{"type":"text","text":"Second"}]}),
            json!({"content":[{"type":"text","text":""}]}),
            json!({"content":[{"type":"text","text":24}]}),
        ] {
            assert!(!valid_mcp_memory_status(&result), "{result}");
        }
        for result in [
            json!({"isError":false,"content":[{"type":"text","text":"Connection status"}]}),
            json!({"content":[{"type":"text","text":"Connection status"}]}),
        ] {
            assert!(valid_mcp_memory_status(&result), "{result}");
        }
    }
}
