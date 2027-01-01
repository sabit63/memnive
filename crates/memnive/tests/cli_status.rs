use super::claude_code_hook as fixture;
use memnive::{
    hook::Host,
    platform::directories::{DirectoryStore, match_key},
};
use serde_json::{Value, json};
use std::{fs, path::Path};

fn registrations(home: &Path) {
    let mut records = Vec::new();
    for host in [Host::Codex, Host::ClaudeCode, Host::Gemini, Host::Agy] {
        fixture::register(home, host);
        let mut record = memnive::host_setup::integrations(home)
            .unwrap()
            .pop()
            .unwrap();
        if host == Host::Gemini {
            record["personaSelection"] = json!({"mode":"explicit","personaId":"pinned"});
        }
        records.push(record);
    }
    fs::write(
        home.join(".memnive/integrations.v1.json"),
        json!({"schemaVersion":1,"records":records}).to_string(),
    )
    .unwrap();
}

async fn status(home: &Path, cwd: &Path, flags: &[&str]) -> String {
    let output = tokio::process::Command::new(env!("CARGO_BIN_EXE_memnive"))
        .arg("status")
        .args(flags)
        .arg("--home")
        .arg(home)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("PATH", home.join("bin"))
        .env_remove("CODEX_HOME")
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("GEMINI_CLI_HOME")
        .env("MEMNIVE_PERSONA", "shell")
        .env(
            "MEMNIVE_READ_SCOPES",
            "forwarded,log,psynive-0123456789abcdef0123456789abcdef",
        )
        .env("MEMNIVE_WRITE_SCOPES", "ignored")
        .current_dir(cwd)
        .output()
        .await
        .unwrap();
    assert!(matches!(output.status.code(), Some(0 | 1)), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

async fn data(home: &Path, directory: &Path) -> Value {
    let text = status(home, directory, &["--json"]).await;
    serde_json::from_str::<Value>(&text).unwrap()["data"].take()
}

#[tokio::test]
async fn status_reports_each_agents_directory_and_permission_commands() {
    let dir = fixture::temporary_home();
    let home = dir.path();
    let worker = fixture::worker(home).await;
    fixture::create_common_scope(&worker).await;
    registrations(home);
    let child = home.join("nested");
    fs::create_dir(&child).unwrap();
    let empty = data(home, &child).await;
    let hosts = &empty["hosts"];
    for name in ["gemini", "claude-code", "agy"] {
        let grant = &hosts[name]["directory"];
        assert_eq!(grant["initialized"], false, "{empty}");
        assert_eq!(grant["access"]["readScopes"], json!([]));
        assert_eq!(grant["captureEnabled"], false);
    }
    let codex = &hosts["codex"];
    assert_ne!(codex["state"], "unavailable");
    assert!(codex["integrations"][0].is_object());
    assert_eq!(
        codex["directory"]["message"],
        "Could not run Codex app-server."
    );
    assert!(
        codex["checks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|check| check["id"] == "codex.directory")
    );
    assert!(hosts["codex"]["directory"]["persona"]["selected"].is_null());
    assert_eq!(
        hosts["gemini"]["directory"]["persona"]["selected"],
        "pinned"
    );
    for name in ["claude-code", "agy"] {
        let persona = &hosts[name]["directory"]["persona"];
        assert_eq!(persona["selected"], "shell");
        assert_eq!(persona["reason"], "unavailable");
        assert!(persona["effective"].is_null());
        assert_eq!(persona["origin"]["environment"], "MEMNIVE_PERSONA");
    }
    assert!(status(home, &child, &[]).await.contains("not initialized"));
    DirectoryStore::for_home(home)
        .unwrap()
        .upsert(None, home, true, &fixture::access())
        .unwrap();
    fixture::persona::create(&worker, "shell").await;
    let result = data(home, &child).await;
    assert_eq!(
        result["hosts"]["agy"]["directory"]["persona"]["effective"],
        "shell"
    );
    for name in ["gemini", "claude-code", "agy"] {
        let grant = &result["hosts"][name]["directory"];
        assert_eq!(grant["path"], match_key(home).unwrap());
        assert_eq!(grant["inherited"], true);
        assert_eq!(grant["access"], json!(fixture::access()));
        assert_eq!(grant["captureEnabled"], true, "{grant}");
        assert!(
            grant["source"]
                .as_str()
                .unwrap()
                .ends_with("directories.v1.json")
        );
    }
    assert_eq!(result["work"]["blocked"], false, "{result}");
    assert_eq!(result["work"]["noPermission"], json!([]));
    assert!(!status(home, &child, &[]).await.contains("No permission:"));
    let mut writer = worker.connect().await.unwrap();
    let hello = json!({
        "connectionKind":"scoped","protocolVersion":1,
        "client":{"kind":"cli"},"memoryAccess":fixture::access()
    });
    fixture::call(&mut writer, "system.hello", hello).await;
    let saved = fixture::call(
        &mut writer,
        "memory.remember",
        json!({"body":"pending plan"}),
    )
    .await;
    assert_eq!(saved["result"]["ok"], true, "{saved}");
    let after = data(home, &child).await;
    let denied = after["work"]["noPermission"].as_array().unwrap();
    assert_eq!(denied.len(), 1, "{after}");
    assert_eq!(
        denied[0]["remediationCommand"],
        format!(
            "memnive --home '{}' admin scope update 'common' --allow-generation true",
            home.display()
        )
    );
    assert_eq!(after["work"]["blocked"], false);
    assert_eq!(after["work"]["pending"], false);
    let output = status(home, &child, &["--scope", "common"]).await;
    assert!(
        output
            .lines()
            .any(|line| line.split_whitespace().eq(["Work:", "idle"])),
        "{output}"
    );
    for part in [
        "inherited from",
        "Work permissions",
        "Read: common, common-log",
        "Write: common",
        "Default write: common",
        "Capture: common-log [on] (allowCapture)",
        "Persona: shell",
        "Persona: pinned [unavailable",
        "Directory: Could not run Codex app-server.",
        "No permission: common",
        "--allow-generation true",
    ] {
        assert!(output.contains(part), "{part}: {output}");
    }
    assert!(!output.contains("No permission: common-log"), "{output}");

    let work = super::cli_invoke::invoke(
        home,
        &["admin", "work", "status", "--scope", "common", "--json"],
        None,
    )
    .await;
    assert!(work.status.success(), "{work:?}");
    let work: Value = serde_json::from_slice(&work.stdout).unwrap();
    let plan = work["data"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["stage"] == "plan")
        .unwrap();
    assert_eq!(plan["blocked"]["code"], "SCOPE_PERMISSION_REQUIRED");
    assert_eq!(plan["pending"]["count"], 1);
    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn status_checks_hooks_and_incomplete_personas_before_reporting_capture() {
    let dir = fixture::temporary_home();
    let home = dir.path();
    let worker = fixture::worker(home).await;
    fixture::create_common_scope(&worker).await;
    fixture::persona::create(&worker, "shell").await;
    registrations(home);
    DirectoryStore::for_home(home)
        .unwrap()
        .upsert(None, home, true, &fixture::access())
        .unwrap();
    fs::create_dir_all(home.join(".gemini/config")).unwrap();
    fs::write(
        home.join(".gemini/config/hooks.json"),
        r#"{"memnive":{"enabled":false}}"#,
    )
    .unwrap();
    let receipt = home.join(".memnive/personas/shell/creation.v1.json");
    let mut creation: Value = serde_json::from_slice(&fs::read(&receipt).unwrap()).unwrap();
    creation["complete"] = json!(false);
    fs::write(receipt, creation.to_string()).unwrap();
    let mut records = memnive::host_setup::integrations(home).unwrap();
    let gemini = records
        .iter_mut()
        .find(|r| r["adapterId"] == "gemini")
        .unwrap();
    gemini["components"] = json!(["mcp"]);
    gemini["managed"].as_object_mut().unwrap().remove("hook");
    fs::write(
        home.join(".memnive/integrations.v1.json"),
        json!({"schemaVersion":1,"records":records}).to_string(),
    )
    .unwrap();
    let hosts = &data(home, home).await["hosts"];
    for (agent, reason) in [("gemini", "Hook not installed"), ("agy", "Hooks disabled")] {
        let grant = &hosts[agent]["directory"];
        assert_eq!(grant["captureEnabled"], false, "{grant}");
        assert_eq!(grant["captureReason"], reason);
    }
    let shell = &hosts["claude-code"]["directory"]["persona"];
    assert_eq!(shell["reason"], "unavailable", "{shell}");
    assert!(shell["effective"].is_null());
    assert!(shell["message"].as_str().unwrap().contains("incomplete"));
    assert_eq!(hosts["claude-code"]["directory"]["captureEnabled"], true);
    let off = super::cli_invoke::invoke(
        home,
        &[
            "admin",
            "scope",
            "update",
            "common-log",
            "--allow-capture",
            "false",
            "--yes",
            "--json",
        ],
        None,
    )
    .await;
    assert!(off.status.success(), "{off:?}");
    let grant = &data(home, home).await["hosts"]["claude-code"]["directory"];
    assert_eq!(grant["access"]["captureScope"], "common-log");
    assert_eq!(grant["captureEnabled"], false);
    assert_eq!(
        grant["sources"]["captureEnabled"],
        json!({"scope":"common-log","permission":"allowCapture"})
    );
    worker.shutdown().await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn codex_status_uses_effective_env_and_layer_origins() {
    use memnive::platform::directories::CodexDirectoryStore;

    let dir = fixture::temporary_home();
    let home = dir.path();
    memnive::host_setup::bootstrap(home).unwrap();
    registrations(home);
    let project = home.join("parent");
    let child = project.join("nested");
    fs::create_dir_all(&child).unwrap();
    let project_folder = project.canonicalize().unwrap().join(".codex");
    let user = home.join(".codex/config.toml");
    let local = json!({"name":{"type":"project","dotCodexFolder":project_folder}});
    let global = json!({"name":{"type":"user","file":user}});
    let response = json!({"id":2,"result":{
        "config":{"mcp_servers":{"memnive":{
            "command":"memnive","args":["serve","--capture-scope","log"],
            "env_vars":["MEMNIVE_READ_SCOPES","MEMNIVE_WRITE_SCOPES","MEMNIVE_PERSONA"],
            "env":{"MEMNIVE_WRITE_SCOPES":"forwarded","MEMNIVE_PERSONA":"project","SECRET":"unrelated"}
        }}},
        "origins":{
            "mcp_servers.memnive.args.0":local,
            "mcp_servers.memnive.args.1":local,
            "mcp_servers.memnive.env_vars.0":global,
            "mcp_servers.memnive.env.MEMNIVE_WRITE_SCOPES":local,
            "mcp_servers.memnive.env.MEMNIVE_PERSONA":local
        }
    }});
    let exe = home.join("bin/codex");
    fs::create_dir(home.join("bin")).unwrap();
    mock_codex(&exe, &response);
    let result = data(home, &child).await;
    let grant = &result["hosts"]["codex"]["directory"];
    assert_eq!(grant["path"], match_key(&project).unwrap(), "{result}");
    assert_eq!(grant["inherited"], true);
    assert_eq!(grant["scopeCheck"], "unchecked");
    assert_eq!(grant["access"]["writeScope"], "forwarded");
    assert_eq!(
        grant["sources"]["readScopes"],
        json!({"file":user,"env_vars":"MEMNIVE_READ_SCOPES"})
    );
    assert_eq!(
        grant["sources"]["writeScopes"],
        json!({"file":project_folder.join("config.toml"),"env":"MEMNIVE_WRITE_SCOPES"})
    );
    assert_eq!(grant["sources"]["writeScope"]["derivedFrom"], "writeScopes");
    assert_eq!(
        grant["sources"]["captureScope"]["argument"],
        "--capture-scope"
    );
    assert_eq!(grant["persona"]["selected"], "project");
    assert!(!result.to_string().contains("unrelated"));
    let text = status(home, &child, &[]).await;
    for part in [
        "env_vars.MEMNIVE_READ_SCOPES",
        "env.MEMNIVE_WRITE_SCOPES",
        "--capture-scope",
        "env.MEMNIVE_PERSONA",
    ] {
        assert!(text.contains(part), "{text}");
    }

    assert!(!text.contains("psynive-"));
    assert!(text.contains("Worker stopped"), "{text}");
    CodexDirectoryStore::for_home(home)
        .unwrap()
        .record(&project)
        .unwrap();
    let response = json!({"id":2,"result":{
        "config":{"mcp_servers":{"memnive":{"command":"memnive","args":["serve"],"env":{"MEMNIVE_PERSONA":"user"}}}},
        "origins":{"mcp_servers.memnive.args.0":global,"mcp_servers.memnive.env.MEMNIVE_PERSONA":global}
    }});
    mock_codex(&exe, &response);
    let grant = &data(home, &child).await["hosts"]["codex"]["directory"];
    assert_eq!(grant["initialized"], true);
    assert_eq!(grant["persona"]["selected"], "user");
    assert_eq!(grant["persona"]["origin"]["file"], json!(user));
    let text = status(home, &child, &[]).await;
    let codex = text
        .split("Codex:")
        .nth(1)
        .unwrap()
        .split("Claude Code:")
        .next()
        .unwrap();
    assert!(
        codex.contains(".codex/config.toml") && codex.contains("Trust this project"),
        "{text}"
    );
    assert!(!codex.contains("run memnive init"));
}

#[tokio::test]
async fn status_reports_the_workers_work_grants_and_scope_diagnostics() {
    let dir = fixture::temporary_home();
    let home = dir.path();
    let worker = fixture::worker(home).await;
    fixture::create_common_scope(&worker).await;
    fixture::register(home, Host::ClaudeCode);
    let mut access = fixture::access();
    access.read_scopes.push("old".into());
    access
        .read_scopes
        .push("psynive-0123456789abcdef0123456789abcdef".into());
    access.write_scopes = vec!["common-log".into()];
    access.write_scope = Some("common-log".into());
    access.capture_scope = Some("common".into());
    DirectoryStore::for_home(home)
        .unwrap()
        .upsert(None, home, true, &access)
        .unwrap();
    let grant = &data(home, home).await["hosts"]["claude-code"]["directory"];
    assert_eq!(
        grant["access"]["readScopes"],
        json!(["common", "common-log"]),
        "{grant}"
    );
    assert_eq!(grant["access"]["writeScopes"], json!([]));
    assert!(grant["access"]["writeScope"].is_null());
    assert!(grant["access"]["captureScope"].is_null());
    assert_eq!(grant["diagnostics"].as_array().unwrap().len(), 3);
    let text = status(home, home, &[]).await;
    for part in [
        "Configured Scope 'old' was unavailable",
        "common-log' holds conversation logs",
        "common' holds knowledge",
        "Default write: none",
    ] {
        assert!(text.contains(part), "{text}");
    }
    worker.shutdown().await.unwrap();
}

#[cfg(unix)]
fn mock_codex(exe: &Path, response: &Value) {
    use std::os::unix::fs::PermissionsExt;
    fs::write(exe,format!("#!/bin/sh\nread -r init\necho '{{\"id\":1,\"result\":{{}}}}'\nread -r initialized\nread -r config\necho '{response}'\nread -r end\n")).unwrap();
    fs::set_permissions(exe, fs::Permissions::from_mode(0o700)).unwrap();
}
