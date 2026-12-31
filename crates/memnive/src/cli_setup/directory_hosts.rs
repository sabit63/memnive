//! Apply the reviewed permissions to each connected host, with revision-safe undo.
use super::{Error, Result};
use crate::{cli_args::Agent, cli_ui};
use chrono::{DateTime, Utc};
use memnive::platform::capture_since::{CaptureAgent, CaptureUpdate};
use memnive::platform::directories::{CodexDirectoryStore, DirectoryStore, Snapshot, match_key};
use memnive::{directory_settings, host_setup::MemorySettings};
use memnive_protocol::access::MemoryAccess;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
    time::Duration,
};

pub(super) struct Hosts {
    pub(super) home: PathBuf,
    pub(super) directory: PathBuf,
    codex_directories: CodexDirectoryStore,
    codex: Option<MemorySettings>,
    shared: (DirectoryStore, Snapshot),
    pub(super) targets: Vec<Agent>,
    pub(super) skill_agents: Vec<Agent>,
    pub(super) can_capture: bool,
    capture_agents: Vec<CaptureAgent>,
}
impl Hosts {
    pub fn prepare(home: &Path, directory: &Path, targets: &[Agent]) -> Result<Self> {
        Ok(Self {
            home: home.into(),
            directory: directory.into(),
            codex_directories: CodexDirectoryStore::for_home(home)?,
            codex: targets
                .contains(&Agent::Codex)
                .then(|| MemorySettings::prepare(directory))
                .transpose()?,
            shared: {
                let store = DirectoryStore::for_home(home)?;
                let snapshot = store.inventory()?;
                (store, snapshot)
            },
            targets: targets.to_vec(),
            skill_agents: Vec::new(),
            can_capture: false,
            capture_agents: Vec::new(),
        })
    }
    pub(super) fn set_hooks(&mut self, records: &[Value]) {
        self.can_capture = records.iter().any(|r| {
            r["components"]
                .as_array()
                .is_some_and(|names| names.iter().any(|name| name == "hook"))
        });
        // Only history importers need the time when capture started.
        self.capture_agents = memnive::platform::capture_since::capture_agents(records);
    }
    pub fn app(&self) -> String {
        self.targets
            .iter()
            .map(|agent| agent.label())
            .collect::<Vec<_>>()
            .join(", ")
    }
    pub fn storage_paths(&self) -> Vec<PathBuf> {
        let mut paths = vec![self.shared.0.path()];
        if let Some(codex) = &self.codex {
            paths.push(codex.path.clone());
        }
        paths
    }
    pub fn storage(&self) -> Value {
        let paths = self.storage_paths();
        if paths.len() == 1 {
            json!(paths[0])
        } else {
            json!(paths)
        }
    }
    pub async fn previous_access(
        &self,
        home: &Path,
        environment: &BTreeMap<String, String>,
    ) -> Result<(MemoryAccess, bool)> {
        let codex_configured = self.codex.as_ref().is_some_and(|s| s.configured);
        if self.targets != [Agent::Codex] {
            let (_, snapshot) = &self.shared;
            let key = match_key(&self.directory)?;
            let shared_configured = snapshot.entries.iter().any(|e| e.path == key);
            if shared_configured || !codex_configured {
                let access = match directory_settings::resolve_memnive(home, &self.directory) {
                    Ok(settings) => settings.map_or_default(|resolved| resolved.settings.access),
                    Err(error) if directory_settings::InvalidDirectoryGrant::is_cause(&error) => {
                        MemoryAccess::default()
                    }
                    Err(error) => return Err(error.into()),
                };
                return Ok((access, shared_configured));
            }
        }
        let access =
            match directory_settings::read(&self.directory, environment, Duration::from_secs(15))
                .await
            {
                Ok(settings) => settings.access,
                Err(error) if directory_settings::InvalidDirectoryGrant::is_cause(&error) => {
                    MemoryAccess::default()
                }
                Err(error) => return Err(error.into()),
            };
        Ok((access, codex_configured))
    }
    fn skill_commands(&self) -> impl Iterator<Item = &'static str> {
        self.skill_agents.iter().filter_map(|agent| match agent {
            Agent::ClaudeCode => Some("Claude Code skills: /memnive-recall, /memnive-resume, /memnive-save, /memnive-forget, /memnive-compact, /memnive-create-persona, /memnive-fork-persona"),
            Agent::Codex => Some("Codex skills: $memnive-recall, $memnive-resume, $memnive-save, $memnive-forget, $memnive-compact, $memnive-create-persona, $memnive-fork-persona"),
            Agent::Agy => Some("Antigravity CLI skills: /memnive-recall, /memnive-resume, /memnive-save, /memnive-forget, /memnive-compact, /memnive-create-persona, /memnive-fork-persona"),
            Agent::Gemini => None,
        })
    }
    pub fn init_steps(&self) -> Vec<String> {
        let mut steps: Vec<_> = self
            .targets
            .iter()
            .enumerate()
            .map(|(index, agent)| {
                let action = match agent {
                    Agent::Codex => "trust this project, then restart Codex or reconnect MCP.",
                    Agent::ClaudeCode => "start a new session here or reconnect with /mcp.",
                    Agent::Gemini | Agent::Agy => "start a new session in this directory.",
                };
                format!("{}. {}: {action}", index + 1, agent.label())
            })
            .collect();
        steps.push(format!(
            "{}. Ask your Agent to search memories to confirm the connection.",
            steps.len() + 1
        ));
        steps.extend(self.skill_commands().map(str::to_owned));
        steps
    }
    pub fn uninit_activation(&self) -> String {
        let mut messages = Vec::new();
        if self.codex.is_some() {
            messages.push("MCP connection disabled in config.toml; reconnect the host. Scopes and memories are retained.");
        }
        if self.targets.contains(&Agent::ClaudeCode) {
            messages.push("Claude Code: start a new session or reconnect with /mcp to apply directory permissions. Scopes and memories are retained.");
        }
        for agent in &self.targets {
            match agent {
                Agent::Gemini => messages.push(
                    "Gemini CLI: start a new session in this directory to apply permissions.",
                ),
                Agent::Agy => messages.push(
                    "Antigravity CLI: start a new session in this directory to apply permissions.",
                ),
                _ => (),
            }
        }
        messages.join("\n")
    }
    pub fn show_uninit_result(&self) -> Result<()> {
        cli_ui::success("Directory memory use stopped. Scopes and memories kept.")?;
        if self.codex.is_some() {
            cli_ui::info("Codex: trust this project and restart Codex or reconnect MCP.")?;
        }
        if self.targets.contains(&Agent::ClaudeCode) {
            cli_ui::info("Claude Code: start a new session here or reconnect with /mcp.")?;
        }
        for agent in self
            .targets
            .iter()
            .filter(|agent| matches!(agent, Agent::Gemini | Agent::Agy))
        {
            cli_ui::info(&format!(
                "{}: start a new session in this directory.",
                agent.label()
            ))?;
        }
        Ok(())
    }
    pub fn apply(&self, enabled: bool, access: &MemoryAccess, capture_on: bool) -> Result<()> {
        self.apply_with_clock(enabled, access, capture_on, Utc::now)
    }

    fn apply_with_clock(
        &self,
        enabled: bool,
        access: &MemoryAccess,
        capture_on: bool,
        now: impl FnOnce() -> DateTime<Utc>,
    ) -> Result<()> {
        let key = match_key(&self.directory)?;
        let capture = (!self.capture_agents.is_empty())
            .then(|| CaptureUpdate::prepare(&self.home, &self.capture_agents, &key))
            .transpose()?;
        let enabled_since = (enabled && capture_on && access.capture_scope.is_some()).then(now);
        let (store, snapshot) = &self.shared;
        let expected = snapshot.revision.as_deref();
        let revision = if self.targets == [Agent::Codex] {
            store.set_codex_enabled(expected, &self.directory, enabled)
        } else {
            store.upsert(expected, &self.directory, enabled, access)
        }
        .map_err(revision_error)?;
        let restore_shared = || {
            let previous = snapshot.entries.iter().find(|e| e.path == key);
            store.restore_entry(
                Some(&revision),
                &self.directory,
                previous,
                snapshot.codex_enabled.get(&key).copied(),
            )?;
            Ok(())
        };
        let mut new_directory = false;
        if let Some(codex) = &self.codex {
            new_directory = self
                .codex_directories
                .record_if_new(&self.directory)
                .map_err(|cause| rollback_error(cause, restore_shared()))?;
            if let Err(cause) = codex.write(enabled, access) {
                let undo = self
                    .forget_new_codex_directory(new_directory)
                    .and(restore_shared());
                return Err(rollback_error(cause, undo));
            }
        }
        if let Some(capture) = &capture
            && let Err(cause) = capture.record(enabled_since)
        {
            let codex_undo = self.codex.as_ref().map_or(Ok(()), |codex| {
                codex.restore(enabled, access)?;
                self.forget_new_codex_directory(new_directory)
            });
            let shared_undo = restore_shared();
            return Err(rollback_error(cause, codex_undo.and(shared_undo)));
        }
        Ok(())
    }
    fn forget_new_codex_directory(&self, added: bool) -> io::Result<()> {
        if added {
            self.codex_directories
                .forget(std::slice::from_ref(&self.directory))?;
        }
        Ok(())
    }
}

pub(super) fn includes_home(home: &Path, directory: &Path) -> io::Result<bool> {
    Ok(Path::new(&match_key(home)?).starts_with(match_key(directory)?))
}

pub(super) fn rollback_error(cause: io::Error, undo: io::Result<()>) -> Error {
    match undo {
        Ok(()) => cause.into(),
        Err(undo) => io::Error::other(format!("Directory setup failed: {cause}. Settings could not be restored: {undo}. Review memnive status before retrying the command.")).into(),
    }
}

fn revision_error(error: io::Error) -> Error {
    if error.kind() == io::ErrorKind::WouldBlock
        && error.to_string() == "DIRECTORY_REVISION_MISMATCH"
    {
        Error::state(
            "Directory settings changed during review. Run init/uninit again to review current settings.",
        )
    } else {
        error.into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn access() -> MemoryAccess {
        MemoryAccess {
            read_scopes: vec!["common".into(), "common-log".into()],
            write_scopes: vec!["common".into()],
            write_scope: Some("common".into()),
            capture_scope: Some("common-log".into()),
        }
    }
    #[tokio::test]
    async fn init_replaces_rejected_capture_grant_without_using_it() {
        let home = tempfile::tempdir().unwrap();
        let project = home.path().join("project");
        std::fs::create_dir(&project).unwrap();
        let store = DirectoryStore::for_home(home.path()).unwrap();
        store.upsert(None, &project, true, &access()).unwrap();
        let file = home.path().join(".memnive/directories.v1.json");
        let mut stored: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        stored["directories"][0]["captureScope"] = json!("unreadable");
        std::fs::write(&file, serde_json::to_vec(&stored).unwrap()).unwrap();
        assert!(directory_settings::resolve_memnive(home.path(), &project).is_err());
        let hosts = Hosts::prepare(home.path(), &project, &[Agent::ClaudeCode]).unwrap();
        let (prior, _) = hosts
            .previous_access(home.path(), &BTreeMap::new())
            .await
            .unwrap();
        assert_eq!(prior, MemoryAccess::default());
        hosts.apply(true, &access(), true).unwrap();
        assert_eq!(store.lookup(&project).unwrap().unwrap().access, access());
    }

    const BOTH: &[Agent] = &[Agent::Codex, Agent::ClaudeCode];
    const NINE: &str = "2000-01-01T09:00:00Z";
    const ELEVEN: &str = "2000-01-01T11:00:00Z";

    fn installed(agents: &[Agent]) -> Vec<Value> {
        agents
            .iter()
            .map(|agent| {
                json!({
                    "adapterId": agent.name(),
                    "components": agent.default_components().split(',').collect::<Vec<_>>()
                })
            })
            .collect()
    }

    fn installed_hosts(home: &Path, directory: &Path, records: &[Value]) -> Hosts {
        let targets = records
            .iter()
            .filter_map(|record| Agent::by_name(record["adapterId"].as_str()?))
            .collect::<Vec<_>>();
        let mut hosts = Hosts::prepare(home, directory, &targets).unwrap();
        hosts.set_hooks(records);
        hosts
    }

    fn apply_at(
        home: &Path,
        directory: &Path,
        records: &[Value],
        enabled: bool,
        access: &MemoryAccess,
        at: &str,
    ) {
        installed_hosts(home, directory, records)
            .apply_with_clock(enabled, access, true, || at.parse().unwrap())
            .unwrap();
    }

    fn entries(home: &Path) -> Vec<Value> {
        let path = home.join(".memnive/capture-since.v1.json");
        match std::fs::read(path) {
            Ok(bytes) => {
                let stored: Value = serde_json::from_slice(&bytes).unwrap();
                assert_eq!(stored["schemaVersion"], 1);
                stored["entries"].as_array().unwrap().clone()
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => vec![],
            Err(e) => panic!("{e}"),
        }
    }

    fn assert_since(home: &Path, directory: &Path, targets: &[Agent], at: &str) {
        let key = match_key(directory).unwrap();
        let actual: Vec<_> = entries(home)
            .into_iter()
            .filter(|entry| entry["path"] == key)
            .collect();
        let expected: Vec<_> = targets
            .iter()
            .map(|agent| json!({"agent":agent.name(),"path":key,"since":at}))
            .collect();
        assert_eq!(actual, expected);
    }

    #[test]
    fn capture_start_survives_scope_change_uninit_and_reactivation() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        apply_at(home, home, &installed(BOTH), true, &access(), NINE);
        assert_since(home, home, BOTH, NINE);
        let mut changed = access();
        changed.read_scopes.push("another".into());
        for (enabled, access) in [
            (true, changed),
            (false, MemoryAccess::default()),
            (true, access()),
        ] {
            apply_at(home, home, &installed(BOTH), enabled, &access, ELEVEN);
            assert_since(home, home, BOTH, NINE);
        }
    }

    #[test]
    fn child_keeps_inherited_start_unless_already_configured_without_capture() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let disabled = home.join("disabled");
        std::fs::create_dir(&disabled).unwrap();
        apply_at(
            home,
            &disabled,
            &installed(BOTH),
            false,
            &MemoryAccess::default(),
            NINE,
        );
        assert!(entries(home).is_empty());
        apply_at(home, home, &installed(BOTH), true, &access(), NINE);
        for (name, enabled) in [("init", true), ("uninit", false), ("read-only", true)] {
            let child = home.join(name);
            std::fs::create_dir(&child).unwrap();
            let mut grant = access();
            if name == "read-only" {
                grant.capture_scope = None;
            }
            apply_at(home, &child, &installed(BOTH), enabled, &grant, ELEVEN);
            assert_since(home, &child, BOTH, NINE);
        }
        apply_at(home, &disabled, &installed(BOTH), true, &access(), ELEVEN);
        assert_since(home, &disabled, BOTH, ELEVEN);
    }

    #[test]
    fn only_agents_with_an_installed_hook_record_capture_starts() {
        let cases = [
            (installed(&[Agent::Gemini]), &[][..]),
            (installed(&[Agent::Agy]), &[Agent::Agy][..]),
            (installed(&[Agent::Codex]), &[Agent::Codex][..]),
            (installed(&[Agent::ClaudeCode]), &[Agent::ClaudeCode][..]),
            (
                vec![
                    json!({"adapterId":"codex","components":["mcp"]}),
                    json!({"adapterId":"claude-code","components":["mcp","instructions"]}),
                ],
                &[][..],
            ),
            (
                vec![
                    json!({"adapterId":"codex","components":["mcp"]}),
                    json!({"adapterId":"claude-code","components":["mcp","hook"]}),
                ],
                &[Agent::ClaudeCode][..],
            ),
        ];
        for (records, recorded) in cases {
            let temp = tempfile::tempdir().unwrap();
            let home = temp.path();
            installed_hosts(home, home, &records)
                .apply_with_clock(true, &access(), false, || NINE.parse().unwrap())
                .unwrap();
            assert!(entries(home).is_empty());
            apply_at(home, home, &records, true, &access(), ELEVEN);
            assert_since(home, home, recorded, ELEVEN);
        }
    }

    #[test]
    fn capture_write_failure_restores_both_hosts_and_codex_inventory() {
        for existing in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let home = temp.path();
            let config = home.join(".codex/config.toml");
            if existing {
                std::fs::create_dir(home.join(".codex")).unwrap();
                std::fs::write(&config, "model = 'retained'\n").unwrap();
                apply_at(
                    home,
                    home,
                    &installed(BOTH),
                    false,
                    &MemoryAccess::default(),
                    NINE,
                );
            }
            let store = DirectoryStore::for_home(home).unwrap();
            let before = store.snapshot().unwrap().entries;
            let contents = std::fs::read(&config).ok();
            let inventory = CodexDirectoryStore::for_home(home).unwrap();
            let directories = inventory.read().unwrap();
            let error = installed_hosts(home, home, &installed(BOTH))
                .apply_with_clock(true, &access(), true, || {
                    // Let the initial snapshot succeed, then prevent the atomic rename.
                    std::fs::create_dir(home.join(".memnive/capture-since.v1.json")).unwrap();
                    ELEVEN.parse().unwrap()
                })
                .unwrap_err();
            assert!(!error.message.is_empty());
            assert_eq!(store.snapshot().unwrap().entries, before);
            assert_eq!(std::fs::read(&config).ok(), contents);
            assert_eq!(inventory.read().unwrap(), directories);
        }
    }

    #[test]
    fn codex_rollback_refuses_to_overwrite_a_later_edit() {
        let temp = tempfile::tempdir().unwrap();
        let settings = MemorySettings::prepare(temp.path()).unwrap();
        settings.write(true, &access()).unwrap();
        std::fs::write(&settings.path, "model = 'changed'\n").unwrap();
        assert!(settings.restore(true, &access()).is_err());
        assert_eq!(
            std::fs::read_to_string(settings.path).unwrap(),
            "model = 'changed'\n"
        );
    }

    #[test]
    fn home_and_ancestors_warn_but_project_directories_do_not() {
        let home = tempfile::tempdir().unwrap();
        let project = home.path().join("project");
        std::fs::create_dir(&project).unwrap();
        assert!(includes_home(home.path(), home.path()).unwrap());
        assert!(includes_home(home.path(), home.path().parent().unwrap()).unwrap());
        assert!(!includes_home(home.path(), &project).unwrap());
    }
    #[test]
    fn claude_only_apply_and_uninit_never_create_codex_settings() {
        let home = tempfile::tempdir().unwrap();
        let hosts = Hosts::prepare(home.path(), home.path(), &[Agent::ClaudeCode]).unwrap();
        hosts.apply(true, &access(), true).unwrap();
        let store = DirectoryStore::for_home(home.path()).unwrap();
        assert!(store.lookup(home.path()).unwrap().unwrap().enabled);
        assert!(!home.path().join(".codex").exists());
        Hosts::prepare(home.path(), home.path(), &[Agent::ClaudeCode])
            .unwrap()
            .apply(false, &MemoryAccess::default(), false)
            .unwrap();
        assert!(!store.lookup(home.path()).unwrap().unwrap().enabled);
    }
    #[test]
    fn codex_only_persona_stops_leave_shared_grants_and_inheritance_untouched() {
        use memnive::platform::{
            PlatformPaths,
            persona::{self, Reason},
        };
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let paths = PlatformPaths::for_home(home).unwrap();
        memnive::host_setup::bootstrap(home).unwrap();
        std::fs::write(
            paths.root.join("config.json"),
            r#"{"schemaVersion":1,"revision":1,"personaId":"mira"}"#,
        )
        .unwrap();
        let project = home.join("project");
        let child = project.join("child");
        std::fs::create_dir_all(&child).unwrap();
        let store = DirectoryStore::for_home(home).unwrap();
        let grant = access();
        store.upsert(None, home, true, &grant).unwrap();
        let original = store.snapshot().unwrap().entries;
        let status = |dir| persona::resolve(&paths, dir).unwrap().reason;
        let apply = |dir, enabled| {
            Hosts::prepare(home, dir, &[Agent::Codex])
                .unwrap()
                .apply(enabled, &MemoryAccess::default(), false)
                .unwrap();
            assert_eq!(store.snapshot().unwrap().entries, original);
            assert_eq!(store.lookup(&child).unwrap().unwrap().access, grant);
        };
        apply(&project, false);
        assert_eq!(status(&child), Reason::Disabled);
        apply(&child, true);
        assert_eq!(status(&child), Reason::Active);
        assert_eq!(status(&project), Reason::Disabled);
        apply(&project, true);
        assert_eq!(status(&project), Reason::Active);
        Hosts::prepare(home, &child, &[Agent::ClaudeCode])
            .unwrap()
            .apply(false, &MemoryAccess::default(), false)
            .unwrap();
        assert_eq!(status(&child), Reason::Disabled);
        assert!(!store.lookup(&child).unwrap().unwrap().enabled);
    }

    #[test]
    fn both_hosts_apply_the_same_permissions() {
        let home = tempfile::tempdir().unwrap();
        Hosts::prepare(home.path(), home.path(), &[Agent::Codex, Agent::ClaudeCode])
            .unwrap()
            .apply(true, &access(), true)
            .unwrap();
        assert_eq!(
            DirectoryStore::for_home(home.path())
                .unwrap()
                .lookup(home.path())
                .unwrap()
                .unwrap()
                .access,
            access()
        );
        assert!(
            std::fs::read_to_string(home.path().join(".codex/config.toml"))
                .unwrap()
                .contains("common")
        );
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn previous_access_uses_codex_when_only_codex_has_project_settings() {
        use std::{fs, os::unix::fs::PermissionsExt};

        let home = tempfile::tempdir().unwrap();
        let project = home.path().join("project");
        let bin = home.path().join("bin");
        fs::create_dir(&project).unwrap();
        fs::create_dir(&bin).unwrap();
        let codex = bin.join("codex");
        fs::write(
            &codex,
            include_str!("../../../../scripts/rust-cli-codex.py"),
        )
        .unwrap();
        fs::set_permissions(&codex, fs::Permissions::from_mode(0o700)).unwrap();
        let environment = BTreeMap::from([("PATH".into(), bin.to_str().unwrap().to_owned())]);
        let codex_access = MemoryAccess {
            read_scopes: vec!["global".into(), "notes".into()],
            write_scopes: vec!["notes".into()],
            write_scope: Some("notes".into()),
            capture_scope: None,
        };
        MemorySettings::prepare(&project)
            .unwrap()
            .write(true, &codex_access)
            .unwrap();
        let both_hosts =
            || Hosts::prepare(home.path(), &project, &[Agent::Codex, Agent::ClaudeCode]).unwrap();
        assert_eq!(
            both_hosts()
                .previous_access(home.path(), &environment)
                .await
                .unwrap(),
            (codex_access.clone(), true)
        );
        let store = DirectoryStore::for_home(home.path()).unwrap();
        let revision = store.upsert(None, home.path(), true, &access()).unwrap();
        assert_eq!(
            both_hosts()
                .previous_access(home.path(), &environment)
                .await
                .unwrap(),
            (codex_access, true)
        );
        store
            .upsert(Some(&revision), &project, true, &access())
            .unwrap();
        assert_eq!(
            both_hosts()
                .previous_access(home.path(), &environment)
                .await
                .unwrap(),
            (access(), true)
        );
    }
    #[test]
    fn codex_failure_restores_existing_or_absent_claude_entry() {
        for existing in [false, true] {
            let home = tempfile::tempdir().unwrap();
            let store = DirectoryStore::for_home(home.path()).unwrap();
            if existing {
                store
                    .upsert(None, home.path(), false, &MemoryAccess::default())
                    .unwrap();
            }
            let revision = store.inventory().unwrap().revision;
            store
                .set_codex_enabled(revision.as_deref(), home.path(), false)
                .unwrap();
            let before = store.snapshot().unwrap();
            let hosts =
                Hosts::prepare(home.path(), home.path(), &[Agent::Codex, Agent::ClaudeCode])
                    .unwrap();
            std::fs::create_dir(home.path().join(".codex")).unwrap();
            std::fs::write(
                home.path().join(".codex/config.toml"),
                "model = \"concurrent\"\n",
            )
            .unwrap();
            assert!(hosts.apply(true, &access(), true).is_err());
            let after = store.snapshot().unwrap();
            assert_eq!(after.entries, before.entries);
            assert_eq!(after.codex_enabled, before.codex_enabled);
            assert_eq!(
                std::fs::read_to_string(home.path().join(".codex/config.toml")).unwrap(),
                "model = \"concurrent\"\n"
            );
        }
    }
    #[test]
    fn stale_review_revision_stops_before_codex_write() {
        let home = tempfile::tempdir().unwrap();
        let hosts =
            Hosts::prepare(home.path(), home.path(), &[Agent::Codex, Agent::ClaudeCode]).unwrap();
        let store = DirectoryStore::for_home(home.path()).unwrap();
        let revision = store
            .upsert(None, home.path(), false, &MemoryAccess::default())
            .unwrap();
        let error = hosts.apply(true, &access(), true).unwrap_err();
        assert_eq!(error.status, 78);
        assert!(error.message.contains("changed during review"));
        assert_eq!(store.snapshot().unwrap().revision, Some(revision));
        assert!(!home.path().join(".codex").exists());
    }
}
