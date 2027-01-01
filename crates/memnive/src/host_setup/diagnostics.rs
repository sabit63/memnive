//! Read-only Agent diagnostics for status and diagnose.
use super::*;
use crate::capture::{RejectionReason, Store};

pub(super) const REJECTION_WINDOW_MS: i64 = 7 * 86_400 * 1000;

/// Collect registered integrations and recent Hook failures using one catalog snapshot.
pub async fn host_status(
    home: &Path,
    directory: Option<&Path>,
    environment: &BTreeMap<String, String>,
) -> io::Result<serde_json::Map<String, Value>> {
    host_status_with(home, directory, environment, claude_code::collect).await
}

async fn host_status_with(
    home: &Path,
    directory: Option<&Path>,
    environment: &BTreeMap<String, String>,
    collect_claude: impl Fn(&integration::Files, &Path, &[Value], i64) -> io::Result<Option<Value>>,
) -> io::Result<serde_json::Map<String, Value>> {
    let records = integrations(home)?;
    let files = integration::Files {
        home: home.into(),
        environment: environment.clone(),
    };
    let now = chrono::Utc::now().timestamp_millis();
    let mut hosts = serde_json::Map::new();
    for agent in Agent::ALL {
        let name = agent.name();
        if agent == Agent::ClaudeCode {
            let status = match directory {
                Some(directory) => {
                    collect_claude(&files, directory, &records, now).unwrap_or_else(|error| {
                        Some(json!({"state":"unavailable","message":error.to_string()}))
                    })
                }
                None => Some(
                    json!({"state":"unavailable","message":"The current directory is unavailable, so Claude Code checks were skipped."}),
                ),
            };
            if let Some(status) = status {
                hosts.insert(name.into(), status);
            }
            continue;
        }
        let mut checks = rejection_checks(home, agent, now);
        let items: Vec<_> = records
            .iter()
            .filter(|r| r["adapterId"] == name)
            .map(|record| integration_item(&files, record, agent, &mut checks))
            .collect();
        if records
            .iter()
            .any(|record| record["adapterId"] == name && record["managed"]["hook"].is_object())
        {
            match integration::disabled_hooks(&files, agent) {
                Ok(Some(path)) => checks.push(json!({"id":format!("{name}.hooks.disabled"),"state":"warning","path":path,
                    "message":format!("{} will not run Memnive hooks. Enable them in the host settings.", agent.label())})),
                Ok(None) => {}
                Err(error) => checks.push(json!({"id":format!("{name}.configuration"),"state":"warning","message":format!("Could not read {} hook settings. {}",agent.label(),error.message)})),
            }
        }
        if !items.is_empty() || !checks.is_empty() {
            hosts.insert(name.into(), json!({"integrations":items,"checks":checks}));
        }
    }
    if let Some(directory) = directory {
        for agent in Agent::ALL {
            let Some(host) = hosts.get_mut(agent.name()) else {
                continue;
            };
            if host["state"] == "unavailable" {
                continue;
            }
            let mut registrations = records
                .iter()
                .filter(|record| record["adapterId"] == agent.name());
            let Some(record) = registrations
                .clone()
                .find(|record| record["managed"]["mcp"].is_object())
                .or_else(|| registrations.next())
            else {
                continue;
            };
            directory_status::populate(host, &files, directory, agent, record).await;
        }
    }
    Ok(hosts)
}

pub(super) fn rejection_checks(home: &Path, agent: Agent, now: i64) -> Vec<Value> {
    let mut checks = Vec::new();
    let label = agent.label();
    let id = format!("{}.capture.dropped", agent.name());
    let rejections = match Store::for_home(home).and_then(|store| store.rejections(agent.name())) {
        Ok(rejections) => rejections,
        Err(error) => {
            checks.push(json!({"id":id,"state":"warning","path":PlatformPaths::for_home(home).ok().map(|paths| paths.root.join("capture/rejections.json")),"message":format!("Could not read dropped {label} Hook input counts: {error}")}));
            Default::default()
        }
    };
    for (reason, count) in rejections {
        if count.count == 0
            || count.last_at < now.saturating_sub(REJECTION_WINDOW_MS)
            || count.last_at > now
        {
            continue;
        }
        let message = match reason {
            RejectionReason::MissingPromptId if agent != Agent::ClaudeCode => continue,
            RejectionReason::MissingPromptId => format!(
                "Dropped {} {label} Hook inputs without prompt_id; automatic capture was not saved. Claude Code may be outdated.",
                count.count
            ),
            RejectionReason::GeminiForgetTurnMissing => format!(
                "Could not match {} Gemini forget events to an active turn.",
                count.count
            ),
            RejectionReason::GeminiForgetMapInvalid => format!(
                "Could not verify the turn mapping for {} Gemini forget events.",
                count.count
            ),
            RejectionReason::GeminiForgetMapUnavailable => format!(
                "Could not read the turn mapping for {} Gemini forget events.",
                count.count
            ),
            RejectionReason::InvalidEvent => format!(
                "Dropped {} {label} Hook inputs because normalization or event validation failed; these inputs were not captured.",
                count.count
            ),
        };
        let mut check = json!({"id":id,"state":"warning","rejectionReason":reason,"count":count.count,"lastAt":count.last_at,"message":message});
        if reason == RejectionReason::MissingPromptId {
            check["reason"] = json!("AGENT_HOST_VERSION_UNSUPPORTED");
            check["remediationCommand"] = json!("claude update");
        }
        checks.push(check);
    }
    checks
}

pub(super) fn integration_item(
    files: &integration::Files,
    record: &Value,
    agent: Agent,
    checks: &mut Vec<Value>,
) -> Value {
    let (mut item, paths_match) = integration::list_item(files, record);
    item["hostVersion"] = record["hostVersion"].clone();
    if paths_match {
        item["ownership"] = component_ownership(files, record);
    }
    if item["state"] != "ready" {
        checks.push(json!({"id":format!("{}.integration",agent.name()),"state":"warning","integrationId":record["integrationId"],
            "message":format!("{} integration ownership could not be confirmed. Run memnive connect ls for details.",agent.label())}));
    }
    item
}

fn component_ownership(files: &integration::Files, record: &Value) -> Value {
    let mut ownership = serde_json::Map::new();
    for component in ["mcp", "hook", "instructions", "permissions", "skills"] {
        let Some(entry) = record["managed"].get(component) else {
            if !matches!(component, "permissions" | "skills") {
                ownership.insert(component.into(), json!("absent"));
            }
            continue;
        };
        let state = if component == "permissions" && entry["managedContentSha256"].is_null() {
            "unmanaged"
        } else {
            integration::inspection_state(
                integration::inspect_component(files, record, component)
                    .err()
                    .as_ref(),
            )
        };
        ownership.insert(component.into(), json!(state));
    }
    Value::Object(ownership)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hook::Host;

    #[test]
    fn only_recent_drops_for_the_corresponding_host_are_reported() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        let store = Store::for_home(home).unwrap();
        let now = 1_800_000_000_000;
        for (source, agent) in [
            (Host::Codex, Agent::Codex),
            (Host::Gemini, Agent::Gemini),
            (Host::Agy, Agent::Agy),
        ] {
            for (at, expected) in [
                (now - REJECTION_WINDOW_MS - 1, 0),
                (now - REJECTION_WINDOW_MS, 1),
                (now + 1, 0),
            ] {
                store
                    .record_rejection(source.source(), RejectionReason::InvalidEvent, at)
                    .unwrap();
                assert_eq!(rejection_checks(home, agent, now).len(), expected);
            }
        }
    }

    #[tokio::test]
    async fn claude_collection_error_preserves_other_hosts() {
        let home = tempfile::tempdir().unwrap();
        let store = Store::for_home(home.path()).unwrap();
        let now = chrono::Utc::now().timestamp_millis();
        for host in [Host::Codex, Host::Gemini, Host::Agy] {
            store
                .record_rejection(host.source(), RejectionReason::InvalidEvent, now)
                .unwrap();
        }
        let hosts = host_status_with(
            home.path(),
            Some(home.path()),
            &BTreeMap::new(),
            |_, _, _, _| Err(io::Error::other("Claude collection failed")),
        )
        .await
        .unwrap();
        assert_eq!(
            hosts["claude-code"],
            json!({"state":"unavailable","message":"Claude collection failed"})
        );
        for name in ["codex", "gemini", "agy"] {
            assert_eq!(
                hosts[name]["checks"][0]["id"],
                format!("{name}.capture.dropped")
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn registered_hosts_report_ownership_and_disabled_hooks_at_their_own_paths() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        let root = home.join(".memnive");
        platform::ensure_private_directory(&root).unwrap();
        let env = BTreeMap::from([(
            "GEMINI_CLI_HOME".into(),
            home.join("custom").display().to_string(),
        )]);
        let gemini = home.join("custom/.gemini/settings.json");
        let agy = home.join(".gemini/config/hooks.json");
        for path in [&gemini, &agy] {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
        }
        fs::write(&agy, r#"{"memnive":{"enabled":false}}"#).unwrap();
        let mut records: Vec<_> = [
            ("codex", ".codex/config.toml", None),
            ("gemini", ".gemini/settings.json", Some((".gemini/settings.json", &gemini))),
            ("agy", ".gemini/config/mcp_config.json", Some((".gemini/config/hooks.json", &agy))),
        ].into_iter().map(|(name, mcp, hook)| {
            let entry = |locator: &str, path: &Path| json!({"locator":format!("user:{locator}"),"path":path,"managedContentSha256":"0".repeat(64),"fileExisted":true});
            let mut record = json!({"integrationId":uuid::Uuid::now_v7(),"adapterId":name,"adapterVersion":"1.0.0","adapterApiVersion":1,
                "host":name,"hostVersion":"2.0.0","target":"user","createdAt":"2026-11-12T00:00:00Z",
                "components":["mcp"],"managed":{"mcp":entry(mcp, &home.join(mcp))}});
            if let Some((locator, path)) = hook {
                record["components"] = json!(["mcp","hook"]);
                record["managed"]["hook"] = entry(locator,path);
                if name == "gemini" { record["managed"]["mcp"] = entry(mcp, path); }
            }
            record
        }).collect();
        let catalog = root.join("integrations.v1.json");
        fs::write(
            &catalog,
            json!({"schemaVersion":1,"records":records}).to_string(),
        )
        .unwrap();
        fs::set_permissions(&catalog, fs::Permissions::from_mode(0o600)).unwrap();
        for config in [json!({"enabled":false}), json!({"disabled":["memnive"]})] {
            let original = format!("{{// JSONC\n \"hooksConfig\":{config}}}");
            fs::write(&gemini, &original).unwrap();
            let hosts = host_status(home, Some(home), &env).await.unwrap();
            assert!(hosts.get("claude-code").is_none());
            for name in ["codex", "gemini", "agy"] {
                let item = &hosts[name]["integrations"][0];
                assert_eq!(item["hostVersion"], "2.0.0");
                assert_ne!(item["state"], "ready");
                assert!(
                    hosts[name]["checks"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|check| check["id"] == format!("{name}.integration")
                            && check["state"] == "warning")
                );
            }
            for (name, path) in [("gemini", &gemini), ("agy", &agy)] {
                assert!(
                    hosts[name]["checks"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|check| check["id"] == format!("{name}.hooks.disabled")
                            && check["path"] == json!(path)
                            && check["state"] == "warning")
                );
            }
            assert_eq!(fs::read_to_string(&gemini).unwrap(), original);
        }

        for record in &mut records {
            record["components"] = json!(["mcp"]);
            record["managed"].as_object_mut().unwrap().remove("hook");
        }
        fs::write(
            &catalog,
            json!({"schemaVersion":1,"records":records}).to_string(),
        )
        .unwrap();
        fs::write(&gemini, r#"{"hooksConfig":{"enabled":false}}"#).unwrap();
        let hosts = host_status(home, Some(home), &env).await.unwrap();
        for name in ["gemini", "agy"] {
            let checks = hosts[name]["checks"].as_array().unwrap();
            assert!(
                !checks
                    .iter()
                    .any(|check| check["id"] == format!("{name}.hooks.disabled"))
            );
        }
    }
}
