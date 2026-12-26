#![cfg(all(feature = "cli", unix))]

use super::cli_invoke::invoke;
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Output, Stdio},
    time::Duration,
};
use tokio::process::Command;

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
    let first_input = json!({"body":first_body}).to_string();
    let first = document(
        &invoke_in(
            home.path(),
            &project,
            &["call", "memory.remember", "--input", &first_input],
        )
        .await,
    );
    let second_input = json!({"body":second_body}).to_string();
    let second = document(
        &invoke_in(
            home.path(),
            &project,
            &["call", "memory.remember", "--input", &second_input],
        )
        .await,
    );
    assert_eq!(first["ok"], true, "{first}");
    assert_eq!(second["ok"], true, "{second}");
    let ids = json!([first["value"]["id"], second["value"]["id"]]);

    let full_input = json!({"ids":ids,"charBudget":256000}).to_string();
    let full = document(
        &invoke_in(
            home.path(),
            &project,
            &["call", "memory.export", "--input", &full_input],
        )
        .await,
    );
    let full_markdown = full["value"]["markdown"].as_str().unwrap();
    assert_eq!(full["value"]["truncated"], false);
    assert!(full_markdown.contains(&first_body));
    assert!(full_markdown.contains(&second_body));

    let limited_input = json!({"ids":ids,"charBudget":1000}).to_string();
    let limited = document(
        &invoke_in(
            home.path(),
            &project,
            &["call", "memory.export", "--input", &limited_input],
        )
        .await,
    );
    let limited_markdown = limited["value"]["markdown"].as_str().unwrap();
    assert_eq!(limited["value"]["truncated"], true);
    assert!(limited_markdown.contains(&first_body));
    assert!(!limited_markdown.contains("second memory record"));

    document(&invoke(home.path(), &["worker", "stop", "--yes", "--json"], None).await);
}
