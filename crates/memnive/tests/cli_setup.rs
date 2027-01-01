#![cfg(feature = "cli")]
//! All setup actions use temporary homes, synthetic Agent files and localhost providers.
use memnive::encoding::sha256_hex;
use memnive::{
    host_setup::{self, MemorySettings, UninstallFiles},
    platform::PlatformPaths,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    path::Path,
    process::{Output, Stdio},
    time::Duration,
};
use tokio::process::Command;

#[cfg(windows)]
#[path = "common/windows.rs"]
mod test_private;

fn write_private_fixture(path: &Path, contents: &[u8]) {
    fs::write(path, contents).unwrap();
    #[cfg(windows)]
    test_private::protect(path);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }
}

fn isolated_command(home: &Path, cwd: &Path, args: &[&str]) -> Command {
    let mut command = default_home_command(home, cwd, args);
    command.arg("--home").arg(home);
    command
}

fn default_home_command(home: &Path, cwd: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_memnive"));
    command
        .args(args)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env_remove("CODEX_HOME")
        .env_remove("MEMNIVE_PERSONA")
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("GEMINI_CLI_HOME")
        .env_remove("XDG_DATA_HOME")
        .env_remove("XDG_BIN_HOME")
        .env_remove("LOCALAPPDATA")
        .env_remove("APPDATA")
        .env_remove("MEMNIVE_NO_UPDATE_CHECK")
        .env_remove("DO_NOT_TRACK")
        .env("PATH", home.join("bin"))
        .current_dir(cwd)
        .stdin(Stdio::null())
        .kill_on_drop(true);
    command
}

async fn invoke(home: &Path, cwd: &Path, args: &[&str]) -> Output {
    command_output(isolated_command(home, cwd, args)).await
}

async fn command_output(mut command: Command) -> Output {
    tokio::time::timeout(Duration::from_secs(40), command.output())
        .await
        .expect("isolated CLI deadline")
        .unwrap()
}
fn assert_status(output: &Output, status: i32) {
    assert_eq!(
        output.status.code(),
        Some(status),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn document(output: &Output, status: i32) -> Value {
    assert_status(output, status);
    serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&output.stdout)))
}

fn uninstall_text(output: &Output) -> &str {
    assert_status(output, 0);
    let text = std::str::from_utf8(&output.stdout).unwrap();
    assert!(text.starts_with("Uninstall plan:\n"), "{text}");
    assert_eq!(text.matches("Uninstall plan:").count(), 1, "{text}");
    assert!(!text.to_ascii_lowercase().contains("sha256"), "{text}");
    assert!(!text.contains("Keep: "), "{text}");
    text
}

fn uninstall_plan(output: &Output) -> String {
    let text = uninstall_text(output);
    assert!(text.ends_with("Preview only.\n"), "{text}");
    text.to_owned()
}

fn assert_uninstalled(output: &Output) {
    let text = uninstall_text(output);
    assert!(
        text.lines()
            .any(|line| line.starts_with("Memnive uninstalled.")),
        "{text}"
    );
}

#[cfg(windows)]
fn uninstall_result_file(summary: &str) -> &Path {
    assert!(
        summary.lines().any(|line| line == "Outcome: handed_off"),
        "{summary}"
    );
    Path::new(
        summary
            .lines()
            .find_map(|line| line.strip_prefix("Result File: "))
            .expect("uninstall result file"),
    )
}

fn write_inventory(path: &Path, contents: &str) {
    write_private_fixture(path, contents.as_bytes());
}

#[cfg(unix)]
async fn install_agent(home: &Path, agent: &str, components: &str) -> Value {
    cli(
        home,
        &[
            "install",
            "--agent",
            agent,
            "--components",
            components,
            "--yes",
            "--json",
        ],
    )
    .await
}

async fn cli(home: &Path, args: &[&str]) -> Value {
    document(&invoke(home, home, args).await, 0)["data"].clone()
}

#[tokio::test]
async fn connect_print_config_outputs_mcp_snippets_without_touching_home() {
    use memnive::host_setup::mcp_config;

    let home = tempfile::tempdir().unwrap();
    for (agent, placement) in [
        ("codex", "~/.codex/config.toml"),
        ("claude-code", "~/.claude.json"),
        ("gemini", "~/.gemini/settings.json"),
        ("agy", "~/.gemini/config/mcp_config.json"),
        ("generic", "configuration file"),
    ] {
        let out = invoke(
            home.path(),
            home.path(),
            &["connect", "print-config", agent],
        )
        .await;
        assert_status(&out, 0);
        let notes = String::from_utf8(out.stderr).unwrap();
        for expected in [
            placement,
            "Omitted work permissions deny access to work Scopes",
            "Persona access is separate",
            "memnive init",
            "Hooks and memory instructions are omitted",
        ] {
            assert!(notes.contains(expected), "{agent}: {notes}");
        }
        match agent {
            "codex" => {
                let toml = String::from_utf8(out.stdout).unwrap();
                assert_eq!(toml, format!("{}\n", mcp_config::codex()));
                let parsed = toml_edit::Document::parse(toml.as_str()).unwrap();
                assert_eq!(
                    parsed["mcp_servers"]["memnive"]["command"].as_str(),
                    Some("memnive")
                );
                assert!(!toml.contains("memnive:v1:"));
            }
            "claude-code" => {
                let snippet: Value = serde_json::from_slice(&out.stdout).unwrap();
                let entry = mcp_config::claude_entry();
                assert_eq!(snippet, json!({"mcpServers":{"memnive":entry}}));
                let command = notes
                    .lines()
                    .find(|line| line.starts_with("claude mcp add "))
                    .unwrap();
                let (client_args, server) = command.split_once(" -- ").unwrap();
                assert_eq!(
                    client_args,
                    "claude mcp add --scope user --transport stdio memnive"
                );
                let (command, args) = server.split_once(' ').unwrap();
                assert_eq!(entry["command"], command);
                assert_eq!(
                    entry["args"],
                    json!(args.split_whitespace().collect::<Vec<_>>())
                );
            }
            "gemini" | "agy" => {
                let snippet: Value = serde_json::from_slice(&out.stdout).unwrap();
                assert_eq!(
                    snippet,
                    json!({"mcpServers":{"memnive":{"command":"memnive","args":["serve","--host",agent]}}})
                );
            }
            "generic" => {
                let snippet: Value = serde_json::from_slice(&out.stdout).unwrap();
                assert_eq!(
                    snippet,
                    json!({"mcpServers":{"memnive":{
                        "command":"memnive","args":["serve"],"env":{
                            "MEMNIVE_READ_SCOPES":"global,project,project-log","MEMNIVE_CAPTURE_SCOPE":"project-log","MEMNIVE_WRITE_SCOPES":"project",
                            "MEMNIVE_DEFAULT_SCOPE":"project"
                        }
                    }}})
                );
            }
            _ => unreachable!("test agent"),
        }
        for path in [".memnive", ".codex", ".claude", ".claude.json"] {
            assert!(!home.path().join(path).exists(), "{agent} created {path}");
        }
        assert_eq!(fs::read_dir(home.path()).unwrap().count(), 0);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn agy_is_detected_and_registers_managed_mcp_and_skills() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let bin = home.join("bin");
    let settings = home.join(".gemini/config/mcp_config.json");
    let gemini = home.join(".gemini/settings.json");
    let project = home.join("project");
    fs::create_dir_all(&bin).unwrap();
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    fs::create_dir(&project).unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::write(bin.join("agy"), "#!/bin/sh\necho 1.5.22\n").unwrap();
    fs::set_permissions(bin.join("agy"), fs::Permissions::from_mode(0o700)).unwrap();
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_memnive"), bin.join("memnive")).unwrap();
    let original = "{\n  \"mcpServers\": {\n    \"other\": {\"command\":\"other\"}\n  }\n}\n";
    fs::write(&settings, original).unwrap();
    fs::write(&gemini, "{}").unwrap();

    let preview = document(
        &invoke(
            home,
            home,
            &["install", "--agent", "agy", "--dry-run", "--json"],
        )
        .await,
        0,
    );
    let changes = preview["changes"][1]["changes"].as_array().unwrap();
    assert_eq!(changes.len(), 12);
    assert_eq!(changes[0]["component"], "mcp");
    assert_eq!(changes[1]["component"], "hook");
    assert!(
        changes[2..]
            .iter()
            .all(|change| change["component"] == "skills")
    );
    assert_eq!(fs::read_to_string(&settings).unwrap(), original);
    assert!(!home.join(".memnive").exists());

    let result = wizard(
        home,
        home,
        json!(["install"]),
        json!([
            ["Which Agents should Memnive connect? (Space selects, Enter continues)", {"keys":"\r"}],
            ["Connect the selected Agents with these changes?", {"keys":"\r"}]
        ]),
    )
    .await;
    assert_eq!(result["status"], 0, "{result}");
    assert!(
        result["output"]
            .as_str()
            .unwrap()
            .contains("Antigravity CLI connected."),
        "{result}"
    );
    let installed = fs::read_to_string(&settings).unwrap();
    let config: Value = serde_json::from_str(&installed).unwrap();
    assert_eq!(
        config["mcpServers"],
        json!({"other":{"command":"other"},"memnive":{"command":"memnive","args":["serve","--host","agy"]}})
    );
    assert_eq!(fs::read_to_string(&gemini).unwrap(), "{}");
    assert!(!home.join(".gemini/GEMINI.md").exists());
    let list = cli(home, &["connect", "ls", "--json"]).await;
    assert_eq!(list["items"][0]["host"], "agy");
    assert_eq!(
        list["items"][0]["components"],
        json!(["hook", "mcp", "skills"])
    );
    let agent = list["items"][0]["adapterId"].as_str().unwrap();
    assert_eq!(
        cli(home, &["connect", "test", agent, "--json"]).await["status"],
        "tested"
    );
    let init = document(
        &invoke(
            home,
            &project,
            &["init", "--scope-name", "global", "--yes", "--json"],
        )
        .await,
        0,
    );
    assert_eq!(init["data"]["app"], "Antigravity CLI");
    assert!(init["data"]["activation"].as_str().unwrap().lines().any(|line| line ==
        "Antigravity CLI skills: /memnive-recall, /memnive-resume, /memnive-save, /memnive-forget, /memnive-compact"));
    assert_eq!(init["data"]["capture"], true);
    let refresh = cli(home, &["install", "--refresh", "--agent", "agy", "--json"]).await;
    assert_eq!(refresh[0]["status"], "unchanged");
    let disabled = document(
        &invoke(home, &project, &["uninit", "--yes", "--json"]).await,
        0,
    );
    assert!(
        !disabled["data"]["activation"]
            .as_str()
            .unwrap()
            .contains("skills:")
    );
    cli(home, &["connect", "remove", agent, "--yes", "--json"]).await;
    assert_eq!(fs::read_to_string(&settings).unwrap(), original);
    assert_eq!(fs::read_to_string(&gemini).unwrap(), "{}");
    stop_worker(home).await;
}

#[cfg(unix)]
#[tokio::test]
async fn agy_dry_run_reports_unsupported_version_when_adding_hook() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let bin = home.join("bin");
    let settings = home.join(".gemini/config/mcp_config.json");
    fs::create_dir_all(&bin).unwrap();
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    use std::os::unix::fs::PermissionsExt;
    let agy = bin.join("agy");
    fs::write(&agy, "#!/bin/sh\necho 1.5.22\n").unwrap();
    fs::set_permissions(&agy, fs::Permissions::from_mode(0o700)).unwrap();
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_memnive"), bin.join("memnive")).unwrap();
    fs::write(&settings, "{}\n").unwrap();

    assert_status(
        &invoke(
            home,
            home,
            &[
                "install",
                "--agent",
                "agy",
                "--components",
                "mcp,skills",
                "--yes",
                "--json",
            ],
        )
        .await,
        0,
    );
    fs::write(&agy, "#!/bin/sh\necho 1.5.21\n").unwrap();

    let preview = document(
        &invoke(
            home,
            home,
            &[
                "install",
                "--agent",
                "agy",
                "--components",
                "mcp,hook,skills",
                "--dry-run",
                "--json",
            ],
        )
        .await,
        0,
    );
    let agy_change = preview["changes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|change| change["adapterId"] == "agy")
        .unwrap();
    assert_eq!(agy_change["action"], "unavailable");
    assert_eq!(agy_change["reason"], "AGENT_HOST_VERSION_UNSUPPORTED");
    stop_worker(home).await;
}

#[tokio::test]
async fn gemini_forget_warns_even_when_the_diagnostic_is_saved() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    host_setup::bootstrap(home).unwrap();
    let id = uuid::Uuid::now_v7().to_string();
    let ownership = json!({"locator":"user:.gemini/settings.json","path":home.join(".gemini/settings.json"),
        "fileExisted":true,"managedContentSha256":"0".repeat(64)});
    let catalog = json!({"schemaVersion":1,"records":[{
        "integrationId":id,"adapterId":"gemini","adapterVersion":"2.0.0","adapterApiVersion":1,
        "host":"gemini","hostVersion":"1","target":"user","createdAt":"2026-11-26T00:00:00Z",
        "components":["mcp","hook"],"managed":{"hook":ownership,"mcp":ownership}
    }]});
    write_inventory(
        &home.join(".memnive/integrations.v1.json"),
        &catalog.to_string(),
    );
    assert_eq!(host_setup::integrations(home).unwrap().len(), 1);
    let input = json!({"cwd":home, "session_id":"private-session", "hook_event_name":"BeforeTool",
        "tool_name":"mcp_memnive_memory_forget", "tool_input":"private content"});
    let stdin = home.join("event");
    fs::write(&stdin, input.to_string()).unwrap();
    use memnive::capture::RejectionReason::*;
    let store = memnive::capture::Store::for_home(home).unwrap();
    let map = home.join(".memnive/capture/gemini-turns.v1.json");
    for reason in [
        GeminiForgetTurnMissing,
        GeminiForgetMapInvalid,
        GeminiForgetMapUnavailable,
    ] {
        if reason == GeminiForgetMapInvalid {
            write_private_fixture(&map, b"{");
        } else if reason == GeminiForgetMapUnavailable {
            fs::remove_file(&map).unwrap();
            fs::create_dir(&map).unwrap();
        }
        let mut command = isolated_command(
            home,
            home,
            &["__hook", "--host", "gemini", "--connection", &id],
        );
        command
            .env_remove("MEMNIVE_NO_CAPTURE")
            .stdin(fs::File::open(&stdin).unwrap());
        let output = command_output(command).await;
        assert_status(&output, 0);
        let warning = String::from_utf8(output.stderr).unwrap();
        assert!(
            warning.contains("could not mark this Gemini turn for forgetting"),
            "{warning}"
        );
        assert!(!warning.contains("private"));
        assert_eq!(store.rejections("gemini").unwrap()[&reason].count, 1);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn gemini_managed_integration_lifecycle() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let project = home.join("project");
    let folder = home.join(".gemini");
    let settings = folder.join("settings.json");
    let instructions = folder.join("GEMINI.md");
    let original_settings = "{\n  // Preserve this comment\n  \"theme\": \"dark\",\n  \"hooks\": {\n    \"BeforeAgent\": [\n      {\"hooks\":[{\"type\":\"command\",\"command\":\"custom-hook\"}]}\n    ]\n  },\n  \"mcpServers\": {\n    \"other\": {\"command\":\"other\"}\n  }\n}\n";
    let original_instructions = "# User instructions\n";
    for directory in [&project, &folder, &home.join("bin")] {
        fs::create_dir(directory).unwrap();
    }
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_memnive"), home.join("bin/memnive")).unwrap();
    fs::write(&settings, original_settings).unwrap();
    fs::write(&instructions, original_instructions).unwrap();

    let preview = document(
        &invoke(
            home,
            home,
            &["install", "--agent", "gemini", "--dry-run", "--json"],
        )
        .await,
        0,
    );
    assert_eq!(preview["changes"][1]["action"], "create");
    assert_eq!(fs::read_to_string(&settings).unwrap(), original_settings);
    assert_eq!(
        fs::read_to_string(&instructions).unwrap(),
        original_instructions
    );
    assert!(!home.join(".memnive").exists());

    let installed = cli(home, &["install", "--agent", "gemini", "--yes", "--json"]).await;
    assert_eq!(installed["status"], "applied");
    let list = cli(home, &["connect", "ls", "--json"]).await;
    let item = &list["items"][0];
    assert_eq!(item["host"], "gemini");
    assert_eq!(item["state"], "ready");
    assert_eq!(item["components"], json!(["hook", "instructions", "mcp"]));
    let agent = item["adapterId"].as_str().unwrap();
    let connected_settings = fs::read_to_string(&settings).unwrap();
    assert!(connected_settings.contains("custom-hook"));
    assert!(connected_settings.contains("memnive __hook --host gemini --connection"));
    assert!(connected_settings.contains("\"theme\": \"dark\""));
    assert!(connected_settings.contains("// Preserve this comment"));
    assert!(connected_settings.contains("\"other\": {\"command\":\"other\"}"));
    let connected_instructions = fs::read_to_string(&instructions).unwrap();
    assert!(connected_instructions.starts_with(original_instructions));
    assert!(connected_instructions.contains("memory_read"));
    assert_eq!(
        cli(home, &["connect", "test", agent, "--json"]).await["status"],
        "tested"
    );

    let initialized = document(
        &invoke(
            home,
            &project,
            &["init", "--scope-name", "global", "--yes", "--json"],
        )
        .await,
        0,
    );
    assert_eq!(initialized["data"]["app"], "Gemini CLI");
    assert_eq!(
        initialized["data"]["nextSteps"],
        json!(["memnive dashboard"])
    );
    let access = || {
        memnive::directory_settings::resolve_memnive(home, &project)
            .unwrap()
            .unwrap()
            .settings
            .access
    };
    assert_eq!(access().write_scope.as_deref(), Some("global"));
    assert!(access().capture_scope.is_some());
    assert_eq!(initialized["data"]["capture"], true);
    assert!(!project.join(".codex").exists());
    document(
        &invoke(home, &project, &["uninit", "--yes", "--json"]).await,
        0,
    );
    assert_eq!(access(), memnive_protocol::access::MemoryAccess::default());

    cli(
        home,
        &[
            "connect",
            "update",
            agent,
            "--remove-component",
            "instructions",
            "--yes",
            "--json",
        ],
    )
    .await;
    assert_eq!(
        fs::read_to_string(&instructions).unwrap(),
        original_instructions
    );
    cli(home, &["install", "--agent", "gemini", "--yes", "--json"]).await;
    assert_eq!(
        fs::read_to_string(&instructions).unwrap(),
        connected_instructions
    );
    let unchanged = cli(
        home,
        &["install", "--refresh", "--agent", "gemini", "--json"],
    )
    .await;
    assert_eq!(unchanged[0]["status"], "unchanged");

    let mut wrong_home =
        isolated_command(home, home, &["connect", "remove", agent, "--yes", "--json"]);
    wrong_home.env("GEMINI_CLI_HOME", home.join("other-home"));
    let wrong_home = command_output(wrong_home).await;
    assert!(!wrong_home.status.success());
    let error: Value = serde_json::from_slice(&wrong_home.stdout).unwrap();
    assert!(error["issues"][0]["details"]["recordedPath"].is_string());
    assert_eq!(fs::read_to_string(&settings).unwrap(), connected_settings);

    let edited = connected_settings.replace("\"command\": \"memnive\"", "\"command\": \"custom\"");
    assert_ne!(edited, connected_settings);
    fs::write(&settings, &edited).unwrap();
    let refused = invoke(home, home, &["connect", "remove", agent, "--yes", "--json"]).await;
    assert!(!refused.status.success());
    assert_eq!(fs::read_to_string(&settings).unwrap(), edited);
    assert_eq!(
        fs::read_to_string(&instructions).unwrap(),
        connected_instructions
    );
    fs::write(&settings, connected_settings).unwrap();
    cli(home, &["connect", "remove", agent, "--yes", "--json"]).await;
    assert_eq!(fs::read_to_string(&settings).unwrap(), original_settings);
    assert_eq!(
        fs::read_to_string(&instructions).unwrap(),
        original_instructions
    );

    cli(home, &["install", "--agent", "gemini", "--yes", "--json"]).await;
    assert_uninstalled(&invoke(home, home, &["uninstall", "--yes"]).await);
    assert_eq!(fs::read_to_string(settings).unwrap(), original_settings);
    assert_eq!(
        fs::read_to_string(instructions).unwrap(),
        original_instructions
    );
    assert!(host_setup::integrations(home).unwrap().is_empty());
}
async fn install(home: &Path) {
    let result = cli(home, &["install", "--json"]).await;
    assert_eq!(result["status"], "applied", "{result}");
}
/// Stops the Worker and waits for its lock to go away. `worker stop` replies
/// `stopping` before the Worker exits, so a later check would race the exit.
#[cfg(unix)]
async fn stop_worker(home: &Path) {
    cli(home, &["worker", "stop", "--yes", "--json"]).await;
    let lock = PlatformPaths::for_home(home).unwrap().worker_lock;
    tokio::time::timeout(Duration::from_secs(10), async {
        while lock.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("Worker lock remained after worker stop");
}
async fn purge(home: &Path) {
    assert_uninstalled(&invoke(home, home, &["uninstall", "--purge", "--yes"]).await);
    assert!(!home.join(".memnive").exists());
}
#[cfg(unix)]
async fn wizard(home: &Path, cwd: &Path, args: Value, answers: Value) -> Value {
    wizard_with(home, cwd, json!({"args":args,"answers":answers})).await
}
/// Runs `scripts/rust-cli-wizard.py` with a full specification, which may
/// also set environment variables (`env`) and delay an answer (`after`).
#[cfg(unix)]
async fn wizard_with(home: &Path, cwd: &Path, specification: Value) -> Value {
    let mut command = Command::new("/usr/bin/python3");
    command
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../scripts/rust-cli-wizard.py"
        ))
        .arg(env!("CARGO_BIN_EXE_memnive"))
        .arg(home)
        .arg(cwd)
        .arg(specification.to_string())
        .env("NO_COLOR", "1")
        .env_remove("CODEX_HOME")
        .env_remove("MEMNIVE_PERSONA")
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("GEMINI_CLI_HOME")
        .kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(35), command.output())
        .await
        .unwrap()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn directory_owned_blocks_match_the_fixture() {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../test/fixtures/rust-migration/cli-setup.json"
    ))
    .unwrap();
    for case in fixture["settings"].as_array().unwrap() {
        let access = serde_json::from_value(case["access"].clone()).unwrap();
        let result = host_setup::render_memory_settings(
            case["content"].as_str().unwrap(),
            case["enabled"].as_bool().unwrap(),
            &access,
        );
        if case["error"] == true {
            assert!(result.is_err(), "{case}");
        } else {
            assert_eq!(
                result.unwrap(),
                case["expected"].as_str().unwrap(),
                "{case}"
            );
        }
    }
}
#[test]
fn concurrent_settings_edit_and_unowned_file_are_retained() {
    let directory = tempfile::tempdir().unwrap();
    fs::create_dir(directory.path().join(".codex")).unwrap();
    let path = directory.path().join(".codex/config.toml");
    fs::write(&path, "model = \"before\"\n").unwrap();
    let settings = MemorySettings::prepare(directory.path()).unwrap();
    fs::write(&path, "model = \"after\"\n").unwrap();
    let access = serde_json::from_value(json!({"readScopes":[],"writeScopes":[]})).unwrap();
    assert!(settings.write(false, &access).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), "model = \"after\"\n");
    fs::write(&path, "[mcp_servers.memnive]\ncommand = \"foreign\"\n").unwrap();
    assert!(MemorySettings::prepare(directory.path()).is_err());
}
fn listed_commands(help: &str) -> Vec<(&str, Vec<&str>)> {
    help.split("\n\n")
        .filter_map(|section| {
            let (heading, commands) = section.split_once(":\n")?;
            if !matches!(
                heading,
                "Setup" | "Daily use" | "Settings and history" | "Maintenance" | "Commands"
            ) {
                return None;
            }
            Some((
                heading,
                commands
                    .lines()
                    .map(|line| {
                        assert!(!line.ends_with('.'), "{line}");
                        line.split_whitespace().next().unwrap()
                    })
                    .collect(),
            ))
        })
        .collect()
}

#[tokio::test]
async fn help_and_completion_cover_the_command_tree_without_node_or_home_writes() {
    let home = tempfile::tempdir().unwrap();
    let mut topics = vec![Vec::new()];
    let mut checked = Vec::new();
    while let Some(topic) = topics.pop() {
        let mut args = vec!["help"];
        args.extend(topic.iter().map(String::as_str));
        let output = invoke(home.path(), home.path(), &args).await;
        assert_status(&output, 0);
        let help = String::from_utf8(output.stdout).unwrap();
        for hidden in ["__remote", "--plan", "--expected-plan", "--expected "] {
            assert!(!help.contains(hidden), "{help}");
        }
        assert!(
            help.contains(format!("Usage: memnive {}", topic.join(" ")).trim_end()),
            "{help}"
        );
        let (local, global) = help.split_once("\nGlobal Options:\n").unwrap();
        assert!(
            local.contains("Options:\n") && local.contains("-h, --help"),
            "{help}"
        );
        assert!(
            !local.contains("--home <PATH>") && global.contains("--home <PATH>"),
            "{help}"
        );
        if topic.is_empty() {
            assert!(local.contains("--version"));
        }
        if topic == ["install"] {
            assert!(!help.contains("--refresh"), "{help}");
        }
        if topic == ["init"] || topic == ["admin", "scope", "create"] {
            assert!(!help.contains("Enter cancels"));
        }
        for (_, commands) in listed_commands(local) {
            for name in commands {
                let mut child = topic.clone();
                child.push(name.to_owned());
                topics.push(child);
            }
        }
        checked.push(topic.join(" "));
    }
    for flag in ["--help", "-h", "help"] {
        let output = invoke(home.path(), home.path(), &[flag]).await;
        assert_status(&output, 0);
        let help = std::str::from_utf8(&output.stdout).unwrap();
        assert_eq!(
            listed_commands(help),
            [
                ("Setup", vec!["install", "init", "uninit", "uninstall"]),
                ("Daily use", vec!["status", "dashboard", "tool"]),
                (
                    "Settings and history",
                    vec!["connect", "provider", "config", "history", "persona"]
                ),
                (
                    "Maintenance",
                    vec!["worker", "remote", "update", "admin", "help"]
                ),
            ]
        );
    }
    for topic in [
        "update",
        "history scan",
        "admin usage",
        "worker clear-cache",
        "tool list",
        "tool call",
        "admin scope delete",
        "config set",
        "worker restart",
    ] {
        assert!(checked.iter().any(|checked| checked == topic), "{topic}");
    }
    for hidden in ["serve", "completion"] {
        assert!(!checked.iter().any(|topic| topic == hidden));
        let output = invoke(home.path(), home.path(), &["help", hidden]).await;
        assert_status(&output, 0);
    }
    for shell in ["bash", "zsh", "fish"] {
        let output = invoke(home.path(), home.path(), &["completion", shell]).await;
        assert_status(&output, 0);
        let script = String::from_utf8(output.stdout).unwrap();
        for name in [
            "memnive", "rollback", "diagnose", "history", "http", "force",
        ] {
            assert!(script.contains(name), "{shell}: {name}");
        }
        // clap_complete's fish generator emits flags through two subcommand levels.
        if shell != "fish" {
            assert!(script.contains("--confirm"), "{shell}");
        }
        // Fish spells long options as "-l name". "plan" is also a public stage value.
        let script = script.replace(" -l ", " --");
        for hidden in [
            "__hook",
            "__remote",
            "--plan",
            "--expected-plan",
            "--expected",
            "__worker",
            "__launch-worker",
            "__uninstall",
            "__probe",
            "__install-runtime",
        ] {
            assert!(
                !script
                    .split(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_')
                    .any(|word| word == hidden),
                "{shell}: {hidden}"
            );
        }
    }
    let error = document(
        &invoke(
            home.path(),
            home.path(),
            &["install", "--", "--help", "--json"],
        )
        .await,
        64,
    );
    assert_eq!(error["command"], "install");
    assert_eq!(error["outcome"], "error");
    assert_eq!(error["schemaVersion"], 1);
    assert!(error["data"].is_null());
    assert_eq!(error["issues"][0]["code"], "INVALID_ARGUMENT");
    assert_eq!(error["issues"][0]["category"], "INVALID_ARGUMENT");
    let version = invoke(home.path(), home.path(), &["--version"]).await;
    assert_status(&version, 0);
    assert_eq!(
        String::from_utf8_lossy(&version.stdout).trim(),
        env!("CARGO_PKG_VERSION")
    );
    let no_args = Command::new(env!("CARGO_BIN_EXE_memnive"))
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .current_dir(home.path())
        .stdin(Stdio::null())
        .output()
        .await
        .unwrap();
    assert_status(&no_args, 64);
    let help = invoke(home.path(), home.path(), &["--help"]).await;
    assert_status(&help, 0);
    assert_eq!(
        String::from_utf8_lossy(&no_args.stdout).trim_end(),
        String::from_utf8_lossy(&help.stdout).trim_end()
    );
    assert_eq!(fs::read_dir(home.path()).unwrap().count(), 0);
}

#[cfg(unix)]
#[tokio::test]
async fn installer_honors_default_home_locations_and_reports_the_invalid_path() {
    use std::os::unix::fs::symlink;
    let home = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    symlink(other.path(), home.path().join(".cache")).unwrap();
    host_setup::bootstrap(home.path()).unwrap();
    let bin = home.path().join("commands");
    let status = |bin: &Path| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_memnive"));
        command
            .args(["status", "--json"])
            .env("HOME", home.path())
            .env("XDG_DATA_HOME", home.path().join("data"))
            .env("XDG_BIN_HOME", bin)
            .env("XDG_CACHE_HOME", other.path());
        command
    };
    let result = document(&command_output(status(&bin)).await, 0);
    assert_eq!(
        result["data"]["runtime"]["command"],
        json!(bin.join("memnive"))
    );
    let error = document(&command_output(status(other.path())).await, 0);
    assert!(
        error["data"]["runtime"]["reason"]
            .as_str()
            .unwrap()
            .contains(other.path().to_str().unwrap())
    );
}

#[tokio::test]
async fn status_before_install_reports_that_memnive_is_not_initialized() {
    let home = tempfile::tempdir().unwrap();
    let output = invoke(home.path(), home.path(), &["status", "--json"]).await;
    let result = document(&output, 2);
    assert_eq!(result["issues"][0]["code"], "DATABASE_NOT_INITIALIZED");
    assert!(!home.path().join(".memnive").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn non_unicode_environment_is_filtered_for_install_dry_run() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

    let fixture = tempfile::tempdir().unwrap();
    let home = fixture.path();
    let install = || isolated_command(home, home, &["install", "--dry-run", "--json"]);
    let invalid = OsStr::from_bytes(b"private-value-\xff");

    let mut command = install();
    command.env("OLDPWD", invalid);
    let planned = document(&command_output(command).await, 0);
    assert_eq!(planned["outcome"], "planned");

    let mut command = install();
    command.env("CODEX_HOME", invalid);
    let output = command_output(command).await;
    let failed = document(&output, 78);
    let issue = &failed["issues"][0];
    assert_eq!(issue["code"], "PROCESS_ENVIRONMENT_INVALID");
    assert!(issue["message"].as_str().unwrap().contains("CODEX_HOME"));
    assert!(!String::from_utf8_lossy(&output.stdout).contains("private-value"));
    assert!(!String::from_utf8_lossy(&output.stderr).contains("private-value"));
}

#[cfg(unix)]
#[tokio::test]
async fn tool_reports_non_unicode_scope_environment_without_leaking_values() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

    let fixture = tempfile::tempdir().unwrap();
    let home = fixture.path();
    let mut command = isolated_command(home, home, &["tool", "list"]);
    command.env(
        "MEMNIVE_READ_SCOPES",
        OsStr::from_bytes(b"private-value-\xff"),
    );
    let output = command_output(command).await;
    let reply = document(&output, 1);
    assert!(memnive_protocol::contract::cui_tools_list().is_valid(&reply));
    assert_eq!(reply["error"]["code"], "INVALID_ARGUMENT");
    assert!(
        reply["error"]["message"]
            .as_str()
            .unwrap()
            .contains("MEMNIVE_READ_SCOPES")
    );
    assert!(!reply.to_string().contains("private-value"));
    assert!(output.stderr.is_empty());
}

#[tokio::test]
async fn invalid_inventory_is_a_state_error_and_home_errors_use_display() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    host_setup::bootstrap(home).unwrap();
    let inventory = home.join(".memnive/integrations.v1.json");
    write_private_fixture(&inventory, b"invalid");
    for args in [
        &["install", "--dry-run", "--json"][..],
        &["connect", "test", "codex", "--json"],
    ] {
        let error = document(&invoke(home, home, args).await, 78);
        assert_eq!(error["issues"][0]["code"], "FAILED_PRECONDITION");
        let message = error["issues"][0]["message"].as_str().unwrap();
        assert!(
            message.starts_with("Integration inventory '")
                && message.contains("integrations.v1.json"),
            "{message}"
        );
        assert!(
            message.ends_with("invalid JSON at line 1, column 1"),
            "{message}"
        );
    }

    let output = invoke(home, home, &["install", "--dry-run"]).await;
    assert_status(&output, 78);
    assert!(!String::from_utf8_lossy(&output.stderr).contains("install --help"));

    let output = Command::new(env!("CARGO_BIN_EXE_memnive"))
        .arg("__worker")
        .env_remove("HOME")
        .env_remove("USERPROFILE")
        .output()
        .await
        .unwrap();
    assert_status(&output, 1);
    assert_eq!(
        String::from_utf8(output.stderr).unwrap().trim(),
        "memnive: Home directory unavailable"
    );
}

#[tokio::test]
async fn dry_run_and_invalid_setup_do_not_create_a_runtime() {
    let home = tempfile::tempdir().unwrap();
    let planned = document(
        &invoke(
            home.path(),
            home.path(),
            &["install", "--dry-run", "--json"],
        )
        .await,
        0,
    );
    assert_eq!(planned["outcome"], "planned");
    for flags in [vec!["uninit"], vec!["uninit", "--dry-run"]] {
        let output = invoke(home.path(), home.path(), &flags).await;
        assert_status(&output, 0);
        assert_eq!(
            std::str::from_utf8(&output.stdout).unwrap(),
            "This directory is not set up for Memnive. Nothing to stop.\n"
        );
        assert!(output.stderr.is_empty());
        let mut json_flags = flags;
        json_flags.push("--json");
        let output = invoke(home.path(), home.path(), &json_flags).await;
        assert_eq!(document(&output, 0)["data"]["outcome"], "unchanged");
        assert!(output.stderr.is_empty());
    }
    let output = invoke(
        home.path(),
        home.path(),
        &["uninstall", "--dry-run", "--json"],
    )
    .await;
    let plan = document(&output, 0);
    assert_eq!(plan["command"], "uninstall");
    assert_eq!(plan["data"]["outcome"], "planned");
    assert!(output.stderr.is_empty());
    let refused = invoke(home.path(), home.path(), &["uninstall", "--json"]).await;
    assert_eq!(
        document(&refused, 64)["issues"][0]["code"],
        "INVALID_ARGUMENT"
    );
    assert!(refused.stderr.is_empty());
    let planned =
        uninstall_plan(&invoke(home.path(), home.path(), &["uninstall", "--dry-run"]).await);
    assert_eq!(
        planned,
        format!(
            "Uninstall plan:\n  No Agent integrations or installed commands to remove.\n  Data: keep {}\nPreview only.\n",
            Path::new("~").join(".memnive").display()
        )
    );
    for args in [
        &["install", "--agent", "codex", "--json"][..],
        &["provider", "add", "--generation", "--vector", "--json"],
        &["provider", "add", "--provider-id", "provider", "--json"],
        &["config", "set", "revision", "2", "--json"],
        &["config", "set", "waitHours", "6.5", "--json"],
        &["config", "set", "queryVectorCache", "0", "--json"],
    ] {
        document(&invoke(home.path(), home.path(), args).await, 64);
    }
    assert_status(&invoke(home.path(), home.path(), &["uninstall"]).await, 64);
    assert_eq!(fs::read_dir(home.path()).unwrap().count(), 0);
    let refused = document(
        &invoke(
            home.path(),
            home.path(),
            &["__uninstall", "--review", "stale-review", "--yes", "--json"],
        )
        .await,
        70,
    );
    assert!(
        refused["issues"][0]["message"]
            .as_str()
            .unwrap()
            .contains("ownership changed")
    );
    assert_eq!(fs::read_dir(home.path()).unwrap().count(), 0);
}
#[tokio::test]
async fn install_reports_one_shortcut_in_preview_and_result() {
    let home = tempfile::tempdir().unwrap();
    let bin = tempfile::tempdir().unwrap();
    let built = Path::new(env!("CARGO_BIN_EXE_memnive"));
    let executable = bin.path().join(built.file_name().unwrap());
    fs::copy(built, &executable).unwrap();
    let run = async |dry_run: bool| {
        let mut command = Command::new(&executable);
        command.arg("install");
        if dry_run {
            command.arg("--dry-run");
        }
        command
            .args(["--yes", "--json", "--home"])
            .arg(home.path())
            .env("HOME", home.path())
            .env("USERPROFILE", home.path())
            .env("XDG_DATA_HOME", bin.path())
            .env("APPDATA", bin.path());
        document(&command_output(command).await, 0)
    };
    let missing = run(true).await;
    let changes: Vec<_> = missing["changes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|change| change["kind"] == "shortcut")
        .collect();
    assert_eq!(changes.len(), 1);
    let path = Path::new(changes[0]["path"].as_str().unwrap());
    assert!(path.starts_with(home.path()));
    assert_eq!(
        *changes[0],
        json!({"kind":"shortcut","action":"skip","reason":"desktop-missing","path":path})
    );
    fs::write(
        bin.path().join(memnive::release::desktop_executable()),
        b"desktop",
    )
    .unwrap();
    let change = |reply: Value| {
        reply["changes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["kind"] == "shortcut")
            .unwrap()
            .clone()
    };
    assert_eq!(
        change(run(true).await),
        json!({"kind":"shortcut","action":"create","path":path})
    );
    assert_eq!(fs::read_dir(home.path()).unwrap().count(), 0);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, b"unrelated").unwrap();
    let foreign = run(true).await;
    assert_eq!(foreign["issues"][0]["severity"], "warning");
    assert_eq!(
        change(foreign),
        json!({"kind":"shortcut","action":"skip","reason":"not-owned","path":path})
    );
    let skipped = run(false).await;
    assert_eq!(skipped["issues"][0]["code"], "SHORTCUT_NOT_OWNED");
    assert_eq!(change(skipped["data"].clone())["reason"], "not-owned");
    assert_eq!(fs::read(path).unwrap(), b"unrelated");
    fs::remove_file(path).unwrap();
    for action in ["create", "retain"] {
        let installed = run(false).await;
        assert_eq!(
            change(installed["data"].clone()),
            json!({"kind":"shortcut","action":action,"path":path})
        );
        assert!(path.exists());
    }
}

#[tokio::test]
async fn install_repeats_keep_configuration_and_keys_and_purge_waits_for_exit() {
    let home = tempfile::tempdir().unwrap();
    install(home.path()).await;
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    let config = fs::read(paths.root.join("config.json")).unwrap();
    let keys = fs::read_dir(paths.root.join("keys"))
        .unwrap()
        .map(|e| {
            let path = e.unwrap().path();
            let bytes = fs::read(&path).unwrap();
            (path, bytes)
        })
        .collect::<Vec<_>>();
    assert!(paths.database.is_file());
    let scopes = cli(home.path(), &["admin", "scope", "ls", "--json"]).await;
    assert_eq!(scopes["items"].as_array().unwrap().len(), 1);
    assert_eq!(scopes["items"][0]["name"], "global");
    let repeated = cli(home.path(), &["install", "--json"]).await;
    assert_eq!(repeated["status"], "unchanged");
    assert_eq!(repeated["changes"].as_array().unwrap().len(), 2);
    assert_eq!(repeated["changes"][1]["kind"], "shortcut");
    assert_eq!(repeated["changes"][0]["kind"], "config");
    assert_eq!(fs::read(paths.root.join("config.json")).unwrap(), config);
    for (path, bytes) in keys {
        assert_eq!(fs::read(path).unwrap(), bytes);
    }
    let read = cli(home.path(), &["config", "ls", "--json"]).await;
    assert!(read["values"].is_array());
    assert!(paths.database.is_file());
    let patch = cli(
        home.path(),
        &["config", "set", "waitHours", "6", "--yes", "--json"],
    )
    .await;
    assert_eq!(patch["status"], "applied");
    assert_eq!(patch["configRevision"], 1);
    let wait = cli(home.path(), &["config", "get", "waitHours", "--json"]).await;
    assert_eq!(wait["value"], 6);
    let patch = cli(
        home.path(),
        &[
            "config",
            "set",
            "queryVectorCache",
            "false",
            "--yes",
            "--json",
        ],
    )
    .await;
    assert_eq!(patch["status"], "applied");
    let cache = cli(
        home.path(),
        &["config", "get", "queryVectorCache", "--json"],
    )
    .await;
    assert_eq!(cache["value"], false);
    let key = "personaFullContextInterval";
    let get = ["config", "get", key, "--json"];
    assert_eq!(cli(home.path(), &get).await["value"], 0);
    let patch = cli(home.path(), &["config", "set", key, "3", "--yes", "--json"]).await;
    assert_eq!(patch["status"], "applied");
    assert_eq!(cli(home.path(), &get).await["value"], 3);
    let cleared = cli(home.path(), &["worker", "clear-cache", "--json"]).await;
    assert_eq!(cleared, json!({"cleared":true}));
    assert_ne!(fs::read(paths.root.join("config.json")).unwrap(), config);
    let value = cli(home.path(), &["config", "get", "schemaVersion", "--json"]).await;
    assert_eq!(value["value"], 1);
    assert_uninstalled(&invoke(home.path(), home.path(), &["uninstall", "--yes"]).await);
    assert!(paths.database.is_file());
    assert!(!paths.worker_lock.exists());
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(!paths.worker_lock.exists());
    purge(home.path()).await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(!paths.root.exists());
}
#[tokio::test]
async fn commands_before_setup_neither_start_a_worker_nor_create_a_database() {
    let home = tempfile::tempdir().unwrap();
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    for args in [
        &["config", "ls", "--json"][..],
        &["admin", "scope", "ls", "--json"],
        &["connect", "ls", "--json"],
    ] {
        let refused = document(&invoke(home.path(), home.path(), args).await, 2);
        assert_eq!(
            refused["issues"][0]["code"], "DATABASE_NOT_INITIALIZED",
            "{args:?}"
        );
        assert!(!paths.database.exists(), "{args:?}");
    }
    for args in [
        &["connect", "test", "codex", "--json"][..],
        &[
            "connect",
            "update",
            "codex",
            "--add-component",
            "skills",
            "--json",
        ],
        &["connect", "remove", "codex", "--json"],
    ] {
        let result = document(&invoke(home.path(), home.path(), args).await, 2);
        assert_eq!(result["issues"][0]["code"], "NOT_FOUND");
        assert_eq!(
            result["issues"][0]["details"]["integrationReason"],
            "INTEGRATION_NOT_FOUND"
        );
        assert!(
            result["issues"][0]["message"]
                .as_str()
                .unwrap()
                .contains("memnive install --agent codex")
        );
    }
    let refused = invoke(
        home.path(),
        home.path(),
        &["__worker", "--idle-timeout-ms", "0"],
    )
    .await;
    assert!(!refused.status.success());
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("memnive install"),
        "{}",
        String::from_utf8_lossy(&refused.stderr)
    );
    assert!(!paths.database.exists());
    assert!(!paths.root.join("keys").exists());
    // Configuration alone does not stand in for the keys, and the Worker
    // checks again under its owner lock.
    host_setup::bootstrap(home.path()).unwrap();
    fs::remove_dir_all(paths.root.join("keys")).unwrap();
    let refused = document(
        &invoke(home.path(), home.path(), &["config", "ls", "--json"]).await,
        2,
    );
    assert_eq!(refused["issues"][0]["code"], "DATABASE_NOT_INITIALIZED");
    assert!(
        memnive::Worker::start_initialized(home.path(), None)
            .await
            .is_err()
    );
    assert!(!paths.database.exists());
    install(home.path()).await;
    assert!(paths.database.is_file());
    purge(home.path()).await;
}
#[tokio::test]
async fn existing_database_missing_keys_or_invalid_configuration_is_not_overwritten() {
    let home = tempfile::tempdir().unwrap();
    install(home.path()).await;
    let root = home.path().join(".memnive");
    let keys = fs::read_dir(root.join("keys"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect::<Vec<_>>();
    fs::remove_file(&keys[0]).unwrap();
    let database = root.join("data/memory.sqlite3");
    fs::create_dir_all(database.parent().unwrap()).unwrap();
    let db = b"existing data";
    fs::write(&database, db).unwrap();
    let missing = document(
        &invoke(home.path(), home.path(), &["install", "--json"]).await,
        75,
    );
    assert_eq!(missing["issues"][0]["code"], "REDACTION_KEY_UNAVAILABLE");
    assert!(!keys[0].exists());
    assert_eq!(fs::read(root.join("data/memory.sqlite3")).unwrap(), db);
    fs::write(root.join("config.json"), "{broken").unwrap();
    let invalid = document(
        &invoke(home.path(), home.path(), &["install", "--json"]).await,
        78,
    );
    assert_eq!(invalid["data"]["code"], "CONFIG_INVALID");
    assert_eq!(invalid["issues"][0]["code"], "INTEGRITY_ERROR");
    assert_eq!(
        fs::read_to_string(root.join("config.json")).unwrap(),
        "{broken"
    );
}
#[cfg(unix)]
fn codex(home: &Path) {
    use std::os::unix::fs::PermissionsExt;
    fs::create_dir_all(home.join("bin")).unwrap();
    let path = home.join("bin/codex");
    fs::write(&path, include_str!("../../../scripts/rust-cli-codex.py")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}
#[tokio::test]
async fn bare_config_requires_a_subcommand_like_provider() {
    for parent in ["config", "provider"] {
        let output = Command::new(env!("CARGO_BIN_EXE_memnive"))
            .arg(parent)
            .output()
            .await
            .unwrap();
        assert_status(&output, 64);
        assert!(output.stdout.is_empty());
        let help = std::str::from_utf8(&output.stderr).unwrap();
        assert!(help.contains(&format!("Usage: memnive {parent} [OPTIONS] <COMMAND>")));
        assert!(help.contains("Commands:\n"));
    }
}

#[tokio::test]
async fn uninstall_applies_with_json_confirmation() {
    let home = tempfile::tempdir().unwrap();
    host_setup::bootstrap(home.path()).unwrap();
    let output = invoke(home.path(), home.path(), &["uninstall", "--yes", "--json"]).await;
    let result = document(&output, 0);
    assert_eq!(result["command"], "uninstall");
    assert_eq!(result["data"]["outcome"], "applied");
    assert!(output.stderr.is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn config_ls_lists_worker_settings() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    install(home).await;
    let list = invoke(home, home, &["config", "ls"]).await;
    assert_status(&list, 0);
    assert!(String::from_utf8_lossy(&list.stdout).contains("waitHours"));
    stop_worker(home).await;
}

#[tokio::test]
async fn provider_select_unchanged_succeeds_without_confirmation() {
    let home = tempfile::tempdir().unwrap();
    install(home.path()).await;
    let result = cli(
        home.path(),
        &["provider", "select", "--vector", "none", "--json"],
    )
    .await;
    assert_eq!(result["status"], "already_selected");
    assert_eq!(result["previous"], result["selection"]);
    #[cfg(unix)]
    stop_worker(home.path()).await;
}

#[tokio::test]
async fn provider_add_reports_required_flags_for_its_kind() {
    let home = tempfile::tempdir().unwrap();
    for (args, message) in [
        (
            &["--generation"][..],
            "Specify --provider-id and --model for the generation provider.",
        ),
        (
            &["--generation", "--model", "gpt-6-luna"],
            "Specify --provider-id for the generation provider.",
        ),
        (
            &["--generation", "--provider-id", "fixture"],
            "Specify --model for the generation provider.",
        ),
        (
            &["--vector", "--provider-id", "fixture"],
            "Specify --provider-id, --endpoint, --model-id, --dimensions and --max-chars for the HTTP Embedding provider.",
        ),
    ] {
        let args = [&["provider", "add", "--dry-run", "--json"][..], args].concat();
        let result = document(&invoke(home.path(), home.path(), &args).await, 64);
        assert_eq!(result["issues"][0]["message"], message);
    }
}

#[tokio::test]
async fn init_reports_the_required_install_command_and_rejects_empty_scope_names() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let output = invoke(home, home, &["init"]).await;
    assert_status(&output, 78);
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("Try next:\n  memnive install --agent <codex|claude-code|gemini|agy>\n")
    );
    let error = document(
        &invoke(home, home, &["init", "--scope-name", "", "--yes", "--json"]).await,
        64,
    );
    assert_eq!(error["issues"][0]["message"], "Scope name cannot be empty.");
}

#[cfg(unix)]
#[tokio::test]
async fn interrupting_agent_selection_leaves_a_fresh_home_untouched() {
    let home = tempfile::tempdir().unwrap();
    let result = wizard(
        home.path(),
        home.path(),
        json!(["install"]),
        json!([
            ["Which Agents should Memnive connect?", {"keys":"\u{3}"}]
        ]),
    )
    .await;
    assert_eq!(result["status"], 130, "{result}");
    assert!(
        result["output"]
            .as_str()
            .unwrap()
            .contains("Cancelled. Nothing was changed.")
    );
    assert!(!home.path().join(".memnive").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn declining_provider_registration_exits_without_starting_a_worker() {
    let home = tempfile::tempdir().unwrap();
    let result = wizard(
        home.path(),
        home.path(),
        json!([
            "provider",
            "add",
            "--generation",
            "--model",
            "gpt-6-luna",
            "--provider-id",
            "fixture",
            "--credential-env",
            "FIXTURE_KEY"
        ]),
        json!([["Register this provider?", {"keys":"n"}]]),
    )
    .await;
    assert_eq!(result["status"], 130, "{result}");
    assert!(
        result["output"]
            .as_str()
            .unwrap()
            .contains("Cancelled. Nothing was changed.")
    );
    assert!(!home.path().join(".memnive/run/worker.lock").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn interactive_provider_preview_prompts_for_a_model_without_registering() {
    let home = tempfile::tempdir().unwrap();
    let result = wizard(
        home.path(),
        home.path(),
        json!(["provider", "add", "--dry-run", "--provider-id", "fixture"]),
        json!([
            ["Provider kind", {"keys":"\r"}],
            ["Generation model", {"keys":"\r"}],
            ["OPENAI_API_KEY", {"keys":"\r"}]
        ]),
    )
    .await;
    assert_eq!(result["status"], 0, "{result}");
    let output = result["output"].as_str().unwrap();
    assert!(!output.contains("Credential:"), "{output}");
    assert!(output.contains("Status: planned"), "{output}");
    assert!(!home.path().join(".memnive").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn embedding_registration_retries_each_invalid_field_before_advancing() {
    let home = tempfile::tempdir().unwrap();
    let result = wizard_with(
        home.path(),
        home.path(),
        json!({
            "args": ["provider", "add", "--vector", "--provider-id", "embed"],
            "term":"dumb",
            "answers":[
                ["HTTP Embedding endpoint", ""],
                ["This field cannot be empty.", "http://127.0.0.1:8000/v1/embeddings"],
                ["Embedding model ID", ""], ["This field cannot be empty.", "sample"],
                ["Vector dimensions", "0"], ["Enter a positive integer.", "128"],
                ["Maximum characters per Embedding input", "-3"], ["Enter a positive integer.", ""],
                ["API key environment variable (empty for none)", ""],
                ["Register this provider? [Y/n]", "n"]
            ]
        }),
    )
    .await;
    assert_eq!(result["status"], 130, "{result}");
    let output = result["output"].as_str().unwrap();
    for expected in [
        "e.g. http://127.0.0.1:8000/v1/embeddings",
        "Dimensions: 128",
        "Max characters: 1500",
        "Cancelled. Nothing was changed.",
    ] {
        assert!(output.contains(expected), "{output}");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_prompt_stays_open_when_the_worker_it_launched_exits() {
    let home = tempfile::tempdir().unwrap();
    codex(home.path());
    install(home.path()).await;
    stop_worker(home.path()).await;
    let outcome = wizard_with(
        home.path(),
        home.path(),
        json!({
            "args": ["provider", "add", "--generation", "--model", "gpt-6-luna", "--provider-id", "fixture", "--credential-env", "FIXTURE_TEST_KEY"],
            "env": {"NODE_ENV": "test", "MEMNIVE_INTERNAL_IDLE_TIMEOUT_MS": "500"},
            "answers": [
                ["Register this provider?", {"keys":"\r"}],
                ["Select fixture for generation and run a connection test?", {"keys":"\r","after":2}]
            ],
        }),
    )
    .await;
    assert_eq!(outcome["status"], 0, "{outcome}");
    let output = outcome["output"].as_str().unwrap();
    for hidden in [
        "Config Revision",
        "Preview Plan Hash",
        "Variable Name",
        "Observation",
    ] {
        assert!(!output.contains(hidden), "{output}");
    }
    assert!(output.contains("none → fixture"), "{output}");
    assert_eq!(
        output.matches("--allow-generation true").count(),
        1,
        "{output}"
    );
    assert!(
        output.contains("memnive provider select --generation 'fixture'"),
        "{output}"
    );
    assert!(!home.path().join(".memnive/run/worker.lock").exists());
}
#[cfg(unix)]
#[test]
fn uninstall_refuses_redirected_paths_and_foreign_commands_and_rechecks_ownership() {
    use std::os::unix::fs::symlink;
    let home = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let exe = Path::new(env!("CARGO_BIN_EXE_memnive"));
    symlink(outside.path(), home.path().join(".local")).unwrap();
    assert!(UninstallFiles::plan(home.path(), &BTreeMap::new(), false).is_err());
    fs::remove_file(home.path().join(".local")).unwrap();
    fs::create_dir_all(home.path().join(".local/bin")).unwrap();
    let shim = home.path().join(".local/bin/memnive");
    fs::write(&shim, "foreign").unwrap();
    assert!(UninstallFiles::plan(home.path(), &BTreeMap::new(), false).is_err());
    fs::remove_file(&shim).unwrap();
    native_uninstall_fixture(home.path());
    let plan = UninstallFiles::plan(home.path(), &BTreeMap::new(), false).unwrap();
    fs::remove_file(&shim).unwrap();
    fs::write(&shim, "changed").unwrap();
    assert!(
        plan.lock()
            .and_then(|mut locked| locked.stage(exe, false))
            .is_err()
    );
    assert_eq!(fs::read_to_string(shim).unwrap(), "changed");
}

fn cargo_uninstall_fixture(home: &Path) -> std::path::PathBuf {
    let source = home.join("checkout");
    fs::create_dir_all(source.join("src/bin")).unwrap();
    fs::write(
        source.join("Cargo.toml"),
        "[package]\nname = \"memnive\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[workspace]\n",
    )
    .unwrap();
    for name in ["memnive", "unrelated"] {
        fs::write(source.join(format!("src/bin/{name}.rs")), "fn main() {}\n").unwrap();
    }
    let output = std::process::Command::new(env!("CARGO"))
        .args(["install", "--offline", "--path", ".", "--root"])
        .arg(home.join(".cargo"))
        .current_dir(&source)
        .env("CARGO_TARGET_DIR", source.join("target"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let desktop = source.join("desktop");
    fs::create_dir_all(desktop.join("src")).unwrap();
    fs::write(desktop.join("Cargo.toml"), "[package]\nname = \"memnive-desktop\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[workspace]\n").unwrap();
    fs::write(desktop.join("src/main.rs"), "fn main() {}\n").unwrap();
    let output = std::process::Command::new(env!("CARGO"))
        .args(["install", "--offline", "--path"])
        .arg(&desktop)
        .arg("--root")
        .arg(home.join(".cargo"))
        .env("CARGO_TARGET_DIR", source.join("target"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    home.join(".cargo")
        .join("bin")
        .join(format!("memnive{}", std::env::consts::EXE_SUFFIX))
}

#[tokio::test]
async fn uninstall_removes_cargo_binary_and_tracking_but_keeps_source_and_sibling_binaries() {
    for purge_data in [false, true] {
        let home = tempfile::tempdir().unwrap();
        let running = cargo_uninstall_fixture(home.path());
        fs::copy(env!("CARGO_BIN_EXE_memnive"), &running).unwrap();
        let call = |args: &[&str]| {
            let mut command = Command::new(&running);
            command
                .args(args)
                .arg("--home")
                .arg(home.path())
                .env_remove("XDG_DATA_HOME")
                .env_remove("XDG_BIN_HOME")
                .env_remove("LOCALAPPDATA")
                .stdin(Stdio::null())
                .kill_on_drop(true);
            command
        };
        let installed = document(&call(&["install", "--json"]).output().await.unwrap(), 0);
        assert_eq!(installed["data"]["status"], "applied");
        let dry = uninstall_plan(&call(&["uninstall", "--dry-run"]).output().await.unwrap());
        let command_line = |path: &Path| {
            format!(
                "  Command: remove {}",
                Path::new("~")
                    .join(path.strip_prefix(home.path()).unwrap())
                    .display()
            )
        };
        assert!(
            dry.lines().any(|line| line == command_line(&running)),
            "{dry}"
        );
        assert!(running.exists());
        let desktop =
            running.with_file_name(format!("memnive-desktop{}", std::env::consts::EXE_SUFFIX));
        assert!(
            dry.lines().any(|line| line == command_line(&desktop)),
            "{dry}"
        );
        assert!(desktop.exists());
        assert_status(&call(&["uninstall"]).output().await.unwrap(), 64);
        assert!(running.exists());
        #[cfg(unix)]
        {
            let failed = call(&["uninstall", "--purge", "--yes"])
                .env("PATH", home.path().join("empty-path"))
                .output()
                .await
                .unwrap();
            assert_status(&failed, 70);
            assert!(String::from_utf8_lossy(&failed.stdout).contains("Could not run Cargo"));
            assert!(running.exists());
            // Plain install created protection keys without starting a Worker.
            assert!(home.path().join(".memnive/keys").exists());
        }
        let args = if purge_data {
            vec!["uninstall", "--purge", "--yes"]
        } else {
            vec!["uninstall", "--yes"]
        };
        let result = call(&args).output().await.unwrap();
        #[cfg(unix)]
        assert_uninstalled(&result);
        #[cfg(windows)]
        {
            let result_file = uninstall_result_file(uninstall_text(&result));
            tokio::time::timeout(Duration::from_secs(40), async {
                loop {
                    if let Ok(bytes) = fs::read(result_file)
                        && let Ok(result) = serde_json::from_slice::<Value>(&bytes)
                    {
                        assert_eq!(result["data"]["outcome"], "applied", "{result}");
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
            })
            .await
            .unwrap();
        }
        assert!(!running.exists());
        assert!(!desktop.exists());
        let receipt: Value =
            serde_json::from_slice(&fs::read(home.path().join(".cargo/.crates2.json")).unwrap())
                .unwrap();
        let bins = receipt["installs"]
            .as_object()
            .unwrap()
            .values()
            .next()
            .unwrap()["bins"]
            .as_array()
            .unwrap();
        assert_eq!(
            bins,
            &vec![json!(format!("unrelated{}", std::env::consts::EXE_SUFFIX))]
        );
        assert!(
            home.path()
                .join(".cargo/bin")
                .join(format!("unrelated{}", std::env::consts::EXE_SUFFIX))
                .exists()
        );
        assert!(home.path().join("checkout/src/bin/memnive.rs").exists());
        assert_eq!(home.path().join(".memnive/keys").exists(), !purge_data);
        if !purge_data {
            purge(home.path()).await;
        }
    }
}

#[test]
fn cargo_uninstall_rechecks_ownership_before_removing_any_installation() {
    let home = tempfile::tempdir().unwrap();
    let binary = cargo_uninstall_fixture(home.path());
    let exe = Path::new(env!("CARGO_BIN_EXE_memnive"));
    let (_, shim, _) = native_uninstall_fixture(home.path());
    let plan = UninstallFiles::plan(home.path(), &BTreeMap::new(), false).unwrap();
    assert!(plan.removals.contains(&binary));
    assert!(plan.removals.contains(&shim));
    assert!(plan.contains_executable(&binary));
    let receipt = home.path().join(".cargo/.crates.toml");
    let before = fs::read_to_string(&receipt).unwrap();
    fs::write(&receipt, format!("{before}\n")).unwrap();
    assert_ne!(
        plan.review_sha256(),
        UninstallFiles::plan(home.path(), &BTreeMap::new(), false)
            .unwrap()
            .review_sha256()
    );
    assert!(
        plan.lock()
            .and_then(|mut locked| locked.stage(exe, false))
            .is_err()
    );
    assert!(binary.exists());
    assert!(shim.exists());
    fs::write(&receipt, "invalid Cargo metadata").unwrap();
    let plan = UninstallFiles::plan(home.path(), &BTreeMap::new(), false).unwrap();
    let mut locked = plan.lock().unwrap();
    locked.stage(exe, false).unwrap();
    assert!(binary.exists());
    assert!(
        locked
            .delete()
            .unwrap_err()
            .to_string()
            .contains("Cargo uninstall failed")
    );
    assert!(binary.exists());
    assert!(shim.exists());
    fs::remove_file(&receipt).unwrap();
    assert!(UninstallFiles::plan(home.path(), &BTreeMap::new(), false).is_err());
}

fn native_uninstall_fixture(
    home: &Path,
) -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
    native_runtime_fixture(home, b"synthetic runtime executable")
}

fn native_runtime_fixture(
    home: &Path,
    binary: &[u8],
) -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
    use memnive::release::{self, CommandFile, Paths, Receipt, Slot};

    let paths = Paths::new(home, &BTreeMap::new()).unwrap();
    let target = release::target();
    let suffix = std::env::consts::EXE_SUFFIX;
    let manifest = serde_json::to_vec(&json!({
        "schemaVersion": 2, "format": "memnive-rust-binary", "version": "0.1.0",
        "gitTag": "v0.1.0", "commitSha": "d".repeat(40), "preview": true,
        "createdAt": "2025-01-01T00:00:00Z", "noticesSha256": sha256_hex(b"[]"),
        "artifacts": [{"target": target, "path": format!("memnive-0.1.0-{target}{suffix}"),
            "sha256": sha256_hex(binary), "size": binary.len(), "minimumOs": "test"}]
    }))
    .unwrap();
    let id = sha256_hex(&manifest);
    let folder = paths.versions.join(&id);
    fs::create_dir_all(&folder).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&paths.data, fs::Permissions::from_mode(0o700)).unwrap();
    }
    fs::create_dir_all(paths.shim.parent().unwrap()).unwrap();
    fs::write(folder.join(release::MANIFEST), manifest).unwrap();
    fs::write(folder.join("third-party-notices.json"), b"[]").unwrap();
    let executable = paths.executable(&id).unwrap();
    fs::write(&executable, binary).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(executable, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let command = paths.command(&id).unwrap();
    let CommandFile::File(text) = &command;
    fs::write(&paths.shim, text).unwrap();
    let receipt = Receipt {
        schema_version: 2,
        target: memnive::release::target(),
        repository: "synthetic/memnive".into(),
        runtime: paths.versions.clone(),
        shim: paths.shim.clone(),
        current: Slot {
            release_id: id,
            version: "0.1.0".into(),
            command,
        },
        previous: None,
    };
    fs::write(&paths.receipt, serde_json::to_vec(&receipt).unwrap()).unwrap();
    fs::write(paths.shim.parent().unwrap().join("unrelated"), b"keep").unwrap();
    (paths.data, paths.shim, folder)
}

#[tokio::test]
async fn local_update_rejects_unknown_versions_and_protects_downgrades() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    native_uninstall_fixture(home);
    host_setup::bootstrap(home).unwrap();
    let checkout = home.join("checkout");
    fs::create_dir_all(checkout.join("crates/memnive")).unwrap();
    fs::write(checkout.join("crates/memnive/Cargo.toml"), "").unwrap();
    fs::write(checkout.join("package.json"), "{}").unwrap();
    let script = if cfg!(windows) {
        "install.ps1"
    } else {
        "install.sh"
    };
    fs::write(
        checkout.join(script),
        r#"echo '{"data":{"outcome":"planned"},"issues":[]}'"#,
    )
    .unwrap();
    let manifest = checkout.join("Cargo.toml");
    let update = async |flag: &str| {
        invoke(
            home,
            home,
            &["update", "--local", "checkout", flag, "--json"],
        )
        .await
    };
    for content in [
        None,
        Some("[package]\nversion='0.2.0'"),
        Some("[workspace.package]\nversion='broken'"),
        Some("[workspace.package]\nversion='0.02.0'"),
        Some("[workspace.package]\nversion='0.2.0-rc..1'"),
    ] {
        if let Some(content) = content {
            fs::write(&manifest, content).unwrap();
        }
        let result = document(&update("--yes").await, 78);
        assert!(
            result["issues"][0]["message"]
                .as_str()
                .unwrap()
                .contains("Cargo.toml")
        );
    }
    fs::write(&manifest, "[workspace.package]\nversion='0.0.9'").unwrap();
    let config = home.join(".memnive/config.json");
    let original = fs::read(&config).unwrap();
    fs::write(
        &config,
        r#"{"schemaVersion":1,"revision":1,"personaId":"mira"}"#,
    )
    .unwrap();
    for flag in ["--dry-run", "--yes"] {
        let result = document(&update(flag).await, 78);
        assert!(
            result["issues"][0]["message"]
                .as_str()
                .unwrap()
                .contains("Downgrade blocked")
        );
    }
    fs::write(config, original).unwrap();
    let id = home.join(".memnive/worker-database-id.v1.json");
    let old = serde_json::to_vec(&uuid::Uuid::now_v7()).unwrap();
    write_private_fixture(&id, &old);
    assert_status(&update("--dry-run").await, 0);
    assert_eq!(fs::read(&id).unwrap(), old);
    assert_status(&update("--yes").await, 0);
    assert_eq!(fs::read(&id).unwrap(), old);

    let paths = memnive::release::Paths::new(home, &BTreeMap::new()).unwrap();
    let receipt = fs::read(&paths.receipt).unwrap();
    let mut after = paths.load().unwrap().unwrap();
    after.current.version = "0.0.9".into();
    after.current.release_id = "a".repeat(64);
    after.current.command = paths.command(&after.current.release_id).unwrap();
    fs::write(checkout.join("after"), serde_json::to_vec(&after).unwrap()).unwrap();
    let (observe, activate) = if cfg!(windows) {
        (
            "Copy-Item -LiteralPath ../.memnive/worker-database-id.v1.json -Destination observed -Force",
            format!(
                "Copy-Item -LiteralPath after -Destination '{}' -Force",
                paths.receipt.display()
            ),
        )
    } else {
        (
            "/bin/cp ../.memnive/worker-database-id.v1.json observed",
            format!("/bin/cp after '{}'", paths.receipt.display()),
        )
    };
    let token = PlatformPaths::for_home(home)
        .unwrap()
        .root
        .join("mcp.token");
    for (outcome, status, activated, has_token) in [
        ("applied", 0, true, false),
        ("cancelled", 0, false, true),
        ("error", 1, false, true),
        ("error", 7, true, true),
        ("applied", 0, false, true),
        ("applied", 0, true, true),
    ] {
        if has_token {
            write_private_fixture(&token, b"unused");
        } else {
            let _ = fs::remove_file(&token);
        }
        write_private_fixture(&id, &old);
        fs::write(&paths.receipt, &receipt).unwrap();
        let publish = if activated { activate.as_str() } else { "" };
        let result = json!({"data":{"outcome":outcome},"issues":[]});
        fs::write(
            checkout.join(script),
            format!("{observe}\n{publish}\necho '{result}'\nexit {status}\n"),
        )
        .unwrap();
        let output = document(
            &isolated_command(
                home,
                home,
                &["update", "--local", "checkout", "--yes", "--json"],
            )
            .env("MEMNIVE_NO_INSTALL_REFRESH", "1")
            .output()
            .await
            .unwrap(),
            status,
        );
        assert_eq!(output["data"]["outcome"], outcome);
        let issues = output["issues"].as_array().unwrap();
        let warning = issues
            .iter()
            .find(|issue| issue["code"] == "MCP_HTTP_RESTART_REQUIRED");
        assert_eq!(warning.is_some(), activated && has_token, "{output}");
        if let Some(issue) = warning {
            assert_eq!(issue["severity"], "warning");
            assert!(
                issue["message"]
                    .as_str()
                    .unwrap()
                    .contains("If `serve --http` is running")
            );
        }
        let skipped = issues
            .iter()
            .find(|issue| issue["code"] == "INTEGRATION_REFRESH_SKIPPED");
        assert_eq!(skipped.is_some(), activated && status != 0, "{output}");
        if let Some(issue) = skipped {
            assert_eq!(issue["severity"], "warning");
            assert!(
                issue["message"]
                    .as_str()
                    .unwrap()
                    .contains("Integration refresh was skipped")
            );
            // The test runs with --home, so the command names that home.
            let command = issue["remediationCommand"].as_str().unwrap();
            assert!(command.contains(" install --home "), "{command}");
            assert!(issue["message"].as_str().unwrap().contains(command));
        }
        let observed = fs::read(checkout.join("observed")).unwrap();
        assert_ne!(observed, old);
        // An applied installer result also prevents undo when the receipt disagrees.
        let expected = if activated || outcome == "applied" {
            &observed
        } else {
            &old
        };
        assert_eq!(&fs::read(&id).unwrap(), expected);
    }

    fs::write(&paths.receipt, &receipt).unwrap();
    write_private_fixture(&id, &old);
    let text = invoke(home, home, &["update", "--local", "checkout", "--yes"]).await;
    assert_status(&text, 0);
    assert!(String::from_utf8_lossy(&text.stderr).contains("If `serve --http` is running"));

    // An unreadable post-install receipt cannot establish that activation failed.
    fs::write(&paths.receipt, &receipt).unwrap();
    write_private_fixture(&id, &old);
    fs::write(checkout.join("after"), "invalid").unwrap();
    fs::write(
        checkout.join(script),
        format!("{observe}\n{activate}\nexit 1\n"),
    )
    .unwrap();
    let failed = document(&update("--yes").await, 1);
    assert!(
        failed["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|issue| issue["code"] == "DATABASE_ID_RESTORE_FAILED"
                && issue["severity"] == "warning"),
        "{failed}"
    );
    assert_ne!(fs::read(&id).unwrap(), old);
}

#[cfg(unix)]
#[tokio::test]
async fn runtime_activation_survives_corrupt_or_unwritable_checkout_records() {
    let source = tempfile::tempdir().unwrap();
    let (_, _, release) = native_runtime_fixture(source.path(), br#"#!/bin/sh
if [ "$1" = --version ]; then echo 0.1.0; else echo '{"dashboardHttp":true,"dashboardAssets":[1,2,3,4]}'; fi
"#);
    fs::rename(
        release.join("memnive"),
        release.join(format!("memnive-0.1.0-{}", memnive::release::target())),
    )
    .unwrap();
    for (local, writable) in [(false, true), (true, true), (true, false)] {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        let (data, _, _) = native_uninstall_fixture(home);
        let records = data.join("local-install.v1.json");
        if writable {
            fs::write(&records, "{").unwrap();
        } else {
            fs::create_dir(&records).unwrap();
        }
        let mut args = vec![
            "__install-runtime",
            "--release",
            release.to_str().unwrap(),
            "--yes",
            "--json",
        ];
        if local {
            args.extend(["--local-checkout", source.path().to_str().unwrap()]);
        }
        let result = document(&invoke(home, home, &args).await, 0);
        assert_eq!(result["data"]["outcome"], "applied");
        assert!(!data.join("runtime-update.v2.json").exists());
        if writable {
            let backup = fs::read_dir(&data)
                .unwrap()
                .flatten()
                .map(|entry| entry.path())
                .find(|path| path.extension().is_some_and(|ext| ext == "corrupt"))
                .unwrap();
            assert_eq!(fs::read(backup).unwrap(), b"{");
            assert_eq!(records.exists(), local);
        } else {
            assert!(
                result["issues"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|issue| issue["code"] == "LOCAL_INSTALL_RECORD_FAILED")
            );
        }
    }
}

fn assert_only_update_cache(home: &Path, latest: Option<&str>) {
    let settings = home.join(".memnive");
    let files = fs::read_dir(&settings)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(
        files,
        ["update-check.v1.json".into(), "update-check.v1.lock".into()].into()
    );
    let cache =
        serde_json::from_slice::<Value>(&fs::read(settings.join("update-check.v1.json")).unwrap())
            .unwrap();
    assert_eq!(cache["latest"], json!(latest));
}

#[tokio::test]
async fn stopped_status_and_diagnose_report_only_a_cached_newer_release() {
    let home = tempfile::tempdir().unwrap();
    crate::worker_fixture::initialize_worker_home(home.path());
    let home = home.path();
    memnive::Worker::start_initialized(home, None)
        .await
        .unwrap()
        .shutdown()
        .await
        .unwrap();
    let cache_path = home.join(".memnive/update-check.v1.json");
    let write_cache = |latest| {
        let cache = serde_json::to_vec(&json!({
            "lastAttemptAt": 1, "lastSuccessAt": 2, "latest": latest,
        }))
        .unwrap();
        fs::write(&cache_path, &cache).unwrap();
        cache
    };
    let newer = write_cache("0.2.0");
    let mut no_receipt_status = document(&invoke(home, home, &["status", "--json"]).await, 0);
    let no_receipt_diagnose = document(
        &invoke(home, home, &["status", "--diagnose", "--json"]).await,
        0,
    );
    native_uninstall_fixture(home);

    assert!(no_receipt_status["data"]["runtime"]["receipt"].is_null());
    no_receipt_status["data"]["runtime"] = memnive::release::Paths::new(home, &BTreeMap::new())
        .unwrap()
        .status()
        .unwrap();
    for (command, baseline) in [
        ("status", no_receipt_status),
        ("status --diagnose", no_receipt_diagnose),
    ] {
        assert_eq!(baseline["issues"], json!([]), "{command} without a receipt");
        if command == "status" {
            assert_eq!(baseline["data"]["workerState"], "stopped");
        }
        let args = command
            .split_whitespace()
            .chain(["--json"])
            .collect::<Vec<_>>();
        fs::write(&cache_path, &newer).unwrap();
        let output = document(&invoke(home, home, &args).await, 0);
        assert_eq!(output["data"], baseline["data"], "{command}");
        assert_eq!(output["outcome"], baseline["outcome"], "{command}");
        assert_eq!(
            output["issues"],
            json!([{
                "severity": "warning",
                "code": "UPDATE_AVAILABLE",
                "remediationCommand": "memnive update",
                "message": "Memnive 0.2.0 is available (installed 0.1.0). Run memnive update.",
            }]),
            "{command}"
        );
        if command == "status --diagnose" {
            assert_eq!(fs::read(&cache_path).unwrap(), newer, "{command}");
            continue;
        }
        for name in ["MEMNIVE_NO_UPDATE_CHECK", "DO_NOT_TRACK"] {
            let output = isolated_command(home, home, &args)
                .env(name, "1")
                .output()
                .await
                .unwrap();
            assert_eq!(
                document(&output, 0)["issues"],
                json!([]),
                "{command} with {name}"
            );
        }
        assert_eq!(fs::read(&cache_path).unwrap(), newer, "{command}");
        write_cache("0.1.0");
        let output = document(&invoke(home, home, &args).await, 0);
        assert_eq!(
            output["issues"],
            json!([]),
            "{command} on the latest release"
        );
    }
}

#[cfg(debug_assertions)]
#[tokio::test]
async fn serve_refreshes_cache_from_the_debug_release_source() {
    assert_serve_refreshes_cache(&["serve"]).await;
    #[cfg(feature = "mcp-http")]
    assert_serve_refreshes_cache(&[
        "serve",
        "--http",
        "--port",
        "0",
        "--read-scopes",
        "log",
        "--capture-scope",
        "log",
    ])
    .await;
}

#[cfg(debug_assertions)]
async fn assert_serve_refreshes_cache(args: &[&str]) {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    native_uninstall_fixture(home);
    host_setup::bootstrap(home).unwrap();
    let source = tempfile::tempdir().unwrap();
    fs::write(source.path().join("latest"), "v0.2.0\n").unwrap();

    let mut serve = isolated_command(home, home, args)
        .env("MEMNIVE_TEST_RELEASE_SOURCE", source.path())
        .env("NODE_ENV", "test")
        .env("MEMNIVE_INTERNAL_IDLE_TIMEOUT_MS", "250")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let cache_path = home.join(".memnive/update-check.v1.json");
    let cache = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(bytes) = fs::read(&cache_path) {
                let cache = serde_json::from_slice::<Value>(&bytes).unwrap();
                if cache["latest"] == "0.2.0" {
                    break cache;
                }
            }
            assert!(
                serve.try_wait().unwrap().is_none(),
                "serve exited before caching the release"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("serve should populate its cache during startup");
    assert!(cache["lastAttemptAt"].as_i64().unwrap() > 0, "{cache}");
    assert!(
        cache["lastSuccessAt"].as_i64().unwrap() >= cache["lastAttemptAt"].as_i64().unwrap(),
        "{cache}"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(cache_path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    serve.start_kill().unwrap();
    let output = tokio::time::timeout(Duration::from_secs(5), serve.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    assert!(
        output.stdout.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
}

#[cfg(debug_assertions)]
#[tokio::test]
async fn explicit_update_check_caches_results_and_honors_opt_out() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    native_uninstall_fixture(home);
    let source = tempfile::tempdir().unwrap();
    let latest = source.path().join("latest");
    let cache_path = home.join(".memnive/update-check.v1.json");
    let check = || {
        let mut command = isolated_command(home, home, &["update", "--check", "--json"]);
        command.env("MEMNIVE_TEST_RELEASE_SOURCE", source.path());
        command
    };
    fs::write(&latest, "v0.2.0\n").unwrap();
    for name in ["MEMNIVE_NO_UPDATE_CHECK", "DO_NOT_TRACK"] {
        let output = check().env(name, "1").output().await.unwrap();
        assert_eq!(document(&output, 0)["data"]["targetVersion"], "0.2.0");
        assert!(!home.join(".memnive").exists(), "{name}");
    }

    let output = check().output().await.unwrap();
    assert_eq!(document(&output, 0)["data"]["updateAvailable"], true);
    let saved = fs::read(&cache_path).unwrap();
    let success = serde_json::from_slice::<Value>(&saved).unwrap();
    assert_eq!(success["latest"], "0.2.0");
    assert!(
        success["lastSuccessAt"].as_i64().unwrap() >= success["lastAttemptAt"].as_i64().unwrap()
    );

    fs::write(&latest, "0.3.0\n").unwrap();
    let output = check()
        .env("MEMNIVE_NO_UPDATE_CHECK", "1")
        .output()
        .await
        .unwrap();
    assert_eq!(document(&output, 0)["data"]["targetVersion"], "0.3.0");
    assert_eq!(fs::read(&cache_path).unwrap(), saved);

    fs::remove_file(latest).unwrap();
    let output = check().output().await.unwrap();
    assert_status(&output, 70);
    let failed = serde_json::from_slice::<Value>(&fs::read(&cache_path).unwrap()).unwrap();
    assert!(failed["lastAttemptAt"].as_i64().unwrap() > success["lastSuccessAt"].as_i64().unwrap());
    assert_eq!(failed["lastSuccessAt"], success["lastSuccessAt"]);
    assert_eq!(failed["latest"], success["latest"]);
}

#[tokio::test]
async fn update_release_source_is_debug_only() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let (data, shim, _) = native_uninstall_fixture(home);
    let receipt = data.join("install-receipt.v2.json");
    let receipt_bytes = fs::read(&receipt).unwrap();
    let shim_bytes = fs::read(&shim).unwrap();
    let source = tempfile::tempdir().unwrap();
    fs::write(source.path().join("latest"), "v0.2.0\n").unwrap();

    let check = isolated_command(home, home, &["update", "--check", "--json"])
        .env("MEMNIVE_TEST_RELEASE_SOURCE", source.path())
        .output()
        .await
        .unwrap();
    if cfg!(debug_assertions) {
        let result = document(&check, 0);
        assert_eq!(result["command"], "update");
        assert_eq!(result["data"]["currentVersion"], "0.1.0");
        assert_eq!(result["data"]["targetVersion"], "0.2.0");
        assert_eq!(result["data"]["updateAvailable"], true);
    } else {
        // The debug release fixture is ignored in release builds.
        let result = document(&check, 70);
        assert!(
            result["issues"][0]["message"]
                .as_str()
                .unwrap()
                .contains("Specify a version")
        );
        let download = isolated_command(home, home, &["update", "v0.2.0", "--dry-run", "--json"])
            .env("MEMNIVE_TEST_RELEASE_SOURCE", source.path())
            .output()
            .await
            .unwrap();
        assert!(
            document(&download, 70)["issues"][0]["message"]
                .as_str()
                .unwrap()
                .contains("Could not download")
        );
    }
    assert_eq!(fs::read(receipt).unwrap(), receipt_bytes);
    assert_eq!(fs::read(shim).unwrap(), shim_bytes);
    assert_only_update_cache(home, cfg!(debug_assertions).then_some("0.2.0"));
}

const JOIN: &[&str] = &[
    "remote",
    "join",
    "--host",
    "127.0.0.1",
    "--port",
    "12345",
    "--no-upload",
    "--yes",
    "--json",
];

#[tokio::test]
async fn remote_choices_and_stopped_status_preserve_the_registration_until_leave() {
    use memnive::WorkerSettings;
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    host_setup::bootstrap(home).unwrap();
    let paths = PlatformPaths::for_home(home).unwrap();
    let settings:WorkerSettings=serde_json::from_value(json!({"schemaVersion":1,
        "upstream":{"host":"127.0.0.1","port":1,"registrationId":uuid::Uuid::now_v7(),"token":"a".repeat(64)}})).unwrap();
    for (active, mode, command, flag) in [
        (&settings, "online", "offline", "--no-download"),
        (&settings.offline(), "offline", "online", "--no-upload"),
    ] {
        WorkerSettings::replace(&paths, Some(active)).unwrap();
        for args in [
            &["status", "--json"][..],
            &["status", "--diagnose", "--json"],
        ] {
            let output = invoke(home, home, args).await;
            let data: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(
                data["data"]["remote"],
                json!({"registered":true,"mode":mode}),
                "{data}"
            );
            assert_eq!(data["data"].get("upstream").is_some(), active.is_client());
            assert!(!paths.worker_endpoint.exists());
        }
        for (args, missing) in [
            (["remote", command, "--yes", "--json"], flag),
            (["remote", command, flag, "--json"], "--yes"),
        ] {
            let failure = document(&invoke(home, home, &args).await, 64);
            assert!(
                failure["issues"][0]["message"]
                    .as_str()
                    .unwrap()
                    .contains(missing),
                "{failure}"
            );
        }
        assert_status(&invoke(home, home, &["remote", command]).await, 64);
        assert_status(
            &invoke(home, home, &["remote", "serve", "--off", "--json"]).await,
            78,
        );
        assert!(WorkerSettings::read(&paths).unwrap().as_ref() == Some(active));
    }
    assert_status(
        &invoke(home, home, &["remote", "leave", "--json"]).await,
        64,
    );
    let result = document(
        &invoke(home, home, &["remote", "leave", "--yes", "--json"]).await,
        0,
    );
    assert_eq!(result["data"]["mode"], "standalone");
    assert_eq!(result["data"]["discardedCaptures"], 0);
    assert_eq!(result["data"]["discardedForgets"], 0);
    assert!(result["data"].get("pendingCaptures").is_none());
    assert!(WorkerSettings::read(&paths).unwrap().is_none());
    assert!(!paths.worker_endpoint.exists());
}

#[tokio::test]
async fn remote_mode_changes_respect_the_installer_lock_without_creating_a_cargo_runtime() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    host_setup::bootstrap(home).unwrap();
    let paths = memnive::release::Paths::new(home, &BTreeMap::new()).unwrap();
    let output = invoke(home, home, JOIN).await;
    assert_eq!(
        document(&output, 64)["issues"][0]["message"],
        "Use --code-stdin to read a registration code."
    );
    assert!(!paths.data.exists());
    fs::create_dir_all(&paths.data).unwrap();
    assert_status(&invoke(home, home, JOIN).await, 64);
    fs::remove_dir(&paths.data).unwrap();

    let _lock = paths.lock().unwrap();
    for args in [
        JOIN,
        &["remote", "serve", "--port", "12345", "--json"],
        &["remote", "serve", "--off", "--json"],
        &["remote", "leave", "--json"],
        &["remote", "online", "--json"],
        &["remote", "offline", "--json"],
    ] {
        let output = invoke(home, home, args).await;
        let result = document(&output, 75);
        assert!(
            result["issues"][0]["message"]
                .as_str()
                .unwrap()
                .contains("Retry")
        );
    }
}

#[tokio::test]
async fn remote_join_blocks_rollback_while_waiting_for_the_code() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    host_setup::bootstrap(home).unwrap();
    native_uninstall_fixture(home);
    let paths = memnive::release::Paths::new(home, &BTreeMap::new()).unwrap();
    let mut receipt = paths.load().unwrap().unwrap();
    receipt.previous = Some(receipt.current.clone());
    fs::write(&paths.receipt, serde_json::to_vec(&receipt).unwrap()).unwrap();
    let mut join = isolated_command(home, home, JOIN)
        .arg("--code-stdin")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let queue = home.join(".memnive/remote.lock");
    tokio::time::timeout(Duration::from_secs(10), async {
        while !queue.exists() {
            assert!(join.try_wait().unwrap().is_none());
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let output = invoke(home, home, &["update", "--rollback", "--yes", "--json"]).await;
    assert!(join.try_wait().unwrap().is_none());
    join.kill().await.unwrap();
    let result = document(&output, 75);
    assert!(
        result["issues"][0]["message"]
            .as_str()
            .unwrap()
            .contains("Retry")
    );
    assert!(!paths.journal.exists());
}

#[cfg(debug_assertions)]
#[tokio::test]
async fn update_downgrade_plan_preserves_the_database_id() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    native_uninstall_fixture(home);
    host_setup::bootstrap(home).unwrap();
    let id = PlatformPaths::for_home(home)
        .unwrap()
        .root
        .join("worker-database-id.v1.json");
    let original = serde_json::to_vec(&uuid::Uuid::now_v7()).unwrap();
    fs::write(&id, &original).unwrap();
    let source = tempfile::tempdir().unwrap();
    let release = source.path().join("v0.0.9");
    fs::create_dir(&release).unwrap();
    let (installer, script) = if cfg!(windows) {
        (
            "install.ps1",
            r#"
$ErrorActionPreference = 'Stop'
$null = Get-Acl -LiteralPath $PSCommandPath
'{"data":{"outcome":"planned"},"issues":[]}'
"#,
        )
    } else {
        (
            "install.sh",
            r#"echo '{"data":{"outcome":"planned"},"issues":[]}'"#,
        )
    };
    fs::write(release.join(installer), script).unwrap();
    fs::write(
        release.join("SHA256SUMS"),
        format!("{}  {installer}\n", sha256_hex(script.as_bytes())),
    )
    .unwrap();
    let mut command = isolated_command(home, home, &["update", "0.0.9", "--dry-run", "--json"]);
    command.env("MEMNIVE_TEST_RELEASE_SOURCE", source.path());
    // Force the 5.1 fallback to autoload Microsoft.PowerShell.Security even on a pwsh host.
    #[cfg(windows)]
    command.env("ProgramFiles", home).env("PSModulePath", home);
    let output = command.output().await.unwrap();
    assert_eq!(document(&output, 0)["data"]["outcome"], "planned");
    assert_eq!(fs::read(id).unwrap(), original);
}

#[cfg(debug_assertions)]
#[tokio::test]
async fn update_checks_version_checksum_and_recovery_before_running_installer() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let (data, shim, _) = native_uninstall_fixture(home);
    let receipt = data.join("install-receipt.v2.json");
    let receipt_bytes = fs::read(&receipt).unwrap();
    let shim_bytes = fs::read(&shim).unwrap();
    let source = tempfile::tempdir().unwrap();
    let latest = source.path().join("latest");
    fs::write(&latest, "0.1.0\n").unwrap();

    let update = |args: &[&str]| {
        let mut cmd = isolated_command(home, home, args);
        cmd.env("MEMNIVE_TEST_RELEASE_SOURCE", source.path());
        async move { cmd.output().await.unwrap() }
    };
    fs::write(&latest, "0.1.0-rc.1\n").unwrap();
    let older = update(&["update", "--yes", "--json"]).await;
    assert!(
        document(&older, 78)["issues"][0]["message"]
            .as_str()
            .unwrap()
            .contains("is older")
    );
    assert_only_update_cache(home, Some("0.1.0-rc.1"));

    fs::write(&latest, "0.2.0\n").unwrap();
    let release = source.path().join("v0.2.0");
    fs::create_dir(&release).unwrap();
    let installer = if cfg!(windows) {
        "install.ps1"
    } else {
        "install.sh"
    };
    fs::write(release.join(installer), "not the expected installer").unwrap();
    fs::write(
        release.join("SHA256SUMS"),
        format!("{}  {installer}\n", "0".repeat(64)),
    )
    .unwrap();
    let checksum = update(&["update", "--yes", "--json"]).await;
    assert!(
        document(&checksum, 78)["issues"][0]["message"]
            .as_str()
            .unwrap()
            .contains("Checksum failed")
    );
    assert_only_update_cache(home, Some("0.2.0"));

    fs::write(
        data.join("runtime-update.v2.json"),
        serde_json::to_vec(&json!({
            "schemaVersion": 2, "before": null, "commandBefore": null,
            "after": serde_json::from_slice::<Value>(&receipt_bytes).unwrap(),
            "wasRunning": false,
        }))
        .unwrap(),
    )
    .unwrap();
    host_setup::bootstrap(home).unwrap();
    for args in [
        &["update", "--check", "--json"][..],
        JOIN,
        &["remote", "serve", "--port", "12345", "--json"],
    ] {
        let interrupted = update(args).await;
        assert_eq!(
            document(&interrupted, 78)["issues"][0]["message"],
            "Runtime update is incomplete; run memnive update --recover --yes first."
        );
    }
    let worker_paths = PlatformPaths::for_home(home).unwrap();
    let client_settings = json!({
        "schemaVersion": 1,
        "upstream": {
            "host": "127.0.0.1",
            "port": 12345,
            "registrationId": uuid::Uuid::now_v7(),
            "token": "a".repeat(64),
        },
    });
    let settings_path = worker_paths.root.join("worker.v1.json");
    write_private_fixture(
        &settings_path,
        &serde_json::to_vec(&client_settings).unwrap(),
    );
    let standalone = update(&["remote", "serve", "--off", "--json"]).await;
    assert_eq!(
        document(&standalone, 78)["issues"][0]["message"],
        "Run memnive remote leave first."
    );
    memnive::WorkerSettings::replace(
        &worker_paths,
        Some(&memnive::WorkerSettings::serve(12345).unwrap()),
    )
    .unwrap();
    let leave = update(&["remote", "leave", "--json"]).await;
    assert_eq!(
        document(&leave, 78)["issues"][0]["message"],
        "No upstream Worker is configured."
    );
    fs::remove_file(settings_path).unwrap();
    // Locations the release installer refuses must not block a Cargo installation.
    let mut join = Command::new(env!("CARGO_BIN_EXE_memnive"));
    join.args(JOIN)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("XDG_DATA_HOME", source.path())
        .env("LOCALAPPDATA", source.path())
        .current_dir(home);
    let outside = command_output(join).await;
    assert_eq!(
        serde_json::from_slice::<Value>(&outside.stdout).unwrap()["issues"][0]["message"],
        "Use --code-stdin to read a registration code."
    );
    assert_eq!(fs::read(receipt).unwrap(), receipt_bytes);
    assert_eq!(fs::read(shim).unwrap(), shim_bytes);
}

#[cfg(unix)]
#[tokio::test]
async fn update_unchanged_refreshes_owned_instructions_but_check_does_not() {
    use std::os::unix::fs::DirBuilderExt;

    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    fs::DirBuilder::new()
        .mode(0o700)
        .create(home.join(".codex"))
        .unwrap();
    let instructions = home.join(".codex/AGENTS.md");
    fs::write(&instructions, format!("# User notes\n{OLD_INSTRUCTIONS}\n")).unwrap();
    let refresh_cwd = home.join("refresh-cwd");
    let refresh_result = json!({
        "schemaVersion":1,
        "command":"install",
        "outcome":"ok",
        "data":[{"adapterId":"codex","integrationId":"01900000-0000-7000-8000-000000000001","status":"refreshed","components":["instructions"]}],
        "issues":[]
    });
    let script = format!(
        "#!/bin/sh\n[ \"$1\" = install ] && [ \"$2\" = --refresh ] || exit 1\nprintf '%s\\n' '# Updated Memnive instructions.' > '{}'\nprintf '%s\\n' \"$PWD\" > '{}'\nprintf '%s\\n' '{}'\n",
        instructions.display(),
        refresh_cwd.display(),
        serde_json::to_string(&refresh_result).unwrap(),
    );
    native_runtime_fixture(home, script.as_bytes());

    let source = tempfile::tempdir().unwrap();
    fs::write(source.path().join("latest"), "0.1.0\n").unwrap();
    let caller = home.join("caller");
    fs::create_dir(&caller).unwrap();
    let instructions = home.join(".codex/AGENTS.md");
    let stale = fs::read(&instructions).unwrap();

    let root = PlatformPaths::for_home(home).unwrap().root;
    fs::create_dir_all(&root).unwrap();
    write_private_fixture(&root.join("mcp.token"), b"unused");
    let mut check = isolated_command(home, &caller, &["update", "--check", "--json"]);
    check.env("MEMNIVE_TEST_RELEASE_SOURCE", source.path());
    let checked = document(&check.output().await.unwrap(), 0);
    assert_eq!(checked["data"]["outcome"], "unchanged");
    assert_eq!(checked["data"]["refresh"], Value::Null);
    assert_eq!(fs::read(&instructions).unwrap(), stale);
    assert!(!refresh_cwd.exists());

    let mut dry_run = isolated_command(home, &caller, &["update", "--dry-run", "--json"]);
    dry_run.env("MEMNIVE_TEST_RELEASE_SOURCE", source.path());
    let planned = document(&dry_run.output().await.unwrap(), 0);
    assert_eq!(planned["data"]["outcome"], "unchanged");
    assert_eq!(planned["data"]["refresh"], Value::Null);
    assert_eq!(fs::read(&instructions).unwrap(), stale);
    assert!(!refresh_cwd.exists());

    let mut opted_out = isolated_command(home, &caller, &["update", "--yes", "--json"]);
    opted_out
        .env("MEMNIVE_TEST_RELEASE_SOURCE", source.path())
        .env("MEMNIVE_NO_INSTALL_REFRESH", "1");
    let skipped = document(&opted_out.output().await.unwrap(), 0);
    assert_eq!(skipped["data"]["outcome"], "unchanged");
    assert_eq!(skipped["data"]["refresh"], Value::Null);
    assert_eq!(fs::read(&instructions).unwrap(), stale);
    assert!(!refresh_cwd.exists());

    let mut update = isolated_command(home, &caller, &["update", "--yes", "--json"]);
    update.env("MEMNIVE_TEST_RELEASE_SOURCE", source.path());
    let updated = document(&update.output().await.unwrap(), 0);
    for report in [&checked, &planned, &skipped, &updated] {
        assert!(
            !report["issues"]
                .as_array()
                .unwrap()
                .iter()
                .any(|issue| issue["code"] == "MCP_HTTP_RESTART_REQUIRED"),
            "{report}"
        );
    }
    assert_eq!(updated["data"]["outcome"], "unchanged");
    assert_eq!(updated["data"]["installer"], Value::Null);
    assert_eq!(updated["data"]["refresh"]["outcome"], "ok");
    assert_eq!(
        updated["data"]["refresh"]["data"][0]["status"], "refreshed",
        "{updated}"
    );
    assert_eq!(
        fs::read_to_string(&instructions).unwrap(),
        "# Updated Memnive instructions.\n"
    );
    assert_eq!(
        fs::read_to_string(refresh_cwd).unwrap().trim_end(),
        fs::canonicalize(home).unwrap().to_str().unwrap()
    );
}

#[cfg(unix)]
#[tokio::test]
async fn rollback_probe_rechecks_reviewed_slot_under_lock() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let (_, _, folder) = native_runtime_fixture(home, b"#!/bin/sh\nexit 0\n");
    let paths = memnive::release::Paths::new(home, &BTreeMap::new()).unwrap();
    let planned = paths.load().unwrap().unwrap().current;
    paths.verify_slot(&planned).unwrap();
    let marker = home.join("executed");
    fs::write(
        folder.join("memnive"),
        format!("#!/bin/sh\n: > '{}'\n", marker.display()),
    )
    .unwrap();
    let _lock = paths.lock().unwrap();
    let error = paths.probe_slot(&planned).await.unwrap_err();
    assert!(error.to_string().contains("integrity"));
    assert!(!marker.exists());
}

#[cfg(unix)]
#[tokio::test]
async fn update_unchanged_rejects_tampered_slot_before_refresh() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let (_, _, folder) = native_runtime_fixture(home, b"#!/bin/sh\n: > intact\n");
    let paths = memnive::release::Paths::new(home, &BTreeMap::new()).unwrap();
    let slot = paths.load().unwrap().unwrap().current;
    paths.verify_slot(&slot).unwrap();
    fs::write(folder.join("memnive"), b"#!/bin/sh\n: > marker\n").unwrap();
    assert!(paths.verified_executable(&slot).is_err());
    let mut update = isolated_command(home, home, &["update", "0.1.0", "--yes", "--json"]);
    update.env_remove("MEMNIVE_NO_INSTALL_REFRESH");
    let result = document(&update.output().await.unwrap(), 0);
    assert!(!home.join("marker").exists());
    assert!(
        result["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|issue| issue["code"] == "INSTALL_REFRESH_FAILED"
                && issue["message"].as_str().unwrap().contains("integrity")),
        "{result}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn uninstall_purges_recorded_integration_without_worker_keys() {
    let temporary = tempfile::tempdir().unwrap();
    let home = temporary.path();
    let paths = PlatformPaths::for_home(home).unwrap();
    host_setup::bootstrap(home).unwrap();
    fs::remove_dir_all(paths.root.join("keys")).unwrap();
    let gemini_home = home.join("gemini-home");
    let settings = gemini_home.join(".gemini/settings.json");
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    let mcp = json!({"args":["serve","--host","gemini"],"command":"memnive"});
    fs::write(
        &settings,
        json!({"mcpServers":{"memnive":mcp},"theme":"keep"}).to_string(),
    )
    .unwrap();
    let record = json!({
        "integrationId":"01900000-0000-7000-8000-000000000001","adapterId":"gemini",
        "adapterVersion":"1.0.0","adapterApiVersion":1,"host":"gemini","hostVersion":"unknown",
        "target":"user","createdAt":"2026-11-26T00:00:00Z","components":["mcp"],
        "managed":{"mcp":{"locator":"user:.gemini/settings.json","path":settings,
            "fileExisted":true,"managedContentSha256":sha256_hex(mcp.to_string())}}
    });
    let catalog = paths.root.join("integrations.v1.json");
    write_inventory(
        &catalog,
        &json!({"schemaVersion":1,"records":[record]}).to_string(),
    );

    let output = isolated_command(home, home, &["uninstall", "--purge", "--yes"])
        .env("GEMINI_CLI_HOME", &gemini_home)
        .output()
        .await
        .unwrap();
    let text = uninstall_text(&output);
    assert_eq!(
        text,
        "Uninstall plan:\n  Gemini CLI: remove MCP server\n  Data: delete ~/.memnive (no backup)\nMemnive uninstalled. All data in ~/.memnive was deleted.\nRestart running Agent sessions to stop their Memnive MCP servers.\n"
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(settings).unwrap()).unwrap(),
        json!({"theme":"keep"})
    );
    assert!(!paths.root.exists());
}

#[cfg(unix)]
#[tokio::test]
async fn failed_purge_staging_restores_runtime_and_data() {
    let temporary = tempfile::tempdir().unwrap();
    let home = temporary.path();
    let (data, shim, slot) = native_uninstall_fixture(home);
    host_setup::bootstrap(home).unwrap();
    let project = host_setup::directory(home).unwrap();
    let settings = MemorySettings::prepare(&project).unwrap();
    settings
        .write(true, &memnive_protocol::access::MemoryAccess::default())
        .unwrap();
    memnive::platform::directories::CodexDirectoryStore::for_home(home)
        .unwrap()
        .record(&project)
        .unwrap();
    let agent_before = fs::read(&settings.path).unwrap();
    let root = home.join(".memnive");
    let config = root.join("config.json");
    let before = fs::read(&config).unwrap();
    let run = root.join("run");
    memnive::platform::WorkerLease::acquire(&PlatformPaths::for_home(home).unwrap())
        .unwrap()
        .release()
        .unwrap();
    // Appending the staging suffix will exceed the filesystem component limit.
    let long = run.join("x".repeat(255));
    fs::write(&long, "retain").unwrap();
    let result = invoke(home, home, &["uninstall", "--purge", "--yes"]).await;
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stdout).contains("Close agent sessions"));
    assert!(slot.is_dir() && shim.is_file() && data.join("install-receipt.v2.json").is_file());
    assert_eq!(fs::read(settings.path).unwrap(), agent_before);
    assert_eq!(fs::read(config).unwrap(), before);
    assert_eq!(fs::read_to_string(long).unwrap(), "retain");
}

#[test]
fn uninstall_removal_preserves_cargo_when_an_installer_is_alive() {
    let home = tempfile::tempdir().unwrap();
    let binary = cargo_uninstall_fixture(home.path());
    let (_, shim, folder) = native_uninstall_fixture(home.path());
    let paths = memnive::release::Paths::new(home.path(), &BTreeMap::new()).unwrap();
    let _lock = paths.lock().unwrap();
    let receipt = home.path().join(".cargo/.crates.toml");
    let before = fs::read(&receipt).unwrap();
    let exe = Path::new(env!("CARGO_BIN_EXE_memnive"));
    let plan = UninstallFiles::plan(home.path(), &BTreeMap::new(), false).unwrap();
    assert!(
        plan.lock()
            .and_then(|mut locked| locked.stage(exe, false))
            .is_err()
    );
    assert!(
        binary.exists(),
        "uninstall removed Cargo binaries before checking the installer lock"
    );
    assert_eq!(fs::read(&receipt).unwrap(), before);
    assert!(shim.symlink_metadata().is_ok());
    assert!(folder.exists());
}

#[cfg(unix)]
#[tokio::test]
async fn uninstall_preserves_settings_and_worker_while_an_installer_is_alive() {
    let home = tempfile::tempdir().unwrap();
    codex(home.path());
    fs::create_dir(home.path().join(".codex")).unwrap();
    fs::write(
        home.path().join(".codex/config.toml"),
        "model = \"retained\"\n",
    )
    .unwrap();
    install(home.path()).await;
    let mut worker = memnive::Worker::start_initialized(home.path(), None)
        .await
        .unwrap();
    worker.listen().await.unwrap();
    let (_, shim, folder) = native_uninstall_fixture(home.path());
    let paths = memnive::release::Paths::new(home.path(), &BTreeMap::new()).unwrap();
    let lock = paths.lock().unwrap();
    let agent = home.path().join(".codex/config.toml");
    let worker_lock = home.path().join(".memnive/run/worker.lock");
    let before = [&agent, &worker_lock].map(|path| fs::read(path).unwrap());
    let refused = invoke(home.path(), home.path(), &["uninstall", "--yes", "--json"]).await;
    assert!(
        document(&refused, 75)["issues"][0]["message"]
            .as_str()
            .unwrap()
            .contains("Retry")
    );
    for (path, bytes) in [&agent, &worker_lock].into_iter().zip(before) {
        assert_eq!(fs::read(path).unwrap(), bytes, "{} changed", path.display());
    }
    assert!(shim.symlink_metadata().is_ok());
    assert!(folder.exists());
    drop(lock);
    worker.shutdown().await.unwrap();
    purge(home.path()).await;
}

#[cfg(unix)]
#[tokio::test]
async fn uninstall_cleans_empty_runtime_directories_and_preserves_other_files() {
    for keep_file in [false, true] {
        let home = tempfile::tempdir().unwrap();
        let (data, _, _) = native_uninstall_fixture(home.path());
        let other = data.join("user-file");
        if keep_file {
            fs::write(&other, "keep").unwrap();
        }
        let result = invoke(home.path(), home.path(), &["uninstall", "--yes"]).await;
        assert_uninstalled(&result);
        assert!(!data.join("run").exists());
        assert_eq!(data.exists(), keep_file);
        if keep_file {
            assert_eq!(fs::read(&other).unwrap(), b"keep");
        }
    }
}

#[test]
fn uninstall_holds_the_installer_lock_through_file_removal() {
    let home = tempfile::tempdir().unwrap();
    let (_, shim, folder) = native_uninstall_fixture(home.path());
    let exe = Path::new(env!("CARGO_BIN_EXE_memnive"));
    let plan = UninstallFiles::plan(home.path(), &BTreeMap::new(), false).unwrap();
    let paths = memnive::release::Paths::new(home.path(), &BTreeMap::new()).unwrap();
    let mut locked = plan.lock().unwrap();
    assert!(paths.lock().is_err());
    locked.stage(exe, false).unwrap();
    locked.delete().unwrap();
    assert!(shim.symlink_metadata().is_err());
    assert!(!folder.exists());
    assert!(paths.lock().is_err());
    drop(locked);
    let _runtime_lock = paths.lock().unwrap();
}

#[test]
#[ignore = "subprocess helper invoked by runtime_recovers_an_interrupted_uninstall_lock"]
fn crash_after_uninstall_lock() {
    let home = std::env::var_os("MEMNIVE_UNINSTALL_CRASH_HOME").unwrap();
    let home = Path::new(&home);
    let plan = UninstallFiles::plan(home, &BTreeMap::new(), false).unwrap();
    let _locked = plan.lock().unwrap();
    // Exit before removal without releasing the lease through Drop.
    std::process::exit(86);
}

#[test]
fn runtime_recovers_an_interrupted_uninstall_lock() {
    let home = tempfile::tempdir().unwrap();
    let (_, _, folder) = native_uninstall_fixture(home.path());
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--ignored",
            "--exact",
            "cli_setup::crash_after_uninstall_lock",
        ])
        .env("MEMNIVE_UNINSTALL_CRASH_HOME", home.path())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(86));
    let paths = memnive::release::Paths::new(home.path(), &BTreeMap::new()).unwrap();
    assert!(paths.pending().unwrap().is_none());
    let _lock = paths.lock().unwrap();
    assert!(folder.exists());
}

#[cfg(windows)]
#[tokio::test]
async fn windows_running_runtime_hands_off_after_review_and_removes_its_temporary_copy() {
    for purge in [false, true] {
        let home = tempfile::tempdir().unwrap();
        install(home.path()).await;
        // An invalid recorded project makes the child report a warning on stderr.
        let project = home.path().join("project");
        fs::create_dir_all(project.join(".codex")).unwrap();
        fs::write(
            project.join(".codex/config.toml"),
            "# memnive:directory:start\n",
        )
        .unwrap();
        memnive::platform::directories::CodexDirectoryStore::for_home(home.path())
            .unwrap()
            .record(&project)
            .unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        let (_, shim, folder) = native_uninstall_fixture(home.path());
        let running = folder.join("memnive.exe");
        fs::copy(env!("CARGO_BIN_EXE_memnive"), &running).unwrap();
        let call = |args: &[&str]| {
            let mut command = Command::new(&running);
            command
                .args(args)
                .arg("--home")
                .arg(home.path())
                .env("HOME", home.path())
                .env("USERPROFILE", home.path())
                .env_remove("LOCALAPPDATA")
                .env("PATH", home.path().join("empty-path"))
                .stdin(Stdio::null());
            command
        };
        let dry = uninstall_plan(&call(&["uninstall", "--dry-run"]).output().await.unwrap());
        assert!(dry.contains("Command: remove "), "{dry}");
        assert!(running.exists());
        assert_status(&call(&["uninstall"]).output().await.unwrap(), 64);
        assert!(running.exists());
        let args = if purge {
            vec!["uninstall", "--purge", "--yes", "--json"]
        } else {
            vec!["uninstall", "--yes"]
        };
        let handed = call(&args).output().await.unwrap();
        let json_result;
        let result_file = if purge {
            json_result = document(&handed, 0);
            assert_eq!(json_result["data"]["outcome"], "handed_off");
            Path::new(json_result["data"]["resultFile"].as_str().unwrap())
        } else {
            uninstall_result_file(uninstall_text(&handed))
        };
        tokio::time::timeout(Duration::from_secs(40), async {
            loop {
                if let Ok(bytes) = fs::read(result_file)
                    && let Ok(result) = serde_json::from_slice::<Value>(&bytes)
                {
                    assert_eq!(result["data"]["outcome"], "applied", "{result}");
                    if !result_file.parent().unwrap().join("memnive.exe").exists() {
                        break;
                    }
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .unwrap();
        let stderr = fs::read(result_file.parent().unwrap().join("stderr.log")).unwrap();
        // Windows PowerShell can redirect the ASCII warning text as UTF-16LE.
        let warning = String::from_utf8_lossy(&stderr).replace('\0', "");
        assert!(
            warning.contains("Codex project settings cleanup failed"),
            "{warning}"
        );
        assert!(!running.exists());
        assert!(!shim.exists());
        assert_eq!(paths.database.exists(), !purge, "purge={purge}");
        assert!(shim.parent().unwrap().join("unrelated").exists());
        // The launcher can still hold its log handles after removing the EXE.
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match fs::remove_dir_all(result_file.parent().unwrap()) {
                    Ok(()) => break,
                    Err(error) if matches!(error.raw_os_error(), Some(32 | 33)) => {
                        tokio::time::sleep(Duration::from_millis(25)).await;
                    }
                    Err(error) => panic!("{error}"),
                }
            }
        })
        .await
        .unwrap();
    }
}

#[cfg(unix)]
fn claude(home: &Path) {
    use std::os::unix::fs::PermissionsExt;
    fs::create_dir_all(home.join("bin")).unwrap();
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_memnive"), home.join("bin/memnive")).unwrap();
    let path = home.join("bin/claude");
    fs::write(
        &path,
        r#"#!/usr/bin/python3
import json, os, pathlib, sys
home = pathlib.Path(os.environ['HOME'])
args = sys.argv[1:]
if args == ['--version']:
    print('2.1.322 (Claude Code)')
    sys.exit(0)
path = pathlib.Path(os.environ.get('CLAUDE_CONFIG_DIR') or home)/'.claude.json'
value = json.loads(path.read_text()) if path.exists() else {}
servers = value.setdefault('mcpServers', {})
if args[:4] == ['mcp','add-json','--scope','user']:
    assert args[4] == 'memnive'
    servers['memnive'] = json.loads(args[5])
elif args == ['mcp','remove','memnive','--scope','user']:
    servers.pop('memnive', None)
else: raise AssertionError(args)
path.write_text(json.dumps(value))
"#,
    )
    .unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

#[cfg(unix)]
async fn invoke_claude_config(home: &Path, config: &Path, args: &[&str]) -> Output {
    let mut command = isolated_command(home, home, args);
    command.env("CLAUDE_CONFIG_DIR", config);
    command_output(command).await
}

#[cfg(unix)]
#[tokio::test]
async fn claude_permissions_dry_run_is_opt_in_and_requires_claude_mcp() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    claude(home);
    codex(home);
    for (agent, components, reason) in [
        ("claude-code", "mcp,hook,instructions,permissions", None),
        (
            "claude-code",
            "permissions",
            Some("INTEGRATION_DEPENDENCY_REQUIRED"),
        ),
        (
            "codex",
            "mcp,permissions",
            Some("INTEGRATION_COMPONENT_INVALID"),
        ),
    ] {
        let result = document(
            &invoke(
                home,
                home,
                &[
                    "install",
                    "--agent",
                    agent,
                    "--components",
                    components,
                    "--dry-run",
                    "--json",
                ],
            )
            .await,
            0,
        );
        let plan = &result["changes"][1];
        if let Some(reason) = reason {
            assert_eq!(plan["action"], "unavailable", "{plan}");
            assert_eq!(plan["reason"], reason, "{plan}");
        } else {
            assert_eq!(plan["action"], "create", "{plan}");
            let changes = plan["changes"].as_array().unwrap();
            assert_eq!(changes.len(), 4);
            assert_eq!(changes[3]["component"], "permissions");
            assert_eq!(
                changes[3]["path"],
                json!(home.join(".claude/settings.json"))
            );
        }
    }
    for path in [".memnive", ".codex", ".claude", ".claude.json"] {
        assert!(!home.join(path).exists(), "dry run created {path}");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn install_restores_the_missing_gemini_mcp_and_adds_components() {
    use memnive::{canonical::canonical_bytes, host_setup::mcp_config};

    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    host_setup::bootstrap(home).unwrap();
    let id = "01900000-0000-7000-8000-000000000001";
    let path = home.join(".gemini/settings.json");
    let inventory = home.join(".memnive/integrations.v1.json");
    let receipt = json!({"schemaVersion":1,"records":[{
        "integrationId":id,"adapterId":"gemini","adapterVersion":"1.0.0","adapterApiVersion":1,
        "host":"gemini","hostVersion":"unknown","target":"user","createdAt":"2026-11-26T00:00:00Z",
        "components":["mcp"],"managed":{"mcp":{"locator":"user:.gemini/settings.json","path":path,
            "fileExisted":false,"managedContentSha256":sha256_hex(canonical_bytes(&mcp_config::gemini_entry()))}}
    }]}).to_string();
    write_inventory(&inventory, &receipt);

    let args = [
        "install",
        "--agent",
        "gemini",
        "--components",
        "mcp,instructions",
    ];
    let preview = document(
        &invoke(
            home,
            home,
            &[args.as_slice(), &["--dry-run", "--json"]].concat(),
        )
        .await,
        0,
    );
    assert_eq!(preview["changes"][1]["refresh"], json!(["mcp"]));
    assert_eq!(preview["changes"][1]["add"], json!(["instructions"]));
    assert!(!path.exists());
    assert_eq!(fs::read_to_string(inventory).unwrap(), receipt);
    install_agent(home, "gemini", "mcp,instructions").await;
    let settings: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(
        settings["mcpServers"]["memnive"],
        mcp_config::gemini_entry()
    );
    assert!(home.join(".gemini/GEMINI.md").is_file());
    let list = cli(home, &["connect", "ls", "--json"]).await;
    assert_eq!(list["items"][0]["state"], "ready");
    stop_worker(home).await;
}

#[cfg(unix)]
#[tokio::test]
async fn install_warns_and_skips_a_conflicting_claude_hook() {
    use memnive::canonical::canonical_bytes;

    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    host_setup::bootstrap(home).unwrap();
    let id = uuid::Uuid::now_v7();
    let command = format!("memnive __hook --host claude-code --connection {id}");
    let owned = json!({"Stop":[{"hooks":[{"type":"command","command":command}]}]});
    let mut settings = json!({"hooks":owned});
    let other_id = uuid::Uuid::now_v7();
    settings["hooks"]["SessionStart"] = json!([{"hooks":[{"type":"command","command":format!("memnive __hook --host claude-code --connection {other_id}")}]}]);
    let file = home.join(".claude/settings.json");
    fs::create_dir(file.parent().unwrap()).unwrap();
    fs::write(&file, settings.to_string()).unwrap();
    let inventory = home.join(".memnive/integrations.v1.json");
    let catalog = json!({"schemaVersion":1,"records":[{
        "integrationId":id,"adapterId":"claude-code","adapterVersion":"2.0.0","adapterApiVersion":1,
        "host":"claude_code","hostVersion":"2.1.322","target":"user","createdAt":"2026-11-26T00:00:00Z",
        "components":["hook"],"managed":{"hook":{"locator":"user:.claude/settings.json","path":file,
            "fileExisted":true,"managedContentSha256":sha256_hex(canonical_bytes(&owned))}}
    }]});
    write_inventory(&inventory, &catalog.to_string());

    let dry = document(
        &invoke(
            home,
            home,
            &["install", "--agent", "claude-code", "--dry-run", "--json"],
        )
        .await,
        0,
    );
    let change = &dry["changes"][1];
    assert_eq!(change["action"], "unavailable");
    assert_eq!(change["reason"], "CLAUDE_HOOK_ALREADY_CONFIGURED");

    let result = document(
        &invoke(home, home, &["install", "--yes", "--json"]).await,
        0,
    );
    let issue = &result["issues"][0];
    assert_eq!(issue["severity"], "warning", "{result}");
    assert_eq!(issue["code"], "CONFLICT");
    assert_eq!(
        issue["details"]["integrationReason"],
        "CLAUDE_HOOK_ALREADY_CONFIGURED"
    );
    assert_integration_issue(
        issue,
        "user:.claude/settings.json",
        &file,
        "Remove the hooks that run memnive __hook",
    );

    let refresh = document(
        &invoke(home, home, &["install", "--refresh", "--json"]).await,
        0,
    );
    assert_eq!(refresh["data"][0]["status"], "skipped");
    assert_eq!(
        refresh["issues"][0]["code"],
        "CLAUDE_HOOK_ALREADY_CONFIGURED"
    );
    assert_eq!(fs::read_to_string(file).unwrap(), settings.to_string());
}

#[cfg(unix)]
#[tokio::test]
async fn install_previews_restoring_claude_permissions_without_writing() {
    use memnive::{canonical::canonical_bytes, host_setup::mcp_config};
    use std::os::unix::fs::DirBuilderExt;

    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let id = "01900000-0000-7000-8000-000000000001";
    let old_rule = "mcp__memnive__read";
    let settings = home.join(".claude/settings.json");
    let mut entry = mcp_config::claude_entry();
    entry["env"] = json!({});
    let catalog = json!({"schemaVersion":1,"records":[{
        "integrationId":id,"adapterId":"claude-code","adapterVersion":"2.0.0","adapterApiVersion":1,
        "host":"claude_code","hostVersion":"2.1.322","target":"user","createdAt":"2026-11-26T00:00:00Z",
        "components":["mcp","permissions"],"managed":{
            "mcp":{"locator":"claude-mcp:user:memnive","path":home.join(".claude.json"),
                "managedContentSha256":sha256_hex(canonical_bytes(&entry))},
            "permissions":{"locator":"user:.claude/settings.json","path":settings,
                "fileExisted":true,"managedContentSha256":sha256_hex(old_rule)}
        }
    }]}).to_string();
    let root = home.join(".memnive");
    fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
    let inventory = root.join("integrations.v1.json");
    write_inventory(&inventory, &catalog);
    fs::write(
        home.join(".claude.json"),
        json!({"mcpServers":{"memnive":entry}}).to_string(),
    )
    .unwrap();
    fs::create_dir(settings.parent().unwrap()).unwrap();
    let stale = json!({"permissions":{"allow":["Read",old_rule],"deny":["Bash"]}}).to_string();
    fs::write(&settings, &stale).unwrap();
    let dry = cli(home, &["install", "--refresh", "--dry-run", "--json"]).await;
    assert_eq!(
        dry,
        json!([{"adapterId":"claude-code","integrationId":id,"status":"refreshed","components":["permissions"]}])
    );
    assert_eq!(fs::read_to_string(&settings).unwrap(), stale);

    let removed = stale.replace(old_rule, "Bash(echo edited)");
    fs::write(&settings, &removed).unwrap();
    assert_eq!(
        cli(home, &["install", "--refresh", "--dry-run", "--json"]).await,
        dry
    );
    let install = document(
        &invoke(
            home,
            home,
            &[
                "install",
                "--agent",
                "claude-code",
                "--components",
                "mcp,permissions",
                "--dry-run",
                "--json",
            ],
        )
        .await,
        0,
    );
    let change = &install["changes"][1];
    assert_eq!(change["action"], "update", "{install}");
    assert_eq!(change["refresh"], json!(["permissions"]));
    let uninstall = uninstall_plan(&invoke(home, home, &["uninstall", "--dry-run"]).await);
    assert!(
        uninstall
            .lines()
            .any(|line| line == "  Claude Code: remove MCP server, permissions"),
        "{uninstall}"
    );
    assert_eq!(fs::read_to_string(&settings).unwrap(), removed);

    let drift =
        json!({"permissions":{"allow":["Read",old_rule,old_rule],"deny":["Bash"]}}).to_string();
    fs::write(&settings, &drift).unwrap();
    assert_eq!(
        cli(home, &["install", "--refresh", "--dry-run", "--json"]).await,
        dry
    );
    assert_eq!(fs::read_to_string(&settings).unwrap(), drift);
    assert_eq!(fs::read_to_string(&inventory).unwrap(), catalog);

    let other_config = home.join("other-claude");
    let other_settings = other_config.join("settings.json");
    fs::create_dir(&other_config).unwrap();
    fs::copy(home.join(".claude.json"), other_config.join(".claude.json")).unwrap();
    fs::write(&other_settings, &stale).unwrap();
    assert_claude_settings_path_rejected(home, &other_config, &settings, id).await;
    assert_eq!(fs::read_to_string(&other_settings).unwrap(), stale);
    assert_eq!(fs::read_to_string(&settings).unwrap(), drift);
    assert_eq!(fs::read_to_string(&inventory).unwrap(), catalog);
    assert!(!root.join("run").exists());
}

#[cfg(unix)]
fn assert_integration_issue(issue: &Value, locator: &str, path: &Path, remediation: &str) {
    let details = &issue["details"];
    assert_eq!(details["locator"], locator, "{issue}");
    assert_eq!(details["path"], json!(path), "{issue}");
    assert!(
        details["remediation"]
            .as_str()
            .is_some_and(|text| text.contains(remediation)),
        "{issue}"
    );
}

#[cfg(unix)]
fn assert_mcp_path_issue(issue: &Value, recorded: &Path, current: &Path) {
    assert_eq!(issue["code"], "MANAGED_CONTENT_MODIFIED", "{issue}");
    let message = issue["message"].as_str().unwrap();
    for expected in [
        recorded.to_str().unwrap(),
        current.to_str().unwrap(),
        "CLAUDE_CONFIG_DIR used when connecting",
    ] {
        assert!(message.contains(expected), "{message}");
    }
    assert_integration_issue(
        issue,
        "claude-mcp:user:memnive",
        current,
        "CLAUDE_CONFIG_DIR used when connecting",
    );
}

#[cfg(unix)]
async fn assert_claude_settings_path_rejected(
    home: &Path,
    config: &Path,
    recorded: &Path,
    id: &str,
) {
    let current = config.join("settings.json");
    let inventory = home.join(".memnive/integrations.v1.json");
    let records = host_setup::integrations(home).unwrap();
    let record = records.iter().find(|r| r["integrationId"] == id).unwrap();
    let recorded_mcp = Path::new(record["managed"]["mcp"]["path"].as_str().unwrap());
    let originals = [&current, recorded, &inventory].map(|path| fs::read(path).unwrap());
    for (args, status) in [
        (
            &["connect", "remove", "claude-code", "--yes", "--json"][..],
            2,
        ),
        (
            &[
                "connect",
                "update",
                "claude-code",
                "--remove-component",
                "permissions",
                "--yes",
                "--json",
            ],
            2,
        ),
        (&["install", "--refresh", "--json"], 0),
    ] {
        let result = document(&invoke_claude_config(home, config, args).await, status);
        let issue = &result["issues"][0];
        assert_mcp_path_issue(issue, recorded_mcp, &config.join(".claude.json"));
        if status == 0 {
            assert_eq!(issue["severity"], "warning");
            assert_eq!(
                result["data"],
                json!([{"adapterId":"claude-code","integrationId":id,"status":"skipped","reason":"MANAGED_CONTENT_MODIFIED"}])
            );
        } else {
            assert_eq!(issue["severity"], "error");
        }
        for (path, original) in [&current, recorded, &inventory].into_iter().zip(&originals) {
            assert_eq!(&fs::read(path).unwrap(), original, "{args:?} {path:?}");
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn claude_permissions_cli_guards_the_recorded_settings_path() {
    const ORIGINAL: &str = "{\"theme\": \"dark\"}\n";
    const USER_SETTINGS: &str = "{\"permissions\": {\"allow\": [\"mcp__memnive__memory_read\"]}}\n";
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    claude(home);
    let config_a = home.join("claude-a");
    let config_b = home.join("claude-b");
    let settings_a = config_a.join("settings.json");
    let settings_b = config_b.join("settings.json");
    fs::create_dir(&config_a).unwrap();
    fs::create_dir(&config_b).unwrap();
    fs::write(&settings_a, ORIGINAL).unwrap();
    let install = invoke_claude_config(
        home,
        &config_a,
        &[
            "install",
            "--agent",
            "claude-code",
            "--components",
            "mcp,permissions",
            "--yes",
            "--json",
        ],
    )
    .await;
    assert_eq!(document(&install, 0)["data"]["status"], "applied");
    let installed = fs::read(&settings_a).unwrap();
    let inventory = home.join(".memnive/integrations.v1.json");
    let catalog = fs::read(&inventory).unwrap();
    let records = host_setup::integrations(home).unwrap();
    let id = records[0]["integrationId"].as_str().unwrap();
    assert_eq!(
        records[0]["managed"]["permissions"]["path"],
        json!(settings_a)
    );
    fs::copy(config_a.join(".claude.json"), config_b.join(".claude.json")).unwrap();
    fs::write(&settings_b, USER_SETTINGS).unwrap();

    assert_claude_settings_path_rejected(home, &config_b, &settings_a, id).await;

    let uninstall = invoke_claude_config(home, &config_b, &["uninstall", "--yes"]).await;
    assert_status(&uninstall, 2);
    let error = String::from_utf8_lossy(&uninstall.stdout);
    for expected in [
        config_a.join(".claude.json").to_str().unwrap(),
        config_b.join(".claude.json").to_str().unwrap(),
        "CLAUDE_CONFIG_DIR used when connecting",
    ] {
        assert!(error.contains(expected), "{error}");
    }
    assert_eq!(fs::read_to_string(&settings_b).unwrap(), USER_SETTINGS);
    assert_eq!(fs::read(&settings_a).unwrap(), installed);
    assert_eq!(fs::read(&inventory).unwrap(), catalog);

    assert_status(
        &invoke_claude_config(
            home,
            &config_a,
            &["connect", "remove", "claude-code", "--yes", "--json"],
        )
        .await,
        0,
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&settings_a).unwrap()).unwrap(),
        serde_json::from_str::<Value>(ORIGINAL).unwrap()
    );
    assert_eq!(fs::read_to_string(settings_b).unwrap(), USER_SETTINGS);
    assert!(host_setup::integrations(home).unwrap().is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn install_and_uninstall_handoff_keep_claude_permissions_path_issue() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let id = "01900000-0000-7000-8000-000000000001";
    let codex_id = "01900000-0000-7000-8000-000000000002";
    let local_config = home.join("other-claude");
    let current = local_config.join("settings.json");
    let recorded = home.join(".claude/settings.json");
    let catalog = json!({"schemaVersion":1,"records":[{
        "integrationId":id,"adapterId":"claude-code","adapterVersion":"2.0.0","adapterApiVersion":1,
        "host":"claude_code","hostVersion":"2.1.322","target":"user","createdAt":"2026-11-26T00:00:00Z",
        "components":["mcp","permissions"],"managed":{
            "mcp":{"locator":"claude-mcp:user:memnive","path":local_config.join(".claude.json"),
                "managedContentSha256":"0".repeat(64)},
            "permissions":{"locator":"user:.claude/settings.json","path":recorded,
                "fileExisted":true,"managedContentSha256":"1".repeat(64)}
        }
    },{
        "integrationId":codex_id,"adapterId":"codex","adapterVersion":"1.3.0","adapterApiVersion":1,
        "host":"codex","hostVersion":"0.154.0","target":"user","createdAt":"2026-11-26T00:00:00Z",
        "components":["mcp"],"managed":{"mcp":{"locator":"user:.codex/config.toml",
            "path":home.join("old-codex/config.toml"),"fileExisted":true,"managedContentSha256":"0".repeat(64)}}
    }]});
    host_setup::bootstrap(home).unwrap();
    fs::create_dir(&local_config).unwrap();
    fs::write(&current, "{}").unwrap();
    let inventory = home.join(".memnive/integrations.v1.json");
    write_inventory(&inventory, &catalog.to_string());

    let dry = invoke_claude_config(
        home,
        &local_config,
        &["install", "--agent", "claude-code", "--dry-run", "--json"],
    )
    .await;
    let change = &document(&dry, 0)["changes"][1];
    assert_eq!(change["action"], "unavailable");
    assert_eq!(change["path"], json!(current));
    assert!(!String::from_utf8_lossy(&dry.stderr).contains("Warning:"));

    let installed = invoke_claude_config(
        home,
        &local_config,
        &["install", "--agent", "claude-code", "--yes", "--json"],
    )
    .await;
    let environment = BTreeMap::from([(
        "CLAUDE_CONFIG_DIR".into(),
        local_config.display().to_string(),
    )]);
    let review = UninstallFiles::plan(home, &environment, false)
        .unwrap()
        .review_sha256();
    let uninstalled = invoke_claude_config(
        home,
        &local_config,
        &["__uninstall", "--review", &review, "--yes", "--json"],
    )
    .await;
    let result = document(&uninstalled, 2);
    let issues = result["issues"].as_array().unwrap();
    assert_eq!(issues.len(), 2);
    assert_eq!(issues[0]["details"]["integrationId"], id);
    assert_eq!(issues[1]["details"]["integrationId"], codex_id);
    assert_integration_issue(
        &issues[1],
        "user:.codex/config.toml",
        &home.join(".codex/config.toml"),
        "CODEX_HOME",
    );
    for (result, severity) in [(document(&installed, 0), "warning"), (result, "error")] {
        let issue = &result["issues"][0];
        assert_eq!(issue["severity"], severity, "{result}");
        assert_integration_issue(
            issue,
            "user:.claude/settings.json",
            &current,
            "CLAUDE_CONFIG_DIR used when connecting",
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn codex_connect_install_and_uninstall_report_integration_failure_details() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    codex(home);
    install(home).await;
    let config = home.join(".codex/config.toml");
    let locator = "user:.codex/config.toml";
    fs::create_dir(config.parent().unwrap()).unwrap();
    fs::write(&config, "[mcp_servers.memnive]\ncommand = \"foreign\"\n").unwrap();
    install_agent(home, "codex", "mcp").await;
    let owned = fs::read_to_string(&config).unwrap();
    let modified = owned.replace("command = \"memnive\"", "command = \"foreign\"");
    assert_ne!(modified, owned);
    fs::write(&config, &modified).unwrap();
    let remediation = "Restore the uniquely marked block";
    for (args, status) in [
        (&["connect", "remove", "codex", "--yes"][..], 2),
        (&["connect", "test", "codex"][..], 2),
    ] {
        let mut json_args = args.to_vec();
        json_args.push("--json");
        let result = document(&invoke(home, home, &json_args).await, status);
        let issue = &result["issues"][0];
        assert_eq!(issue["code"], "MANAGED_CONTENT_MODIFIED", "{result}");
        assert_integration_issue(issue, locator, &config, remediation);
        let output = invoke(home, home, args).await;
        assert_status(&output, status);
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(text.contains(".codex/config.toml"), "{text}");
        assert!(text.contains(remediation), "{text}");
    }
    let uninstalled = wizard(
        home,
        home,
        json!(["uninstall"]),
        json!([["Uninstall Memnive?", {"keys":"\u{1b}[B\r"}]]),
    )
    .await;
    assert_eq!(uninstalled["status"], 0, "{uninstalled}");
    let text = uninstalled["output"].as_str().unwrap();
    assert!(
        text.contains("Data kept in ~/.memnive. Delete that folder to remove it."),
        "{text}"
    );
    assert!(
        text.contains("Restart running Agent sessions to stop their Memnive MCP servers."),
        "{text}"
    );
    assert!(text.contains("~/.codex/config.toml"), "{text}");
    assert!(text.contains(remediation), "{text}");
    assert_eq!(fs::read_to_string(config).unwrap(), modified);
}

#[cfg(unix)]
#[tokio::test]
async fn uninstall_removes_other_components_and_warns_about_edited_skills() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    claude(home);
    codex(home);
    let settings = home.join(".claude/settings.json");
    fs::create_dir(settings.parent().unwrap()).unwrap();
    let original = json!({"theme":"dark","permissions":{"allow":["Read"]}});
    fs::write(&settings, original.to_string()).unwrap();
    let agents = [
        (
            "claude-code",
            "mcp,hook,instructions,permissions,skills",
            ".claude/skills",
        ),
        ("codex", "mcp,hook,instructions,skills", ".agents/skills"),
    ];
    for (agent, components, root) in agents {
        install_agent(home, agent, components).await;
        let skill = home.join(root).join("memnive-save/SKILL.md");
        fs::write(skill, "user edit").unwrap();
    }

    let uninstalled = invoke(home, home, &["uninstall", "--yes"]).await;
    assert_uninstalled(&uninstalled);
    let text = uninstall_text(&uninstalled);
    for expected in [
        "  Codex: remove MCP server, hooks, instructions, skills",
        "  Claude Code: remove MCP server, hooks, instructions, permissions, skills",
        "Data kept in ~/.memnive. Delete that folder to remove it.",
        "Restart running Agent sessions to stop their Memnive MCP servers.",
    ] {
        assert_eq!(
            text.lines().filter(|line| *line == expected).count(),
            1,
            "{text}"
        );
    }
    let warnings = String::from_utf8_lossy(&uninstalled.stderr);
    let records = host_setup::integrations(home).unwrap();
    for (agent, _, root) in agents {
        let skill = format!("{root}/memnive-save/SKILL.md");
        assert!(warnings.contains(&skill), "{warnings}");
        assert_eq!(fs::read_to_string(home.join(skill)).unwrap(), "user edit");
        let record = records.iter().find(|r| r["adapterId"] == agent).unwrap();
        assert_eq!(record["components"], json!(["mcp", "skills"]), "{agent}");
    }
    assert!(!home.join(".codex/AGENTS.md").exists());
    assert!(!home.join(".claude/CLAUDE.md").exists());
    let codex_config = fs::read_to_string(home.join(".codex/config.toml")).unwrap();
    assert!(!codex_config.contains("[[hooks.") && !codex_config.contains("[hooks.state."));
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(settings).unwrap()).unwrap(),
        original
    );
}

#[cfg(unix)]
#[tokio::test]
async fn status_and_diagnose_skip_claude_checks_from_a_deleted_directory() {
    use std::os::unix::fs::DirBuilderExt;

    let home = tempfile::tempdir().unwrap();
    host_setup::bootstrap(home.path()).unwrap();
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    fs::DirBuilder::new()
        .mode(0o700)
        .create(paths.database.parent().unwrap())
        .unwrap();
    drop(memnive_core::Core::open(&paths.database).unwrap());
    for command in [&["status"][..], &["status", "--diagnose"]] {
        let directory = home.path().join("deleted");
        fs::create_dir(&directory).unwrap();
        let output = tokio::time::timeout(
            Duration::from_secs(40),
            Command::new("/bin/sh")
                .args([
                    "-c",
                    "cd \"$1\" && rmdir \"$1\" && shift && exec \"$@\"",
                    "memnive-test",
                ])
                .arg(&directory)
                .arg(env!("CARGO_BIN_EXE_memnive"))
                .args(command)
                .arg("--home")
                .arg(home.path())
                .arg("--json")
                .env_clear()
                .env("HOME", home.path())
                .env("PATH", "/usr/bin:/bin")
                .current_dir(home.path())
                .stdin(Stdio::null())
                .kill_on_drop(true)
                .output(),
        )
        .await
        .unwrap()
        .unwrap();
        let result = document(&output, 0);
        if command == ["status"] {
            assert_eq!(result["data"]["workerState"], "stopped", "{result}");
        }
        assert_eq!(
            result["data"]["claudeCode"],
            json!({"state":"unavailable","message":"The current directory is unavailable, so Claude Code checks were skipped."})
        );
        assert!(
            !result["data"]["checks"]
                .as_array()
                .is_some_and(|checks| checks.iter().any(|check| check["id"]
                    .as_str()
                    .is_some_and(|id| id.starts_with("claude-code.")))),
            "{result}"
        );
    }
}

#[tokio::test]
async fn install_rejects_unknown_component_names() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let output = invoke(
        home,
        home,
        &["install", "--components", "mcp,typo", "--dry-run"],
    )
    .await;
    assert_status(&output, 64);
    assert!(String::from_utf8_lossy(&output.stderr).contains("Unknown component: typo."));
    assert!(!home.join(".memnive").exists());
}

#[tokio::test]
async fn install_refresh_rejects_yes_and_components() {
    let home = tempfile::tempdir().unwrap();
    for flags in [&["--yes"][..], &["--components", "mcp"][..]] {
        let mut args = vec!["install", "--refresh"];
        args.extend_from_slice(flags);
        let output = invoke(home.path(), home.path(), &args).await;
        assert_status(&output, 64);
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains("cannot be used with"), "{error}");
        assert!(error.contains(flags[0]), "{error}");
    }
    assert!(!home.path().join(".memnive").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn install_preview_and_apply_skip_detected_unconfigured_agents_without_a_prompt() {
    for yes in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        codex(home);
        claude(home);
        let mut flags = vec!["install", "--json"];
        if yes {
            flags.push("--yes");
        }
        flags.push("--dry-run");
        let preview = document(&invoke(home, home, &flags).await, 0);
        assert!(
            preview["changes"]
                .as_array()
                .unwrap()
                .iter()
                .all(|change| change["kind"] != "integration"),
            "{preview}"
        );
        flags.pop();
        assert_status(&invoke(home, home, &flags).await, 0);
        assert!(host_setup::integrations(home).unwrap().is_empty());
    }
}

#[cfg(unix)]
#[tokio::test]
async fn install_refresh_ignores_detected_agents_without_records() {
    let home = tempfile::tempdir().unwrap();
    codex(home.path());
    claude(home.path());
    for args in [
        &["install", "--refresh", "--json"][..],
        &["install", "--refresh", "--agent", "codex", "--json"][..],
    ] {
        let result = document(&invoke(home.path(), home.path(), args).await, 0);
        assert_eq!(result["schemaVersion"], 1);
        assert_eq!(result["command"], "install");
        assert_eq!(result["outcome"], "ok");
        assert_eq!(result["data"], json!([]));
        assert_eq!(result["issues"], json!([]));
    }
    for path in [".memnive", ".codex", ".claude", ".claude.json"] {
        assert!(!home.path().join(path).exists(), "{path}");
    }
}

#[cfg(unix)]
const OLD_INSTRUCTIONS: &str = "<!-- memnive:instructions:start -->\nOld Memnive instructions.\n<!-- memnive:instructions:end -->";

#[cfg(unix)]
#[tokio::test]
async fn install_dry_run_plans_repairs_and_additions_without_writing() {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    codex(home);
    fs::DirBuilder::new()
        .mode(0o700)
        .create(home.join(".memnive"))
        .unwrap();
    fs::create_dir(home.join(".codex")).unwrap();
    let id = "01900000-0000-7000-8000-000000000001";
    let mcp = format!(
        "# memnive:v1:{id}:mcp:start\n[mcp_servers.memnive]\ncommand = \"memnive\"\nargs = [\"serve\"]\n# memnive:v1:{id}:mcp:end"
    );
    let catalog = json!({"schemaVersion":1,"records":[{
        "integrationId":id,"adapterId":"codex","adapterVersion":"1.3.0","adapterApiVersion":1,
        "host":"codex","hostVersion":"0.154.0","target":"user","createdAt":"2026-11-13T00:00:00Z",
        "components":["instructions","mcp"],"managed":{
            "mcp":{"locator":"user:.codex/config.toml","path":home.join(".codex/config.toml"),
                "fileExisted":false,"managedContentSha256":sha256_hex(&mcp)},
            "instructions":{"locator":"user:.codex/AGENTS.md","path":home.join(".codex/AGENTS.md"),
                "fileExisted":true,"managedContentSha256":sha256_hex(OLD_INSTRUCTIONS)}
        }
    }]});
    let files = [
        (".memnive/integrations.v1.json", catalog.to_string()),
        (".codex/config.toml", format!("{mcp}\n")),
        (
            ".codex/AGENTS.md",
            format!("# User notes\n{OLD_INSTRUCTIONS}\n"),
        ),
    ];
    for (name, content) in &files {
        fs::write(home.join(name), content).unwrap();
    }
    fs::set_permissions(home.join(files[0].0), fs::Permissions::from_mode(0o600)).unwrap();
    let preview = wizard(
        home,
        home,
        json!(["install", "--dry-run", "--components", "mcp,hook"]),
        json!([]),
    )
    .await;
    assert_eq!(preview["status"], 0, "{preview}");
    let output = preview["output"].as_str().unwrap();
    assert!(output.contains("AGENTS.md"), "{output}");
    assert!(output.contains("Hook"), "{output}");
    assert!(!output.contains("settings kept"), "{output}");

    let output = invoke(
        home,
        home,
        &["install", "--agent", "codex", "--components", "mcp,hook"],
    )
    .await;
    assert_status(&output, 64);
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("use --yes to apply without a terminal")
    );
    for (name, content) in &files {
        assert_eq!(fs::read_to_string(home.join(name)).unwrap(), *content);
    }

    let plan = document(
        &invoke(home, home, &["install", "--refresh", "--dry-run", "--json"]).await,
        0,
    );
    assert_eq!(plan["outcome"], "planned");
    assert_eq!(
        plan["data"],
        json!([{"adapterId":"codex","integrationId":id,"status":"refreshed","components":["mcp","instructions"]}])
    );
    for (name, content) in &files {
        assert_eq!(fs::read_to_string(home.join(name)).unwrap(), *content);
    }

    assert!(!home.join(".memnive/run").exists());
    let instructions = home.join(".codex/AGENTS.md");
    let outside_marker = format!("{}<!-- memnive:instructions:end -->\n", files[2].1);
    fs::write(&instructions, &outside_marker).unwrap();
    let config = home.join(".codex/config.toml");
    let end = format!("# memnive:v1:{id}:mcp:end");
    let moved = format!(
        "[hooks.state.example]\ntrusted_hash = 'keep'\n{end}\n[mcp_servers.foo]\ncommand = 'true'\n{}",
        mcp.replace(&end, "")
    );
    fs::write(&config, &moved).unwrap();
    let result = document(
        &invoke(
            home,
            home,
            &[
                "install",
                "--agent",
                "codex",
                "--components",
                "mcp,instructions,skills",
                "--dry-run",
                "--json",
            ],
        )
        .await,
        0,
    );
    assert_eq!(result["changes"][1]["action"], "update", "{result}");
    assert_eq!(
        result["changes"][1]["refresh"],
        json!(["mcp", "instructions"])
    );
    assert_eq!(result["changes"][1]["add"], json!(["skills"]));
    assert_eq!(
        cli(home, &["install", "--refresh", "--dry-run", "--json"]).await,
        plan["data"]
    );
    assert_eq!(fs::read_to_string(instructions).unwrap(), outside_marker);
    assert_eq!(fs::read_to_string(config).unwrap(), moved);
    assert_eq!(
        fs::read_to_string(home.join(files[0].0)).unwrap(),
        files[0].1
    );
    assert!(!home.join(".agents").exists());
    assert!(!home.join(".memnive/run").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn install_previews_and_refreshes_stale_skills_without_refresh_flag() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    codex(home);
    claude(home);
    let catalog = home.join(".memnive/integrations.v1.json");
    for (agent, parent) in [
        ("claude-code", ".claude/skills"),
        ("codex", ".agents/skills"),
    ] {
        let components = if agent == "codex" {
            "mcp,instructions,skills"
        } else {
            "mcp,skills"
        };
        let args = ["install", "--agent", agent, "--components", components];
        let apply = [args.as_slice(), &["--yes", "--json"]].concat();
        let installed = invoke(home, home, &apply).await;
        assert_status(&installed, 0);
        if agent == "codex" {
            assert!(
                String::from_utf8_lossy(&installed.stderr)
                    .contains("Gemini CLI also reads skills in ~/.agents/skills")
            );
        }
        let relative = "memnive-save/SKILL.md";
        let file = home.join(parent).join(relative);
        let current = fs::read_to_string(&file).unwrap();
        let old = "previous skill contents\n";
        let mut records: Value = serde_json::from_slice(&fs::read(&catalog).unwrap()).unwrap();
        let record = records["records"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|record| record["adapterId"] == agent)
            .unwrap();
        // The ordinary Codex install checks the Skill locally. Its Worker refreshes
        // the stale instructions in the same operation.
        let expected = if agent == "codex" {
            fs::write(
                home.join(".codex/AGENTS.md"),
                format!("{OLD_INSTRUCTIONS}\n"),
            )
            .unwrap();
            record["managed"]["instructions"]["managedContentSha256"] =
                json!(sha256_hex(OLD_INSTRUCTIONS));
            vec!["instructions", "skills"]
        } else {
            vec!["skills"]
        };
        // Leave the recorded hash current to exercise edits made outside install.
        fs::write(&catalog, records.to_string()).unwrap();
        fs::write(&file, old).unwrap();
        let preview = document(
            &invoke(
                home,
                home,
                &[args.as_slice(), &["--dry-run", "--json"]].concat(),
            )
            .await,
            0,
        );
        assert_eq!(
            preview["changes"][1]["refresh"],
            json!(expected),
            "{preview}"
        );
        assert_eq!(fs::read_to_string(&file).unwrap(), old);
        let updated = invoke(home, home, &[args.as_slice(), &["--yes"]].concat()).await;
        assert_status(&updated, 0);
        let message = String::from_utf8_lossy(&updated.stdout);
        assert!(
            message.contains(&format!("refreshed {}", expected.join(", "))),
            "{message}"
        );
        assert_eq!(fs::read_to_string(&file).unwrap(), current);
        let records = host_setup::integrations(home).unwrap();
        let record = records
            .iter()
            .find(|record| record["adapterId"] == agent)
            .unwrap();
        assert_eq!(
            record["managed"]["skills"]["files"][relative],
            sha256_hex(current)
        );
    }
    stop_worker(home).await;
}

#[cfg(unix)]
#[tokio::test]
async fn install_refresh_updates_owned_components_and_keeps_removed_hooks_absent() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    codex(home);
    claude(home);
    let catalog = home.join(".memnive/integrations.v1.json");
    let claude_install = cli(
        home,
        &["install", "--agent", "claude-code", "--yes", "--json"],
    )
    .await;
    assert_eq!(claude_install["status"], "applied");
    let records_after_claude: Value = serde_json::from_slice(&fs::read(&catalog).unwrap()).unwrap();
    let adapters_after_claude = records_after_claude["records"]
        .as_array()
        .unwrap()
        .iter()
        .map(|record| record["adapterId"].as_str().unwrap())
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(
        adapters_after_claude,
        std::collections::BTreeSet::from(["claude-code"])
    );

    let codex_install = cli(home, &["install", "--agent", "codex", "--yes", "--json"]).await;
    assert_eq!(codex_install["status"], "unchanged");
    let records_after_codex: Value = serde_json::from_slice(&fs::read(&catalog).unwrap()).unwrap();
    let adapters_after_codex = records_after_codex["records"]
        .as_array()
        .unwrap()
        .iter()
        .map(|record| record["adapterId"].as_str().unwrap())
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(
        adapters_after_codex,
        std::collections::BTreeSet::from(["claude-code", "codex"])
    );

    let codex_md = home.join(".codex/AGENTS.md");
    let claude_md = home.join(".claude/CLAUDE.md");
    let original_codex = fs::read_to_string(&codex_md).unwrap();
    let original_claude = fs::read_to_string(&claude_md).unwrap();
    let mark_old = |codex: bool, claude: bool| {
        let mut records: Value = serde_json::from_slice(&fs::read(&catalog).unwrap()).unwrap();
        for record in records["records"].as_array_mut().unwrap() {
            let path = match record["adapterId"].as_str().unwrap() {
                "codex" if codex => &codex_md,
                "claude-code" if claude => &claude_md,
                _ => continue,
            };
            // An older install recorded the hash of the instructions it wrote.
            fs::write(path, format!("# User notes\n{OLD_INSTRUCTIONS}\n")).unwrap();
            record["managed"]["instructions"]["managedContentSha256"] =
                json!(sha256_hex(OLD_INSTRUCTIONS));
        }
        fs::write(&catalog, records.to_string()).unwrap();
    };
    mark_old(true, true);
    let results = cli(home, &["install", "--refresh", "--json"]).await;
    assert_eq!(results.as_array().unwrap().len(), 2);
    for entry in results.as_array().unwrap() {
        assert_eq!(entry["status"], "refreshed");
        assert_eq!(entry["components"], json!(["instructions"]));
    }
    assert_eq!(
        fs::read_to_string(&codex_md).unwrap(),
        format!("# User notes\n{original_codex}")
    );
    assert_eq!(
        fs::read_to_string(&claude_md).unwrap(),
        format!("# User notes\n{original_claude}")
    );

    let codex_id = results
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["adapterId"] == "codex")
        .unwrap()["integrationId"]
        .as_str()
        .unwrap();
    cli(
        home,
        &[
            "connect",
            "update",
            "codex",
            "--remove-component",
            "hook",
            "--yes",
            "--json",
        ],
    )
    .await;
    let config = home.join(".codex/config.toml");
    let without_hooks = fs::read_to_string(&config).unwrap();
    assert!(!without_hooks.contains("[[hooks.") && !without_hooks.contains("[hooks.state."));
    mark_old(true, false);
    let drift = format!("# User notes\n{original_claude}<!-- memnive:instructions:end -->\n");
    fs::write(&claude_md, &drift).unwrap();
    let result = document(
        &invoke(home, home, &["install", "--refresh", "--json"]).await,
        0,
    );
    assert_eq!(result["data"][0]["adapterId"], "claude-code");
    assert_eq!(result["data"][0]["status"], "refreshed");
    assert_eq!(result["data"][0]["components"], json!(["instructions"]));
    assert_eq!(
        result["data"][1],
        json!({"adapterId":"codex","integrationId":codex_id,"status":"refreshed","components":["instructions"]})
    );
    assert_eq!(
        fs::read_to_string(&claude_md).unwrap(),
        format!("# User notes\n{original_claude}")
    );
    assert_eq!(
        fs::read_to_string(&codex_md).unwrap(),
        format!("# User notes\n{original_codex}")
    );
    assert_eq!(fs::read_to_string(config).unwrap(), without_hooks);
    let codex_only = cli(
        home,
        &["install", "--refresh", "--agent", "codex", "--json"],
    )
    .await;
    assert_eq!(
        codex_only,
        json!([{"adapterId":"codex","integrationId":codex_id,"status":"unchanged"}])
    );
    stop_worker(home).await;
}

#[cfg(unix)]
#[tokio::test]
async fn real_worker_installs_initializes_selects_provider_and_uninstalls() {
    let home = tempfile::tempdir().unwrap();
    let project = home.path().join("sample-project");
    fs::create_dir(&project).unwrap();
    claude(home.path());
    std::os::unix::fs::symlink("/usr/bin/git", home.path().join("bin/git")).unwrap();
    let git = |args: &[&str]| {
        assert!(
            std::process::Command::new("/usr/bin/git")
                .current_dir(&project)
                .env("HOME", home.path())
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    };
    git(&["init", "--quiet"]);
    git(&[
        "remote",
        "add",
        "origin",
        "https://fixture-user:fixture-password@example.invalid/team/project.git",
    ]);

    let installed = cli(
        home.path(),
        &["install", "--agent", "claude-code", "--yes", "--json"],
    )
    .await;
    assert_eq!(installed["status"], "applied");
    assert!(home.path().join(".claude/settings.json").is_file());
    assert!(home.path().join(".claude.json").is_file());
    let catalog = cli(home.path(), &["connect", "ls", "--json"]).await;
    assert_eq!(catalog["items"][0]["adapterId"], "claude-code");
    assert_eq!(catalog["items"][0]["state"], "ready");
    let agent = catalog["items"][0]["adapterId"].as_str().unwrap();
    let tested = cli(home.path(), &["connect", "test", agent, "--json"]).await;
    assert_eq!(tested["status"], "tested");

    let initialized = document(
        &invoke(home.path(), &project, &["init", "--yes", "--json"]).await,
        0,
    );
    let capture_name = initialized["data"]["access"]["captureScope"]
        .as_str()
        .unwrap();
    assert!(capture_name.starts_with("sample-project-log-"));
    assert!(initialized["data"]["activation"].as_str().unwrap().lines().any(|line| line ==
        "Claude Code skills: /memnive-recall, /memnive-resume, /memnive-save, /memnive-forget, /memnive-compact"));
    assert_eq!(
        initialized["data"]["createScopes"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        initialized["data"]["access"]["writeScope"],
        "sample-project"
    );
    let resolved = memnive::directory_settings::resolve_memnive(home.path(), &project)
        .unwrap()
        .unwrap();
    assert_eq!(
        resolved.settings.access.write_scope.as_deref(),
        Some("sample-project")
    );
    let scopes = cli(home.path(), &["admin", "scope", "ls", "--json"]).await;
    assert_eq!(scopes["items"].as_array().unwrap().len(), 3);
    assert_eq!(scopes["items"][0]["name"], "global");
    let scope = &scopes["items"][1];
    assert_eq!(scope["name"], "sample-project");
    assert!(!scopes.to_string().contains("fixture-password"));

    let added = cli(
        home.path(),
        &[
            "provider",
            "add",
            "--vector",
            "--provider-id",
            "embedding",
            "--endpoint",
            "https://example.invalid/v1/embeddings",
            "--model-id",
            "sample",
            "--dimensions",
            "8",
            "--max-chars",
            "1024",
            "--yes",
            "--json",
        ],
    )
    .await;
    assert_eq!(added["providerId"], "embedding");
    let preview = cli(
        home.path(),
        &[
            "provider",
            "select",
            "--vector",
            "embedding",
            "--dry-run",
            "--json",
        ],
    )
    .await;
    assert_eq!(preview["status"], "planned");
    assert_eq!(preview["previous"]["vector"], Value::Null);
    let selected = cli(
        home.path(),
        &[
            "provider",
            "select",
            "--vector",
            "embedding",
            "--yes",
            "--json",
        ],
    )
    .await;
    assert_eq!(selected["status"], "applied");
    assert_eq!(
        selected["selection"],
        json!({"generation":null,"vector":"embedding"})
    );
    let providers = cli(home.path(), &["provider", "ls", "--json"]).await;
    assert_eq!(providers["selection"], selected["selection"]);
    assert_uninstalled(&invoke(home.path(), home.path(), &["uninstall", "--yes"]).await);
    let claude_config: Value =
        serde_json::from_slice(&fs::read(home.path().join(".claude.json")).unwrap()).unwrap();
    assert!(claude_config["mcpServers"].get("memnive").is_none());
    assert!(host_setup::integrations(home.path()).unwrap().is_empty());
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    assert!(!paths.worker_lock.exists());
    assert!(paths.database.exists());
}
#[cfg(unix)]
#[tokio::test]
async fn interactive_install_can_skip_detected_agents_in_codex_then_claude_order() {
    let home = tempfile::tempdir().unwrap();
    codex(home.path());
    claude(home.path());
    let result = wizard(
        home.path(),
        home.path(),
        json!(["install", "--components", "mcp"]),
        json!([
            ["Which Agents should Memnive connect? (Space selects, Enter continues)", {"keys":" \u{001b}[B \r"}]
        ]),
    )
    .await;
    assert_eq!(result["status"], 0, "{result}");
    let output = result["output"].as_str().unwrap();
    let choices = ["Codex", "Claude Code", "Gemini CLI", "Antigravity CLI"]
        .map(|label| output.find(label).unwrap());
    assert!(choices.is_sorted(), "{output}");
    assert!(home.path().join(".memnive/config.json").is_file());
    assert!(!home.path().join(".memnive/run/worker.lock").exists());
    assert!(!home.path().join(".memnive/integrations.v1.json").exists());
    assert!(!home.path().join(".codex").exists());
    assert!(!home.path().join(".claude").exists());
}
#[cfg(unix)]
#[tokio::test]
async fn interactive_install_updates_a_preselected_connection_only_when_selected() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    fs::create_dir(home.join("bin")).unwrap();
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_memnive"), home.join("bin/memnive")).unwrap();
    install_agent(home, "gemini", "mcp").await;
    let records = host_setup::integrations(home).unwrap();
    let settings = home.join(".gemini/settings.json");
    let original = fs::read(&settings).unwrap();
    let instructions = home.join(".gemini/GEMINI.md");
    let prompt = "Which Agents should Memnive connect? (Space selects, Enter continues)";

    let skipped = wizard(
        home,
        home,
        json!(["install"]),
        json!([[prompt, {"keys":" \r"}]]),
    )
    .await;
    assert_eq!(skipped["status"], 0, "{skipped}");
    let output = skipped["output"].as_str().unwrap();
    assert!(output.contains("(connected)"), "{output}");
    assert_eq!(
        output.matches("Gemini CLI: settings kept.").count(),
        1,
        "{output}"
    );
    assert_eq!(host_setup::integrations(home).unwrap(), records);
    assert_eq!(fs::read(&settings).unwrap(), original);
    assert!(!instructions.exists());

    let updated = wizard(
        home,
        home,
        json!(["install"]),
        json!([
            [prompt, {"keys":"\r"}],
            ["Add instructions, hook to Gemini CLI?", {"keys":"\r"}]
        ]),
    )
    .await;
    assert_eq!(updated["status"], 0, "{updated}");
    assert!(
        updated["output"]
            .as_str()
            .unwrap()
            .contains("Gemini CLI updated."),
        "{updated}"
    );
    assert!(
        fs::read_to_string(instructions)
            .unwrap()
            .contains("memory_read")
    );
    stop_worker(home).await;
}

#[tokio::test]
async fn claude_install_dry_run_is_read_only_and_uses_claude_adapter() {
    let home = tempfile::tempdir().unwrap();
    let output = invoke(
        home.path(),
        home.path(),
        &["install", "--agent", "claude-code", "--dry-run"],
    )
    .await;
    assert_status(&output, 0);
    let text = String::from_utf8(output.stdout).unwrap();
    for expected in [
        "Outcome: planned",
        "Adapter Id: claude-code",
        "Action: unavailable",
        "AGENT_HOST_VERSION_UNSUPPORTED",
    ] {
        assert!(text.contains(expected), "{text}");
    }
    assert_eq!(fs::read_dir(home.path()).unwrap().count(), 0);
}

#[cfg(unix)]
#[tokio::test]
async fn install_dry_run_lists_agent_targets_without_creating_files() {
    for agent in ["claude-code", "codex"] {
        let home = tempfile::tempdir().unwrap();
        if agent == "claude-code" {
            claude(home.path());
        } else {
            codex(home.path());
        }
        let planned = document(
            &invoke(
                home.path(),
                home.path(),
                &["install", "--agent", agent, "--dry-run", "--json"],
            )
            .await,
            0,
        );
        assert_eq!(planned["command"], "install");
        assert_eq!(planned["outcome"], "planned");
        assert_eq!(
            planned["changes"][0],
            json!({"kind":"config","action":"create-or-retain"})
        );
        let integration = &planned["changes"][1];
        assert_eq!(integration["action"], "create", "{planned}");
        let changes = integration["changes"].as_array().unwrap();
        let skill_count = if agent == "codex" { 17 } else { 10 };
        assert_eq!(changes.len(), 3 + skill_count);
        assert_eq!(
            changes
                .iter()
                .filter(|c| c["component"] == "skills" && c["action"] == "create")
                .count(),
            skill_count
        );
        for (component, path) in if agent == "claude-code" {
            [
                ("hook", json!(home.path().join(".claude/settings.json"))),
                ("instructions", json!(home.path().join(".claude/CLAUDE.md"))),
                ("mcp", json!("Claude Code user MCP server \"memnive\"")),
            ]
        } else {
            [
                ("hook", json!(home.path().join(".codex/config.toml"))),
                ("instructions", json!(home.path().join(".codex/AGENTS.md"))),
                ("mcp", json!(home.path().join(".codex/config.toml"))),
            ]
        } {
            let change = changes
                .iter()
                .find(|c| c["component"] == component)
                .unwrap();
            assert_eq!(change["path"], path);
            assert_eq!(
                change["action"],
                if agent == "codex" && component == "hook" {
                    "update"
                } else {
                    "create"
                }
            );
        }
        for path in [".memnive", ".claude", ".claude.json", ".codex", ".agents"] {
            assert!(!home.path().join(path).exists(), "{agent} {path}");
        }
        let (path, content) = if agent == "claude-code" {
            (
                home.path().join(".claude.json"),
                "{\"mcpServers\":{\"memnive\":{\"command\":\"other\"}}}\n",
            )
        } else {
            fs::create_dir(home.path().join(".codex")).unwrap();
            (
                home.path().join(".codex/config.toml"),
                "[mcp_servers.memnive]\ncommand = \"other\"\n",
            )
        };
        fs::write(&path, content).unwrap();
        let planned = document(
            &invoke(
                home.path(),
                home.path(),
                &["install", "--agent", agent, "--dry-run", "--json"],
            )
            .await,
            0,
        );
        let change = &planned["changes"][1];
        assert_eq!(change["action"], "create", "{planned}");
        let mcp = change["changes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["component"] == "mcp")
            .unwrap();
        assert_eq!(mcp["action"], "update");
        assert_eq!(fs::read_to_string(path).unwrap(), content);
        assert!(!home.path().join(".memnive").exists());
    }
}

#[cfg(unix)]
#[tokio::test]
async fn uninstall_removes_recorded_codex_project_settings() {
    let home = tempfile::tempdir().unwrap();
    install(home.path()).await;
    let directories =
        memnive::platform::directories::CodexDirectoryStore::for_home(home.path()).unwrap();
    let access = memnive_protocol::access::MemoryAccess {
        read_scopes: vec!["common".into()],
        write_scopes: vec![],
        write_scope: None,
        capture_scope: None,
    };
    let mut paths = Vec::new();
    for (name, command) in [
        ("existing", "init"),
        ("new", "init"),
        ("disabled", "uninit"),
    ] {
        let directory = home.path().join(name);
        fs::create_dir(&directory).unwrap();
        let path = directory.join(".codex/config.toml");
        if name == "existing" {
            fs::create_dir(path.parent().unwrap()).unwrap();
            fs::write(&path, "model = \"retained\"\n").unwrap();
        }
        let directory = fs::canonicalize(&directory).unwrap();
        host_setup::MemorySettings::prepare(&directory)
            .unwrap()
            .write(command == "init", &access)
            .unwrap();
        directories.record(&directory).unwrap();
        assert!(
            fs::read_to_string(&path)
                .unwrap()
                .contains("# memnive:directory:start")
        );
        paths.push(path);
    }
    let plan = uninstall_plan(&invoke(home.path(), home.path(), &["uninstall", "--dry-run"]).await);
    for path in &paths {
        let expected = format!(
            "  Codex project settings: remove from ~/{}",
            path.strip_prefix(home.path()).unwrap().display()
        );
        assert!(plan.lines().any(|line| line == expected), "{plan}");
    }
    purge(home.path()).await;
    assert_eq!(
        fs::read_to_string(&paths[0]).unwrap(),
        "model = \"retained\"\n"
    );
    assert!(!paths[1].exists());
    assert!(!paths[2].exists());
}

#[cfg(unix)]
#[tokio::test]
async fn interactive_init_uses_existing_codex_only_project_defaults() {
    use memnive::directory_settings::resolve_memnive;
    use memnive_protocol::access::MemoryAccess;

    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let project = home.join("project");
    fs::create_dir(&project).unwrap();
    codex(home);
    claude(home);
    install_agent(home, "codex", "mcp,skills").await;
    let init = document(
        &invoke(
            home,
            &project,
            &["init", "--scope-name", "notes", "--yes", "--json"],
        )
        .await,
        0,
    );
    assert!(init["data"]["activation"].as_str().unwrap().lines().any(|line| line ==
        "Codex skills: $memnive-recall, $memnive-resume, $memnive-save, $memnive-forget, $memnive-compact"));
    let log_name = init["data"]["access"]["captureScope"].as_str().unwrap();
    let expected = MemoryAccess {
        read_scopes: vec!["notes".into(), log_name.into(), "global".into()],
        write_scopes: vec!["notes".into()],
        write_scope: Some("notes".into()),
        capture_scope: Some(log_name.into()),
    };
    MemorySettings::prepare(&project)
        .unwrap()
        .write(true, &expected)
        .unwrap();
    install_agent(home, "claude-code", "mcp").await;
    assert!(resolve_memnive(home, &project).unwrap().is_none());

    let result = wizard(
        home,
        &project,
        json!(["init"]),
        json!([
            ["Apply these directory settings?", {"keys":"\r"}]
        ]),
    )
    .await;
    assert_eq!(result["status"], 0, "{result}");
    let output = result["output"].as_str().unwrap();
    assert!(output.contains("Customize"), "{output}");
    assert!(!output.contains("Also read (Space selects"), "{output}");
    assert!(
        !output.contains("Save conversations automatically"),
        "{output}"
    );
    assert!(output.contains("Codex skills: $memnive-recall"), "{output}");
    assert!(!output.contains("Claude Code skills:"), "{output}");
    assert_eq!(
        resolve_memnive(home, &project)
            .unwrap()
            .unwrap()
            .settings
            .access,
        expected
    );
    stop_worker(home).await;
}

#[cfg(unix)]
#[tokio::test]
async fn interactive_init_customizes_and_reuses_the_reviewed_choices_in_line_mode() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let project = home.join("notes");
    fs::create_dir(&project).unwrap();
    claude(home);
    install_agent(home, "claude-code", "mcp,hook").await;

    cli(
        home,
        &[
            "provider",
            "add",
            "--generation",
            "--model",
            "gpt-6-luna",
            "--provider-id",
            "gen",
            "--yes",
            "--json",
        ],
    )
    .await;
    cli(
        home,
        &[
            "provider",
            "select",
            "--generation",
            "gen",
            "--yes",
            "--json",
        ],
    )
    .await;
    let result = wizard_with(
        home,
        &project,
        json!({
            "args": ["init"],
            "term": "dumb",
            "answers": [
                ["Apply these directory settings? (apply / customize / cancel)", "customize"],
                ["Save memories to", "3"],
                ["New Scope name", ""],
                ["New Scope name", "journal"],
                ["Save conversations automatically [on]", "off"],
                ["Also read (comma-separated", "global"],
                ["Also allow saving to (comma-separated", "global"],
                ["Allow the generation provider to process memories in the new Scope journal? [y/N]", "y"],
                ["Apply these directory settings?", "customize"],
                ["Save memories to", ""],
                ["Save conversations automatically [off]", ""],
                ["Also read (comma-separated", "global"],
                ["Also allow saving to (comma-separated", "global"],
                ["Allow the generation provider to process memories in the new Scope journal? [Y/n]", ""],
                ["Apply these directory settings?", "apply"]
            ]
        }),
    )
    .await;
    assert_eq!(result["status"], 0, "{result}");
    let output = result["output"].as_str().unwrap();
    assert!(output.contains("init plan:"), "{output}");
    assert!(output.contains("Scope name cannot be empty."));
    let (first_review, rest) = output
        .split_once("Apply these directory settings?")
        .unwrap();
    assert!(!first_review.contains("Allow the generation provider"));
    assert!(first_review.contains("Allow Generation: false"));
    assert!(rest.contains("Allow Generation: true"));
    let scopes = cli(home, &["admin", "scope", "ls", "--json"]).await;
    let journal = scopes["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|scope| scope["name"] == "journal")
        .unwrap();
    assert_eq!(journal["allowGeneration"], true);
    let access = memnive::directory_settings::resolve_memnive(home, &project)
        .unwrap()
        .unwrap()
        .settings
        .access;
    let log_name = access.capture_scope.as_deref().unwrap();
    assert!(log_name.starts_with("journal-log-"));
    assert_eq!(
        scopes["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["name"] == log_name)
            .unwrap()["allowCapture"],
        false
    );
    assert_eq!(access.read_scopes, ["journal", log_name, "global"]);
    assert_eq!(access.write_scopes, ["journal", "global"]);
    assert_eq!(access.write_scope.as_deref(), Some("journal"));
    stop_worker(home).await;
}

#[cfg(unix)]
#[tokio::test]
async fn interactive_init_can_cancel_and_limits_choices_for_explicit_access() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let project = home.join("project");
    fs::create_dir(&project).unwrap();
    claude(home);
    install_agent(home, "claude-code", "mcp").await;
    cli(
        home,
        &[
            "admin", "scope", "create", "--name", "shared", "--yes", "--json",
        ],
    )
    .await;

    let result = wizard(
        home,
        &project,
        json!(["init", "--scope-name", "notes", "--capture", "off"]),
        json!([
            ["Apply these directory settings?", {"keys":"\u{001b}[B\r"}],
            ["Also read (Space selects, Enter continues)", {"keys":"\r"}],
            ["Apply these directory settings?", {"keys":"\u{001b}[B\u{001b}[B\r"}]
        ]),
    )
    .await;
    assert_eq!(result["status"], 130, "{result}");
    let output = result["output"].as_str().unwrap();
    assert!(
        output.contains("Cancelled. Nothing was changed."),
        "{output}"
    );
    assert!(
        !output.contains("Save conversations automatically"),
        "{output}"
    );

    for (args, row) in [
        (
            json!(["init", "--scope-name", "shared", "--write-scopes", "global"]),
            "Also save to: global",
        ),
        (
            json!(["init", "--scope-name", "notes", "--read-only"]),
            "Read memories from: notes (read-only)",
        ),
    ] {
        let result = wizard(
            home,
            &project,
            args,
            json!([["Apply these directory settings?", {"keys":"\u{001b}[B\u{001b}[B\r"}]]),
        )
        .await;
        assert_eq!(result["status"], 130, "{result}");
        let output = result["output"].as_str().unwrap();
        assert!(output.contains(row), "{output}");
        assert!(output.contains("Customize"), "{output}");
        assert!(
            output.contains("Cancelled. Nothing was changed."),
            "{output}"
        );
    }
    assert!(
        memnive::directory_settings::resolve_memnive(home, &project)
            .unwrap()
            .is_none()
    );
    let scopes = cli(home, &["admin", "scope", "ls", "--json"]).await;
    assert_eq!(scopes["items"].as_array().unwrap().len(), 2);
    stop_worker(home).await;
}

#[cfg(unix)]
#[tokio::test]
async fn interactive_install_preview_uses_short_paths_and_friendly_components() {
    let home = tempfile::tempdir().unwrap();
    codex(home.path());
    claude(home.path());
    for (agent, path) in [
        ("codex", "~/.codex/config.toml"),
        ("claude-code", "~/.claude/settings.json"),
    ] {
        let result = wizard(
            home.path(),
            home.path(),
            json!(["install", "--agent", agent, "--dry-run"]),
            json!([]),
        )
        .await;
        assert_eq!(result["status"], 0, "{result}");
        let output = result["output"].as_str().unwrap();
        assert!(output.contains(path), "{path}: {output}");
        assert!(output.contains("Dashboard shortcut:"), "{output}");
        assert!(output.contains("Preview only."), "{output}");
        assert!(!output.contains("Next:"), "{output}");
        for hidden in [
            "Sha256",
            "Locator:",
            "claude-mcp:",
            "Schema Version",
            "Adapter Id",
            "Status: planned",
        ] {
            assert!(!output.contains(hidden), "{hidden}: {output}");
        }
        if agent == "claude-code" {
            assert!(
                output.contains("Claude Code — MCP server: create — user scope \"memnive\""),
                "{output}"
            );
        }
    }
    assert!(!home.path().join(".memnive").exists());
    assert!(!home.path().join(".codex").exists());
    assert!(!home.path().join(".claude").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn interactive_uninstall_defaults_to_cancel_and_requires_confirmation_to_delete_data() {
    let home = tempfile::tempdir().unwrap();
    host_setup::bootstrap(home.path()).unwrap();
    let config = home.path().join(".memnive/config.json");
    let before = fs::read(&config).unwrap();
    let confirm = "Uninstall Memnive and permanently delete ~/.memnive? There is no backup and this cannot be undone.";
    for (args, answers, asks_choice) in [
        (
            json!(["uninstall"]),
            json!([["Uninstall Memnive?", {"keys":"\r"}]]),
            true,
        ),
        (
            json!(["uninstall"]),
            json!([["Uninstall Memnive?", {"keys":"\u{1b}[B\u{1b}[B\r"}], [confirm, {"keys":"\r"}]]),
            true,
        ),
        (
            json!(["uninstall", "--purge"]),
            json!([[confirm, {"keys":"\r"}]]),
            false,
        ),
    ] {
        let result = wizard(home.path(), home.path(), args, answers).await;
        assert_eq!(result["status"], 130, "{result}");
        let output = result["output"].as_str().unwrap();
        assert!(output.contains("Uninstall plan"), "{output}");
        assert_eq!(
            output.contains("Uninstall Memnive?"),
            asks_choice,
            "{output}"
        );
        assert_eq!(
            output.contains("Data: delete ~/.memnive (no backup)"),
            !asks_choice,
            "{output}"
        );
        assert!(!output.contains("Data: keep"), "{output}");
        assert!(
            output.contains("Cancelled. Nothing was changed."),
            "{output}"
        );
        assert_eq!(fs::read(&config).unwrap(), before);
        assert!(!home.path().join(".memnive/run/worker.lock").exists());
    }
    let kept = wizard(
        home.path(),
        home.path(),
        json!(["uninstall"]),
        json!([["Uninstall Memnive?", {"keys":"\u{1b}[B\r"}]]),
    )
    .await;
    assert_eq!(kept["status"], 0, "{kept}");
    let output = kept["output"].as_str().unwrap();
    assert!(
        output.contains("Data kept in ~/.memnive. Delete that folder to remove it."),
        "{output}"
    );
    assert_eq!(fs::read(&config).unwrap(), before);
    let result = wizard(
        home.path(),
        home.path(),
        json!(["uninstall"]),
        json!([["Uninstall Memnive?", {"keys":"\u{1b}[B\u{1b}[B\r"}], [confirm, {"keys":"y"}]]),
    )
    .await;
    assert_eq!(result["status"], 0, "{result}");
    let output = result["output"].as_str().unwrap();
    assert!(
        output.contains("Memnive uninstalled. All data in ~/.memnive was deleted."),
        "{output}"
    );
    assert!(
        output.contains("Done.") && !output.contains("Next:"),
        "{output}"
    );
    assert!(
        !output.contains("Restart running Agent sessions"),
        "{output}"
    );
    assert!(!home.path().join(".memnive").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn interactive_uninit_cancellation_and_activation_stay_in_the_frame() {
    let home = tempfile::tempdir().unwrap();
    host_setup::bootstrap(home.path()).unwrap();
    let project = home.path().join("project");
    fs::create_dir(&project).unwrap();
    let empty = wizard(home.path(), &project, json!(["uninit"]), json!([])).await;
    assert_eq!(empty["status"], 0, "{empty}");
    assert!(!project.join(".codex").exists());

    let inventory = home.path().join(".memnive/integrations.v1.json");
    let record = json!({
        "integrationId":"01900000-0000-7000-8000-000000000001","adapterId":"codex",
        "adapterVersion":"1","adapterApiVersion":1,"host":"codex","hostVersion":"1",
        "target":"user","createdAt":"2026-11-26T00:00:00Z","components":["mcp"],
        "managed":{"mcp":{"locator":"user:.codex/config.toml","path":home.path().join(".codex/config.toml"),
            "fileExisted":false,"managedContentSha256":sha256_hex("mcp")}}
    });
    write_inventory(
        &inventory,
        &json!({"schemaVersion":1, "records":[record]}).to_string(),
    );
    for keys in ["\r", "\u{001b}", "\u{0003}"] {
        let result = wizard(
            home.path(),
            &project,
            json!(["uninit"]),
            json!([
                ["Stop using memories in this directory?", {"keys":keys}]
            ]),
        )
        .await;
        assert_eq!(result["status"], 130, "{result}");
        assert!(
            result["output"]
                .as_str()
                .unwrap()
                .contains("Cancelled. Nothing was changed."),
            "{result}"
        );
        assert!(!project.join(".codex/config.toml").exists());
    }
    let result = wizard(
        home.path(),
        &project,
        json!(["uninit"]),
        json!([
            ["Stop using memories in this directory?", {"keys":"y"}]
        ]),
    )
    .await;
    assert_eq!(result["status"], 0, "{result}");
    let output = result["output"].as_str().unwrap();
    for expected in [
        "Directory: ~/project",
        "Directory memory use stopped. Scopes and memories kept.",
        "Codex: trust this project",
    ] {
        assert!(output.contains(expected), "{expected}: {output}");
    }
    for hidden in ["\\n", "Outcome:", "Settings ─", "Capture Default"] {
        assert!(!output.contains(hidden), "{hidden}: {output}");
    }
    assert!(
        fs::read_to_string(project.join(".codex/config.toml"))
            .unwrap()
            .contains("enabled = false")
    );
}

#[cfg(unix)]
mod worker_access {
    use super::*;
    use memnive::platform::WorkerLease;
    use std::os::unix::fs::{PermissionsExt, symlink};

    fn lock_mode(home: &Path, mode: u32) {
        host_setup::bootstrap(home).unwrap();
        let paths = PlatformPaths::for_home(home).unwrap();
        drop(WorkerLease::acquire(&paths).unwrap());
        fs::write(&paths.worker_lock, b"").unwrap();
        fs::set_permissions(&paths.worker_lock, fs::Permissions::from_mode(mode)).unwrap();
    }

    async fn stderr_denied(home: &Path, args: &[&str], operation: &str) {
        let output = invoke(home, home, args).await;
        assert_status(&output, 78);
        assert!(output.stdout.is_empty());
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(
            error.contains("WORKER_ACCESS_DENIED") && error.contains(operation),
            "{error}"
        );
    }

    async fn denied(home: &Path, args: &[&str], operation: &str) -> Value {
        let reply = document(&invoke(home, home, args).await, 78);
        assert_eq!(reply.get("data"), Some(&Value::Null));
        assert_eq!(
            reply["issues"][0],
            json!({
                "severity":"error", "code":"WORKER_ACCESS_DENIED", "category":"FAILED_PRECONDITION",
                "message":format!("Permission was denied while {operation}. Check file permissions or, if running in a sandbox, request approval to run this command outside it.")
            }),
            "{args:?}"
        );
        reply
    }

    async fn personas(home: &Path, operation: &str) {
        fs::write(
            home.join("seed.json"),
            r#"{"name":"mira","profile":"test","beliefs":[]}"#,
        )
        .unwrap();
        for args in [
            &["persona", "list", "--json"][..],
            &[
                "persona",
                "create",
                "first",
                "--seed",
                "seed.json",
                "--yes",
                "--json",
            ],
            &["persona", "inspect", "first", "--json"],
            &["persona", "use", "first", "--yes", "--json"],
        ] {
            denied(home, args, operation).await;
        }
    }

    #[tokio::test]
    async fn lock_open_denied() {
        // SAFETY: geteuid has no preconditions. Root can bypass file permissions.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        lock_mode(home, 0o400);
        let operation = "acquiring the local Worker lock";
        personas(home, operation).await;
        stderr_denied(home, &["__worker", "--idle-timeout-ms", "0"], operation).await;
        denied(home, &["worker", "status", "--json"], operation).await;
        denied(home, &["status", "--diagnose", "--json"], operation).await;
        let output = invoke(home, home, &["persona", "list"]).await;
        assert_status(&output, 78);
        assert!(!String::from_utf8_lossy(&output.stderr).contains("status --diagnose"));
    }

    #[tokio::test]
    async fn stopped_worker_reports_lock_denial_before_the_readiness_timeout() {
        // SAFETY: geteuid has no preconditions. Root can bypass file permissions.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        lock_mode(home, 0o400);
        let operation = "acquiring the local Worker lock";
        for args in [
            &["config", "ls", "--json"][..],
            &["worker", "start", "--yes", "--json"],
            &["persona", "learning", "on", "first", "--yes", "--json"],
            &["persona", "embedding", "on", "first", "--yes", "--json"],
            &["remote", "devices", "--json"],
        ] {
            tokio::time::timeout(Duration::from_secs(5), denied(home, args, operation))
                .await
                .unwrap_or_else(|_| panic!("waiting for Worker readiness: {args:?}"));
        }
        let output = tokio::time::timeout(
            Duration::from_secs(5),
            invoke(home, home, &["tool", "list"]),
        )
        .await
        .expect("tool list waited for Worker readiness despite lock denial");
        let reply = document(&output, 1);
        assert!(memnive_protocol::contract::cui_tools_list().is_valid(&reply));
        assert_eq!(reply["error"]["code"], "FAILED_PRECONDITION");
        assert_eq!(reply["error"]["retryable"], false);
        assert!(
            reply["error"]["message"]
                .as_str()
                .unwrap()
                .contains(operation)
        );
        #[cfg(feature = "dashboard-http")]
        stderr_denied(home, &["dashboard", "--http"], operation).await;
    }

    #[tokio::test]
    async fn socket_connect_denied() {
        // SAFETY: geteuid has no preconditions. Root can bypass directory permissions.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        host_setup::bootstrap(home).unwrap();
        let paths = PlatformPaths::for_home(home).unwrap();
        let _lease = WorkerLease::acquire(&paths).unwrap();
        // Deny path traversal at connect even on systems that ignore socket mode bits.
        let blocked = paths.root.join("run/blocked");
        fs::create_dir(&blocked).unwrap();
        fs::set_permissions(&blocked, fs::Permissions::from_mode(0o600)).unwrap();
        symlink("blocked/worker.sock", &paths.worker_endpoint).unwrap();
        let operation = "connecting to the local Worker";
        personas(home, operation).await;
        stderr_denied(home, &["serve"], operation).await;
        #[cfg(feature = "dashboard-http")]
        stderr_denied(home, &["dashboard", "--http"], operation).await;
        let reply = document(
            &invoke(
                home,
                home,
                &[
                    "tool",
                    "call",
                    "memory_read",
                    "--json",
                    r#"{"action":"session"}"#,
                ],
            )
            .await,
            1,
        );
        assert!(memnive_protocol::contract::cui_tool_call().is_valid(&reply));
        assert_eq!(reply["error"]["code"], "FAILED_PRECONDITION");
        assert!(
            reply["error"]["message"]
                .as_str()
                .unwrap()
                .contains(operation)
        );
        for args in [
            &["status", "--json"][..],
            &["status", "--diagnose", "--json"],
            &["worker", "status", "--json"],
            &["worker", "logs", "--json"],
            &["config", "ls", "--json"],
            &["remote", "devices", "--json"],
        ] {
            denied(home, args, operation).await;
        }

        let settings = serde_json::from_value(json!({"schemaVersion":1,
            "upstream":{"host":"127.0.0.1","port":1,"registrationId":uuid::Uuid::now_v7(),"token":"a".repeat(64)}})).unwrap();
        memnive::WorkerSettings::replace(&paths, Some(&settings)).unwrap();
        let reply = denied(
            home,
            &["remote", "leave", "--discard-pending", "--yes", "--json"],
            operation,
        )
        .await;
        assert_eq!(reply["issues"][1]["severity"], "warning");
        assert_eq!(reply["issues"][1]["code"], "DISCARD_PENDING");
    }

    #[tokio::test]
    async fn invalid_lock_mode_is_still_internal() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        lock_mode(home, 0o644);
        let reply = document(
            &invoke(home, home, &["persona", "list", "--json"]).await,
            70,
        );
        assert_eq!(reply["issues"][0]["code"], "INTERNAL");
    }
}

#[tokio::test]
async fn persona_commands_preserve_work_access_and_allow_a_persona_alone() {
    use memnive::platform::directories::DirectoryStore;
    use memnive_protocol::access::MemoryAccess;
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let child = home.join("child");
    fs::create_dir(&child).unwrap();
    let seed = home.join("seed.json");
    fs::write(&seed, r#"{"name":"mira","profile":"test","beliefs":[]}"#).unwrap();
    let create = [
        "persona",
        "create",
        "first",
        "--seed",
        "seed.json",
        "--yes",
        "--json",
    ];
    let bind = ["persona", "use", "first", "--yes", "--json"];
    let off = ["persona", "off", "--yes", "--json"];
    let preview = cli(
        home,
        &[
            "persona",
            "create",
            "first",
            "--seed",
            "seed.json",
            "--dry-run",
            "--json",
        ],
    )
    .await;
    assert_eq!(preview["outcome"], "planned");
    assert!(!home.join(".memnive").exists());
    fs::write(
        &seed,
        r#"{"name":"memnive-user","profile":"test","beliefs":[]}"#,
    )
    .unwrap();
    let issue = &document(&invoke(home, home, &create).await, 2)["issues"][0];
    assert_eq!(issue["code"], "INVALID_ARGUMENT");
    assert!(issue["message"].as_str().unwrap().contains("reserved"));
    assert!(!home.join(".memnive/personas/first").exists());
    fs::write(&seed, r#"{"name":"mira","profile":"test","beliefs":[]}"#).unwrap();
    for _ in 0..2 {
        assert_eq!(cli(home, &create).await["personaId"], "first");
    }
    assert!(home.join(".memnive/personas/first/persona.db").is_file());
    let preview = cli(
        home,
        &[
            "persona",
            "create",
            "second",
            "--seed",
            "seed.json",
            "--dry-run",
            "--json",
        ],
    )
    .await;
    assert_eq!(preview["outcome"], "planned");
    assert!(!home.join(".memnive/personas/second").exists());
    fs::write(&seed, r#"{"name":"other","profile":"test","beliefs":[]}"#).unwrap();
    assert_eq!(
        document(&invoke(home, home, &create).await, 2)["issues"][0]["code"],
        "CONFLICT"
    );
    for id in ["missing", "../first"] {
        assert_status(
            &invoke(home, home, &["persona", "use", id, "--yes", "--json"]).await,
            2,
        );
    }
    assert_status(
        &invoke(
            home,
            home,
            &["persona", "use", "first", "--partner", "bob", "--yes"],
        )
        .await,
        64,
    );
    let file = home.join(".memnive/directories.v1.json");
    assert!(!file.exists());
    let config = home.join(".memnive/config.json");
    let read = || serde_json::from_slice::<Value>(&fs::read(&config).unwrap()).unwrap();
    let settings = home.join(".memnive/personas/first/scopes.v1.json");
    cli(home, &["persona", "use", "first", "--dry-run", "--json"]).await;
    assert!(!settings.exists());
    assert!(read().get("personaId").is_none());
    assert_eq!(cli(home, &bind).await["personaId"], "first");
    assert_eq!(read()["personaId"], "first");
    assert!(!file.exists());
    assert_eq!(
        cli(home, &["persona", "list", "--json"]).await["personas"],
        json!([{"personaId":"first","seedName":"mira","hasIcon":false,"embeddingEnabled":false,"workBoundary":false,"learningEnabled":false,"available":true}])
    );
    assert!(!settings.exists());
    let store = DirectoryStore::for_home(home).unwrap();
    let access = MemoryAccess {
        read_scopes: vec!["work".into(), "log".into()],
        write_scopes: vec!["work".into()],
        write_scope: Some("work".into()),
        capture_scope: Some("log".into()),
    };
    store
        .upsert(
            store.snapshot().unwrap().revision.as_deref(),
            home,
            true,
            &access,
        )
        .unwrap();
    let revision = store.inventory().unwrap().revision;
    store
        .upsert(revision.as_deref(), &child, false, &MemoryAccess::default())
        .unwrap();
    let before = fs::read(&file).unwrap();
    document(&invoke(home, &child, &off).await, 0);
    assert!(read().get("personaId").is_none());
    assert_eq!(persona_status(home, home).await["reason"], "unselected");
    document(&invoke(home, &child, &bind).await, 0);
    assert_eq!(read()["personaId"], "first");
    assert_eq!(
        persona_status(home, &child).await,
        json!({"selected":"first","effective":null,"directoryEnabled":false,"explicitIntegrations":[],"reason":"disabled","source":"home","personaDirectory":null})
    );
    assert_eq!(persona_status(home, home).await["effective"], "first");
    assert_eq!(fs::read(&file).unwrap(), before);
    assert_eq!(store.lookup(home).unwrap().unwrap().access, access);
    assert!(!home.join(".memnive/capture-since.v1.json").exists());
}

async fn create_mira(home: &Path) {
    fs::write(
        home.join("seed.json"),
        r#"{"name":"mira","profile":"test","beliefs":[]}"#,
    )
    .unwrap();
    cli(
        home,
        &[
            "persona",
            "create",
            "mira",
            "--seed",
            "seed.json",
            "--yes",
            "--json",
        ],
    )
    .await;
}

async fn persona_status(home: &Path, cwd: &Path) -> Value {
    document(
        &invoke(home, cwd, &["persona", "status", "--json"]).await,
        0,
    )["data"]
        .take()
}

#[cfg(unix)]
#[tokio::test]
async fn remote_serve_keeps_existing_personas_available_for_install() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    create_mira(home).await;
    let port = std::net::TcpListener::bind(("0.0.0.0", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let served = cli(
        home,
        &["remote", "serve", "--port", &port.to_string(), "--json"],
    )
    .await;
    assert_eq!(served["mode"], "server");
    let result = wizard(
        home,
        home,
        json!(["install"]),
        json!([
            ["Which Agents", {"keys":"\r"}],
            ["Use a persona", {"keys":"y"}],
            ["Choose a persona", {"keys":"\r"}]
        ]),
    )
    .await;
    let status = persona_status(home, home).await;
    let info = cli(home, &["persona", "inspect", "mira", "--json"]).await;
    stop_worker(home).await;
    assert_eq!(result["status"], 0, "{result}");
    assert_eq!(status["effective"], "mira");
    assert_eq!(info["seed"]["name"], "mira");
}

#[cfg(unix)]
#[tokio::test]
async fn install_persona_requires_an_explicit_terminal_choice() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    create_mira(home).await;
    let selected_id = || {
        let config: Value =
            serde_json::from_slice(&fs::read(home.join(".memnive/config.json")).unwrap()).unwrap();
        config["personaId"].clone()
    };
    for selected in [None, Some("mira")] {
        if selected.is_some() {
            let result = wizard(
                home,
                home,
                json!(["install"]),
                json!([
                    ["Which Agents", {"keys":"\r"}],
                    ["Use a persona", {"keys":"y"}],
                    ["Choose a persona", {"keys":"\r"}]
                ]),
            )
            .await;
            assert_eq!(result["status"], 0, "{result}");
            assert_eq!(selected_id(), "mira");
        }
        for flag in ["--yes", "--json", "--dry-run", "--refresh"] {
            let result = wizard(home, home, json!(["install", flag]), json!([])).await;
            assert_eq!(result["status"], 0, "{flag}: {result}");
            let output = result["output"].as_str().unwrap();
            for prompt in ["Use a persona", "Current persona:", "Choose a persona"] {
                assert!(!output.contains(prompt), "{flag}: {output}");
            }
            assert_eq!(selected_id(), json!(selected), "{flag}");
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn install_persona_off_clears_only_the_home_default() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let project = home.join("project");
    fs::create_dir(&project).unwrap();
    create_mira(home).await;
    cli(home, &["persona", "use", "mira", "--yes", "--json"]).await;
    cli(
        home,
        &[
            "persona",
            "use",
            "mira",
            "--directory",
            "project",
            "--yes",
            "--json",
        ],
    )
    .await;
    let result = wizard(
        home,
        home,
        json!(["install"]),
        json!([
            ["Which Agents", {"keys":"\r"}],
            ["Current persona:", {"keys":"y"}],
            ["Off (do not use persona)", {"keys":"\u{001b}[B\r"}]
        ]),
    )
    .await;
    assert_eq!(result["status"], 0, "{result}");
    assert_eq!(persona_status(home, home).await["reason"], "unselected");
    assert_eq!(persona_status(home, &project).await["effective"], "mira");
}

#[cfg(unix)]
#[tokio::test]
async fn install_persona_interrupts_at_the_question_or_the_list() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    create_mira(home).await;
    for answers in [
        json!([
            ["Which Agents", {"keys":"\r"}],
            ["Use a persona", {"keys":"\u{0003}"}]
        ]),
        json!([
            ["Which Agents", {"keys":"\r"}],
            ["Use a persona", {"keys":"y"}],
            ["Choose a persona", {"keys":"\u{0003}"}]
        ]),
    ] {
        let result = wizard(home, home, json!(["install"]), answers).await;
        assert_eq!(result["status"], 130, "{result}");
        assert!(
            result["output"]
                .as_str()
                .unwrap()
                .contains("Cancelled. Completed steps are retained.")
        );
        assert!(persona_status(home, home).await["selected"].is_null());
    }
}

#[cfg(unix)]
#[tokio::test]
async fn persona_creation_shows_review_before_confirmation() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let seed = r#"{"name":"mira","profile":"test","beliefs":[]}"#;
    fs::write(home.join("seed.json"), seed).unwrap();
    let result = wizard(
        home,
        home,
        json!(["persona", "create", "mira", "--seed", "seed.json"]),
        json!([["Create this persona", {"keys":"n"}]]),
    )
    .await;
    let output = result["output"].as_str().unwrap();
    let (review, _) = output
        .split_once("Create this persona")
        .expect("confirmation");
    for field in [
        "Persona Id: mira",
        "Background Input Count: 0",
        "Background Count: 0",
        &format!("Total Bytes: {}", seed.len()),
    ] {
        assert!(review.contains(field), "{output}");
    }
    assert!(!home.join(".memnive/personas/mira").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn persona_template_confirmation_keeps_reviewed_input_and_never_overwrites_a_racing_file() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let template = home.join("template");
    let replacement = home.join("replacement");
    fs::write(
        &template,
        json!({
            "formatVersion":1, "kind":"seed", "backgrounds":[],
            "seed":{"name":"Mira","profile":"reviewed profile","beliefs":[]}
        })
        .to_string(),
    )
    .unwrap();
    fs::write(&replacement, "invalid replacement").unwrap();
    let result = wizard(
        home,
        home,
        json!(["persona", "create", "mira", "--from-template", "template"]),
        json!([["Create this persona", {"keys":"y","replace":[replacement,template]}]]),
    )
    .await;
    assert_eq!(result["status"], 0, "{result}");
    assert_eq!(
        cli(home, &["persona", "inspect", "mira", "--json"]).await["seed"]["profile"],
        "reviewed profile"
    );

    let output = home.join("backup");
    let result = wizard(
        home,
        home,
        json!(["persona", "export", "mira", "--output", "backup"]),
        json!([["Export this template?", {"keys":"y","replace":[template,output]}]]),
    )
    .await;
    assert_ne!(result["status"], 0, "{result}");
    let text = result["output"].as_str().unwrap();
    assert!(
        text.contains("verbatim") && !text.contains("reviewed profile"),
        "{result}"
    );
    assert_eq!(fs::read_to_string(output).unwrap(), "invalid replacement");
}

#[tokio::test]
async fn persona_status_resolves_environment_without_a_home_default() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let status = async |value: &std::ffi::OsStr| {
        let mut command = isolated_command(home, home, &["persona", "status", "--json"]);
        command.env("MEMNIVE_PERSONA", value);
        command_output(command).await
    };
    assert_eq!(
        document(&status("mira".as_ref()).await, 0)["data"],
        json!({"selected":"mira","effective":"mira","reason":"active",
            "directoryEnabled":true,"explicitIntegrations":[],"source":"connection","personaDirectory":null})
    );
    let mut human = isolated_command(home, home, &["persona", "status"]);
    human.env("MEMNIVE_PERSONA", "mira");
    let text = String::from_utf8(command_output(human).await.stdout).unwrap();
    assert!(
        text.contains(if cfg!(windows) {
            "Remove-Item Env:MEMNIVE_PERSONA"
        } else {
            "unset MEMNIVE_PERSONA"
        }),
        "{text}"
    );
    assert_status(&status("invalid id".as_ref()).await, 64);
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        assert_status(&status(std::ffi::OsStr::from_bytes(&[0xff])).await, 64);
    }
}

fn codex_persona_record(home: &Path, id: &str, selection: &Value) -> Value {
    json!({
        "integrationId":id,"adapterId":"codex","adapterVersion":"1","adapterApiVersion":1,
        "host":"codex","hostVersion":"1","target":"user","createdAt":"2026-11-26T00:00:00Z",
        "components":["mcp"],"personaSelection":selection,
        "managed":{"mcp":{"locator":"user:.codex/config.toml","path":home.join(".codex/config.toml"),
            "fileExisted":false,"managedContentSha256":sha256_hex("mcp")}}
    })
}

#[cfg(unix)]
#[tokio::test]
async fn persona_status_distinguishes_disabled_selection_from_uninit_with_overrides() {
    use memnive::platform::directories::DirectoryStore;
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    host_setup::bootstrap(home).unwrap();
    let inventory = home.join(".memnive/integrations.v1.json");
    let record = |id, selection| codex_persona_record(home, id, &selection);
    let first = "01900000-0000-7000-8000-000000000001";
    let second = "01900000-0000-7000-8000-000000000002";
    write_inventory(
        &inventory,
        &json!({"schemaVersion":1,"records":[
            record(second, json!({"mode":"explicit","personaId":"yuki"})),
            record("01900000-0000-7000-8000-000000000003", json!({"mode":"disabled"})),
            record(first, json!({"mode":"explicit","personaId":"mira"}))
        ]})
        .to_string(),
    );
    let mut command = isolated_command(home, home, &["persona", "status", "--json"]);
    command.env("MEMNIVE_PERSONA", "");
    let mut expected = json!({
        "selected":null,"effective":null,"reason":"disabled","directoryEnabled":true,
        "explicitIntegrations":[
            {"integrationId":first,"adapterId":"codex","personaId":"mira"},
            {"integrationId":second,"adapterId":"codex","personaId":"yuki"}
        ],
        "source":"connection","personaDirectory":null
    });
    assert_eq!(
        document(&command_output(command).await, 0)["data"],
        expected
    );
    let human = invoke(home, home, &["persona", "status"]).await;
    assert_status(&human, 0);
    let text = String::from_utf8(human.stdout).unwrap();
    for field in [
        "Explicit Integrations",
        first,
        "codex",
        "mira",
        second,
        "yuki",
    ] {
        assert!(text.contains(field), "{text}");
    }
    DirectoryStore::for_home(home)
        .unwrap()
        .upsert(None, home, false, &Default::default())
        .unwrap();
    expected["directoryEnabled"] = json!(false);
    // Without the empty variable, the home default decides.
    expected["source"] = json!("home");
    assert_eq!(persona_status(home, home).await, expected);
    write_inventory(&inventory, "{");
    assert!(
        !invoke(home, home, &["persona", "status", "--json"])
            .await
            .status
            .success()
    );
}

#[tokio::test]
async fn persona_directory_off_warns_only_for_explicit_integrations_in_human_output() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    host_setup::bootstrap(home).unwrap();
    let inventory = home.join(".memnive/integrations.v1.json");
    let save = |records: Value| {
        write_inventory(
            &inventory,
            &json!({"schemaVersion":1,"records":records}).to_string(),
        );
    };
    let first = "01900000-0000-7000-8000-000000000001";
    let second = "01900000-0000-7000-8000-000000000002";
    let off = ["persona", "off", "--directory", "--yes"];
    save(json!([codex_persona_record(
        home,
        first,
        &json!({"mode":"disabled"})
    )]));
    let plain = invoke(home, home, &off).await;
    assert_status(&plain, 0);
    assert!(!String::from_utf8(plain.stdout).unwrap().contains("Warning"));

    let explicit = json!({"mode":"explicit","personaId":"mira"});
    let mut claude = codex_persona_record(home, second, &explicit);
    claude["adapterId"] = json!("claude-code");
    claude["host"] = json!("claude_code");
    claude["managed"]["mcp"] = json!({"locator":"claude-mcp:user:memnive",
        "path":home.join(".claude.json"),"managedContentSha256":sha256_hex("mcp")});
    save(json!([
        codex_persona_record(home, first, &explicit),
        claude
    ]));
    let warned = invoke(home, home, &off).await;
    assert_status(&warned, 0);
    let warning = String::from_utf8(warned.stdout).unwrap();
    assert!(
        warning.contains("Warning: Explicit integration personas override"),
        "{warning}"
    );
    let status = invoke(home, home, &["persona", "status"]).await;
    assert_status(&status, 0);
    let status = String::from_utf8(status.stdout).unwrap();
    for agent in ["codex", "claude-code"] {
        let command = format!("memnive install --agent {agent} --inherit-persona");
        assert!(warning.contains(&command), "{warning}");
        assert!(status.contains(&command), "{status}");
    }
    let json = invoke(home, home, &[&off[..], &["--json"]].concat()).await;
    let reply = document(&json, 0);
    assert_eq!(reply["issues"], json!([]));
    assert_eq!(reply["data"].get("personaId"), Some(&Value::Null));
    assert!(reply["data"].get("warning").is_none());
    assert!(reply["data"].get("clearIntegrationOverrides").is_none());
    assert_eq!(persona_status(home, home).await["reason"], "disabled");

    write_inventory(&inventory, "{");
    let unchecked = invoke(home, home, &off).await;
    assert_status(&unchecked, 0);
    assert!(
        String::from_utf8(unchecked.stdout)
            .unwrap()
            .contains("Could not check for integration overrides")
    );
}

#[tokio::test]
async fn persona_unset_requires_directory_and_matches_use_inherit() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let project = home.join("my project");
    let nested = project.join("nested");
    fs::create_dir_all(&nested).unwrap();
    create_mira(home).await;
    cli(home, &["persona", "use", "mira", "--yes", "--json"]).await;
    let human = invoke(home, home, &["persona", "status"]).await;
    assert!(
        String::from_utf8(human.stdout)
            .unwrap()
            .contains("memnive persona off")
    );
    let missing = invoke(home, home, &["persona", "unset", "--yes", "--json"]).await;
    assert!(!missing.status.success());

    for command in [&["unset"][..], &["use", "--inherit"]] {
        let pin = cli(
            home,
            &[
                "persona",
                "off",
                "--directory",
                "my project",
                "--yes",
                "--json",
            ],
        )
        .await;
        let human = invoke(home, &nested, &["persona", "status"]).await;
        let hint = format!(
            "memnive persona unset --directory '{}'",
            pin["directory"].as_str().unwrap()
        );
        assert!(String::from_utf8(human.stdout).unwrap().contains(&hint));
        let preview = cli(
            home,
            &[
                &["persona"],
                command,
                &["--directory", "my project", "--dry-run", "--json"],
            ]
            .concat(),
        )
        .await;
        assert_eq!(preview["inherit"], true);
        assert_eq!(preview["outcome"], "planned");
        assert_eq!(persona_status(home, &nested).await["reason"], "disabled");

        let output = invoke(
            home,
            &project,
            &[&["persona"], command, &["--directory", "--yes", "--json"]].concat(),
        )
        .await;
        let reply = document(&output, 0);
        assert_eq!(reply["command"], format!("persona {}", command[0]));
        assert_eq!(reply["data"]["directory"], pin["directory"]);
        assert_eq!(reply["data"]["inherit"], true);
        assert!(reply["data"].get("personaId").is_none());
        assert_eq!(persona_status(home, &nested).await["effective"], "mira");
    }
}

#[tokio::test]
async fn persona_directory_selections_pin_turn_off_and_inherit_below_the_home_default() {
    use memnive::platform::directories::{DirectoryStore, match_key};
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let project = home.join("project");
    let private = project.join("private");
    fs::create_dir_all(&private).unwrap();
    create_mira(home).await;
    let create = ["persona", "create", "yuki", "--seed", "seed.json"];
    cli(home, &[&create[..], &["--yes", "--json"]].concat()).await;
    cli(home, &["persona", "use", "mira", "--yes", "--json"]).await;
    let run = async |cwd: &Path, args: &[&str]| {
        document(
            &invoke(home, cwd, &[args, &["--yes", "--json"]].concat()).await,
            0,
        );
    };
    let status = |selected: Value, reason: &str, source: &str, directory: Value| {
        let effective = if reason == "active" {
            selected.clone()
        } else {
            Value::Null
        };
        json!({"selected":selected,"effective":effective,"reason":reason,"directoryEnabled":true,
            "explicitIntegrations":[],"source":source,"personaDirectory":directory})
    };
    let pinned = match_key(&project).unwrap();
    let off = match_key(&private).unwrap();
    let from_home = status(json!("mira"), "active", "home", Value::Null);
    let from_project = status(json!("yuki"), "active", "directory", json!(pinned));

    // The path defaults to the current directory. A relative one starts there.
    run(&project, &["persona", "use", "yuki", "--directory"]).await;
    for directory in [&project, &private] {
        assert_eq!(persona_status(home, directory).await, from_project);
    }
    assert_eq!(persona_status(home, home).await, from_home);
    run(home, &["persona", "off", "--directory", "project/private"]).await;
    assert_eq!(
        persona_status(home, &private).await,
        status(Value::Null, "disabled", "directory", json!(off))
    );
    assert_eq!(persona_status(home, &project).await, from_project);
    assert_eq!(persona_status(home, home).await, from_home);
    let mut explicit = isolated_command(home, &private, &["persona", "status", "--json"]);
    explicit.env("MEMNIVE_PERSONA", "mira");
    assert_eq!(
        document(&command_output(explicit).await, 0)["data"],
        status(json!("mira"), "active", "connection", Value::Null)
    );
    let selections =
        async || cli(home, &["persona", "list", "--json"]).await["personaDirectories"].take();
    assert_eq!(selections().await, json!({&pinned:"yuki", &off:null}));

    // Neither a missing persona nor a missing ID changes a selection.
    for args in [
        &["persona", "use", "ghost", "--directory"][..],
        &["persona", "use"],
        &["persona", "use", "--inherit"],
        &["persona", "use", "yuki", "--inherit", "--directory"],
    ] {
        let output = invoke(home, &project, &[args, &["--yes", "--json"]].concat()).await;
        assert!(!output.status.success(), "{args:?}");
    }
    assert_eq!(selections().await, json!({&pinned:"yuki", &off:null}));
    assert_eq!(persona_status(home, home).await, from_home);

    // A selection outlives its directory and can still be removed.
    fs::remove_dir(&private).unwrap();
    run(
        home,
        &[
            "persona",
            "use",
            "--inherit",
            "--directory",
            "project/private",
        ],
    )
    .await;
    assert_eq!(selections().await, json!({&pinned:"yuki"}));
    fs::create_dir(&private).unwrap();
    assert_eq!(persona_status(home, &private).await, from_project);

    DirectoryStore::for_home(home)
        .unwrap()
        .upsert(None, &project, false, &Default::default())
        .unwrap();
    let mut stopped = status(json!("yuki"), "disabled", "directory", json!(pinned));
    stopped["directoryEnabled"] = json!(false);
    assert_eq!(persona_status(home, &private).await, stopped);
}

#[tokio::test]
async fn remote_offline_preserves_directory_pins_until_leave() {
    use memnive::{WorkerSettings, platform::directories::match_key};
    for offline_first in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let paths = PlatformPaths::for_home(home).unwrap();
        create_mira(home).await;
        cli(home, &["persona", "use", "mira", "--yes", "--json"]).await;
        let server = home.join("server");
        let shared = home.join("shared");
        let off = home.join("off");
        for dir in [&server, &shared, &off] {
            fs::create_dir(dir).unwrap();
        }
        let file = paths.root.join("config.json");
        let read = || serde_json::from_slice::<Value>(&fs::read(&file).unwrap()).unwrap();
        let kept = json!({(match_key(&shared).unwrap()):"mira", (match_key(&off).unwrap()):null});
        let terminal = serde_json::from_value(json!({"schemaVersion":1,"upstream":{
            "registrationId":uuid::Uuid::now_v7(),"token":"a".repeat(64),"host":"127.0.0.1","port":1
        }}))
        .unwrap();
        let mut config = read();
        let revision = config["revision"].as_i64().unwrap();
        config["personaDirectories"] = kept.clone();
        config["personaDirectories"][match_key(&server).unwrap()] = json!("yuki");
        fs::write(&file, serde_json::to_vec(&config).unwrap()).unwrap();
        WorkerSettings::replace(&paths, Some(&terminal)).unwrap();
        if offline_first {
            cli(
                home,
                &["remote", "offline", "--no-download", "--yes", "--json"],
            )
            .await;
            assert_eq!(read(), config);
            let disabled = persona_status(home, &server).await;
            assert_eq!(disabled["source"], "directory");
            assert_eq!(disabled["selected"], "yuki");
            assert_eq!(disabled["reason"], "disabled");
            assert_eq!(disabled["effective"], Value::Null);
            assert_eq!(persona_status(home, &shared).await["effective"], "mira");
            assert_eq!(persona_status(home, &off).await["reason"], "disabled");
        }
        cli(home, &["remote", "leave", "--yes", "--json"]).await;
        cli(home, &["worker", "stop", "--yes", "--json"]).await;
        let after = read();
        assert_eq!(after["personaDirectories"], kept);
        assert_eq!(after["revision"], revision + 1);
        let inherited = persona_status(home, &server).await;
        assert_eq!(inherited["source"], "home");
        assert_eq!(inherited["effective"], "mira");
        assert_eq!(persona_status(home, &shared).await["source"], "directory");
        assert_eq!(persona_status(home, &off).await["reason"], "disabled");
    }
}

#[tokio::test]
async fn persona_directory_off_and_inherit_work_while_the_server_is_unreachable() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    create_mira(home).await;
    cli(
        home,
        &["persona", "use", "mira", "--directory", "--yes", "--json"],
    )
    .await;
    let paths = PlatformPaths::for_home(home).unwrap();
    let terminal = serde_json::from_value(json!({"schemaVersion":1,"upstream":{
        "registrationId":uuid::Uuid::now_v7(),"token":"a".repeat(64),"host":"localhost","port":1
    }}))
    .unwrap();
    memnive::WorkerSettings::replace(&paths, Some(&terminal)).unwrap();
    let status = persona_status(home, home).await;
    assert_eq!(status["source"], "directory");
    assert_eq!(
        status["personaDirectory"],
        memnive::platform::directories::match_key(home).unwrap()
    );
    assert_eq!(status["serverConversation"], "active");
    for args in [
        &["persona", "ls", "--json"][..],
        &["persona", "use", "mira", "--directory", "--yes", "--json"],
    ] {
        let output = invoke(home, home, args).await;
        assert!(!output.status.success(), "{output:?}");
        let body: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(
            body["issues"][0]["category"], "STORAGE_UNAVAILABLE",
            "{body}"
        );
    }
    cli(home, &["persona", "off", "--directory", "--yes", "--json"]).await;
    assert_eq!(
        persona_status(home, home).await["serverConversation"],
        "disabled"
    );
    cli(
        home,
        &[
            "persona",
            "use",
            "--inherit",
            "--directory",
            "--yes",
            "--json",
        ],
    )
    .await;
    assert_eq!(persona_status(home, home).await["source"], "home");
    cli(home, &["persona", "off", "--directory", "--yes", "--json"]).await;
    cli(
        home,
        &["persona", "unset", "--directory", "--yes", "--json"],
    )
    .await;
    assert_eq!(persona_status(home, home).await["source"], "home");
}

#[tokio::test]
async fn persona_status_uses_only_settings_and_off_survives_a_broken_database() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let outside = tempfile::tempdir().unwrap();
    assert_eq!(
        persona_status(home, home).await,
        json!({"selected":null,"effective":null,"directoryEnabled":true,"explicitIntegrations":[],"reason":"unselected","source":"home","personaDirectory":null})
    );
    assert!(!home.join(".memnive").exists());
    create_mira(home).await;
    cli(home, &["persona", "use", "mira", "--yes", "--json"]).await;
    let db = home.join(".memnive/personas/mira/persona.db");
    fs::write(&db, b"broken").unwrap();
    assert_eq!(
        persona_status(home, outside.path()).await,
        json!({"selected":"mira","effective":"mira","directoryEnabled":true,"explicitIntegrations":[],"reason":"active","source":"home","personaDirectory":null})
    );
    let paths = PlatformPaths::for_home(home).unwrap();
    let server = memnive::WorkerSettings::serve(12345).unwrap();
    memnive::WorkerSettings::replace(&paths, Some(&server)).unwrap();
    assert_eq!(
        persona_status(home, home).await,
        json!({"selected":"mira","effective":"mira","directoryEnabled":true,"explicitIntegrations":[],"reason":"active","source":"home","personaDirectory":null})
    );
    let terminal = serde_json::from_value(json!({"schemaVersion":1,"upstream":{
        "registrationId":uuid::Uuid::now_v7(),"token":"a".repeat(64),"host":"localhost","port":1
    }}))
    .unwrap();
    memnive::WorkerSettings::replace(&paths, Some(&terminal)).unwrap();
    assert_eq!(
        persona_status(home, home).await,
        json!({"selected":"mira","effective":null,"directoryEnabled":true,"explicitIntegrations":[],"reason":"remote","serverConversation":null,"source":"home","personaDirectory":null})
    );
    for args in [
        &["inspect", "mira"][..],
        &["use", "mira"],
        &["off"],
        &["embedding", "status", "mira"],
        &["learning", "status", "mira"],
        &["recover", "--dry-run"],
    ] {
        let output = invoke(home, home, &[&["persona"], args, &["--json"]].concat()).await;
        assert_eq!(
            document(&output, 2)["issues"][0]["code"],
            "SCOPE_DENIED",
            "{args:?}"
        );
    }
    memnive::WorkerSettings::replace(&paths, None).unwrap();
    assert_eq!(fs::read(db).unwrap(), b"broken");
    assert_eq!(
        cli(home, &["persona", "list", "--json"]).await["personas"],
        json!([{"personaId":"mira","seedName":null,"hasIcon":false,"embeddingEnabled":false,"workBoundary":false,"learningEnabled":false,"available":false}])
    );
    cli(home, &["persona", "off", "--yes", "--json"]).await;
    assert_eq!(persona_status(home, home).await["reason"], "unselected");
    for file in ["config.json", "directories.v1.json", "worker.v1.json"] {
        let path = paths.root.join(file);
        let before = fs::read(&path).ok();
        fs::write(&path, b"{").unwrap();
        assert!(
            !invoke(home, home, &["persona", "status", "--json"])
                .await
                .status
                .success()
        );
        if let Some(bytes) = before {
            fs::write(&path, bytes).unwrap();
        } else {
            fs::remove_file(path).unwrap();
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn persona_follows_nearest_init_for_shared_and_codex_only_setups() {
    use memnive::platform::directories::DirectoryStore;
    for agent in ["claude-code", "codex"] {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let child = home.join("child");
        let nested = child.join("nested");
        fs::create_dir_all(&nested).unwrap();
        if agent == "codex" {
            codex(home);
        } else {
            claude(home);
        }
        cli(home, &["install", "--agent", agent, "--yes", "--json"]).await;
        create_mira(home).await;
        let use_mira = ["persona", "use", "mira", "--yes", "--json"];
        cli(home, &use_mira).await;
        let init = ["init", "--scope-name", "global", "--yes", "--json"];
        document(&invoke(home, &child, &init).await, 0);
        assert_eq!(persona_status(home, &child).await["effective"], "mira");
        document(
            &invoke(home, &child, &["uninit", "--yes", "--json"]).await,
            0,
        );
        assert_eq!(
            persona_status(home, &nested).await,
            json!({"selected":"mira","effective":null,"directoryEnabled":false,"explicitIntegrations":[],"reason":"disabled","source":"home","personaDirectory":null})
        );
        document(&invoke(home, &nested, &init).await, 0);
        assert_eq!(persona_status(home, &nested).await["reason"], "active");
        assert_eq!(persona_status(home, &child).await["reason"], "disabled");
        document(&invoke(home, &child, &init).await, 0);
        assert_eq!(persona_status(home, &child).await["reason"], "active");
        let store = DirectoryStore::for_home(home).unwrap();
        if agent == "codex" {
            assert!(store.lookup(&child).unwrap().is_none());
        } else {
            assert_eq!(
                store
                    .lookup(&child)
                    .unwrap()
                    .unwrap()
                    .access
                    .write_scope
                    .as_deref(),
                Some("global")
            );
        }
        cli(home, &["worker", "stop", "--yes", "--json"]).await;
    }
}

#[tokio::test]
async fn persona_learning_is_home_wide_and_requires_review() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let other = home.join("unbound");
    fs::create_dir(&other).unwrap();
    fs::write(
        home.join("seed.json"),
        r#"{"name":"mira","profile":"test","beliefs":[]}"#,
    )
    .unwrap();
    cli(
        home,
        &[
            "persona",
            "create",
            "mira",
            "--seed",
            "seed.json",
            "--yes",
            "--json",
        ],
    )
    .await;
    let run = async |action: &str, flags: &[&str]| {
        let mut args = vec!["persona", "learning", action, "mira", "--json"];
        args.extend_from_slice(flags);
        invoke(home, &other, &args).await
    };
    let preview = document(&run("on", &["--dry-run"]).await, 0);
    assert_eq!(preview["data"]["outcome"], "planned");
    assert_eq!(preview["data"]["enabled"], false);
    assert_status(&run("on", &[]).await, 64);
    assert_eq!(
        document(&run("on", &["--yes"]).await, 0)["data"]["enabled"],
        true
    );
    let settings: Value =
        serde_json::from_slice(&fs::read(home.join(".memnive/config.json")).unwrap()).unwrap();
    assert_eq!(settings["personaLearning"], json!({"mira":true}));
    let status = cli(home, &["persona", "learning", "status", "mira", "--json"]).await;
    assert_eq!(status["reason"], "PROVIDER_MISSING");
    assert_eq!(status["pendingTraces"], 0);
    assert_eq!(
        document(&run("retry", &["--yes"]).await, 0)["data"]["enabled"],
        true
    );
    fs::remove_dir_all(home.join(".memnive/personas/mira")).unwrap();
    assert_eq!(
        document(&run("off", &["--yes"]).await, 0)["data"]["enabled"],
        false
    );
    #[cfg(unix)]
    stop_worker(home).await;
    #[cfg(windows)]
    cli(home, &["worker", "stop", "--yes", "--json"]).await;
}

#[tokio::test]
async fn persona_recovery_requires_confirmation_to_quarantine_a_remote_save() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    create_mira(home).await;
    let pending = home.join(".memnive/capture/remote-save-pending.v1.json");
    write_private_fixture(&pending, b"broken");
    let plan = cli(home, &["persona", "recover", "--dry-run", "--json"]).await;
    assert_eq!(
        plan["remoteSavePending"],
        json!({"present":true,"damaged":true,"digest":sha256_hex(b"broken")})
    );
    #[cfg(unix)]
    {
        let review = wizard(
            home,
            home,
            json!(["persona", "recover", "--discard-remote-save"]),
            json!([["Quarantine 1 damaged pending remote save", {"keys":"n"}]]),
        )
        .await;
        assert_eq!(review["status"], 130, "{review}");
    }
    assert!(pending.is_file());
    let result = cli(
        home,
        &[
            "persona",
            "recover",
            "--discard-remote-save",
            "--yes",
            "--json",
        ],
    )
    .await;
    assert_eq!(
        result["remoteSavePending"],
        json!({"present":false,"damaged":false,"digest":null})
    );
    assert_eq!(result["outcome"], "applied");
    for flag in ["--discard-remote-save", "--discard-undeliverable"] {
        let unchanged = cli(home, &["persona", "recover", flag, "--yes", "--json"]).await;
        assert_eq!(unchanged["outcome"], "unchanged");
    }
    assert_eq!(
        fs::read(pending.with_extension("invalid")).unwrap(),
        b"broken"
    );
}

#[tokio::test]
async fn persona_creation_reports_pending_turns_before_starting_a_worker() {
    use memnive::{
        capture::{Store, persona::Action},
        hook::{Host, capture_event},
        platform::directories::DirectoryStore,
    };
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    host_setup::bootstrap(home).unwrap();
    DirectoryStore::for_home(home)
        .unwrap()
        .upsert(None, home, true, &Default::default())
        .unwrap();
    let config = home.join(".memnive/config.json");
    fs::write(
        &config,
        json!({"schemaVersion":1,"revision":1,"personaId":"sky"}).to_string(),
    )
    .unwrap();
    let input = json!({"cwd":home,"session_id":"session","turn_id":"turn",
        "hook_event_name":"UserPromptSubmit","prompt":"private question"});
    let event = capture_event(Host::ClaudeCode, &input).unwrap().unwrap();
    let store = Store::for_home(home).unwrap();
    assert!(matches!(
        store.stage_persona(&event).unwrap(),
        Action::Context(_)
    ));
    let lock = home.join(".memnive/capture/queue.lock");
    fs::remove_file(&lock).unwrap();
    fs::remove_file(&config).unwrap();
    fs::write(
        home.join("seed.json"),
        r#"{"name":"new","profile":"New persona","beliefs":[]}"#,
    )
    .unwrap();
    for flag in ["--dry-run", "--yes"] {
        let output = invoke(
            home,
            home,
            &[
                "persona",
                "create",
                "sky",
                "--seed",
                "seed.json",
                flag,
                "--json",
            ],
        )
        .await;
        let issue = &document(&output, 2)["issues"][0];
        assert_eq!(issue["code"], "CONFLICT");
        assert_eq!(
            issue["message"],
            "Conversations are still pending for sky. Use a different ID or review cleanup with memnive persona delete sky --dry-run."
        );
        assert!(!lock.exists());
        assert!(!config.exists());
        assert!(!home.join(".memnive/personas").exists());
    }
    let args = [
        "persona",
        "recover",
        "--discard-undeliverable",
        "--persona",
        "sky",
        "--json",
    ];
    let plan = cli(home, &[args.as_slice(), &["--dry-run"]].concat()).await;
    assert_eq!(plan["totalUndeliverableTurns"], 1);
    document(&invoke(home, home, &args).await, 64);
    let result = cli(home, &[args.as_slice(), &["--yes"]].concat()).await;
    assert_eq!(result["totalUndeliverableTurns"], 0);
    cli(
        home,
        &[
            "persona",
            "create",
            "sky",
            "--seed",
            "seed.json",
            "--yes",
            "--json",
        ],
    )
    .await;
    assert_eq!(
        cli(home, &["persona", "ls", "--json"]).await["personas"][0]["personaId"],
        "sky"
    );
}

#[tokio::test]
async fn persona_backgrounds_preview_errors_and_inspection() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let seed = r#"{"name":"mira","profile":"Evening star","beliefs":[]}"#;
    fs::write(home.join("seed.json"), seed).unwrap();
    let source = home.join("backgrounds.json");
    let run = async |flag: &str| {
        invoke(
            home,
            home,
            &[
                "persona",
                "create",
                "sky",
                "--seed",
                "seed.json",
                "--backgrounds",
                "backgrounds.json",
                flag,
                "--json",
            ],
        )
        .await
    };
    for bad in [
        json!({"text":"secret document","partner_id":"someone"}),
        json!({"text":"secret document","occurred_at":null}),
        json!({"text":"secret document","secret document":false}),
        json!("secret document"),
    ] {
        fs::write(&source, json!([{"text":"a"},{"text":"a"},bad]).to_string()).unwrap();
        for flag in ["--dry-run", "--yes"] {
            let output = run(flag).await;
            let error = document(&output, 2);
            assert!(error.to_string().contains("background[2]"));
            assert!(!error.to_string().contains("secret document"));
            assert!(!String::from_utf8_lossy(&output.stderr).contains("secret document"));
        }
    }
    // The preview must fit the applied request, whose "false" is one byte longer.
    let id = uuid::Uuid::nil();
    let docs = json!([{"text":"secret document"}]).to_string();
    let envelope = json!({"jsonrpc":"2.0","id":id,"requestId":id,"method":"admin.persona.create",
        "params":{"personaId":"sky","seedJson":seed,"backgroundsJson":docs,"dryRun":false}});
    let padding = memnive_protocol::frame::MAX_JSON_PAYLOAD_BYTES - envelope.to_string().len();
    let exact = format!("{docs}{}", " ".repeat(padding));
    fs::write(&source, &exact).unwrap();
    assert_status(&run("--dry-run").await, 0);
    fs::write(&source, format!("{exact} ")).unwrap();
    for flag in ["--dry-run", "--yes"] {
        let error = document(&run(flag).await, 64);
        assert!(error.to_string().contains("8 MiB"));
        assert!(!error.to_string().contains("secret document"));
    }
    let docs = json!([{"text":"Orion 星図"},{"text":"Orion 星図"}]).to_string();
    fs::write(&source, &docs).unwrap();
    let preview = document(&run("--dry-run").await, 0);
    assert_eq!(preview["data"]["backgroundInputCount"], 2);
    assert_eq!(preview["data"]["backgroundCount"], 1);
    assert_eq!(preview["data"]["totalBytes"], seed.len() + docs.len());
    assert!(!home.join(".memnive").exists());
    for _ in 0..2 {
        assert_eq!(
            document(&run("--yes").await, 0)["data"]["backgroundCount"],
            1
        );
    }
    let counts = || {
        let memory = rusqlite::Connection::open(home.join(".memnive/data/memory.sqlite3")).unwrap();
        memory.query_row("SELECT (SELECT count(*) FROM scope), (SELECT count(*) FROM memory_input), (SELECT count(*) FROM environment_info)",[], |r| Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?,r.get::<_,i64>(2)?))).unwrap()
    };
    let initial = counts();
    let db = home.join(".memnive/personas/sky/persona.db");
    let before = fs::read(&db).unwrap();
    let info = cli(home, &["persona", "inspect", "sky", "--json"]).await;
    assert!(info.get("text").is_none());
    assert_eq!(info["seed"]["profile"], "Evening star");
    assert_eq!(info["pendingEmbeddings"], 1);
    assert_eq!(info["failedEmbeddings"], 0);
    assert_eq!(info["backgroundCount"], 1);
    assert!(info.get("matches").is_none());
    let report = cli(
        home,
        &["persona", "inspect", "sky", "--query", "Orion", "--json"],
    )
    .await;
    assert_eq!(report["matches"][0]["included"], true);
    assert!(report.get("text").is_none());
    assert_eq!(report["matches"][0]["excerpt"], "Orion 星図");
    assert_eq!(report["backgroundSemantic"], "notRequested");
    let status = cli(home, &["persona", "embedding", "status", "sky", "--json"]).await;
    assert_eq!(status["enabled"], false);
    assert_eq!(status["pendingEmbeddings"], 1);
    let plan = cli(
        home,
        &["persona", "embedding", "on", "sky", "--dry-run", "--json"],
    )
    .await;
    let prompt = plan["confirmation"].as_str().unwrap();
    for part in [
        "text",
        "1 background entry",
        "every message",
        "none selected",
    ] {
        assert!(prompt.contains(part), "{prompt}");
    }
    assert_eq!(
        cli(home, &["persona", "embedding", "status", "sky", "--json"]).await,
        status
    );
    assert!(fs::read(db).unwrap() == before);
    assert_eq!(counts(), initial);
    fs::write(&source, r#"[{"text":"secret document"}]"#).unwrap();
    for flag in ["--dry-run", "--yes"] {
        let error = document(&run(flag).await, 2);
        assert_eq!(error["issues"][0]["code"], "CONFLICT");
        assert!(!error.to_string().contains("secret document"));
    }

    let config = home.join(".memnive/config.json");
    let mut settings: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
    fs::remove_dir_all(home.join(".memnive/personas/sky")).unwrap();
    let check_conflict = async |command: &str| {
        for flag in ["--dry-run", "--yes"] {
            let error = document(&run(flag).await, 2);
            assert!(error.to_string().contains(command), "{error}");
            assert!(!home.join(".memnive/personas/sky").exists());
        }
    };
    let mut learning = settings.clone();
    learning["personaLearning"] = json!({"sky":true});
    fs::write(&config, learning.to_string()).unwrap();
    check_conflict("memnive persona learning off sky").await;

    let mut boundary = settings.clone();
    boundary["personaWorkBoundary"] = json!({"sky":false});
    fs::write(&config, boundary.to_string()).unwrap();
    check_conflict("memnive persona work-boundary off sky").await;
    cli(
        home,
        &["persona", "work-boundary", "off", "sky", "--yes", "--json"],
    )
    .await;
    assert!(
        serde_json::from_slice::<Value>(&fs::read(&config).unwrap())
            .unwrap()
            .get("personaWorkBoundary")
            .is_none()
    );

    settings["personaEmbedding"] = json!({"sky":true});
    settings["personaId"] = json!("sky");
    fs::write(&config, settings.to_string()).unwrap();
    check_conflict("memnive persona embedding off sky").await;
    cli(
        home,
        &["persona", "embedding", "off", "sky", "--yes", "--json"],
    )
    .await;
    check_conflict("memnive persona off").await;
    cli(home, &["persona", "off", "--yes", "--json"]).await;
    assert_eq!(
        document(&run("--yes").await, 0)["data"]["backgroundCount"],
        1
    );
}

#[tokio::test]
async fn persona_work_boundary_is_opt_in_and_shared_by_inspection_and_context() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    fs::write(
        home.join("seed.json"),
        r#"{"name":"sky","profile":"Star","beliefs":[]}"#,
    )
    .unwrap();
    cli(
        home,
        &[
            "persona",
            "create",
            "sky",
            "--seed",
            "seed.json",
            "--yes",
            "--json",
        ],
    )
    .await;
    let status = async || {
        cli(
            home,
            &["persona", "work-boundary", "status", "sky", "--json"],
        )
        .await
    };
    let toggle = async |action: &str, flag: &str| {
        cli(
            home,
            &["persona", "work-boundary", action, "sky", flag, "--json"],
        )
        .await
    };
    let context = async || cli(home, &["persona", "context", "sky", "--json"]).await;
    let before = context().await;
    let initial = status().await;
    assert_eq!(initial["enabled"], false);
    assert_eq!(toggle("on", "--dry-run").await["outcome"], "planned");
    assert_eq!(status().await, initial);
    assert_eq!(toggle("on", "--yes").await["enabled"], true);
    assert_eq!(status().await["enabled"], true);
    let list = cli(home, &["persona", "list", "--json"]).await;
    assert_eq!(list["personas"][0]["workBoundary"], true);
    let report = cli(
        home,
        &["persona", "inspect", "sky", "--follow-up", "--json"],
    )
    .await;
    assert_eq!(report["workBoundary"], true);
    assert_eq!(report["context"]["full"], false);
    assert!(
        context().await["text"]
            .as_str()
            .unwrap()
            .contains("\nIn technical work")
    );
    assert_eq!(toggle("off", "--dry-run").await["enabled"], true);
    assert_eq!(toggle("off", "--yes").await["enabled"], false);
    assert_eq!(context().await, before);
}

#[tokio::test]
async fn persona_context_prints_only_the_hook_persona_text() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    fs::write(
        home.join("seed.json"),
        r#"{"name":"mira","profile":"Evening star","beliefs":[]}"#,
    )
    .unwrap();
    cli(
        home,
        &[
            "persona",
            "create",
            "sky",
            "--seed",
            "seed.json",
            "--yes",
            "--json",
        ],
    )
    .await;
    let missing = invoke(home, home, &["persona", "context", "--json"]).await;
    assert_status(&missing, 78);
    cli(home, &["persona", "use", "sky", "--yes", "--json"]).await;

    let plain = invoke(home, home, &["persona", "context"]).await;
    assert_status(&plain, 0);
    let text = String::from_utf8(plain.stdout).unwrap();
    assert!(text.starts_with("Respond as mira.\n\nEvening star"));
    assert!(!text.contains("## Quoted records"));

    let json = cli(home, &["persona", "context", "--json"]).await;
    assert_eq!(json["personaId"], "sky");
    assert_eq!(format!("{}\n", json["text"].as_str().unwrap()), text);
    let explicit = cli(home, &["persona", "context", "sky", "--json"]).await;
    assert_eq!(explicit, json);

    let inspect = cli(home, &["persona", "inspect", "sky", "--json"]).await;
    assert!(inspect.get("text").is_none());
    assert!(inspect.get("personaText").is_none());
}

#[cfg(unix)]
#[tokio::test]
async fn persona_agent_install_preview_and_invalid_ids_do_not_write() {
    let fixture = tempfile::tempdir().unwrap();
    let home = fixture.path();
    codex(home);
    let args = [
        "install",
        "--agent",
        "codex",
        "--components",
        "mcp,hook",
        "--dry-run",
        "--json",
    ];
    for flags in [
        &[][..],
        &["--persona", "mira"],
        &["--no-persona"],
        &["--inherit-persona"],
    ] {
        let mut command = isolated_command(home, home, &[args.as_slice(), flags].concat());
        command.env("MEMNIVE_PERSONA", "invalid id");
        let preview = document(&command_output(command).await, 0);
        assert_eq!(preview["changes"][1]["action"], "create", "{preview}");
    }
    for flags in [
        &["--persona", "invalid;command"][..],
        &["--persona", "mira", "--no-persona"],
        &["--persona", "mira", "--inherit-persona"],
        &["--no-persona", "--inherit-persona"],
    ] {
        let result = invoke(home, home, &[args.as_slice(), flags].concat()).await;
        assert!(!result.status.success());
    }
    assert!(!home.join(".codex").exists());
    assert!(!home.join(".memnive").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn persona_agent_install_refresh_trust_and_uninstall() {
    let fixture = tempfile::tempdir().unwrap();
    let home = fixture.path();
    codex(home);
    let config = home.join(".codex/config.toml");
    let args = [
        "install",
        "--agent",
        "codex",
        "--components",
        "mcp,hook",
        "--yes",
        "--json",
    ];
    for (flags, suffix, env) in [
        (&[][..], "", None),
        (&["--persona", "mira"][..], " --persona mira", Some("mira")),
        (&[][..], " --persona mira", Some("mira")),
        (&["--no-persona"][..], " --no-persona", Some("")),
        (&["--inherit-persona"][..], "", None),
    ] {
        let mut command = isolated_command(home, home, &[args.as_slice(), flags].concat());
        command.env("MEMNIVE_PERSONA", "ambient");
        document(&command_output(command).await, 0);
        let text = fs::read_to_string(&config).unwrap();
        let records = host_setup::integrations(home).unwrap();
        let id = records[0]["integrationId"].as_str().unwrap();
        let expected = if env == Some("mira") {
            json!([{"integrationId":id,"adapterId":"codex","personaId":"mira"}])
        } else {
            json!([])
        };
        assert_eq!(
            persona_status(home, home).await["explicitIntegrations"],
            expected
        );
        if let Some(env) = env {
            assert!(
                text.contains(&format!("MEMNIVE_PERSONA = \"{env}\"")),
                "{text}"
            );
        } else {
            assert!(!text.contains("MEMNIVE_PERSONA"), "{text}");
        }
        assert_eq!(
            text.matches(&format!("--connection {id}{suffix}\""))
                .count(),
            4
        );
        assert_eq!(text.matches("[hooks.state.").count(), 4);
    }
    cli(home, &["uninstall", "--yes", "--json"]).await;
    assert!(host_setup::integrations(home).unwrap().is_empty());
    assert!(!config.exists());
}

#[tokio::test]
async fn persona_recovery_archives_only_the_confirmed_incomplete_persona() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    create_mira(home).await;
    let dir = home.join(".memnive/personas/mira");
    let path = dir.join("creation.v1.json");
    let mut receipt: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    receipt["complete"] = json!(false);
    fs::write(&path, receipt.to_string()).unwrap();
    let args = [
        "persona",
        "recover",
        "--discard-incomplete",
        "--persona",
        "mira",
        "--json",
    ];
    let plan = cli(home, &[args.as_slice(), &["--dry-run"]].concat()).await;
    assert_eq!(plan["incompletePersonas"], json!([{"personaId":"mira"}]));
    document(&invoke(home, home, &args).await, 64);
    assert!(path.exists());
    #[cfg(unix)]
    {
        let review = wizard(
            home,
            home,
            json!([
                "persona",
                "recover",
                "--discard-incomplete",
                "--persona",
                "mira"
            ]),
            json!([["Archive 1 incomplete persona (mira)", {"keys":"n"}]]),
        )
        .await;
        assert_eq!(review["status"], 130, "{review}");
        assert!(path.exists());
    }
    let result = cli(home, &[args.as_slice(), &["--yes"]].concat()).await;
    assert_eq!(result["outcome"], "applied");
    let archived = Path::new(result["archivePath"].as_str().unwrap());
    assert!(archived.join("personas/mira/persona.db").is_file());
    assert!(!dir.exists());
}

#[tokio::test]
async fn data_home_is_remembered_even_with_a_long_user_home_and_purged_last() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("h".repeat(110));
    fs::create_dir(&home).unwrap();
    let data = tempfile::tempdir().unwrap();
    let root = data.path().join(".memnive");
    let local = home.join(".memnive");
    let location = local.join("location.v1.json");
    let run = async |args: &[&str]| command_output(default_home_command(&home, &home, args)).await;
    let target = data.path().to_str().unwrap();
    for args in [
        &["install", "--data-home", "relative"][..],
        &["install", "--data-home", target, "--data-home", target],
        &["status", "--data-home", target],
    ] {
        assert_status(&run(args).await, 64);
    }
    let preview = run(&["install", "--data-home", target, "--dry-run", "--json"]).await;
    assert_eq!(document(&preview, 0)["dataDirectory"], json!(root));
    assert!(!local.exists() && !root.exists());
    fs::create_dir(&local).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&local, fs::Permissions::from_mode(0o700)).unwrap();
    }
    #[cfg(windows)]
    test_private::protect(&local);
    write_private_fixture(&local.join("update-check.v1.json"), b"{}");
    write_private_fixture(&local.join("update-check.v1.lock"), b"");
    let args = ["install", "--data-home", target, "--json"];
    assert_eq!(
        document(&run(&args).await, 0)["data"]["dataDirectory"],
        json!(root)
    );
    let db = root.join("data/memory.sqlite3");
    assert!(location.is_file() && db.is_file());
    assert_eq!(
        document(&run(&args).await, 0)["data"]["status"],
        "unchanged"
    );
    let status = run(&["status", "--json"]).await;
    assert_eq!(
        document(&status, 0)["data"]["runtime"]["preservedData"],
        json!(root)
    );
    assert!(
        String::from_utf8_lossy(&run(&["status"]).await.stdout).contains(root.to_str().unwrap())
    );
    assert!(!local.join("keys").exists());
    let sibling = data.path().join("other");
    fs::write(&sibling, b"keep").unwrap();
    let plan = run(&["uninstall", "--purge", "--dry-run"]).await;
    assert!(uninstall_plan(&plan).contains(root.to_str().unwrap()));
    assert_uninstalled(&run(&["uninstall", "--yes"]).await);
    assert!(location.is_file() && db.is_file());
    #[cfg(unix)]
    {
        let long = root.join("run").join("x".repeat(255));
        fs::write(&long, "prevent staging").unwrap();
        assert!(
            !run(&["uninstall", "--purge", "--yes"])
                .await
                .status
                .success()
        );
        assert!(location.is_file() && db.is_file());
        fs::remove_file(long).unwrap();
    }
    // A cache that cannot be removed must not leave the record behind.
    let cache = local.join("update-check.v1.lock");
    let _ = fs::remove_file(&cache);
    fs::create_dir(&cache).unwrap();
    assert_uninstalled(&run(&["uninstall", "--purge", "--yes"]).await);
    assert!(!root.exists() && !location.exists());
    fs::remove_dir(&cache).unwrap();
    assert_eq!(fs::read_dir(&local).unwrap().count(), 0);
    assert_eq!(fs::read(sibling).unwrap(), b"keep");
}

#[tokio::test]
async fn data_home_never_reinitializes_or_switches_existing_storage() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let data = tempfile::tempdir().unwrap();
    let target = data.path().to_str().unwrap();
    let root = data.path().join(".memnive");
    let local = home.join(".memnive");
    let location = local.join("location.v1.json");
    let install_args = ["install", "--data-home", target, "--json"];
    host_setup::bootstrap(home).unwrap();
    let config = fs::read(local.join("config.json")).unwrap();
    let refused = document(&invoke(home, home, &install_args).await, 78);
    assert!(refused.to_string().contains("move"));
    assert!(!root.exists() && !location.exists());
    fs::rename(&local, &root).unwrap();
    // Integrations left behind by a partial move still belong to the old location.
    host_setup::bootstrap(home).unwrap();
    fs::remove_file(local.join("config.json")).unwrap();
    fs::remove_dir_all(local.join("keys")).unwrap();
    write_private_fixture(&local.join("integrations.v1.json"), b"{}");
    document(&invoke(home, home, &install_args).await, 78);
    assert!(!location.exists());
    fs::remove_dir_all(&local).unwrap();
    cli(home, &install_args).await;
    assert_eq!(fs::read(root.join("config.json")).unwrap(), config);
    let saved = fs::read(&location).unwrap();
    let other = tempfile::tempdir().unwrap();
    let switch = [
        "install",
        "--data-home",
        other.path().to_str().unwrap(),
        "--json",
    ];
    document(&invoke(home, home, &switch).await, 78);
    assert!(!other.path().join(".memnive").exists());
    assert_eq!(fs::read(&location).unwrap(), saved);
    for bytes in [b"{".as_slice(), br#"{"dataHome":"relative"}"#] {
        write_private_fixture(&location, bytes);
        let error = document(&invoke(home, home, &["status", "--json"]).await, 78);
        assert!(error.to_string().contains("location.v1.json"));
        assert!(!local.join("data").exists());
    }
    write_private_fixture(&location, &saved);
    fs::rename(&root, data.path().join("unmounted")).unwrap();
    for args in [
        &install_args[..],
        &["install", "--json"],
        &["status", "--json"],
        &["worker", "start", "--json"],
    ] {
        let error = document(&invoke(home, home, args).await, 78);
        assert!(
            error["issues"][0]["message"]
                .as_str()
                .unwrap()
                .contains(root.to_str().unwrap())
        );
    }
    let hook = invoke(
        home,
        home,
        &[
            "__hook",
            "--host",
            "claude-code",
            "--connection",
            &uuid::Uuid::now_v7().to_string(),
        ],
    )
    .await;
    assert_status(&hook, 0);
    assert_eq!(
        serde_json::from_slice::<Value>(&hook.stdout).unwrap(),
        json!({})
    );
    assert!(!root.exists() && !local.join("keys").exists() && !local.join("data").exists());
}

#[tokio::test]
async fn data_home_refuses_the_runtime_directory_that_uninstall_deletes() {
    // A Unix socket path must stay short.
    #[cfg(unix)]
    let home = tempfile::tempdir_in("/tmp").unwrap();
    #[cfg(windows)]
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let runtime = memnive::release::Paths::new(home, &BTreeMap::new()).unwrap();
    let args = [
        "install",
        "--data-home",
        runtime.versions.to_str().unwrap(),
        "--json",
    ];
    assert_status(&invoke(home, home, &args).await, 64);
    assert!(!runtime.versions.exists() && !home.join(".memnive").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn data_home_rejects_runtime_alias_on_install_and_before_uninstall() {
    use std::os::unix::fs::symlink;

    let temp = tempfile::tempdir_in("/tmp").unwrap();
    let home = temp.path();
    native_uninstall_fixture(home);
    let runtime = memnive::release::Paths::new(home, &BTreeMap::new()).unwrap();
    let alias = home.join("alias");
    symlink(&runtime.versions, &alias).unwrap();
    let data = alias.join("nested");
    let args = ["install", "--data-home", data.to_str().unwrap(), "--json"];
    let error = document(&invoke(home, home, &args).await, 64);
    assert!(error.to_string().contains("runtime-rust"), "{error}");
    assert!(!data.exists());

    fs::remove_file(&alias).unwrap();
    fs::create_dir_all(&data).unwrap();
    cli(home, &args).await;
    let plan = host_setup::UninstallFiles::plan(home, &BTreeMap::new(), false).unwrap();
    let mut locked = plan.lock().unwrap();
    // The alias can change after the uninstall plan was reviewed.
    fs::rename(&data, runtime.versions.join("nested")).unwrap();
    fs::remove_dir(&alias).unwrap();
    symlink(&runtime.versions, &alias).unwrap();
    let error = locked
        .stage(&std::env::current_exe().unwrap(), false)
        .unwrap_err();
    assert!(error.to_string().contains("runtime-rust"), "{error}");
    assert!(data.join(".memnive/data/memory.sqlite3").is_file());
    assert!(runtime.receipt.is_file());

    // Also guard the renamed directory if the alias changes after staging.
    fs::remove_file(&alias).unwrap();
    fs::create_dir(&alias).unwrap();
    fs::rename(runtime.versions.join("nested"), &data).unwrap();
    locked
        .stage(&std::env::current_exe().unwrap(), false)
        .unwrap();
    let staged = fs::read_dir(&runtime.data)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("runtime-rust.remove-")
        })
        .unwrap();
    fs::rename(&data, staged.join("nested")).unwrap();
    fs::remove_dir(&alias).unwrap();
    symlink(staged, &alias).unwrap();
    assert!(locked.delete().is_err());
    assert!(data.join(".memnive/data/memory.sqlite3").is_file());
}

#[tokio::test]
async fn work_boundary_blocks_equal_release_switch_and_rollback_before_download() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    native_uninstall_fixture(home);
    host_setup::bootstrap(home).unwrap();
    let paths = memnive::release::Paths::new(home, &BTreeMap::new()).unwrap();
    let mut receipt = paths.load().unwrap().unwrap();
    receipt.current.version = "0.2.4".into();
    receipt.previous = Some(receipt.current.clone());
    let saved = serde_json::to_vec(&receipt).unwrap();
    fs::write(&paths.receipt, &saved).unwrap();
    let lease = paths.lock().unwrap();
    paths.record_checkout(&receipt.current, Some(home)).unwrap();
    drop(lease);
    let config = home.join(".memnive/config.json");
    let settings = r#"{"schemaVersion":1,"revision":1,"personaWorkBoundary":{"mira":true}}"#;
    fs::write(&config, settings).unwrap();
    for target in ["0.2.3", "v0.2.4", "--rollback"] {
        let error = document(
            &invoke(home, home, &["update", target, "--yes", "--json"]).await,
            78,
        );
        assert!(
            error.to_string().contains("persona work-boundary off"),
            "{error}"
        );
        assert_eq!(fs::read(&paths.receipt).unwrap(), saved);
        assert_eq!(fs::read_to_string(&config).unwrap(), settings);
    }
}

#[tokio::test]
async fn data_home_blocks_old_update_and_rollback_before_downloading_or_switching() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let data = tempfile::tempdir().unwrap();
    cli(
        home,
        &[
            "install",
            "--data-home",
            data.path().to_str().unwrap(),
            "--json",
        ],
    )
    .await;
    native_uninstall_fixture(home);
    let paths = memnive::release::Paths::new(home, &BTreeMap::new()).unwrap();
    let mut receipt = paths.load().unwrap().unwrap();
    receipt.current.version = "0.2.2".into();
    let mut previous = receipt.current.clone();
    previous.version = "0.2.1".into();
    receipt.previous = Some(previous);
    let saved = serde_json::to_vec(&receipt).unwrap();
    fs::write(&paths.receipt, &saved).unwrap();
    for target in ["0.1.1", "v0.2.1", "--rollback"] {
        let error = document(
            &invoke(home, home, &["update", target, "--yes", "--json"]).await,
            78,
        );
        assert!(error.to_string().contains("--data-home"), "{error}");
        assert_eq!(fs::read(&paths.receipt).unwrap(), saved);
    }
    assert_eq!(
        cli(home, &["update", "0.2.2", "--dry-run", "--json"]).await["outcome"],
        "unchanged"
    );
    // A checkout build may have the version of a release without this support.
    receipt.current.version = "0.2.1".into();
    fs::write(&paths.receipt, serde_json::to_vec(&receipt).unwrap()).unwrap();
    let lease = paths.lock().unwrap();
    paths.record_checkout(&receipt.current, Some(home)).unwrap();
    drop(lease);
    let error = document(
        &invoke(home, home, &["update", "0.2.1", "--yes", "--json"]).await,
        78,
    );
    assert!(error.to_string().contains("--data-home"), "{error}");
}

#[cfg(unix)]
#[tokio::test]
async fn data_home_adopts_unlinked_data_and_keeps_agent_files_in_the_user_home() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let data = tempfile::tempdir().unwrap();
    let data = data.path();
    let root = data.join(".memnive");
    claude(data);
    claude(home);
    install_agent(data, "claude-code", "mcp,hook,instructions,skills").await;
    cli(
        data,
        &["config", "set", "waitHours", "6", "--yes", "--json"],
    )
    .await;
    stop_worker(data).await;
    let args = [
        "install",
        "--data-home",
        data.to_str().unwrap(),
        "--agent",
        "claude-code",
        "--yes",
        "--json",
    ];
    cli(
        data,
        &["connect", "remove", "claude-code", "--yes", "--json"],
    )
    .await;
    stop_worker(data).await;
    let run = async |args: &[&str]| command_output(default_home_command(home, home, args)).await;
    document(&run(&args).await, 0);
    let config = document(&run(&["config", "get", "waitHours", "--json"]).await, 0);
    assert_eq!(config["data"]["value"], 6);
    for path in [".claude/skills/memnive-save/SKILL.md", ".claude/CLAUDE.md"] {
        assert!(home.join(path).is_file() && !data.join(path).exists());
    }
    let id = host_setup::integrations(home).unwrap()[0]["integrationId"]
        .as_str()
        .unwrap()
        .to_owned();
    let settings = fs::read_to_string(home.join(".claude/settings.json")).unwrap();
    assert!(settings.contains(&format!(
        "memnive __hook --host claude-code --connection {id}"
    )));
    assert!(!settings.contains("--home"));
    let mcp: Value = serde_json::from_slice(&fs::read(home.join(".claude.json")).unwrap()).unwrap();
    assert_eq!(
        mcp["mcpServers"]["memnive"],
        host_setup::mcp_config::claude_entry()
    );
    let project = home.join("project");
    fs::create_dir(&project).unwrap();
    let init = command_output(default_home_command(
        home,
        &project,
        &["init", "--yes", "--json"],
    ))
    .await;
    assert!(
        document(&init, 0)
            .to_string()
            .contains(root.to_str().unwrap())
    );
    stop_worker(home).await;
    // Simulate an old service with --home pointing at the data parent.
    cli(data, &["admin", "scope", "ls", "--json"]).await;
    let call = async |name: &str, input: Value| {
        let args = ["tool", "call", name, "--json", &input.to_string()];
        let output = command_output(default_home_command(home, &project, &args)).await;
        let reply = document(&output, 0);
        assert!(memnive_protocol::contract::cui_tool_call().is_valid(&reply));
        assert_eq!(reply["ok"], true, "{reply}");
        reply
    };
    let memory = call(
        "memory_write",
        json!({"action":"remember","content":"shared storage"}),
    )
    .await;
    let record = call(
        "memory_read",
        json!({"action":"get","ref":memory["structuredContent"]["ref"]}),
    )
    .await;
    assert!(record["text"].as_str().unwrap().contains("shared storage"));
    stop_worker(home).await;
    let message = project.join("initialize.json");
    let initialize = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
        "protocolVersion":"2025-11-25","clientInfo":{"name":"test","version":"1"},"capabilities":{}
    }});
    fs::write(&message, format!("{initialize}\n")).unwrap();
    let mut serve = default_home_command(home, &project, &["serve", "--read-scopes", "global"]);
    serve.stdin(fs::File::open(message).unwrap());
    let output = command_output(serve).await;
    assert_status(&output, 0);
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap()["result"]["protocolVersion"],
        "2025-11-25"
    );
    assert!(root.join("run/worker.lock").is_file());
    assert!(!home.join(".memnive/run").exists());
    stop_worker(data).await;
}

#[cfg(unix)]
#[tokio::test]
async fn data_home_worker_mismatch_blocks_only_integration_changes_in_both_directions() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let data = tempfile::tempdir().unwrap();
    let data = data.path();
    codex(home);
    codex(data);
    cli(
        home,
        &["install", "--data-home", data.to_str().unwrap(), "--json"],
    )
    .await;
    let catalog = data.join(".memnive/integrations.v1.json");
    for (client, worker) in [(home, data), (data, home)] {
        cli(worker, &["admin", "scope", "ls", "--json"]).await;
        let add = [
            "install",
            "--agent",
            "codex",
            "--components",
            "mcp,skills",
            "--yes",
            "--json",
        ];
        let error = document(&invoke(client, client, &add).await, 78);
        assert!(error.to_string().contains("memnive worker stop"));
        assert!(!worker.join(".agents/skills/memnive-save/SKILL.md").exists());
        assert!(!client.join(".agents/skills/memnive-save/SKILL.md").exists());
        stop_worker(client).await;
        cli(client, &add).await;
        stop_worker(data).await;
        cli(worker, &["admin", "scope", "ls", "--json"]).await;
        let before = fs::read(&catalog).unwrap();
        let remove = ["connect", "remove", "codex", "--yes", "--json"];
        for args in [
            &remove[..],
            &[
                "connect",
                "update",
                "codex",
                "--remove-component",
                "skills",
                "--yes",
                "--json",
            ],
            &["install", "--refresh", "--json"],
        ] {
            let error = document(&invoke(client, client, args).await, 78);
            assert!(error.to_string().contains("memnive worker stop"));
            assert_eq!(fs::read(&catalog).unwrap(), before);
            assert!(
                client
                    .join(".agents/skills/memnive-save/SKILL.md")
                    .is_file()
            );
        }
        stop_worker(data).await;
        cli(client, &remove).await;
        stop_worker(data).await;
    }
    let alias_parent = tempfile::tempdir().unwrap();
    let alias_root = alias_parent.path().join("parent");
    std::os::unix::fs::symlink(home.parent().unwrap(), &alias_root).unwrap();
    let alias = alias_root.join(home.file_name().unwrap());
    cli(home, &["admin", "scope", "ls", "--json"]).await;
    install_agent(&alias, "codex", "mcp,skills").await;
    assert!(home.join(".agents/skills/memnive-save/SKILL.md").is_file());
    cli(home, &["connect", "remove", "codex", "--yes", "--json"]).await;
    stop_worker(data).await;
}

#[tokio::test]
async fn persona_delete_reviews_archives_only_one_id_and_allows_immediate_reuse() {
    use memnive::{
        capture::{Store, persona::Action},
        hook::{Host, capture_event},
        platform::directories::{DirectoryStore, match_key},
    };
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    create_mira(home).await;
    cli(
        home,
        &[
            "persona",
            "create",
            "yuki",
            "--seed",
            "seed.json",
            "--yes",
            "--json",
        ],
    )
    .await;
    let root = home.join(".memnive");
    let config = root.join("config.json");
    DirectoryStore::for_home(home)
        .unwrap()
        .upsert(None, home, true, &Default::default())
        .unwrap();
    let store = Store::for_home(home).unwrap();
    let stage = |id: &str| {
        let settings = json!({"schemaVersion":1,"revision":8,"personaId":id});
        write_private_fixture(&config, settings.to_string().as_bytes());
        let input = json!({"cwd":home,"session_id":"session","turn_id":id,
            "hook_event_name":"UserPromptSubmit","prompt":"private question"});
        let event = capture_event(Host::ClaudeCode, &input).unwrap().unwrap();
        let Action::Context(request) = store.stage_persona(&event).unwrap() else {
            panic!("missing prompt")
        };
        root.join(format!("capture/persona/pending/{}.json", request.key))
    };
    let other = stage("yuki");
    let target = stage("mira");
    let pin = |name: &str| {
        let path = home.join(name);
        fs::create_dir(&path).unwrap();
        match_key(&path).unwrap()
    };
    let (mira, yuki, off) = (pin("one"), pin("two"), pin("three"));
    let settings = json!({"schemaVersion":1,"revision":9,"personaId":"mira",
        "personaLearning":{"mira":true,"yuki":true},"personaEmbedding":{"mira":true,"yuki":false},
        "personaWorkBoundary":{"mira":false,"yuki":true},
        "personaDirectories":{(mira):"mira",(yuki.clone()):"yuki",(off.clone()):null}});
    write_private_fixture(&config, settings.to_string().as_bytes());
    let before = [&config, &target, &other].map(|path| fs::read(path).unwrap());
    let lock = root.join("capture/queue.lock");
    fs::remove_file(&lock).unwrap();
    let args = ["persona", "delete", "mira", "--json"];
    let plan = cli(home, &[args.as_slice(), &["--dry-run"]].concat()).await;
    assert_eq!(plan["configRevision"], 9);
    for field in [
        "directoryPresent",
        "homeDefault",
        "learningPermission",
        "embeddingPermission",
        "workBoundarySetting",
    ] {
        assert_eq!(plan[field], true, "{plan}");
    }
    assert_eq!(plan["directoryPins"], 1);
    assert_eq!(plan["pendingTurns"], 1);
    assert!(!plan.to_string().contains("private question"));
    assert!(
        plan["archivePath"]
            .as_str()
            .unwrap()
            .contains("discarded-personas")
    );
    let rejected = document(&invoke(home, home, &args).await, 64);
    assert!(rejected.to_string().contains("--yes"), "{rejected}");
    assert!(!lock.exists());
    assert!(!root.join("discarded-personas").exists());
    assert_eq!(
        before,
        [&config, &target, &other].map(|path| fs::read(path).unwrap())
    );
    let result = cli(home, &[args.as_slice(), &["--yes"]].concat()).await;
    assert_eq!(result["configRevision"], 10);
    let archive = Path::new(result["archivePath"].as_str().unwrap());
    assert!(archive.starts_with(root.join("discarded-personas")));
    assert!(archive.join("personas/mira/persona.db").is_file());
    assert!(!root.join("personas/mira").exists());
    assert!(root.join("personas/yuki/persona.db").is_file());
    assert!(!target.exists());
    assert_eq!(fs::read(other).unwrap(), before[2]);
    let saved: Value = serde_json::from_slice(&fs::read(config).unwrap()).unwrap();
    assert!(saved.get("personaId").is_none());
    assert_eq!(saved["personaLearning"], json!({"yuki":true}));
    assert_eq!(saved["personaEmbedding"], json!({"yuki":false}));
    assert_eq!(saved["personaWorkBoundary"], json!({"yuki":true}));
    assert_eq!(
        saved["personaDirectories"],
        json!({(yuki):"yuki",(off):null})
    );
    let missing = document(
        &invoke(home, home, &[args.as_slice(), &["--yes"]].concat()).await,
        2,
    );
    assert_eq!(missing["issues"][0]["code"], "NOT_FOUND");
    create_mira(home).await;
    assert!(root.join("personas/mira/persona.db").is_file());
}

#[tokio::test]
async fn persona_delete_validates_ids_and_refuses_remote_terminals() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    document(
        &invoke(
            home,
            home,
            &["persona", "delete", "../mira", "--yes", "--json"],
        )
        .await,
        64,
    );
    assert!(!home.join(".memnive").exists());
    create_mira(home).await;
    let paths = PlatformPaths::for_home(home).unwrap();
    let terminal = serde_json::from_value(json!({"schemaVersion":1,"upstream":{
        "registrationId":uuid::Uuid::now_v7(),"token":"a".repeat(64),"host":"localhost","port":1
    }}))
    .unwrap();
    memnive::WorkerSettings::replace(&paths, Some(&terminal)).unwrap();
    for flag in ["--yes", "--dry-run"] {
        let reply = document(
            &invoke(home, home, &["persona", "delete", "mira", flag, "--json"]).await,
            2,
        );
        assert_eq!(reply["issues"][0]["code"], "SCOPE_DENIED");
    }
    assert!(paths.root.join("personas/mira/persona.db").is_file());
}

#[cfg(unix)]
#[tokio::test]
async fn persona_delete_requires_interactive_approval() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    create_mira(home).await;
    for (answer, status) in [("n", 130), ("y", 0)] {
        let result = wizard(
            home,
            home,
            json!(["persona", "delete", "mira"]),
            json!([["Delete persona mira", {"keys":answer}]]),
        )
        .await;
        assert_eq!(result["status"], status, "{result}");
        let output = result["output"].as_str().unwrap();
        assert!(
            output
                .split_once("Delete persona mira")
                .unwrap()
                .0
                .contains("discarded-personas"),
            "{output}"
        );
        assert_eq!(home.join(".memnive/personas/mira").exists(), answer == "n");
    }
}

#[tokio::test]
async fn persona_delete_clears_residual_settings_without_a_persona_directory() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    host_setup::bootstrap(home).unwrap();
    let config = home.join(".memnive/config.json");
    write_private_fixture(
        &config,
        br#"{"schemaVersion":1,"revision":1,"personaId":"mira"}"#,
    );
    let result = cli(home, &["persona", "delete", "mira", "--yes", "--json"]).await;
    assert_eq!(result["directoryPresent"], false);
    assert_eq!(result["homeDefault"], true);
    assert_eq!(result["pendingTurns"], 0);
    assert_eq!(result["configRevision"], 2);
    create_mira(home).await;
}

#[tokio::test]
async fn persona_direction_uses_active_or_named_persona_and_checks_version() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    fs::write(
        home.join("seed.json"),
        r#"{"name":"sky","profile":"Star","beliefs":[],"learning_direction":"Original"}"#,
    )
    .unwrap();
    cli(
        home,
        &[
            "persona",
            "create",
            "sky",
            "--seed",
            "seed.json",
            "--yes",
            "--json",
        ],
    )
    .await;
    let run = async |args: &[&str]| {
        let mut command = vec!["persona", "direction"];
        command.extend_from_slice(args);
        command.push("--json");
        cli(home, &command).await
    };
    let first = run(&["show", "--persona", "sky"]).await;
    assert_eq!(first["statement"], "Original");
    cli(home, &["persona", "use", "sky", "--yes", "--json"]).await;
    let version = first["stateVersion"].to_string();
    let updated = run(&["set", "New", "--version", &version]).await;
    assert_eq!(updated["statement"], "New");
    let stale = invoke(
        home,
        home,
        &[
            "persona",
            "direction",
            "clear",
            "--version",
            &version,
            "--json",
        ],
    )
    .await;
    assert!(!stale.status.success());
    assert!(String::from_utf8_lossy(&stale.stdout).contains("CONFLICT"));
    fs::write(home.join("direction.txt"), "A\nB").unwrap();
    assert_eq!(
        run(&["set", "--file", "direction.txt"]).await["statement"],
        "A\nB"
    );
    assert_eq!(run(&["clear"]).await["source"], "cleared");
    assert_eq!(run(&["reset"]).await["statement"], "Original");
}
