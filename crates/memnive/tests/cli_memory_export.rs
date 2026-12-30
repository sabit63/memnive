#![cfg(all(feature = "cli", unix))]

use super::cli_invoke::invoke;
use memnive::ipc::{WorkerEndpoint, WorkerIpcClient};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Output, Stdio},
    time::Duration,
};
use tokio::process::Command;
use uuid::Uuid;

/// Run the CLI from a project directory separate from the home, so the
/// project's Codex settings are not the user's.
async fn invoke_in(home: &Path, project: &Path, args: &[&str]) -> Output {
    let child = Command::new(env!("CARGO_BIN_EXE_memnive"))
        .args(args)
        .arg("--home")
        .arg(home)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env_remove("CODEX_HOME")
        .env_remove("CLAUDE_CONFIG_DIR")
        .env("PATH", home.join("bin"))
        .current_dir(project)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(40), child.wait_with_output())
        .await
        .expect("isolated CLI deadline")
        .unwrap()
}

fn codex(home: &Path) {
    fs::create_dir_all(home.join("bin")).unwrap();
    let path = home.join("bin/codex");
    fs::write(&path, include_str!("../../../scripts/rust-cli-codex.py")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
}

fn document(output: &Output) -> Value {
    assert_eq!(
        output.status.code(),
        Some(0),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|error| panic!("{error}: {}", String::from_utf8_lossy(&output.stdout)))
}

#[tokio::test]
async fn cli_memory_export_uses_worker_records_without_splitting_them() {
    let home = tempfile::tempdir().unwrap();
    let project = home.path().join("project");
    fs::create_dir(&project).unwrap();
    codex(home.path());
    document(
        &invoke(
            home.path(),
            &["install", "--agent", "codex", "--yes", "--json"],
            None,
        )
        .await,
    );
    document(&invoke_in(home.path(), &project, &["init", "--yes", "--json"]).await);

    let first_body = "first memory record ".repeat(20);
    let second_body = "second memory record ".repeat(20);
    let remember = async |body: &str| {
        let input = json!({"action":"remember","content":body}).to_string();
        let output = invoke_in(
            home.path(),
            &project,
            &["tool", "call", "memory_write", "--json", &input],
        )
        .await;
        let reply = document(&output);
        assert!(memnive_protocol::contract::cui_tool_call().is_valid(&reply));
        let reference = reply["structuredContent"]["ref"].as_str().unwrap();
        Uuid::parse_str(reference.strip_prefix("m_").unwrap()).unwrap()
    };
    let ids = [remember(&first_body).await, remember(&second_body).await];

    // Export is a Worker operation outside the public tool set.
    let endpoint = WorkerEndpoint::for_home(home.path()).unwrap();
    let mut client = WorkerIpcClient::connect(&endpoint).await.unwrap();
    let hello = json!({"protocolVersion":1,"connectionKind":"system-read","client":{"kind":"cli"}});
    let reply = client
        .request("system.hello", hello, &Uuid::now_v7().to_string())
        .await
        .unwrap();
    assert!(reply.get("result").is_some(), "{reply}");
    let mut export = async |budget| {
        let reply = memnive::memory_export::request(
            &mut client,
            json!({"ids":ids}),
            &Uuid::now_v7().to_string(),
            budget,
        )
        .await
        .unwrap();
        assert_eq!(reply["result"]["ok"], true, "{reply}");
        reply["result"]["value"].clone()
    };
    let full = export(256000).await;
    let full_markdown = full["markdown"].as_str().unwrap();
    assert_eq!(full["truncated"], false);
    assert!(full_markdown.contains(&first_body));
    assert!(full_markdown.contains(&second_body));

    let limited = export(1000).await;
    let limited_markdown = limited["markdown"].as_str().unwrap();
    assert_eq!(limited["truncated"], true);
    assert!(limited_markdown.contains(&first_body));
    assert!(!limited_markdown.contains("second memory record"));

    drop(client);
    document(&invoke(home.path(), &["worker", "stop", "--yes", "--json"], None).await);
}
