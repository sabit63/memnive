//! Read-only CLI diagnostics. Reuse integration list ownership checks without a Worker.
use super::*;
use crate::{directory_settings, integration};

/// Called only after the Worker reports that the integration is ready.
pub fn stale_components(
    home: &Path,
    record: &Value,
    environment: &BTreeMap<String, String>,
) -> Result<Vec<String>, Value> {
    integration::claude_stale_components(
        &integration::Files {
            home: home.into(),
            environment: environment.clone(),
        },
        record,
    )
    .map_err(|error| error.envelope(uuid::Uuid::now_v7()))
}

pub async fn status(
    home: &Path,
    directory: &Path,
    environment: &BTreeMap<String, String>,
) -> io::Result<Option<Value>> {
    status_at(
        home,
        directory,
        environment,
        chrono::Utc::now().timestamp_millis(),
    )
    .await
}

async fn status_at(
    home: &Path,
    directory: &Path,
    environment: &BTreeMap<String, String>,
    now: i64,
) -> io::Result<Option<Value>> {
    let files = integration::Files {
        home: home.into(),
        environment: environment.clone(),
    };
    collect(&files, directory, &integrations(home)?, now)
}

pub(super) fn collect(
    files: &integration::Files,
    directory: &Path,
    records: &[Value],
    now: i64,
) -> io::Result<Option<Value>> {
    let home = &files.home;
    let environment = &files.environment;
    let records = records
        .iter()
        .filter(|r| r["adapterId"] == Agent::ClaudeCode.name())
        .collect::<Vec<_>>();
    // Read as the integration runtime reads it, so both see the same files.
    let config = integration::claude_config_dir(environment, Ok(directory.into()))?;
    let absolute = |path: PathBuf| {
        if path.is_absolute() {
            path
        } else {
            directory.join(path)
        }
    };
    let user_mcp = config
        .clone()
        .unwrap_or_else(|| absolute(home.into()))
        .join(".claude.json");
    let settings = config
        .unwrap_or_else(|| absolute(home.join(".claude")))
        .join("settings.json");
    let mut checks = diagnostics::rejection_checks(home, Agent::ClaudeCode, now);
    if !records.is_empty() {
        if let Some(value) = read_json(&user_mcp, &mut checks)
            && let Some(projects) = value["projects"].as_object()
        {
            for (project, value) in projects {
                if value["mcpServers"].get("memnive").is_some() {
                    checks.push(json!({"id":"claude-code.mcp.other-scope","state":"warning","path":user_mcp,"project":project,"message":"Another scope defines the memnive MCP server; check for duplicate or overriding connections."}));
                }
            }
        }
        for ancestor in directory.ancestors() {
            let path = ancestor.join(".mcp.json");
            if let Some(value) = read_json(&path, &mut checks)
                && value["mcpServers"].get("memnive").is_some()
            {
                checks.push(json!({"id":"claude-code.mcp.other-scope","state":"warning","path":path,"message":"Project scope defines the memnive MCP server; check for duplicate or overriding connections."}));
            }
        }
        if let Some(value) = read_json(&settings, &mut checks)
            && value["disableAllHooks"] == true
        {
            checks.push(json!({"id":"claude-code.hooks.disabled","state":"warning","path":settings,"message":"disableAllHooks is true; Claude Code will not run Memnive Hooks."}));
        }
    }
    let mut items = Vec::new();
    for record in records {
        let item = diagnostics::integration_item(files, record, Agent::ClaudeCode, &mut checks);
        let id = record["integrationId"]
            .as_str()
            .expect("validated integration id");
        // Only checked for a ready integration. An unreadable settings.json
        // is reported by the checks above.
        if item["state"] == "ready"
            && let Ok(Some((recorded, expected))) =
                integration::claude_hook_program_mismatch(files, id)
        {
            // This command's PATH decides here; the Worker that rewrites the
            // hooks may have been started with another one.
            checks.push(json!({"id":"claude-code.hooks.program","state":"warning","integrationId":id,"path":settings,"message":format!("Claude Code hooks run `{recorded} __hook`, which Git Bash cannot start when `{expected}` is the only Memnive program on PATH. Run memnive worker stop --yes so that the next command starts the Worker with this PATH, then run memnive install --agent claude-code.")}));
        }
        items.push(item);
    }
    let permission = match directory_settings::resolve_memnive(home, directory) {
        Ok(Some(resolved)) => {
            json!({"initialized":true,"path":resolved.matched,"enabled":resolved.enabled,"access":resolved.settings.access})
        }
        Ok(None) => json!({"initialized":false}),
        Err(error) => {
            checks.push(json!({"id":"claude-code.directory","state":"error","message":error.to_string(),"path":home.join(".memnive/directories.v1.json")}));
            json!({"initialized":null,"state":"invalid"})
        }
    };
    if items.is_empty() && checks.is_empty() && permission["initialized"] == false {
        return Ok(None);
    }
    Ok(Some(
        json!({"integrations":items,"directory":permission,"checks":checks}),
    ))
}
fn read_json(path: &Path, checks: &mut Vec<Value>) -> Option<Value> {
    let result =
        fs::read(path).and_then(|bytes| serde_json::from_slice(&bytes).map_err(io::Error::other));
    match result {
        Ok(value) => Some(value),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => {
            checks.push(json!({"id":"claude-code.configuration","state":"warning","path":path,"message":format!("Could not read Claude Code configuration: {error}")}));
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::diagnostics::REJECTION_WINDOW_MS;
    use super::*;
    use crate::{
        capture::{RejectionReason, Store},
        platform::directories::DirectoryStore,
    };
    #[tokio::test]
    async fn status_warns_for_each_recent_rejection_without_integrations_or_permissions() {
        let home = tempfile::tempdir().unwrap();
        let env = BTreeMap::new();
        let now = 1_800_000_000_000;
        assert!(
            status_at(home.path(), home.path(), &env, now)
                .await
                .unwrap()
                .is_none()
        );
        assert!(!home.path().join(".memnive").exists());
        let store = Store::for_home(home.path()).unwrap();
        store
            .record_rejection(
                "claude-code",
                RejectionReason::MissingPromptId,
                now - REJECTION_WINDOW_MS,
            )
            .unwrap();
        store
            .record_rejection(
                "claude-code",
                RejectionReason::MissingPromptId,
                now - REJECTION_WINDOW_MS,
            )
            .unwrap();
        store
            .record_rejection("claude-code", RejectionReason::InvalidEvent, now)
            .unwrap();
        let path = home.path().join(".memnive/capture/rejections.json");
        let before = fs::read(&path).unwrap();
        let result = status_at(home.path(), home.path(), &env, now)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(result["directory"]["initialized"], false);
        let checks = result["checks"].as_array().unwrap();
        assert_eq!(checks.len(), 2);
        for check in checks {
            assert_eq!(check["id"], "claude-code.capture.dropped");
            assert_eq!(check["state"], "warning");
            assert!(check["message"].as_str().unwrap().contains("Claude Code"));
            if check["rejectionReason"] == "missingPromptId" {
                assert_eq!(check["reason"], "AGENT_HOST_VERSION_UNSUPPORTED");
                assert_eq!(check["remediationCommand"], "claude update");
                assert_eq!(check["count"], 2);
                assert_eq!(check["lastAt"], now - REJECTION_WINDOW_MS);
                assert!(check["message"].as_str().unwrap().contains("prompt_id"));
            } else {
                assert_eq!(check["rejectionReason"], "invalidEvent");
                assert!(check.get("reason").is_none());
                assert!(check.get("remediationCommand").is_none());
                assert_eq!(check["count"], 1);
                assert_eq!(check["lastAt"], now);
            }
        }
        assert_eq!(fs::read(&path).unwrap(), before);
        assert!(!home.path().join(".memnive/run").exists());
    }

    #[tokio::test]
    async fn unreadable_rejections_warn_without_failing_the_other_checks() {
        let home = tempfile::tempdir().unwrap();
        let store = Store::for_home(home.path()).unwrap();
        store
            .record_rejection("claude-code", RejectionReason::InvalidEvent, 0)
            .unwrap();
        fs::write(home.path().join(".memnive/capture/rejections.json"), "{}").unwrap();
        let result = status_at(home.path(), home.path(), &BTreeMap::new(), 0)
            .await
            .unwrap()
            .unwrap();
        let checks = result["checks"].as_array().unwrap();
        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0]["id"], "claude-code.capture.dropped");
        assert_eq!(checks[0]["state"], "warning");
        assert!(
            checks[0]["message"]
                .as_str()
                .unwrap()
                .contains("CAPTURE_INVALID_FILE")
        );
    }

    #[tokio::test]
    async fn status_ignores_old_rejections_and_other_sources() {
        let home = tempfile::tempdir().unwrap();
        let env = BTreeMap::new();
        let now = 1_800_000_000_000;
        let store = Store::for_home(home.path()).unwrap();
        for reason in [
            RejectionReason::MissingPromptId,
            RejectionReason::InvalidEvent,
        ] {
            store
                .record_rejection("claude-code", reason, now - REJECTION_WINDOW_MS - 1)
                .unwrap();
            store.record_rejection("codex", reason, now).unwrap();
        }
        assert!(
            status_at(home.path(), home.path(), &env, now)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn status_ignores_host_configuration_without_claude_records() {
        let home = tempfile::tempdir().unwrap();
        let project = home.path().join("project");
        fs::create_dir(&project).unwrap();
        fs::create_dir(home.path().join(".claude")).unwrap();
        let settings = home.path().join(".claude/settings.json");
        let user_mcp = home.path().join(".claude.json");
        let project_mcp = home.path().join(".mcp.json");
        fs::write(&settings, r#"{"disableAllHooks":true}"#).unwrap();
        fs::write(
            &user_mcp,
            r#"{"projects":{"other":{"mcpServers":{"memnive":{}}}}}"#,
        )
        .unwrap();
        fs::write(&project_mcp, r#"{"mcpServers":{"memnive":{}}}"#).unwrap();
        for invalid in [false, true] {
            if invalid {
                for path in [&settings, &user_mcp, &project_mcp] {
                    fs::write(path, "{invalid").unwrap();
                }
            }
            assert!(
                status_at(home.path(), &project, &BTreeMap::new(), 0)
                    .await
                    .unwrap()
                    .is_none()
            );
        }
        DirectoryStore::for_home(home.path())
            .unwrap()
            .upsert(None, home.path(), true, &MemoryAccess::default())
            .unwrap();
        let result = status_at(home.path(), &project, &BTreeMap::new(), 0)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(result["directory"]["enabled"], true);
        assert_eq!(result["checks"], json!([]));
    }

    #[tokio::test]
    async fn status_reads_custom_claude_scopes_hooks_and_inherited_permissions_without_writing() {
        let home = tempfile::tempdir().unwrap();
        let project = home.path().join("project");
        fs::create_dir(&project).unwrap();
        let custom = home.path().join("custom");
        fs::create_dir(&custom).unwrap();
        let mut task = crate::integration::test_support::claude_task(home.path());
        crate::platform::ensure_private_directory(&home.path().join(".memnive")).unwrap();
        task.catalog = home.path().join(".memnive/integrations.v1.json");
        task.input["components"] = json!(["mcp"]);
        task.files
            .environment
            .insert("CLAUDE_CONFIG_DIR".into(), custom.display().to_string());
        let environment = task.files.environment.clone();
        let (_sender, signal) = tokio::sync::watch::channel(false);
        let result = integration::run(task, signal).await;
        assert_eq!(result.reply["ok"], true, "{}", result.reply);
        fs::write(
            custom.join(".claude.json"),
            json!({"projects":{"/other":{"mcpServers":{"memnive":{}}}},"mcpServers":{"memnive":{"type":"stdio","command":"memnive","args":["serve","--host","claude-code"]}}}).to_string(),
        )
        .unwrap();
        fs::write(custom.join("settings.json"), r#"{"disableAllHooks":true}"#).unwrap();
        fs::write(
            project.join(".mcp.json"),
            r#"{"mcpServers":{"memnive":{}}}"#,
        )
        .unwrap();
        let store = DirectoryStore::for_home(home.path()).unwrap();
        store
            .upsert(
                None,
                home.path(),
                true,
                &MemoryAccess {
                    read_scopes: vec!["common".into()],
                    ..Default::default()
                },
            )
            .unwrap();
        let files = [
            custom.join(".claude.json"),
            custom.join("settings.json"),
            project.join(".mcp.json"),
            home.path().join(".memnive/directories.v1.json"),
        ];
        let before = files
            .iter()
            .map(|p| fs::read(p).unwrap())
            .collect::<Vec<_>>();
        let result = status(home.path(), &project, &environment)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(result["directory"]["enabled"], true);
        assert_eq!(
            result["directory"]["access"]["readScopes"],
            json!(["common"])
        );
        assert_eq!(result["checks"].as_array().unwrap().len(), 3);
        for (path, bytes) in files.iter().zip(before) {
            assert_eq!(fs::read(path).unwrap(), bytes);
        }
        assert!(!home.path().join(".claude").exists());
    }
    #[tokio::test]
    async fn status_reports_disabled_uninitialized_and_invalid_directory_permissions() {
        let home = tempfile::tempdir().unwrap();
        fs::write(
            home.path().join(".claude.json"),
            r#"{"projects":{"x":{"mcpServers":{"memnive":{}}}}}"#,
        )
        .unwrap();
        // Bind the environment across awaits.
        let env = BTreeMap::new();
        assert!(
            status(home.path(), home.path(), &env)
                .await
                .unwrap()
                .is_none()
        );
        DirectoryStore::for_home(home.path())
            .unwrap()
            .upsert(None, home.path(), false, &MemoryAccess::default())
            .unwrap();
        assert_eq!(
            status(home.path(), home.path(), &env)
                .await
                .unwrap()
                .unwrap()["directory"]["enabled"],
            false
        );
        fs::write(home.path().join(".memnive/directories.v1.json"), "{}").unwrap();
        assert_eq!(
            status(home.path(), home.path(), &env)
                .await
                .unwrap()
                .unwrap()["checks"][0]["state"],
            "error"
        );
    }
    #[tokio::test]
    async fn status_reuses_list_ownership_and_recorded_host_version() {
        let home = tempfile::tempdir().unwrap();
        let mut task = crate::integration::test_support::claude_task(home.path());
        task.input["components"]
            .as_array_mut()
            .unwrap()
            .push(json!("skills"));
        // Write the catalog where status reads it. A copy would not keep the
        // private ACL that Windows checks on read.
        crate::platform::ensure_private_directory(&home.path().join(".memnive")).unwrap();
        task.catalog = home.path().join(".memnive/integrations.v1.json");
        let env = task.files.environment.clone();
        let (_sender, signal) = tokio::sync::watch::channel(false);
        let result = integration::run(task, signal).await;
        assert_eq!(result.reply["ok"], true, "{}", result.reply);
        let result = status(home.path(), home.path(), &env)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(result["integrations"][0]["state"], "ready");
        assert_eq!(result["integrations"][0]["hostVersion"], "2.1.322");
        assert_eq!(result["integrations"][0]["ownership"]["hook"], "ready");
        assert_eq!(result["integrations"][0]["ownership"]["skills"], "ready");
        fs::write(
            home.path().join(".claude/skills/memnive-save/SKILL.md"),
            "edited",
        )
        .unwrap();
        fs::write(home.path().join(".claude/settings.json"), "{}").unwrap();
        let result = status(home.path(), home.path(), &env)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(result["integrations"][0]["state"], "modified");
        assert_eq!(result["integrations"][0]["ownership"]["hook"], "modified");
        assert_eq!(result["integrations"][0]["ownership"]["mcp"], "ready");
        assert_eq!(result["integrations"][0]["ownership"]["skills"], "modified");
    }
    #[cfg(windows)]
    #[tokio::test]
    async fn status_warns_about_a_bare_hook_where_only_the_shim_is_installed() {
        fn hook_warning(result: &Value) -> Option<&str> {
            result["checks"]
                .as_array()
                .unwrap()
                .iter()
                .find(|check| check["id"] == "claude-code.hooks.program")?["message"]
                .as_str()
        }

        let home = tempfile::tempdir().unwrap();
        let mut task = crate::integration::test_support::claude_task(home.path());
        crate::platform::ensure_private_directory(&home.path().join(".memnive")).unwrap();
        task.catalog = home.path().join(".memnive/integrations.v1.json");
        let env = task.files.environment.clone();
        let (_sender, signal) = tokio::sync::watch::channel(false);
        // No Memnive program is on PATH, so the hooks name a bare memnive.
        let result = integration::run(task, signal).await;
        assert_eq!(result.reply["ok"], true, "{}", result.reply);
        let result = status(home.path(), home.path(), &env)
            .await
            .unwrap()
            .unwrap();
        assert!(hook_warning(&result).is_none(), "{result}");
        fs::write(home.path().join("bin").join("memnive.cmd"), "").unwrap();
        let result = status(home.path(), home.path(), &env)
            .await
            .unwrap()
            .unwrap();
        assert!(
            hook_warning(&result)
                .is_some_and(|message| message.ends_with("memnive install --agent claude-code.")),
            "{result}"
        );
        // A memnive.exe anywhere on PATH, even after the shim, runs the bare
        // name, so nothing is wrong.
        let exe = home.path().join("exe");
        fs::create_dir(&exe).unwrap();
        fs::write(exe.join("memnive.exe"), "").unwrap();
        let mut env = env;
        let path = env
            .get(crate::integration::test_support::path_variable())
            .unwrap()
            .clone();
        env.insert(
            crate::integration::test_support::path_variable().into(),
            format!("{path};{}", exe.display()),
        );
        let result = status(home.path(), home.path(), &env)
            .await
            .unwrap()
            .unwrap();
        assert!(hook_warning(&result).is_none(), "{result}");
    }
}
