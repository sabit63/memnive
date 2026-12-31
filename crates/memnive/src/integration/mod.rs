//! Materialize owned Agent configuration outside the SQLite Worker thread.
mod adapters;
pub(crate) mod agent;
mod agy_hooks;
pub(crate) mod catalog;
mod claude_permissions;
mod file_paths;
mod gemini_hooks;
mod host_cli;
mod json_mcp;
mod json_settings;
#[cfg(test)]
mod list_tests;
pub mod mcp_config;
#[cfg(windows)]
mod process_tree;
#[cfg(test)]
#[path = "../../tests/save_guidance.rs"]
mod save_guidance;
pub(crate) mod skills;
#[cfg(test)]
pub(crate) mod test_support;
pub(crate) mod toml;
mod trust;
use crate::platform::persona::PersonaSelection;
use crate::platform::{FileState, set_variable, variable};
use adapters::{Change, hash};
use agent::Agent;
use host_cli::{agy_version, change_mcp, claude_version, codex_version};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
    path::{Path, PathBuf},
};
use tokio::sync::watch;
#[cfg(all(test, feature = "mcp"))]
pub(crate) use trust::valid_mcp_memory_status;
use uuid::Uuid;
#[derive(Debug)]
pub(crate) struct Error {
    pub reason: &'static str,
    pub message: String,
    pub details: Value,
}
type Result<T> = std::result::Result<T, Error>;
impl Error {
    fn new(reason: &'static str, message: impl Into<String>) -> Self {
        Self::with(reason, message, json!({}))
    }
    fn with(reason: &'static str, message: impl Into<String>, details: Value) -> Self {
        Self {
            reason,
            message: message.into(),
            details,
        }
    }
    fn modified(id: &str, locator: &str, component: &str) -> Self {
        Self::with(
            "MANAGED_CONTENT_MODIFIED",
            "Managed integration content was modified.",
            json!({"integrationId":id,"locator":locator,"component":component}),
        )
    }
    fn missing(record: &Value, locator: &str, component: &str) -> Self {
        let agent = record["adapterId"].as_str().unwrap();
        Self::with(
            "MANAGED_CONTENT_MODIFIED",
            "Managed integration content is missing.",
            json!({"integrationId":record["integrationId"],"locator":locator,"component":component,
                "remediation":format!("Run memnive connect remove {agent}, then install the integration again.")}),
        )
    }
    pub(crate) fn io(error: impl std::fmt::Display) -> Self {
        Self::with(
            "INTEGRATION_APPLY_FAILED",
            "An Agent integration file could not be read.",
            json!({"cause":error.to_string()}),
        )
    }
    fn at(mut self, files: &Files, locator: &str) -> Self {
        let details = self
            .details
            .as_object_mut()
            .expect("integration error details");
        details.entry("locator").or_insert_with(|| json!(locator));
        if !details.contains_key("path")
            && let Some(locator) = details["locator"].as_str()
            && let Ok(path) = files.path(locator)
        {
            details.insert("path".into(), json!(path.display().to_string()));
        }
        self
    }
    pub(crate) fn envelope(self, request: Uuid) -> Value {
        if self.reason == "INVALID_ARGUMENT" {
            return json!({"ok":false,"requestId":request,"error":{"code":"INVALID_ARGUMENT","message":"Request rejected by domain policy.","retryable":false}});
        }
        let mut details = json!({"integrationReason":self.reason});
        for (k, v) in self.details.as_object().unwrap() {
            details[k] = v.clone();
        }
        if details.get("remediation").is_none() {
            details["remediation"] = json!(
                "Review the listed Agent integration targets and host version, fix the reported conflict, then retry the command."
            );
        }
        let mut error = json!({"code":if self.reason=="INTEGRATION_NOT_FOUND"{"NOT_FOUND"}else{"CONFLICT"},"message":self.message,"retryable":false,"details":details});
        if self.reason == "MANAGED_CONTENT_MODIFIED" {
            error["reason"] = json!(self.reason);
        }
        json!({"ok":false,"requestId":request,"error":error})
    }
}
pub(crate) struct Input {
    pub operation: String,
    pub request: Uuid,
    pub input: Value,
    pub records: Vec<Value>,
    pub catalog: PathBuf,
    pub catalog_before: Option<Vec<u8>>,
    pub files: Files,
    pub now: i64,
}
pub(crate) fn is_claude(task: &Input) -> bool {
    task.input["adapterId"] == "claude-code"
        || task.records.iter().any(|record| {
            record["integrationId"] == task.input["integrationId"]
                && record["adapterId"] == "claude-code"
        })
}
fn adding(task: &Input) -> bool {
    task.operation == "admin.integration.add"
        || task.operation == "admin.integration.update" && task.input["action"] == "add"
}
pub(crate) struct Outcome {
    pub reply: Value,
}
#[derive(Debug, PartialEq, Eq)]
struct FileTarget {
    path: PathBuf,
    state: Option<FileState>,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Snapshots {
    contents: BTreeMap<String, Option<String>>,
    targets: BTreeMap<String, FileTarget>,
}

impl Snapshots {
    // Consecutive components can edit the same file. Only our own atomic
    // replacement may advance its identity after planning.
    fn expected<'a>(
        &'a self,
        locator: &str,
        applied: &'a [Applied],
        changes: &[Change],
    ) -> &'a FileTarget {
        applied
            .iter()
            .rev()
            .find(|a| changes[a.index].locator == locator)
            .map_or_else(|| &self.targets[locator], |a| &a.target)
    }
}

#[derive(Clone)]
pub(crate) struct Files {
    pub home: PathBuf,
    pub environment: BTreeMap<String, String>,
}
/// The base is needed only for a relative override; an unavailable working
/// directory must not prevent using an absolute override or the caller's default.
pub(crate) fn claude_config_dir(
    environment: &BTreeMap<String, String>,
    base: std::io::Result<PathBuf>,
) -> std::io::Result<Option<PathBuf>> {
    let Some(config) = variable(environment, "CLAUDE_CONFIG_DIR").filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let config = PathBuf::from(config);
    Ok(Some(if config.is_absolute() {
        config
    } else {
        base?.join(config)
    }))
}
impl Files {
    fn variable(&self, name: &str) -> Option<&str> {
        variable(&self.environment, name)
    }

    /// The name Claude Code hooks use to run Memnive. On Windows they run in
    /// Git Bash, which adds only `.exe` to a bare name, so the runtime's
    /// `memnive.cmd` shim must be named with its extension. PowerShell, used
    /// when Git Bash is missing, accepts either form.
    pub(crate) fn hook_program(&self) -> &'static str {
        #[cfg(windows)]
        if let Some(paths) = self.variable("PATH") {
            for directory in std::env::split_paths(paths).filter(|d| d.is_absolute()) {
                if directory.join("memnive.exe").is_file() {
                    return "memnive";
                }
                if directory.join("memnive.cmd").is_file() {
                    return "memnive.cmd";
                }
            }
        }
        "memnive"
    }

    /// The program connect test runs as `memnive serve`. On Windows,
    /// the first `memnive.exe` in an absolute PATH directory, else the running
    /// Memnive, which is the runtime's `memnive.exe` that a bare name reached
    /// through the program's own directory. Never the `memnive.cmd` shim:
    /// ending the test would then end only cmd.exe and leave the server
    /// running.
    #[cfg(windows)]
    pub(crate) fn serve_program(&self) -> PathBuf {
        if let Some(path) = self.memnive_exe().or_else(|| std::env::current_exe().ok()) {
            return path;
        }
        PathBuf::from("memnive")
    }

    /// The first memnive.exe in an absolute PATH directory, which Git Bash
    /// also finds for a bare memnive. Only Windows has such a program.
    fn memnive_exe(&self) -> Option<PathBuf> {
        if !cfg!(windows) {
            return None;
        }
        std::env::split_paths(self.variable("PATH")?)
            .filter(|directory| directory.is_absolute())
            .map(|directory| directory.join("memnive.exe"))
            .find(|candidate| candidate.is_file())
    }

    fn finds_memnive_exe(&self) -> bool {
        self.memnive_exe().is_some()
    }

    pub(crate) fn path(&self, locator: &str) -> Result<PathBuf> {
        if locator == adapters::CLAUDE_MCP {
            let base = claude_config_dir(&self.environment, std::env::current_dir())
                .map_err(Error::io)?
                .unwrap_or_else(|| self.home.clone());
            return Ok(if base.is_absolute() {
                base
            } else {
                std::env::current_dir().map_err(Error::io)?.join(base)
            }
            .join(".claude.json"));
        }
        let relative = locator
            .strip_prefix("user:")
            .ok_or_else(|| Error::io("integration locator is invalid"))?;
        let (mut path, relative) = if locator.starts_with("user:.gemini/config/") {
            (self.home.clone(), relative)
        } else if let Some(relative) = relative.strip_prefix(".codex/") {
            let home = self
                .variable("CODEX_HOME")
                .filter(|s| !s.is_empty())
                .map_or_else(|| self.home.join(".codex"), PathBuf::from);
            (
                if home.is_absolute() {
                    home
                } else {
                    std::env::current_dir().map_err(Error::io)?.join(home)
                },
                relative,
            )
        } else if let Some(relative) = relative.strip_prefix(".claude/") {
            let home = claude_config_dir(&self.environment, std::env::current_dir())
                .map_err(Error::io)?
                .unwrap_or_else(|| self.home.join(".claude"));
            (
                if home.is_absolute() {
                    home
                } else {
                    std::env::current_dir().map_err(Error::io)?.join(home)
                },
                relative,
            )
        } else if let Some(relative) = relative.strip_prefix(".gemini/") {
            let root = self
                .variable("GEMINI_CLI_HOME")
                .filter(|value| !value.is_empty())
                .map_or(self.home.as_path(), Path::new);
            if !root.is_absolute() {
                return Err(Error::io("GEMINI_CLI_HOME must be an absolute path"));
            }
            (root.join(".gemini"), relative)
        } else {
            (self.home.clone(), relative)
        };
        for component in Path::new(relative).components() {
            match component {
                std::path::Component::Normal(c) => path.push(c),
                std::path::Component::CurDir => {}
                _ => return Err(Error::io("integration locator escapes its target root")),
            }
        }
        Ok(path)
    }
    fn resolve_file(&self, locator: &str) -> Result<PathBuf> {
        let path = self.path(locator)?;
        file_paths::resolve(&path, skill_location(locator).is_none())
    }

    fn read(&self, locator: &str) -> Result<Option<String>> {
        self.snapshot(locator).map(|(_, content)| content)
    }

    fn snapshot(&self, locator: &str) -> Result<(FileTarget, Option<String>)> {
        let path = self.resolve_file(locator)?;
        let Some((bytes, state)) = FileState::read(&path).map_err(Error::io)? else {
            return Ok((FileTarget { path, state: None }, None));
        };
        let text = String::from_utf8(bytes).map_err(|_| {
            let logical = self.path(locator).unwrap_or_else(|_| path.to_owned());
            Error::with(
                "INTEGRATION_FILE_NOT_UTF8",
                "An Agent integration file is not valid UTF-8.",
                json!({
                    "cause":format!("integration file is not valid UTF-8: {}", logical.display()),
                    "remediation":"Save the integration file as UTF-8, then retry."
                }),
            )
        })?;
        let target = FileTarget {
            path,
            state: Some(state),
        };
        if locator == adapters::CLAUDE_MCP {
            json_settings::settings(&text)?;
            let config: Value = serde_json::from_str(&text).map_err(Error::io)?;
            if !config.is_object() || config.get("mcpServers").is_some_and(|v| !v.is_object()) {
                return Err(Error::io("Invalid Claude .claude.json"));
            }
            return Ok((
                target,
                config["mcpServers"].get("memnive").map(Value::to_string),
            ));
        }
        Ok((target, Some(text)))
    }

    #[cfg(test)]
    fn write(&self, locator: &str, value: Option<&str>) -> Result<()> {
        let (target, expected) = self.snapshot(locator)?;
        self.write_checked(
            locator,
            &target,
            expected.as_deref(),
            value,
            target.state.as_ref(),
        )?;
        if value.is_none() {
            self.remove_empty_skill_dirs(locator)?;
        }
        Ok(())
    }

    fn write_checked(
        &self,
        locator: &str,
        target: &FileTarget,
        expected: Option<&str>,
        value: Option<&str>,
        original: Option<&FileState>,
    ) -> Result<FileTarget> {
        if locator == adapters::CLAUDE_MCP {
            return Err(Error::io(
                "Claude MCP entries must be changed through the Claude CLI",
            ));
        }
        let verify = || {
            let (current, content) = self.snapshot(locator)?;
            if &current != target || content.as_deref() != expected {
                return Err(Error::io("Integration file changed before replacement."));
            }
            Ok(())
        };
        let state = if let Some(text) = value {
            Some(file_paths::replace(&target.path, text, original, verify)?)
        } else {
            verify()?;
            if expected.is_some() {
                std::fs::remove_file(&target.path).map_err(Error::io)?;
            }
            None
        };
        Ok(FileTarget {
            path: target.path.clone(),
            state,
        })
    }
    fn remove_empty_skill_dirs(&self, locator: &str) -> Result<()> {
        if let Some((agent, relative)) = skill_location(locator)
            && skills::valid_relative_path(relative)
        {
            let (name, file) = relative.split_once('/').expect("validated skill path");
            let directory = self.path(agent.locator("skills"))?.join(name);
            if file.starts_with("references/") {
                Self::remove_empty_dir(&directory.join("references"))?;
            }
            Self::remove_empty_dir(&directory.join("agents"))?;
            Self::remove_empty_dir(&directory)?;
        }
        Ok(())
    }
    fn remove_empty_dir(path: &Path) -> Result<()> {
        let result = match std::fs::symlink_metadata(path) {
            Ok(meta) if file_paths::removable_directory(&meta) => std::fs::remove_dir(path),
            Ok(_) => return Ok(()),
            Err(error) => Err(error),
        };
        match result {
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::DirectoryNotEmpty
                ) =>
            {
                Ok(())
            }
            other => other.map_err(Error::io),
        }
    }
    fn read_all(&self, mut locators: Vec<String>) -> Result<Snapshots> {
        locators.sort_unstable();
        locators.dedup();
        let mut snapshots = Snapshots::default();
        for locator in locators {
            let (target, content) = self.snapshot(&locator).map_err(|e| e.at(self, &locator))?;
            snapshots.targets.insert(locator.clone(), target);
            snapshots.contents.insert(locator, content);
        }
        Ok(snapshots)
    }
}
fn skill_location(locator: &str) -> Option<(Agent, &str)> {
    [Agent::Codex, Agent::ClaudeCode, Agent::Agy]
        .into_iter()
        .find_map(|agent| {
            let relative = locator
                .strip_prefix(agent.locator("skills"))?
                .strip_prefix('/')?;
            Some((agent, relative))
        })
}
fn components(record: &Value) -> Vec<String> {
    record["components"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s.as_str().unwrap().to_owned())
        .collect()
}
fn require<'a>(records: &'a [Value], id: &str) -> Result<&'a Value> {
    records
        .iter()
        .find(|r| r["integrationId"] == id)
        .ok_or_else(|| {
            Error::with(
                "INTEGRATION_NOT_FOUND",
                "The integration was not found.",
                json!({"integrationId":id}),
            )
        })
}
fn check_new_integration(task: &Input, id: &str) -> Result<()> {
    if let Some(record) = task.records.iter().find(|record| {
        record["adapterId"] == task.input["adapterId"] || record["integrationId"] == id
    }) {
        let existing_id = record["integrationId"]
            .as_str()
            .expect("validated integration ID");
        let agent = record["adapterId"].as_str().unwrap();
        let remediation = format!("Run memnive connect remove {agent} before connecting again.");
        return Err(Error::with(
            "INTEGRATION_ALREADY_EXISTS",
            format!("Integration {existing_id} already exists. {remediation}"),
            json!({"integrationId":existing_id,"remediation":remediation}),
        ));
    }
    Ok(())
}
fn checked(files: &Files, record: &Value, names: &[String]) -> Result<()> {
    for component in names {
        check_component(files, record, component)?;
    }
    Ok(())
}
fn components_for_update(mut enabled: Vec<String>, updating_skills: bool) -> Vec<String> {
    if !updating_skills {
        enabled.retain(|component| component != "skills");
    }
    enabled
}
fn inspect_components(files: &Files, record: &Value) -> Result<()> {
    let mut modified = None;
    for component in components(record) {
        let result = inspect_component(files, record, &component);
        if let Err(error) = result {
            if error.reason != "MANAGED_CONTENT_MODIFIED" {
                return Err(error);
            }
            modified.get_or_insert(error);
        }
    }
    modified.map_or(Ok(()), Err)
}

pub(crate) fn inspect_component(files: &Files, record: &Value, component: &str) -> Result<()> {
    if external_permission(record, component) {
        let locator = claude_permissions::SETTINGS;
        files
            .read(locator)
            .and_then(|text| {
                text.map(|text| serde_json::from_str::<Value>(&text))
                    .transpose()
                    .map(|_| ())
                    .map_err(Error::io)
            })
            .map_err(|error| error.at(files, locator))
    } else {
        check_component(files, record, component)
    }
}

pub(crate) fn inspection_state(error: Option<&Error>) -> &'static str {
    match error {
        None => "ready",
        Some(error) if error.reason == "MANAGED_CONTENT_MODIFIED" => "modified",
        Some(_) => "degraded",
    }
}

pub(crate) fn list_item(files: &Files, record: &Value) -> (Value, bool) {
    let paths = check_recorded_paths(files, record);
    let paths_match = paths.is_ok();
    let error = paths.and_then(|()| inspect_components(files, record)).err();
    let state = inspection_state(error.as_ref());
    let item = json!({"integrationId":record["integrationId"],"adapterId":record["adapterId"],"host":record["host"],
        "target":record["target"],"state":state,"components":record["components"],"createdAt":record["createdAt"]});
    (item, paths_match)
}

/// The settings file that explicitly disables Memnive hooks, if any.
pub(crate) fn disabled_hooks(files: &Files, agent: Agent) -> Result<Option<PathBuf>> {
    let disabled = match agent {
        Agent::Gemini => gemini_hooks::disabled,
        Agent::Agy => agy_hooks::disabled,
        _ => return Ok(None),
    };
    let locator = agent.locator("hook");
    let Some(text) = files.read(locator)? else {
        return Ok(None);
    };
    if disabled(&text)? {
        return files.path(locator).map(Some);
    }
    Ok(None)
}

pub(crate) fn check_readiness(files: &Files, record: &Value) -> Result<()> {
    check_recorded_paths(files, record)?;
    inspect_components(files, record).map_err(|mut error| {
        match error.reason {
            "INTEGRATION_FILE_NOT_UTF8" => {}
            "CODEX_CONFIG_INVALID" if record["adapterId"] == "codex" => {
                error.details["remediation"] =
                    json!("Fix the invalid TOML in the integration's config.toml, then retry.");
            }
            reason
                if Agent::by_name(record["adapterId"].as_str().unwrap_or_default())
                    .and_then(Agent::json_mcp)
                    .is_some_and(|config| config.invalid_reason() == reason) =>
            {
                error.details["remediation"] = if error.details["locator"] == agy_hooks::LOCATOR {
                    json!("Fix the invalid JSON in the named hooks.json, then retry.")
                } else {
                    json!("Fix the invalid JSON in the named MCP configuration file, then retry.")
                };
            }
            _ => return error,
        }
        error.details["reason"] = json!(error.reason);
        error.reason = "MANAGED_CONTENT_MODIFIED";
        error.details["integrationId"] = record["integrationId"].clone();
        error
    })
}
pub(crate) fn check_recorded_paths(files: &Files, record: &Value) -> Result<()> {
    let target = Agent::by_name(record["adapterId"].as_str().unwrap()).expect("validated adapter");
    for component in components(record) {
        let ownership = &record["managed"][&component];
        let locator = ownership["locator"].as_str().expect("validated locator");
        let path = files.path(locator)?;
        let recorded = ownership["path"].as_str().expect("validated path");
        let id = record["integrationId"].as_str().unwrap();
        if Path::new(recorded) == path {
            continue;
        }
        let remediation = match target {
            Agent::ClaudeCode => {
                "Retry with the CLAUDE_CONFIG_DIR used when connecting Claude Code. If the Worker uses a different directory, run memnive worker stop --yes first."
            }
            Agent::Gemini => {
                "Retry with the GEMINI_CLI_HOME used when connecting Gemini CLI. Restart the Worker if its environment differs."
            }
            Agent::Codex if component != "skills" => {
                "Retry with the original CODEX_HOME and home directory. If the Worker uses a different environment, run memnive worker stop --yes first."
            }
            _ => "Retry with the home directory used to register the integration.",
        };
        let mut error = Error::modified(id, locator, &component);
        error.message = format!(
            r#"{} {component} was recorded at "{recorded}". The current path is "{}". {remediation}"#,
            target.label(),
            path.display()
        );
        error.details["recordedPath"] = json!(recorded);
        error.details["remediation"] = json!(remediation);
        return Err(error.at(files, locator));
    }
    Ok(())
}

/// Check retained components against the same files used to plan removal.
/// An unrelated Skill does not block updating another component.
fn removal_snapshots(
    files: &Files,
    record: &Value,
    target: &str,
    mut locators: Vec<String>,
) -> Result<Snapshots> {
    let mut retained = components(record);
    retained
        .retain(|name| name != target && name != "skills" && !external_permission(record, name));
    locators.extend(retained.iter().map(|name| {
        record["managed"][name]["locator"]
            .as_str()
            .expect("validated locator")
            .to_owned()
    }));
    let snapshots = files.read_all(locators)?;
    for component in retained {
        checked_snapshot(files, record, &component, &snapshots)?;
    }
    Ok(snapshots)
}

fn checked_snapshot(
    files: &Files,
    record: &Value,
    component: &str,
    snapshots: &Snapshots,
) -> Result<Option<String>> {
    let locator = record["managed"][component]["locator"]
        .as_str()
        .expect("validated locator");
    checked_owned(
        files,
        record,
        component,
        snapshots.contents[locator].as_deref(),
        true,
    )
    .map_err(|error| error.at(files, locator))
}

fn check_component(files: &Files, record: &Value, component: &str) -> Result<()> {
    if component == "skills" {
        return skills::checked(files, record, false).map(|_| ());
    }
    let locator = record["managed"][component]["locator"]
        .as_str()
        .expect("validated locator");
    if external_permission(record, component) {
        return Ok(());
    }
    files
        .read(locator)
        .and_then(|text| checked_owned(files, record, component, text.as_deref(), false))
        .map(|_| ())
        .map_err(|error| error.at(files, locator))
}

fn external_permission(record: &Value, component: &str) -> bool {
    component == "permissions" && record["managed"][component]["managedContentSha256"].is_null()
}
fn checked_owned(
    files: &Files,
    record: &Value,
    component: &str,
    content: Option<&str>,
    allow_absent: bool,
) -> Result<Option<String>> {
    let id = record["integrationId"].as_str().unwrap();
    let ownership = &record["managed"][component];
    let locator = ownership["locator"].as_str().unwrap_or("");
    let absent = || {
        if allow_absent {
            Ok(None)
        } else {
            Err(Error::missing(record, locator, component).at(files, locator))
        }
    };
    let owned = if component == "permissions" {
        let digest = ownership["managedContentSha256"]
            .as_str()
            .expect("owned permission hash");
        let settings = serde_json::from_str(content.unwrap_or("{}")).map_err(Error::io)?;
        match claude_permissions::owned(&settings, digest) {
            Ok(None) => return absent(),
            // An invalid allow list or duplicate rule cannot prove ownership.
            result => result.unwrap_or_default(),
        }
    } else {
        content
            .map(|text| owned_content(record, locator, component, text))
            .transpose()?
            .flatten()
    };
    // Absent means nothing of ours is left, not merely nothing exact: a hook
    // whose command was edited still names this connection, and a Codex MCP
    // table can outlive its markers. Those are modified, so removal refuses.
    if component != "permissions"
        && owned.is_none()
        && match content {
            None => true,
            // The connection ID is a UUID, so any mention of it outside our
            // markers (in any argument spelling) is a hook of ours.
            Some(_) if locator == agy_hooks::LOCATOR => true, // Only the top-level group identifies ownership.
            Some(text) if component == "hook" => {
                let marker = format!("memnive:v1:{id}:");
                !text
                    .lines()
                    .any(|line| line.contains(id) && !line.contains(&marker))
                    && (text.trim_start().starts_with('{')
                        || adapters::absent(text, id, component, locator)?)
            }
            Some(text) if component == "mcp" && record["adapterId"] == "codex" => {
                adapters::absent(text, id, component, locator)?
                    && !toml::has_path(toml::parse(text)?.as_item(), &["mcp_servers", "memnive"])
            }
            Some(text) => adapters::absent(text, id, component, locator)?,
        }
    {
        return absent();
    }
    // Removal deletes every complete instructions block between the markers,
    // edited or not, as it always has; only the other components need the
    // installed contents.
    if allow_absent && component == "instructions" {
        return Ok(Some(owned.unwrap_or_default()));
    }
    if owned.as_ref().is_none_or(|text| {
        Some(adapters::managed_hash(text).as_str()) != ownership["managedContentSha256"].as_str()
    }) {
        let mut error = Error::modified(id, locator, component);
        error.message = "Managed integration content or its ownership boundaries were modified; the file was not changed.".into();
        error.details["path"] = json!(files.path(locator)?.display().to_string());
        error.details["remediation"] = if component == "mcp"
            && json_mcp::for_locator(locator).is_some()
        {
            json!(
                "Restore the installed mcpServers.memnive entry or remove that entry, then retry removal."
            )
        } else if component == "hook" && locator.ends_with(".json") {
            json!(
                "Restore the installed Memnive Hook entries in the named file or remove them, then retry."
            )
        } else if component == "permissions" {
            json!(
                "Restore the installed Memnive allow rule in settings.json to a single entry, then retry."
            )
        } else {
            json!(
                "Restore the uniquely marked block to its installed contents, then retry removal. Keep all text outside the markers."
            )
        };
        return Err(error);
    }
    Ok(owned)
}

fn ownership(
    files: &Files,
    adapter: &str,
    component: &str,
    changes: &[Change],
    previous: Option<&Value>,
) -> Result<Value> {
    let mut matching = changes
        .iter()
        .filter(|change| change.component == component);
    if component == "skills" {
        return skills::ownership(
            files,
            Agent::by_name(adapter).expect("validated adapter"),
            changes,
        );
    }
    let mut owned = if component == "permissions" {
        claude_permissions::ownership(matching.next())?
    } else {
        let change = matching.next_back().expect("planned component");
        json!({"locator":change.locator,"managedContentSha256":adapters::managed_hash(&change.managed)})
    };
    let locator = owned["locator"].as_str().expect("planned locator");
    let path = files.path(locator)?;
    if locator != adapters::CLAUDE_MCP {
        let existed = previous
            .and_then(|record| file_existed(record, locator))
            .unwrap_or_else(|| {
                changes
                    .iter()
                    .find(|change| change.locator == locator)
                    .is_none_or(|change| change.expected.is_some())
            });
        owned["fileExisted"] = json!(existed);
    }
    owned["path"] = json!(
        path.to_str()
            .ok_or_else(|| Error::io("Integration path is not UTF-8"))?
    );
    Ok(owned)
}
fn file_existed(record: &Value, locator: &str) -> Option<bool> {
    record["managed"]
        .as_object()?
        .values()
        .find(|entry| entry["locator"] == locator)
        .and_then(|entry| entry["fileExisted"].as_bool())
}

fn after_removal(record: &Value, locator: &str, text: String) -> Option<String> {
    let empty = if locator.ends_with(".json") {
        // JSONC comments, even in an otherwise empty object, belong to the user.
        text.trim()
            .strip_prefix('{')
            .and_then(|s| s.strip_suffix('}'))
            .is_some_and(|s| s.trim().is_empty())
    } else {
        text.trim().is_empty()
    };
    (!empty || file_existed(record, locator) != Some(false)).then_some(text)
}

#[derive(Default)]
struct CatalogPublication {
    original: Option<Vec<u8>>,
    published: Option<Vec<u8>>,
}

fn catalog_bytes(path: &Path) -> Result<Option<Vec<u8>>> {
    use std::io::Read;
    let mut file = match crate::platform::read_private_file(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(Error::io(e)),
    };
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).map_err(Error::io)?;
    Ok(Some(bytes))
}

#[cfg(test)]
thread_local! {
    static FAIL_AFTER_PUBLISH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

impl CatalogPublication {
    fn save(&mut self, catalog: &Path, records: &[Value]) -> Result<()> {
        if records.iter().any(|r| !catalog::valid_record(r)) {
            return Err(Error::io("integration catalog record is invalid"));
        }
        let mut sorted = records.to_vec();
        sorted.sort_by(|a, b| {
            a["integrationId"]
                .as_str()
                .cmp(&b["integrationId"].as_str())
        });
        let mut bytes =
            serde_json::to_vec(&json!({"schemaVersion":1,"records":sorted})).map_err(Error::io)?;
        bytes.push(b'\n');
        self.publish(catalog, Some(bytes))
    }

    fn restore(&mut self, catalog: &Path) -> Result<()> {
        if self.published.is_none() {
            return Ok(());
        }
        let original = self.original.take();
        self.publish(catalog, original)
    }

    fn publish(&mut self, catalog: &Path, bytes: Option<Vec<u8>>) -> Result<()> {
        let parent = catalog
            .parent()
            .ok_or_else(|| Error::io("invalid catalog path"))?;
        crate::platform::ensure_private_directory(parent).map_err(Error::io)?;
        let target = crate::platform::long_path(catalog).map_err(Error::io)?;
        let temp = if let Some(data) = &bytes {
            let mut temp = tempfile::NamedTempFile::new_in(
                crate::platform::long_path(parent).map_err(Error::io)?,
            )
            .map_err(Error::io)?;
            #[cfg(windows)]
            crate::platform::open_private_file(temp.path(), false).map_err(Error::io)?;
            temp.write_all(data).map_err(Error::io)?;
            temp.as_file().sync_all().map_err(Error::io)?;
            Some(temp)
        } else {
            None
        };
        let current = catalog_bytes(catalog)?;
        if self.published.is_none() && current != self.original {
            return Err(Error::io("Integration catalog changed before publication."));
        }
        if self.published.is_some() && self.published != current {
            return Err(Error::io("Integration catalog changed after publication."));
        }
        if let Some(temp) = temp {
            if current.is_none() {
                temp.persist_noclobber(target).map_err(Error::io)?;
            } else {
                temp.persist(target).map_err(Error::io)?;
            }
        } else {
            std::fs::remove_file(target).map_err(Error::io)?;
        }
        // Publication is visible even if the directory sync or validation fails.
        self.published = bytes;
        self.finish(catalog, parent)
    }

    fn finish(&self, catalog: &Path, parent: &Path) -> Result<()> {
        #[cfg(test)]
        if FAIL_AFTER_PUBLISH.replace(false) {
            return Err(Error::io("Injected post-publish failure"));
        }
        #[cfg(unix)]
        std::fs::File::open(parent)
            .and_then(|f| f.sync_all())
            .map_err(Error::io)?;
        #[cfg(not(unix))]
        let _ = parent;
        if self.published != catalog_bytes(catalog)? {
            return Err(Error::io("Integration catalog changed after publication."));
        }
        Ok(())
    }
}
fn plan_value<'a>(id: &str, adapter: &str, changes: impl IntoIterator<Item = &'a Change>) -> Value {
    json!({"schemaVersion":1,"integrationId":id,"adapterId":adapter,"changes":changes.into_iter().map(Change::value).collect::<Vec<_>>()})
}
fn cancelled(signal: &watch::Receiver<bool>) -> Result<()> {
    if *signal.borrow() {
        Err(Error::io("Integration operation cancelled"))
    } else {
        Ok(())
    }
}
struct Applied {
    index: usize,
    target: FileTarget,
}

async fn rollback(
    files: &Files,
    applied: &[Applied],
    snapshots: &Snapshots,
    changes: &[Change],
) -> Result<()> {
    let mut done = BTreeSet::new();
    let mut failures = Vec::new();
    for Applied { index, target } in applied.iter().rev() {
        let change = &changes[*index];
        let locator = &change.locator;
        if !done.insert(locator) {
            continue;
        }
        let old = snapshots.contents[locator].as_deref();
        let original = &snapshots.targets[locator];
        let path = &original.path;
        let result = async {
            if change.replacement.is_none()
                && !change.is_command()
                && let Some(text) = old
                && let link = files.path(locator)?
                && link.is_symlink()
                && !path.try_exists().map_err(Error::io)?
            {
                return file_paths::restore_link_target(&link, path, text, original.state.as_ref());
            }
            let (actual, current) = files.snapshot(locator)?;
            if actual.path != original.path || &actual != target {
                return Err(Error::io("rollback target changed"));
            }
            if same_content(locator, current.as_deref(), old)? {
                return Ok(());
            }
            if !same_content(locator, change.replacement.as_deref(), current.as_deref())? {
                return Err(Error::io("rollback target changed"));
            }
            if locator == adapters::CLAUDE_MCP {
                change_mcp(files, &change.inverse(), None).await
            } else {
                files.write_checked(
                    locator,
                    target,
                    current.as_deref(),
                    old,
                    original.state.as_ref(),
                )?;
                if old.is_none() {
                    files.remove_empty_skill_dirs(locator)?;
                }
                Ok(())
            }
        }
        .await;
        if result.is_err() {
            failures.push(locator.clone());
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(Error::with(
            "INTEGRATION_ROLLBACK_FAILED",
            "The integration rollback failed.",
            json!({"locators":failures}),
        ))
    }
}
fn record_new_hook_starts(task: &Input, id: &str, records: &[Value]) -> Result<()> {
    use crate::platform::capture_since;
    let installed = |items: &[Value]| {
        items
            .iter()
            .find(|r| r["integrationId"] == id)
            .and_then(capture_since::capture_agent)
    };
    let Some(agent) = installed(records) else {
        return Ok(());
    };
    if installed(&task.records).is_some() {
        return Ok(());
    }
    let home = &task.files.home;
    let policy = match crate::capture::Store::for_home(home).and_then(|s| s.policy()) {
        Ok(policy) => policy,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(Error::io(e)),
    };
    let since = chrono::DateTime::from_timestamp_millis(task.now)
        .ok_or_else(|| Error::io("invalid timestamp"))?;
    capture_since::record_matching(home, &[agent], since, |name| {
        policy
            .scopes
            .iter()
            .any(|s| s.allow_capture && s.scope.name == name)
    })
    .map_err(Error::io)
}

async fn apply(
    task: &Input,
    id: &str,
    records: &mut [Value],
    changes: &mut Vec<Change>,
    snapshots: &Snapshots,
    signal: &watch::Receiver<bool>,
) -> Result<Option<Vec<u8>>> {
    let files = &task.files;
    let catalog = &task.catalog;
    let initial_add = task.operation == "admin.integration.add";
    cancelled(signal)?;
    let mut publication = CatalogPublication {
        original: task.catalog_before.clone(),
        published: None,
    };
    let mut applied = Vec::new();
    let result = async {
        if initial_add {
            publication.save(catalog, records)?;
        }
        for (index, change) in changes.iter().enumerate() {
            cancelled(signal)?;
            let expected = snapshots.expected(&change.locator, &applied, changes);
            let (target, content) = files
                .snapshot(&change.locator)
                .map_err(|error| error.at(files, &change.locator))?;
            if &target != expected
                || !same_content(
                    &change.locator,
                    content.as_deref(),
                    change.expected.as_deref(),
                )
                .map_err(|error| error.at(files, &change.locator))?
            {
                return Err(Error::modified(id, &change.locator, &change.component)
                    .at(files, &change.locator));
            }
            if change.component == "skills"
                && change.expected.is_none()
                && change.replacement.is_none()
            {
                files
                    .remove_empty_skill_dirs(&change.locator)
                    .map_err(|error| error.at(files, &change.locator))?;
                continue;
            }
            if change.is_command() {
                // A failed external command may already have changed the entry.
                applied.push(Applied { index, target });
                let result = change_mcp(files, change, Some(signal)).await;
                let (written, _) = files.snapshot(&change.locator)?;
                let command = applied.last_mut().expect("recorded command");
                if written.path != command.target.path {
                    return Err(Error::io("Integration command target changed."));
                }
                command.target = written;
                result.map_err(|error| error.at(files, &change.locator))?;
            } else {
                let target = files
                    .write_checked(
                        &change.locator,
                        &target,
                        content.as_deref(),
                        change.replacement.as_deref(),
                        snapshots.targets[&change.locator].state.as_ref(),
                    )
                    .map_err(|error| error.at(files, &change.locator))?;
                applied.push(Applied { index, target });
                if change.replacement.is_none() {
                    files
                        .remove_empty_skill_dirs(&change.locator)
                        .map_err(|e| e.at(files, &change.locator))?;
                }
            }
        }
        let codex_hook = records.iter().position(|record| {
            record["integrationId"] == id
                && record["adapterId"] == "codex"
                && record["managed"]["hook"].is_object()
        });
        if let Some(index) = codex_hook {
            let record = records[index].clone();
            let hashes = trust::hooks(
                files,
                &record,
                snapshots,
                &mut applied,
                changes,
                signal.clone(),
                |hashes| {
                    if initial_add {
                        records[index]["managed"]["hook"]["trustedHashes"] = json!(hashes);
                        publication.save(catalog, records)?;
                    }
                    Ok(())
                },
            )
            .await
            .map_err(|error| error.at(files, "user:.codex/config.toml"))?;
            records[index]["managed"]["hook"]["trustedHashes"] = json!(hashes);
        }
        cancelled(signal)?;
        if !initial_add || codex_hook.is_some() {
            publication.save(catalog, records)?;
        }
        record_new_hook_starts(task, id, records)
    }
    .await;
    if let Err(cause) = result {
        if let Err(mut error) = rollback(files, &applied, snapshots, changes).await {
            if let Some(original) = cause.details.get("cause") {
                error.details["cause"] = original.clone();
            }
            return Err(error);
        }
        if let Err(error) = publication.restore(catalog) {
            return Err(Error::with(
                "INTEGRATION_ROLLBACK_FAILED",
                "Could not restore the integration catalog after rollback.",
                json!({"cause":error.details["cause"],"path":catalog}),
            ));
        }
        let mut details = cause.details;
        if details.get("cause").is_none() {
            details["cause"] = json!(format!("{}: {}", cause.reason, cause.message));
        }
        return Err(Error::with(
            "INTEGRATION_APPLY_FAILED",
            "The integration update could not be applied.",
            details,
        ));
    }
    Ok(publication.published)
}
fn untrust_hook(record: &Value, snapshots: &Snapshots, changes: &mut Vec<Change>) -> Result<()> {
    let Some(hashes) = record["managed"]["hook"]["trustedHashes"].as_array() else {
        return Ok(());
    };
    let hashes = hashes
        .iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    let locator = "user:.codex/config.toml";
    let index = changes.iter().rposition(|change| change.locator == locator);
    let current = if let Some(index) = index {
        changes[index].replacement.clone()
    } else {
        snapshots.contents[locator].clone()
    };
    let Some(current) = current else {
        return Ok(());
    };
    let next = toml::untrust(&current, &hashes)?;
    if next == current {
        return Ok(());
    }
    let replacement = after_removal(record, locator, next);
    if let Some(index) = index {
        changes[index].action = if replacement.is_some() {
            "update"
        } else {
            "remove"
        }
        .into();
        changes[index].replacement = replacement;
    } else {
        changes.push(Change {
            component: "hook".into(),
            locator: locator.into(),
            action: if replacement.is_some() {
                "update"
            } else {
                "remove"
            }
            .into(),
            expected: snapshots.contents[locator].clone(),
            replacement,
            managed: String::new(),
        });
    }
    Ok(())
}

fn plan_install(
    task: &Input,
    id: &str,
    agent: Agent,
    names: &[String],
) -> Result<(Snapshots, Vec<Change>)> {
    let adapter = agent.name();
    adapters::validate(adapter, names)?;
    let snapshots = task.files.read_all(adapters::locators(adapter, names))?;
    let changes = adapters::plan(
        id,
        adapter,
        names,
        &snapshots.contents,
        &mcp_config::selection(&task.input)?,
        &|| task.files.hook_program(),
    )
    .map_err(|error| plan_error(error, &task.files, &task.records))?;
    Ok((snapshots, changes))
}

fn installed_records(
    task: &Input,
    id: &str,
    agent: Agent,
    mut names: Vec<String>,
    changes: &[Change],
    host_version: &str,
) -> Result<Vec<Value>> {
    let mut managed = serde_json::Map::new();
    for component in &names {
        managed.insert(
            component.clone(),
            ownership(&task.files, agent.name(), component, changes, None)?,
        );
    }
    names.sort();
    let at = chrono::DateTime::from_timestamp_millis(task.now)
        .ok_or_else(|| Error::io("invalid timestamp"))?
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let mut records = task.records.clone();
    let mut record = json!({
        "integrationId":id,"adapterId":agent.name(),"adapterVersion":agent.version(),
        "adapterApiVersion":1,"host":agent.host(),"hostVersion":host_version,"target":"user",
        "components":names,"createdAt":at,"managed":managed
    });
    if let Some(selection) = task.input.get("personaSelection") {
        record["personaSelection"] = selection.clone();
    }
    records.push(record);
    Ok(records)
}

pub(crate) async fn run(mut input: Input, signal: watch::Receiver<bool>) -> Outcome {
    let result = execute(&mut input, signal).await;
    let reply = match result {
        Ok(value) => json!({"ok":true,"requestId":input.request,"value":value}),
        Err(error) => error.envelope(input.request),
    };
    Outcome { reply }
}
async fn execute(task: &mut Input, signal: watch::Receiver<bool>) -> Result<Value> {
    cancelled(&signal)?;
    let method = task.operation.as_str();
    let input = &task.input;
    let files = &task.files;
    if method == "admin.integration.list" {
        let mut records = task.records.clone();
        records.sort_by(|a, b| {
            a["integrationId"]
                .as_str()
                .cmp(&b["integrationId"].as_str())
        });
        let offset = offset(input["cursor"].as_str())?;
        let limit = memnive_protocol::contract::optional_integer::<usize>(&input["limit"])
            .map_err(|message| Error::new("INVALID_ARGUMENT", message))?
            .unwrap_or(50);
        let items: Vec<_> = records
            .iter()
            .skip(offset)
            .take(limit)
            .map(|record| list_item(files, record).0)
            .collect();
        let mut value = json!({"items":items});
        let next = offset.saturating_add(limit);
        if next < records.len() {
            use base64::Engine;
            value["nextCursor"] =
                json!(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(next.to_string()));
        }
        return Ok(value);
    }
    if method == "admin.integration.update" && input["action"] == "refresh" {
        return refresh(task, &signal).await;
    }
    if is_claude(task) {
        return execute_claude(task, signal).await;
    }
    let id = input["integrationId"]
        .as_str()
        .map_or_else(|| task.request.to_string(), str::to_owned);
    let dry = input["dryRun"] == true;
    if method == "admin.integration.add" {
        check_new_integration(task, &id)?;
        let names = components(input);
        let agent = adapters::agent(input["adapterId"].as_str().unwrap())?;
        let host_version = match agent {
            Agent::Codex => codex_version(files, &signal).await?,
            Agent::Agy if names.iter().any(|c| c == "hook") => agy_version(files, &signal).await?,
            _ => "unknown".into(),
        };
        let (snapshots, mut changes) = plan_install(task, &id, agent, &names)?;
        let plan = plan_value(&id, agent.name(), &changes);
        if dry {
            return Ok(json!({"integrationId":id,"status":"planned","changePlan":plan}));
        }
        let mut records = installed_records(task, &id, agent, names, &changes, &host_version)?;
        task.catalog_before =
            apply(task, &id, &mut records, &mut changes, &snapshots, &signal).await?;
        task.records = records;
        return Ok(json!({"integrationId":id,"status":"installed","changePlan":plan}));
    }
    let record = require(&task.records, &id)?;
    if method == "admin.integration.test" {
        let agent = adapters::agent(record["adapterId"].as_str().unwrap())?;
        if record["managed"]["hook"].is_object() && matches!(agent, Agent::Gemini | Agent::Agy) {
            check_recorded_paths(files, record)?;
            // Antigravity stores enabled inside the owned group. Report the
            // explicit opt-out before the resulting ownership hash mismatch.
            let disabled = disabled_hooks(files, agent).or_else(|error| {
                // Preserve the standard remediation for malformed managed files.
                check_readiness(files, record)?;
                Err(error.at(files, agent.locator("hook")))
            })?;
            if let Some(path) = disabled {
                return Err(Error::with(
                    "INTEGRATION_INGESTION_CONFLICT",
                    format!(
                        "{} disables Memnive hooks. Enable them to use conversation capture.",
                        agent.label()
                    ),
                    json!({"path":path,"warning":if agent == Agent::Gemini { "GEMINI_HOOKS_DISABLED" } else { "AGY_HOOKS_DISABLED" }}),
                ));
            }
        }
        check_readiness(files, record)?;
        trust::test_mcp(files, record, &signal).await?;
        return Ok(json!({"integrationId":id,"status":"tested"}));
    }
    check_recorded_paths(files, record)?;
    let adapter = record["adapterId"].as_str().unwrap();
    let names = components(record);
    if method == "admin.integration.remove" {
        let mut locators: Vec<_> = names
            .iter()
            .filter(|c| c.as_str() != "skills")
            .map(|c| record["managed"][c]["locator"].as_str().unwrap().into())
            .collect();
        if names.iter().any(|c| c == "skills") {
            locators.extend(skills::recorded_locators(record));
        }
        if !dry && record["managed"]["hook"]["trustedHashes"].is_array() {
            locators.push("user:.codex/config.toml".into());
        }
        let snapshots = files.read_all(locators)?;
        let mut removing = Vec::new();
        let mut skill_changes = Vec::new();
        for component in &names {
            if component == "skills" {
                skill_changes = skills::remove(files, record, &snapshots.contents)?;
            } else if checked_snapshot(files, record, component, &snapshots)?.is_some() {
                removing.push(component);
            }
        }
        if dry {
            return Ok(json!({"integrationId":id,"status":"planned"}));
        }
        let mut pending = snapshots.contents.clone();
        for c in removing {
            let l = record["managed"][c]["locator"].as_str().unwrap();
            let current = pending[l].as_deref().expect("present managed content");
            let next = adapters::remove(current, &id, c, l)?;
            pending.insert(l.into(), Some(next));
        }
        let mut changes = Vec::new();
        for (l, next) in pending {
            if next == snapshots.contents[&l] || next.is_none() {
                continue;
            }
            let replacement = next.and_then(|text| after_removal(record, &l, text));
            changes.push(Change {
                component: names
                    .iter()
                    .find(|c| record["managed"][*c]["locator"] == l)
                    .unwrap()
                    .clone(),
                locator: l.clone(),
                action: if replacement.is_none() {
                    "remove"
                } else {
                    "update"
                }
                .into(),
                expected: snapshots.contents[&l].clone(),
                replacement,
                managed: String::new(),
            });
        }
        if names.iter().any(|c| c == "hook") {
            untrust_hook(record, &snapshots, &mut changes)?;
        }
        changes.extend(skill_changes);
        let mut records = task
            .records
            .iter()
            .filter(|r| r["integrationId"] != id)
            .cloned()
            .collect::<Vec<_>>();
        task.catalog_before =
            apply(task, &id, &mut records, &mut changes, &snapshots, &signal).await?;
        task.records = records;
        return Ok(json!({"integrationId":id,"status":"removed"}));
    }
    if method != "admin.integration.update" {
        return Err(Error::io("unknown operation"));
    }
    let component = input["component"].as_str().unwrap();
    let add = input["action"] == "add";
    let enabled = names.iter().any(|c| c == component);
    if add == enabled {
        return Err(Error::with(
            "INTEGRATION_COMPONENT_INVALID",
            if add {
                "The integration component is already enabled."
            } else {
                "The integration component is not enabled."
            },
            json!({"component":component}),
        ));
    }
    let mut next_names = names.clone();
    if add {
        next_names.push(component.into());
    }
    if !add {
        next_names.retain(|c| c != component);
    }
    adapters::validate(adapter, &next_names)?;
    let agy_version = if adapter == "agy" && add && component == "hook" {
        Some(agy_version(files, &signal).await?)
    } else {
        None
    };
    let locator = record["managed"][component]["locator"]
        .as_str()
        .map_or_else(|| adapters::locator(adapter, component), str::to_owned);
    let mut locators = if component == "skills" && !add {
        skills::recorded_locators(record).collect()
    } else {
        adapters::locators(adapter, &[component.into()])
    };
    if component != "skills" {
        locators.push(locator.clone());
    }
    if adapter == "codex"
        && let Some(hook) = record["managed"]["hook"]["locator"].as_str()
    {
        locators.extend(["user:.codex/config.toml".to_owned(), hook.to_owned()]);
    }
    let snapshots = if add {
        files.read_all(locators)?
    } else {
        removal_snapshots(files, record, component, locators)?
    };
    let mut changes = if add {
        adapters::plan(
            &id,
            adapter,
            &[component.into()],
            &snapshots.contents,
            &mcp_config::selection(record)?,
            &|| files.hook_program(),
        )
        .map_err(|error| plan_error(error, files, &task.records))?
    } else if component == "skills" {
        skills::remove(files, record, &snapshots.contents)?
    } else if let Some(owned) = checked_snapshot(files, record, component, &snapshots)? {
        let current = snapshots.contents[&locator].as_deref().unwrap();
        let next = after_removal(
            record,
            &locator,
            adapters::remove(current, &id, component, &locator)?,
        );
        vec![Change {
            component: component.into(),
            locator: locator.clone(),
            action: if next.is_none() { "remove" } else { "update" }.into(),
            expected: Some(current.into()),
            replacement: next,
            managed: owned,
        }]
    } else {
        Vec::new()
    };
    if !add && component == "hook" {
        untrust_hook(record, &snapshots, &mut changes)?;
    }
    let plan = plan_value(&id, adapter, &changes);
    if dry {
        return Ok(json!({"integrationId":id,"status":"planned","changePlan":plan}));
    }
    let mut records = task.records.clone();
    let next = records
        .iter_mut()
        .find(|entry| entry["integrationId"] == id)
        .expect("registered integration");
    if let Some(version) = agy_version {
        next["hostVersion"] = json!(version);
    }
    next_names.sort();
    next["components"] = json!(next_names);
    next["adapterVersion"] = json!(adapters::agent(adapter)?.version());
    if add {
        next["managed"][component] = ownership(files, adapter, component, &changes, Some(record))?;
    } else {
        next["managed"]
            .as_object_mut()
            .unwrap()
            .shift_remove(component);
    }
    task.catalog_before = apply(task, &id, &mut records, &mut changes, &snapshots, &signal).await?;
    task.records = records;
    Ok(json!({"integrationId":id,"status":if add{"installed"}else{"removed"},"changePlan":plan}))
}

async fn refresh(task: &mut Input, signal: &watch::Receiver<bool>) -> Result<Value> {
    let id = task.input["integrationId"].as_str().unwrap();
    let mut planned = require(&task.records, id)?.clone();
    if let Some(selection) = task.input.get("personaSelection") {
        planned["personaSelection"] = selection.clone();
    }
    let record = &planned;
    check_recorded_paths(&task.files, record)?;
    let mut locators = Vec::new();
    for component in components(record) {
        if component == "skills" {
            locators.extend(skills::refresh_locators(record));
        } else {
            locators.push(
                record["managed"][component]["locator"]
                    .as_str()
                    .unwrap()
                    .into(),
            );
        }
    }
    if record["adapterId"] == "codex" && record["managed"]["hook"].is_object() {
        locators.push("user:.codex/config.toml".into());
    }
    let snapshots = task.files.read_all(locators)?;
    let (adapter, mut changes) = match record["adapterId"].as_str() {
        Some("codex") => (
            "codex",
            codex_stale_components(&task.files, record, &snapshots)?,
        ),
        Some("claude-code") => (
            "claude-code",
            claude_refresh_changes(&task.files, record, &snapshots)?,
        ),
        Some(adapter @ ("gemini" | "agy")) => {
            let target = Agent::by_name(adapter).expect("known MCP adapter");
            (
                target.name(),
                json_mcp_refresh_changes(&task.files, target, record, &snapshots)?,
            )
        }
        _ => {
            return Err(Error::new(
                "INVALID_ARGUMENT",
                "Unknown integration adapter",
            ));
        }
    };
    if record["managed"]["skills"].is_object() {
        changes.extend(skills::refresh(record, &snapshots.contents));
    }
    let dry = task.input["dryRun"] == true;
    let detected = match adapter {
        "codex" if !dry => codex_version(&task.files, signal).await.ok(),
        "agy" if !dry && record["managed"]["hook"].is_object() => {
            agy_version(&task.files, signal).await.ok()
        }
        _ => None,
    };
    cancelled(signal)?;
    // Without a usable CLI, leave unchanged Codex hooks and their trust intact.
    // Applying actual hook changes still requires trust verification in apply.
    let renew_trust =
        adapter == "codex" && detected.is_some() && record["managed"]["hook"].is_object();
    let version_changed = detected
        .as_deref()
        .is_some_and(|version| record["hostVersion"] != version);
    if !dry && (!changes.is_empty() || renew_trust || version_changed) {
        let mut records = task.records.clone();
        let next = records
            .iter_mut()
            .find(|entry| entry["integrationId"] == id)
            .expect("registered integration");
        *next = planned;
        next["adapterVersion"] = json!(adapters::agent(adapter)?.version());
        if adapter == "claude-code" {
            next["hostVersion"] = json!(claude_version(&task.files, signal).await?);
        } else if let Some(version) = detected {
            next["hostVersion"] = json!(version);
        }
        for change in changes.iter().filter(|c| c.component != "skills") {
            if change.component == "permissions" && change.managed.is_empty() {
                let permission = next["managed"]["permissions"].as_object_mut().unwrap();
                permission.shift_remove("managedContentSha256");
                permission.shift_remove("createdContainer");
            } else {
                next["managed"][&change.component]["managedContentSha256"] =
                    json!(adapters::managed_hash(&change.managed));
            }
        }
        if changes.iter().any(|c| c.component == "skills") {
            next["managed"]["skills"] = skills::current_ownership(
                &task.files,
                Agent::by_name(adapter).expect("validated adapter"),
            )?;
        }
        task.catalog_before =
            apply(task, id, &mut records, &mut changes, &snapshots, signal).await?;
        task.records = records;
    }
    Ok(
        json!({"integrationId":id,"status":if dry {"planned"} else {"installed"},"changePlan":plan_value(id,adapter,&changes)}),
    )
}

// Several components can own different parts of one settings file.
fn planned_text<'a>(
    changes: &'a [Change],
    snapshots: &'a BTreeMap<String, Option<String>>,
    locator: &str,
) -> Option<&'a str> {
    changes
        .iter()
        .rev()
        .find(|change| change.locator == locator)
        .map_or(snapshots[locator].as_deref(), |change| {
            change.replacement.as_deref()
        })
}

fn plan_json_hooks(
    target: Agent,
    id: &str,
    current: Option<&str>,
    selection: &PersonaSelection,
) -> Result<Change> {
    match target {
        Agent::Gemini => gemini_hooks::plan(id, current, selection),
        Agent::Agy => agy_hooks::plan(id, current, selection),
        _ => unreachable!("JSON MCP adapter"),
    }
}

/// The write that restores a component, unless both the file and its receipt already match.
fn overwrite(
    record: &Value,
    component: &str,
    locator: &str,
    text: Option<&str>,
    (next, managed): (String, String),
) -> Option<Change> {
    let recorded = record["managed"][component]["managedContentSha256"].as_str();
    if text == Some(next.as_str()) && recorded == Some(adapters::managed_hash(&managed).as_str()) {
        return None;
    }
    Some(Change {
        component: component.into(),
        locator: locator.into(),
        action: if text.is_some() { "update" } else { "create" }.into(),
        expected: text.map(str::to_owned),
        replacement: Some(next),
        managed,
    })
}

fn json_mcp_refresh_changes(
    files: &Files,
    target: Agent,
    record: &Value,
    snapshots: &Snapshots,
) -> Result<Vec<Change>> {
    let mut changes = Vec::new();
    let config = target.json_mcp().expect("JSON MCP adapter");
    let selection = mcp_config::selection(record)?;
    let id = record["integrationId"].as_str().unwrap();
    for component in components(record).into_iter().filter(|c| c != "skills") {
        let locator = target.locator(&component);
        let text = planned_text(&changes, &snapshots.contents, locator);
        let written = match component.as_str() {
            "hook" => plan_json_hooks(target, id, text, &selection).map(|change| {
                (
                    change.replacement.expect("planned Hook file"),
                    change.managed,
                )
            }),
            "mcp" => config.write(text, &selection),
            _ => Ok(adapters::replace_instructions(text)),
        }
        .map_err(|error| error.at(files, locator))?;
        changes.extend(overwrite(record, &component, locator, text, written));
    }
    Ok(changes)
}

fn codex_stale_components(
    files: &Files,
    record: &Value,
    snapshots: &Snapshots,
) -> Result<Vec<Change>> {
    let id = record["integrationId"].as_str().unwrap();
    let mut stale: Vec<Change> = Vec::new();
    let selection = mcp_config::selection(record)?;
    // Inline Hooks and MCP share config.toml. Build each edit on the previous one.
    for component in ["mcp", "instructions", "hook"] {
        let ownership = &record["managed"][component];
        let Some(locator) = ownership["locator"].as_str() else {
            continue;
        };
        let text = planned_text(&stale, &snapshots.contents, locator);
        let written = adapters::codex_overwrite(
            id,
            component,
            locator,
            text,
            ownership["managedContentSha256"].as_str(),
            &selection,
        )
        .map_err(|error| error.at(files, locator))?;
        stale.extend(overwrite(record, component, locator, text, written));
    }
    Ok(stale)
}

fn claude_refresh_changes(
    files: &Files,
    record: &Value,
    snapshots: &Snapshots,
) -> Result<Vec<Change>> {
    let id = record["integrationId"].as_str().unwrap();
    let mut changes: Vec<Change> = Vec::new();
    let selection = mcp_config::selection(record)?;
    // Hook and permission edits share settings.json. Apply the latter to the
    // planned Hook edit so its replacement preserves both changes.
    for component in ["mcp", "instructions", "hook", "permissions"] {
        let ownership = &record["managed"][component];
        let Some(locator) = ownership["locator"].as_str() else {
            continue;
        };
        let text = planned_text(&changes, &snapshots.contents, locator);
        if external_permission(record, component) {
            json_settings::settings(text.unwrap_or("{}"))
                .map_err(|error| error.at(files, locator))?;
            continue;
        }
        let written = match component {
            "mcp" => {
                let entry = mcp_config::claude_with_selection(&selection);
                let managed = adapters::normalize_entry(&entry)?;
                // Claude Code may format an unchanged entry differently.
                let installed = text
                    .map(|text| {
                        adapters::normalize_entry(&serde_json::from_str(text).map_err(Error::io)?)
                    })
                    .transpose()?;
                let next = match text {
                    Some(text) if installed.as_ref() == Some(&managed) => text.to_owned(),
                    _ => entry.to_string(),
                };
                Ok((next, managed))
            }
            "instructions" => Ok(adapters::replace_instructions(text)),
            "hook" => adapters::claude_hooks_write(
                text.unwrap_or("{}\n"),
                id,
                files.hook_program(),
                &selection,
            )
            .and_then(|next| {
                let managed =
                    adapters::claude_hooks_extract(&next, id)?.expect("written Claude Hooks");
                Ok((next, managed))
            }),
            _ => {
                let digest = ownership["managedContentSha256"]
                    .as_str()
                    .expect("owned permission hash");
                let change = claude_permissions::refresh(text, digest)
                    .map_err(|error| error.at(files, locator))?;
                changes.extend(change);
                continue;
            }
        }
        .map_err(|error| error.at(files, locator))?;
        changes.extend(overwrite(record, component, locator, text, written));
    }
    Ok(changes)
}

fn plan_error(mut error: Error, files: &Files, records: &[Value]) -> Error {
    if error.reason == "CODEX_CONNECTION_ALREADY_CONFIGURED"
        && let Some(owner) = error.details["integrationId"].as_str()
        && records
            .iter()
            .any(|record| record["integrationId"] == owner && record["adapterId"] == "codex")
    {
        error.details["remediation"] = json!(
            "Remove the recorded connection with memnive connect remove codex before adding a new one."
        );
    }
    // A path that cannot be resolved must not replace the conflict itself.
    if let Some(path) = error.details["locator"]
        .as_str()
        .and_then(|locator| files.path(locator).ok())
    {
        error.details["path"] = json!(path);
    }
    if error.reason.starts_with("CODEX_") {
        error.details["reason"] = json!(error.reason);
        error.reason = "INTEGRATION_APPLY_FAILED";
    }
    error
}

fn offset(cursor: Option<&str>) -> Result<usize> {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};

    let Some(cursor) = cursor else { return Ok(0) };
    let invalid_cursor = || Error::new("INVALID_ARGUMENT", "invalid cursor");
    let bytes = URL_SAFE_NO_PAD
        .decode(cursor)
        .map_err(|_| invalid_cursor())?;
    let text = std::str::from_utf8(&bytes).map_err(|_| invalid_cursor())?;
    if !text.bytes().all(|b| b.is_ascii_digit()) || text.len() > 1 && text.starts_with('0') {
        return Err(invalid_cursor());
    }
    text.parse().map_err(|_| invalid_cursor())
}

fn owned_content(
    record: &Value,
    locator: &str,
    component: &str,
    text: &str,
) -> Result<Option<String>> {
    if locator == adapters::CLAUDE_MCP {
        return adapters::normalize_entry(&serde_json::from_str(text).map_err(Error::io)?)
            .map(Some);
    }
    if record["adapterId"] == "claude-code"
        && locator == claude_permissions::SETTINGS
        && component == "hook"
    {
        return adapters::claude_hooks_extract(text, record["integrationId"].as_str().unwrap());
    }
    adapters::extract(
        text,
        record["integrationId"].as_str().unwrap(),
        component,
        locator,
    )
}
fn same_content(locator: &str, a: Option<&str>, b: Option<&str>) -> Result<bool> {
    if locator != adapters::CLAUDE_MCP {
        return Ok(a == b);
    }
    let normalize =
        |text: &str| adapters::normalize_entry(&serde_json::from_str(text).map_err(Error::io)?);
    Ok(a.map(normalize).transpose()? == b.map(normalize).transpose()?)
}
struct ClaudePlan {
    changes: Vec<Change>,
    snapshots: Snapshots,
    records: Vec<Value>,
}
fn plan_claude(task: &Input) -> Result<ClaudePlan> {
    let input = &task.input;
    let files = &task.files;
    let id = input["integrationId"]
        .as_str()
        .map_or_else(|| task.request.to_string(), str::to_owned);
    if task.operation == "admin.integration.add" {
        check_new_integration(task, &id)?;
        let names = components(input);
        let agent = Agent::ClaudeCode;
        let (snapshots, changes) = plan_install(task, &id, agent, &names)?;
        // Claude checks the host after planning, including on a dry run.
        let records = installed_records(task, &id, agent, names, &changes, "pending")?;
        return Ok(ClaudePlan {
            changes,
            snapshots,
            records,
        });
    }
    let record = require(&task.records, &id)?;
    check_recorded_paths(files, record)?;
    let names = components(record);
    let update = task.operation == "admin.integration.update";
    let add = update && input["action"] == "add";
    let mut removing = if update {
        let c = input["component"].as_str().unwrap().to_owned();
        if add && names.contains(&c) {
            return Err(Error::new(
                "INTEGRATION_COMPONENT_INVALID",
                "The integration component is already in the requested state.",
            ));
        }
        vec![c]
    } else {
        input["components"].as_array().map_or_else(
            || names.clone(),
            |a| a.iter().map(|c| c.as_str().unwrap().to_owned()).collect(),
        )
    };
    if removing.is_empty()
        || removing.iter().collect::<BTreeSet<_>>().len() != removing.len()
        || !add && removing.iter().any(|c| !names.contains(c))
    {
        return Err(Error::new(
            "INTEGRATION_COMPONENT_INVALID",
            "The integration removal component set is invalid.",
        ));
    }
    let mut remaining = names
        .iter()
        .filter(|c| add || !removing.contains(c))
        .cloned()
        .collect::<Vec<_>>();
    if add {
        remaining.extend(removing.iter().cloned());
    }
    remaining.sort();
    if update {
        adapters::validate("claude-code", &remaining)?;
    } else {
        adapters::dependencies("claude-code", &remaining)?;
    }
    let mut locators = if add {
        adapters::locators("claude-code", &removing)
    } else {
        removing
            .iter()
            .filter(|c| c.as_str() != "skills" && !external_permission(record, c))
            .map(|c| record["managed"][c]["locator"].as_str().unwrap().to_owned())
            .collect()
    };
    if !add && removing.iter().any(|c| c == "skills") {
        locators.extend(skills::recorded_locators(record));
    }
    let snapshots = if update && !add {
        removal_snapshots(
            files,
            record,
            input["component"].as_str().unwrap(),
            locators,
        )?
    } else {
        files.read_all(locators)?
    };
    let changes = if add {
        adapters::plan(
            &id,
            "claude-code",
            &removing,
            &snapshots.contents,
            &mcp_config::selection(record)?,
            &|| files.hook_program(),
        )
        .map_err(|error| plan_error(error, files, &task.records))?
    } else {
        removing.sort_by_key(|c| match c.as_str() {
            "hook" => 0,
            "mcp" => 1,
            _ => 2,
        });
        let mut pending = snapshots.contents.clone();
        let mut changes = Vec::new();
        for c in &removing {
            if c == "skills" {
                changes.extend(skills::remove(files, record, &snapshots.contents)?);
                continue;
            }
            if external_permission(record, c) {
                continue;
            }
            let locator = record["managed"][c]["locator"].as_str().unwrap();
            let current = pending[locator].clone();
            let Some(owned) = checked_snapshot(files, record, c, &snapshots)? else {
                continue;
            };
            let text = current.as_deref().unwrap();
            let next = if c == "permissions" {
                Some(claude_permissions::remove(
                    text,
                    &owned,
                    &record["managed"][c],
                )?)
            } else if locator == adapters::CLAUDE_MCP {
                None
            } else {
                Some(adapters::remove(text, &id, c, locator)?)
            };
            let next = next.and_then(|text| after_removal(record, locator, text));
            pending.insert(locator.into(), next.clone());
            changes.push(Change {
                component: c.clone(),
                locator: locator.into(),
                action: if next.is_none() { "remove" } else { "update" }.into(),
                expected: current,
                replacement: next,
                managed: owned,
            });
        }
        changes
    };
    let mut next = record.clone();
    next["components"] = json!(remaining);
    for c in &removing {
        if add {
            next["managed"][c] = ownership(files, "claude-code", c, &changes, Some(record))?;
        } else {
            next["managed"].as_object_mut().unwrap().shift_remove(c);
        }
    }
    let mut records = task
        .records
        .iter()
        .filter(|r| r["integrationId"] != id)
        .cloned()
        .collect::<Vec<_>>();
    if !remaining.is_empty() {
        records.push(next);
    }
    Ok(ClaudePlan {
        changes,
        snapshots,
        records,
    })
}
/// Detect a PATH change that leaves a bare Hook command unreachable from Git Bash.
pub(crate) fn claude_hook_program_mismatch(
    files: &Files,
    id: &str,
) -> Result<Option<(&'static str, &'static str)>> {
    let Some(text) = files.read(claude_permissions::SETTINGS)? else {
        return Ok(None);
    };
    Ok(
        match (
            adapters::claude_hook_program(&text, id)?,
            files.hook_program(),
        ) {
            // Git Bash still finds a memnive.exe in any PATH directory, even
            // one after the shim's, and then the bare name works.
            (Some("memnive"), "memnive.cmd") if !files.finds_memnive_exe() => {
                Some(("memnive", "memnive.cmd"))
            }
            _ => None,
        },
    )
}
async fn verify_claude(
    files: &Files,
    record: &Value,
    signal: &watch::Receiver<bool>,
) -> Result<String> {
    let detected = claude_version(files, signal).await?;
    if !record["managed"]["hook"].is_object() {
        return Ok(detected);
    }
    if adapters::claude_hooks_disabled(
        files
            .read(claude_permissions::SETTINGS)?
            .as_deref()
            .unwrap_or("{}"),
    )? {
        return Err(Error::with(
            "INTEGRATION_INGESTION_CONFLICT",
            "Claude Code disables all hooks; enable hooks to use conversation capture.",
            json!({"warning":"CLAUDE_HOOKS_DISABLED","disableAllHooks":true}),
        ));
    }
    let id = record["integrationId"]
        .as_str()
        .expect("registered integration");
    if let Some((recorded, expected)) = claude_hook_program_mismatch(files, id)? {
        return Err(Error::with(
            "INTEGRATION_INGESTION_CONFLICT",
            "Claude Code hooks name a program that Git Bash cannot start here.",
            json!({"warning":"CLAUDE_HOOK_PROGRAM_UNAVAILABLE","hookProgram":recorded,"expectedHookProgram":expected,"remediation":"Run memnive install --agent claude-code with the current PATH."}),
        ));
    }
    Ok(detected)
}

async fn execute_claude(task: &mut Input, signal: watch::Receiver<bool>) -> Result<Value> {
    let id = task.input["integrationId"]
        .as_str()
        .map_or_else(|| task.request.to_string(), str::to_owned);
    if task.operation == "admin.integration.test" {
        let record = require(&task.records, &id)?;
        check_readiness(&task.files, record)?;
        verify_claude(&task.files, record, &signal).await?;
        trust::test_mcp(&task.files, record, &signal).await?;
        return Ok(json!({"integrationId":id,"status":"tested"}));
    }
    let mut plan = plan_claude(task)?;
    let mut changes = plan.changes;
    let adding = adding(task);
    if adding {
        let detected = claude_version(&task.files, &signal).await?;
        let record = plan
            .records
            .iter_mut()
            .find(|record| record["integrationId"] == id)
            .expect("planned Claude integration");
        record["hostVersion"] = json!(detected);
    }
    let public = plan_value(&id, "claude-code", &changes);
    if task.input["dryRun"] == true {
        return Ok(json!({"integrationId":id,"status":"planned","changePlan":public}));
    }
    task.catalog_before = apply(
        task,
        &id,
        &mut plan.records,
        &mut changes,
        &plan.snapshots,
        &signal,
    )
    .await?;
    task.records = plan.records;
    Ok(
        json!({"integrationId":id,"status":if adding {"installed"} else {"removed"},"changePlan":public}),
    )
}
