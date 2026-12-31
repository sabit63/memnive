#![cfg(all(feature = "cli", unix))]
use memnive::platform::PlatformPaths;
use std::{
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

#[test]
fn history_roots_are_shown_once_before_scanning() {
    let home = tempfile::tempdir().unwrap();
    let filters = ["--sources", "codex,agy", "--claude-code-root", "/unused"];
    let input = r#"{"version":3,"sources":["codex","agy"],"roots":{"claude-code":"/unused"},"expectedConfigRevision":1,"mappings":{}}"#;
    for (scans, command) in [
        (true, [&["scan"][..], &filters].concat()),
        (
            true,
            [&["import", "--yes", "--mappings", "{}"][..], &filters].concat(),
        ),
        (false, vec!["import", "--yes", "--input", input]),
    ] {
        for json in [false, true] {
            let mut cmd = Command::new(env!("CARGO_BIN_EXE_memnive"));
            cmd.arg("--home")
                .arg(home.path())
                .arg("history")
                .args(&command)
                .env("CODEX_HOME", "custom-codex");
            if json {
                cmd.arg("--json");
            }
            let output = cmd.output().unwrap();
            // The uninitialized Worker cannot supply roots for either operation.
            assert!(!output.status.success());
            let stderr = String::from_utf8(output.stderr).unwrap();
            if json {
                let status: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
                assert_eq!(status["outcome"], "error");
                assert!(stderr.is_empty(), "{stderr}");
                continue;
            }
            let lines = stderr
                .lines()
                .filter(|line| line.contains("Scanning"))
                .collect::<Vec<_>>();
            if scans {
                assert_eq!(
                    lines,
                    [
                        format!(
                            "Scanning Codex history: {}",
                            home.path().join("custom-codex/sessions").display()
                        ),
                        format!(
                            "Scanning Antigravity CLI history: {}",
                            home.path().join(".gemini/antigravity-cli").display()
                        ),
                    ]
                );
            } else {
                assert!(lines.is_empty(), "{stderr}");
            }
        }
    }
}

#[test]
fn long_home_reports_the_socket_path_in_human_and_json_output() {
    let home = std::path::Path::new("/").join("a".repeat(110));
    let message = PlatformPaths::for_home(&home).unwrap_err().to_string();
    for explicit in [false, true] {
        for json in [false, true] {
            let mut cmd = Command::new(env!("CARGO_BIN_EXE_memnive"));
            cmd.arg("status").env("HOME", &home);
            if explicit {
                cmd.arg("--home").arg(&home);
            }
            if json {
                cmd.arg("--json");
            }
            let output = cmd.output().unwrap();
            assert_eq!(output.status.code(), Some(if explicit { 64 } else { 78 }));
            if json {
                let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
                assert_eq!(result["issues"][0]["message"], message);
            } else {
                assert!(String::from_utf8_lossy(&output.stderr).contains(&message));
            }
        }
    }
}

#[test]
fn diagnose_reports_core_database_state_without_starting_a_worker() {
    use std::os::unix::fs::DirBuilderExt;

    let home = tempfile::tempdir().unwrap();
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    let diagnose = |exit_code| {
        let output = home_command(home.path(), &["status", "--diagnose", "--json"])
            .current_dir(home.path())
            .env("HOME", home.path())
            .env("CLAUDE_CONFIG_DIR", home.path().join(".claude"))
            .output()
            .unwrap();
        let response: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(output.status.code(), Some(exit_code), "{response}");
        assert!(!paths.worker_lock.exists());
        assert!(!paths.worker_endpoint.exists());
        response["data"].clone()
    };

    let missing = diagnose(2);
    assert_eq!(missing["checks"][0]["reason"], "DATABASE_NOT_INITIALIZED");
    assert_eq!(missing["pathDisplay"], paths.database.to_str().unwrap());
    assert!(missing.get("sizeBytes").is_none());
    assert!(!paths.database.exists());

    let data = paths.database.parent().unwrap();
    std::fs::DirBuilder::new().mode(0o700).create(data).unwrap();
    drop(memnive_core::Core::open(&paths.database).unwrap());
    diagnose(0);
}
struct ChildGuard(Child);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
#[test]
fn internal_worker_handles_interrupt_and_terminate_then_reopens() {
    let home = tempfile::tempdir().unwrap();
    // The Worker starts only in a home that setup initialized.
    memnive::host_setup::bootstrap(home.path()).unwrap();
    for signal in [libc::SIGINT, libc::SIGTERM] {
        let mut child = ChildGuard(
            home_command(home.path(), &["__worker"])
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Ok(status) = worker_status(home.path()) {
                assert_eq!(status["state"], "ready", "{status}");
                break;
            }
            assert!(
                child.0.try_wait().unwrap().is_none(),
                "Worker exited before readiness"
            );
            assert!(Instant::now() < deadline, "Worker did not become ready");
            std::thread::sleep(Duration::from_millis(25));
        }
        assert_eq!(
            // SAFETY: this is the still-running child created above; no foreign PID.
            unsafe { libc::kill(child.0.id() as libc::pid_t, signal) },
            0
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(status) = child.0.try_wait().unwrap() {
                assert!(status.success(), "{status}");
                break;
            }
            assert!(
                Instant::now() < deadline,
                "Worker did not close after a signal"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        assert!(!paths.worker_lock.exists());
        assert!(!std::path::Path::new(&paths.worker_endpoint).exists());
    }
}

#[cfg(feature = "dashboard-http")]
#[tokio::test]
async fn dashboard_interrupt_closes_http_without_stopping_the_shared_worker() {
    use tokio::{io::AsyncBufReadExt, time::timeout};
    let home = tempfile::tempdir().unwrap();
    crate::worker_fixture::initialize_worker_home(home.path());
    let mut worker = memnive::Worker::start_initialized(home.path(), None)
        .await
        .unwrap();
    worker.listen().await.unwrap();
    for signal in [libc::SIGINT, libc::SIGTERM] {
        let mut child = tokio::process::Command::from(home_command(home.path(), &["dashboard"]))
            .args(["--http", "--port", "0"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut lines = tokio::io::BufReader::new(child.stdout.take().unwrap()).lines();
        let line = timeout(Duration::from_secs(10), lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(
            line.starts_with("Dashboard listening at http://127.0.0.1:"),
            "{line}"
        );
        assert_eq!(
            // SAFETY: the PID belongs to the running child whose readiness we read.
            unsafe { libc::kill(child.id().unwrap() as libc::pid_t, signal) },
            0
        );
        assert!(
            timeout(Duration::from_secs(5), child.wait())
                .await
                .unwrap()
                .unwrap()
                .success()
        );
        assert_eq!(worker.status().await.unwrap().state, "ready");
    }
    worker.shutdown().await.unwrap();
}

#[cfg(feature = "dashboard-http")]
#[tokio::test]
async fn dashboard_starts_a_stopped_worker_and_releases_it_to_idle_shutdown() {
    use tokio::{io::AsyncBufReadExt, time::timeout};
    let home = tempfile::tempdir().unwrap();
    memnive::host_setup::bootstrap(home.path()).unwrap();
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    assert!(!paths.worker_lock.exists());
    let mut child = tokio::process::Command::from(home_command(home.path(), &["dashboard"]))
        .args(["--http", "--port", "0"])
        .env("NODE_ENV", "test")
        .env("MEMNIVE_INTERNAL_IDLE_TIMEOUT_MS", "500")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut lines = tokio::io::BufReader::new(child.stdout.take().unwrap()).lines();
    let line = timeout(Duration::from_secs(10), lines.next_line())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(
        line.starts_with("Dashboard listening at http://127.0.0.1:"),
        "{line}"
    );
    tokio::time::sleep(Duration::from_millis(750)).await;
    assert!(
        paths.worker_lock.exists(),
        "Dashboard must keep its Worker alive"
    );
    assert_eq!(stop_worker(home.path())["state"], "stopping");
    timeout(Duration::from_secs(5), async {
        while paths.worker_lock.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the first Worker did not exit");
    super::dashboard_http::assert_cli_dashboard_can_read_work(
        line.strip_prefix("Dashboard listening at ").unwrap(),
    )
    .await;
    assert_eq!(
        // SAFETY: the PID belongs to the running child whose readiness we read.
        unsafe { libc::kill(child.id().unwrap() as libc::pid_t, libc::SIGTERM) },
        0
    );
    assert!(
        timeout(Duration::from_secs(5), child.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
    timeout(Duration::from_secs(5), async {
        while paths.worker_lock.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("Dashboard left a permanent Worker keepalive");
}

#[test]
fn launched_worker_takes_over_when_the_stopping_owner_releases_its_lock() {
    let home = tempfile::tempdir().unwrap();
    memnive::host_setup::bootstrap(home.path()).unwrap();
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    // Stands in for a Worker that has closed its listener but not yet exited.
    let owner = memnive::platform::WorkerLease::acquire(&paths).unwrap();
    let release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(3));
        drop(owner);
    });
    let started = Instant::now();
    let output = home_command(home.path(), &["worker", "start", "--yes", "--json"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    release.join().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(started.elapsed() >= Duration::from_secs(3));
    let output = home_command(home.path(), &["worker", "stop", "--yes", "--json"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    wait_for_stop(&paths);
}

fn wait_for_stop(paths: &PlatformPaths) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while paths.worker_lock.exists() {
        assert!(Instant::now() < deadline, "Worker did not exit after stop");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn home_command(home: &std::path::Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_memnive"));
    command.args(args).arg("--home").arg(home);
    command
}

fn stop_worker(home: &std::path::Path) -> serde_json::Value {
    let output = home_command(home, &["worker", "stop", "--yes", "--json"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}");
    let document: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(document["outcome"], "ok", "{stdout}");
    // `worker stop` answers before the Worker has released its database.
    wait_for_stop(&PlatformPaths::for_home(home).unwrap());
    document["data"].clone()
}

fn stop_was_requested(paths: &PlatformPaths) -> bool {
    std::fs::read_dir(paths.root.join("logs")).is_ok_and(|entries| {
        entries.flatten().any(|entry| {
            std::fs::read_to_string(entry.path())
                .is_ok_and(|text| text.contains("worker.stop_requested"))
        })
    })
}

#[test]
fn worker_stop_reports_stopped_without_starting_a_worker_in_either_home() {
    for initialized in [false, true] {
        let home = tempfile::tempdir().unwrap();
        if initialized {
            memnive::host_setup::bootstrap(home.path()).unwrap();
        }
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        assert_eq!(
            stop_worker(home.path()),
            serde_json::json!({"state":"stopped","activeRequestCount":0})
        );
        assert!(!paths.worker_lock.exists());
        assert!(!stop_was_requested(&paths));
        if !initialized {
            assert_eq!(std::fs::read_dir(home.path()).unwrap().count(), 0);
        }
    }
}

#[test]
fn worker_stop_waits_for_an_owner_that_does_not_answer() {
    let home = tempfile::tempdir().unwrap();
    memnive::host_setup::bootstrap(home.path()).unwrap();
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    // Stands in for a Worker that has closed its listener but not yet exited.
    let owner = memnive::platform::WorkerLease::acquire(&paths).unwrap();
    let release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(1));
        drop(owner);
    });
    let started = Instant::now();
    assert_eq!(
        stop_worker(home.path()),
        serde_json::json!({"state":"stopped","activeRequestCount":0})
    );
    release.join().unwrap();
    assert!(started.elapsed() >= Duration::from_secs(1));
    assert!(!paths.worker_lock.exists());
    assert!(!stop_was_requested(&paths));
}

const RESTART_KEY: &str = "MEMNIVE_TEST_RESTART_KEY";

fn restart_command(home: &std::path::Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_memnive"));
    command
        .args(args)
        .args(["--json", "--home"])
        .arg(home)
        .env("NODE_ENV", "test")
        .env("MEMNIVE_INTERNAL_IDLE_TIMEOUT_MS", "500")
        .env_remove("SHELL")
        .env_remove(RESTART_KEY)
        .stdin(Stdio::null());
    command
}

fn admin_output(command: &mut Command, exit: i32) -> serde_json::Value {
    let output = command.output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(exit),
        "{command:?}\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn worker_status(home: &std::path::Path) -> std::io::Result<serde_json::Value> {
    use memnive::ipc::WorkerIpcClient;
    use serde_json::json;
    let endpoint = memnive::ipc::WorkerEndpoint::for_home(home)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let request = async {
            let mut client = WorkerIpcClient::connect(&endpoint).await?;
            let hello = client
                .request(
                    "system.hello",
                    json!({"client":{"kind":"cli"},"connectionKind":"global-admin","protocolVersion":1}),
                    &uuid::Uuid::now_v7().to_string(),
                )
                .await?;
            assert_eq!(hello["result"]["connectionKind"], "global-admin", "{hello}");
            let status = client
                .request("admin.worker.status", json!({}), &uuid::Uuid::now_v7().to_string())
                .await?;
            assert_eq!(status["result"]["ok"], true, "{status}");
            Ok(status["result"]["value"].clone())
        };
        tokio::time::timeout(Duration::from_secs(2), request)
            .await
            .map_err(std::io::Error::other)?
    })
}

struct RestartHome(tempfile::TempDir);

impl RestartHome {
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        memnive::host_setup::bootstrap(home.path()).unwrap();
        Self(home)
    }

    fn admin(&self, args: &[&str]) -> Command {
        restart_command(self.0.path(), args)
    }

    fn assert_worker_stays_running_and_stops(&self, pid: &serde_json::Value) {
        std::thread::sleep(Duration::from_millis(1500));
        let status = worker_status(self.0.path()).unwrap();
        assert_eq!(status["state"], "ready", "{status}");
        assert_eq!(&status["processId"], pid, "{status}");
        assert_eq!(stop_worker(self.0.path())["state"], "stopping");
        let paths = PlatformPaths::for_home(self.0.path()).unwrap();
        wait_for_stop(&paths);
    }
}

impl Drop for RestartHome {
    fn drop(&mut self) {
        let paths = PlatformPaths::for_home(self.0.path()).unwrap();
        if paths.worker_lock.exists() {
            let _ = self.admin(&["worker", "stop", "--yes"]).output();
        }
    }
}

#[test]
fn worker_uses_login_profile_for_missing_provider_credentials() {
    let export = format!("export {RESTART_KEY}=synthetic-key\n");
    let mut cases = vec![
        ("/bin/sh", Vec::new(), false),
        // A startup file that logs the session must not log the key.
        (
            "/bin/sh",
            vec![(".profile", format!("exec >> ~/session.log\n{export}"))],
            true,
        ),
    ];
    if std::path::Path::new("/bin/bash").is_file() {
        cases.extend([
            (
                "/bin/bash",
                vec![
                    (".bash_profile", "# Does not source .bashrc\n".to_owned()),
                    (".bashrc", export.clone()),
                ],
                true,
            ),
            // The login profile replaces the unusable key from .bashrc.
            (
                "/bin/bash",
                vec![
                    (".bash_profile", format!(". ~/.bashrc\n{export}")),
                    (".bashrc", format!("export {RESTART_KEY}=$'un\\nusable'\n")),
                ],
                true,
            ),
        ]);
    }

    for (shell, files, exported) in cases {
        let home = RestartHome::new();
        for (name, contents) in files {
            std::fs::write(home.0.path().join(name), contents).unwrap();
        }
        let output = admin_output(
            home.admin(&[
                "provider",
                "add",
                "--generation",
                "--model",
                "gpt-6-luna",
                "--provider-id",
                "profile",
                "--credential-env",
                RESTART_KEY,
                "--yes",
            ])
            .env("HOME", home.0.path())
            .env("SHELL", shell)
            .env_remove(RESTART_KEY)
            .env_remove("ENV"),
            0,
        );
        if exported {
            assert_eq!(output["issues"], serde_json::json!([]));
        } else {
            assert_eq!(output["issues"][0]["code"], "CREDENTIAL_MISSING");
        }
        let log = std::fs::read_to_string(home.0.path().join("session.log")).unwrap_or_default();
        assert!(!log.contains("synthetic-key"));
    }
}

#[test]
fn cli_worker_restart_replaces_the_process_and_inherits_the_cli_credential() {
    let home = RestartHome::new();
    let before = admin_output(&mut home.admin(&["worker", "start", "--yes"]), 0);
    let register = |id| {
        home.admin(&[
            "provider",
            "add",
            "--generation",
            "--model",
            "gpt-6-luna",
            "--provider-id",
            id,
            "--credential-env",
            RESTART_KEY,
            "--yes",
        ])
    };
    assert_eq!(
        admin_output(&mut register("before"), 0)["issues"][0]["code"],
        "CREDENTIAL_MISSING"
    );

    let after = admin_output(
        home.admin(&["worker", "restart", "--yes"])
            .env(RESTART_KEY, "synthetic-key"),
        0,
    );
    assert_eq!(after["outcome"], "ok", "{after}");
    assert_eq!(after["data"]["state"], "ready", "{after}");
    assert!(after["data"]["processId"].is_u64(), "{after}");
    assert_ne!(after["data"]["processId"], before["data"]["processId"]);
    assert!(after["data"]["activeRequestCount"].is_u64(), "{after}");
    assert_eq!(after["issues"], serde_json::json!([]));
    let status = worker_status(home.0.path()).unwrap();
    assert_eq!(status["processId"], after["data"]["processId"], "{status}");
    assert_eq!(
        admin_output(&mut register("after"), 0)["issues"],
        serde_json::json!([])
    );
    home.assert_worker_stays_running_and_stops(&after["data"]["processId"]);
}

#[test]
fn cli_worker_restart_keeps_success_when_credential_check_is_unavailable() {
    let home = RestartHome::new();
    let paths = PlatformPaths::for_home(home.0.path()).unwrap();
    std::fs::write(paths.root.join("config.json"), b"{").unwrap();

    let result = admin_output(&mut home.admin(&["worker", "restart", "--yes"]), 0);
    assert_eq!(result["outcome"], "ok", "{result}");
    assert_eq!(result["data"]["state"], "ready", "{result}");
    assert_eq!(result["issues"].as_array().unwrap().len(), 1, "{result}");
    let issue = &result["issues"][0];
    assert_eq!(issue["severity"], "warning", "{issue}");
    assert_eq!(issue["code"], "CREDENTIAL_CHECK_UNAVAILABLE", "{issue}");
    assert!(
        issue["message"]
            .as_str()
            .unwrap()
            .contains("memnive worker restart")
    );
}

#[test]
fn cli_worker_restart_starts_and_keeps_alive_a_worker_when_stopped() {
    let home = RestartHome::new();
    let before = admin_output(&mut home.admin(&["status"]), 0);
    assert_eq!(before["data"]["workerState"], "stopped", "{before}");
    let restarted = admin_output(&mut home.admin(&["worker", "restart", "--yes"]), 0);
    assert_eq!(restarted["data"]["state"], "ready", "{restarted}");
    home.assert_worker_stays_running_and_stops(&restarted["data"]["processId"]);
}

#[test]
fn cli_worker_restart_warns_once_for_selected_credentials_missing_in_the_worker() {
    const VECTOR_KEY: &str = "MEMNIVE_TEST_RESTART_VECTOR_KEY";
    let home = RestartHome::new();
    admin_output(&mut home.admin(&["worker", "start", "--yes"]), 0);
    for (flags, id, credential) in [
        (
            &["--generation", "--model", "gpt-6-luna"][..],
            "restart-generation",
            RESTART_KEY,
        ),
        (
            &[
                "--vector",
                "--endpoint",
                "http://127.0.0.1:1/embeddings",
                "--model-id",
                "example",
                "--dimensions",
                "2",
                "--max-chars",
                "1000",
            ][..],
            "restart-vector",
            VECTOR_KEY,
        ),
    ] {
        let mut args = vec![
            "provider",
            "add",
            "--yes",
            "--provider-id",
            id,
            "--credential-env",
            credential,
        ];
        args.extend(flags);
        let result = admin_output(&mut home.admin(&args), 0);
        assert_eq!(result["data"]["providerId"], id, "{result}");
    }
    admin_output(
        &mut home.admin(&[
            "provider",
            "select",
            "--yes",
            "--generation",
            "restart-generation",
            "--vector",
            "restart-vector",
        ]),
        0,
    );
    // Nonempty but unusable as API keys, regardless of the Worker environment.
    let restart = || home.admin(&["worker", "restart", "--yes"]);
    let after = admin_output(restart().env(RESTART_KEY, " ").env(VECTOR_KEY, " "), 0);
    let issues = after["issues"].as_array().unwrap();
    assert_eq!(issues.len(), 1, "{after}");
    assert_eq!(issues[0]["code"], "CREDENTIAL_UNUSABLE");
    assert_eq!(issues[0]["severity"], "warning");
    let message = issues[0]["message"].as_str().unwrap();
    for text in [RESTART_KEY, VECTOR_KEY, "memnive worker restart"] {
        assert!(message.contains(text), "{message}");
    }
    let after = admin_output(restart().env_remove(VECTOR_KEY), 0);
    assert_eq!(after["issues"], serde_json::json!([]));
}

#[test]
fn cli_worker_restart_in_an_uninitialized_home_matches_start_and_writes_nothing() {
    let home = tempfile::tempdir().unwrap();
    let start = admin_output(
        &mut restart_command(home.path(), &["worker", "start", "--yes"]),
        2,
    );
    let restart = admin_output(
        &mut restart_command(home.path(), &["worker", "restart", "--yes"]),
        2,
    );
    for field in ["outcome", "data", "issues"] {
        assert_eq!(restart[field], start[field]);
    }
    assert_eq!(restart["issues"][0]["code"], "DATABASE_NOT_INITIALIZED");
    assert_eq!(std::fs::read_dir(home.path()).unwrap().count(), 0);
}

#[test]
fn backup_restore_requires_matching_confirmation_and_accepts_input_confirmation() {
    let home = RestartHome::new();
    let run = |args: &[&str], status| admin_output(&mut home.admin(args), status);
    let name = "project";
    run(&["admin", "scope", "create", "--name", name, "--yes"], 0);
    let created = run(&["admin", "backup", "create", "--yes"], 0);
    let backup_id = created["data"]["backupId"].as_str().unwrap();
    assert_eq!(created["data"]["format"], "local-bundle");
    assert_eq!(created["data"]["personaCount"], 0);
    assert_eq!(
        run(&["admin", "backup", "ls"], 0)["data"]["items"][0],
        created["data"]
    );
    assert_eq!(
        run(&["admin", "backup", "show", backup_id], 0)["data"],
        created["data"]
    );
    run(&["admin", "scope", "delete", name, "--confirm", name], 0);
    let preview = run(&["admin", "backup", "restore", backup_id, "--dry-run"], 0);
    let plan = &preview["data"];
    assert_eq!(plan["status"], "planned");
    assert_eq!(plan["restoredPersonas"], serde_json::json!([]));
    assert_eq!(plan["manifestDigest"].as_str().unwrap().len(), 64);
    let refused = run(
        &[
            "admin",
            "backup",
            "restore",
            backup_id,
            "--discard-personas",
            "--dry-run",
        ],
        2,
    );
    assert!(refused.to_string().contains("legacy database backups"));
    let stale = serde_json::json!({"backupId":backup_id,"confirmedBackupId":backup_id,
        "expectedConfigRevision":plan["configRevision"],"confirmedManifestDigest":"0".repeat(64)});
    run(
        &["admin", "backup", "restore", "--input", &stale.to_string()],
        2,
    );

    let missing = run(&["admin", "backup", "restore", backup_id], 2);
    assert_eq!(missing["issues"][0]["code"], "CONFIRMATION_REQUIRED");

    let wrong_id = uuid::Uuid::now_v7().to_string();
    let mismatch = run(
        &[
            "admin",
            "backup",
            "restore",
            backup_id,
            "--confirm",
            &wrong_id,
        ],
        2,
    );
    assert_eq!(mismatch["issues"][0]["code"], "CONFIRMATION_REQUIRED");
    let missing_scope = run(&["admin", "scope", "show", name], 2);
    assert_eq!(missing_scope["issues"][0]["code"], "NOT_FOUND");

    let restored = run(
        &[
            "admin",
            "backup",
            "restore",
            backup_id,
            "--confirm",
            backup_id,
        ],
        0,
    );
    assert_eq!(restored["data"]["status"], "restored");
    assert_eq!(
        run(&["admin", "scope", "show", name], 0)["data"]["name"],
        name
    );

    run(&["admin", "scope", "delete", name, "--confirm", name], 0);
    let input = serde_json::json!({
        "backupId": backup_id,
        "confirmedBackupId": backup_id
    })
    .to_string();
    let restored = run(&["admin", "backup", "restore", "--input", &input], 0);
    assert_eq!(restored["data"]["status"], "restored");
}

#[test]
fn scope_create_log_of_reports_the_generated_name_and_leaves_capture_off() {
    let home = RestartHome::new();
    let run = |args: &[&str], status| admin_output(&mut home.admin(args), status);
    let main = run(
        &["admin", "scope", "create", "--name", "project", "--yes"],
        0,
    );
    let id = main["data"]["scopeId"].as_str().unwrap();
    let created = run(
        &["admin", "scope", "create", "--log-of", "project", "--yes"],
        0,
    );
    let name = created["data"]["name"].as_str().unwrap();
    let log = run(&["admin", "scope", "show", name], 0);
    assert_eq!(log["data"]["scopeId"], created["data"]["scopeId"]);
    assert_eq!(log["data"]["logOf"], id);
    assert_eq!(log["data"]["allowCapture"], false);
    let duplicate = run(&["admin", "scope", "create", "--log-of", id, "--yes"], 2);
    assert_eq!(duplicate["issues"][0]["category"], "CONFLICT");
}

#[test]
fn scoped_cli_resolves_names_and_purges_only_after_name_confirmation() {
    let home = RestartHome::new();
    let run = |args: &[&str], status| admin_output(&mut home.admin(args), status);
    let name = "project";
    let created = run(&["admin", "scope", "create", "--name", name, "--yes"], 0);
    let id = created["data"]["scopeId"].as_str().unwrap();
    assert_eq!(
        run(&["admin", "scope", "show", name], 0)["data"]["scopeId"],
        id
    );
    let purge = ["admin", "data", "purge", "--scope", name];
    assert_eq!(
        run(&[&purge[..], &["--dry-run"]].concat(), 0)["data"]["scopeId"],
        id
    );
    for args in [purge.to_vec(), [&purge[..], &["--confirm", id]].concat()] {
        let error = run(&args, 2);
        assert_eq!(error["issues"][0]["category"], "FAILED_PRECONDITION");
        assert_eq!(error["issues"][0]["code"], "CONFIRMATION_REQUIRED");
    }
    let result = run(&[&purge[..], &["--confirm", name]].concat(), 0);
    assert_eq!(result["data"]["scopeId"], id);
    assert_eq!(result["data"]["status"], "purged");
    let input = serde_json::json!({"scopeId":id,"confirmedScopeId":id}).to_string();
    assert_eq!(
        run(&["admin", "data", "purge", "--input", &input], 0)["data"]["status"],
        "purged"
    );
    let raw_name = serde_json::json!({"scopeId":name}).to_string();
    assert_eq!(
        run(&["admin", "scope", "show", "--input", &raw_name], 64)["issues"][0]["code"],
        "INVALID_ARGUMENT"
    );
    let missing = run(&["admin", "scope", "show", "missing"], 2);
    assert_eq!(missing["issues"][0]["code"], "NOT_FOUND");
    assert_eq!(
        missing["issues"][0]["message"],
        "No Scope is named missing."
    );
    let unknown = uuid::Uuid::new_v4().to_string();
    assert_eq!(
        run(&["admin", "scope", "show", &unknown], 2)["issues"][0]["code"],
        "NOT_FOUND"
    );
}

#[test]
fn stopped_relay_status_skips_local_storage() {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let home = tempfile::tempdir().unwrap();
    memnive::host_setup::bootstrap(home.path()).unwrap();
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    let settings = serde_json::json!({"schemaVersion":1,"upstream":{"host":"127.0.0.1","port":1,"registrationId":uuid::Uuid::now_v7(),"token":"a".repeat(64)}});
    let mut file = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(paths.root.join("worker.v1.json"))
        .unwrap();
    file.write_all(settings.to_string().as_bytes()).unwrap();
    drop(file);
    let local = admin_output(
        &mut home_command(home.path(), &["worker", "status", "--json"]),
        0,
    );
    assert_eq!(local["data"]["state"], "stopped");
    for args in [&["status"][..], &["status", "--diagnose"]] {
        let output = home_command(home.path(), args)
            .current_dir(home.path())
            .env("HOME", home.path())
            .output()
            .unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(
            output.status.success(),
            "{stdout} {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            stdout.contains("Local Worker:") && stdout.contains("stopped"),
            "{stdout}"
        );
        assert!(
            stdout.contains("Upstream:") && stdout.contains("unchecked"),
            "{stdout}"
        );
        assert!(stdout.contains("registered, online"), "{stdout}");
        assert!(!stdout.contains(paths.database.to_str().unwrap()));
        assert!(!stdout.contains(&"a".repeat(64)));
        assert!(!paths.worker_endpoint.exists());
    }
}

#[test]
fn remote_join_and_leave_keep_pending_captures_until_explicit_discard() {
    use memnive::capture::{Content, PermissionSource, Record, Store};
    use std::io::Write;

    let port = std::net::TcpListener::bind(("127.0.0.1", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
        .to_string();
    let server = tempfile::tempdir().unwrap();
    let terminal = tempfile::tempdir().unwrap();
    for home in [&server, &terminal] {
        memnive::host_setup::bootstrap(home.path()).unwrap();
    }
    let paths = PlatformPaths::for_home(terminal.path()).unwrap();
    let store = || Store::for_home(terminal.path()).unwrap();
    let pending = || store().pending().unwrap().captures;
    // Unreadable directory settings hold a capture until they are repaired.
    let directories = paths.root.join("directories.v1.json");
    let hold = || {
        std::fs::write(&directories, "{").unwrap();
        let access = memnive_protocol::access::MemoryAccess {
            read_scopes: vec!["archive".into()],
            capture_scope: Some("archive".into()),
            ..Default::default()
        };
        let queued = store()
            .enqueue(
                PermissionSource::MemniveDirectories,
                &serde_json::json!({"client":{"adapterId":"personal:directory"},"memoryAccess":access}),
                &Record {
                    source: "claude-code".into(),
                    directory: terminal.path().canonicalize().unwrap().to_str().unwrap().into(),
                    session: "pending".into(),
                    turn: "turn".into(),
                    body: Content::User {
                        content: "held".into(),
                    },
                },
            )
            .unwrap();
        assert_eq!(queued["status"], "queued");
    };
    let create_log = |home: &tempfile::TempDir| {
        let run = |args: &[&str]| {
            admin_output(
                home_command(home.path(), args)
                    .args(["--yes", "--json"])
                    .current_dir(home.path()),
                0,
            )
        };
        run(&["install", "--agent", "gemini"]);
        let created = run(&["init", "--scope-name", "work"]);
        let log = created["data"]["access"]["captureScope"].as_str().unwrap();
        run(&["admin", "scope", "update", log, "--name", "archive"]);
    };
    // Only the deliberately held captures should hit the stall timeout.
    let stalled = |args: &[&str]| {
        let mut command = home_command(terminal.path(), args);
        command
            .env("NODE_ENV", "test")
            .env("MEMNIVE_INTERNAL_DRAIN_TIMEOUT_MS", "500");
        command
    };
    let blocked = |args: &[&str]| {
        let result = admin_output(stalled(args).stdin(Stdio::null()), 78);
        assert_eq!(result["issues"][0]["category"], "FAILED_PRECONDITION");
        assert!(
            result["issues"][0]["message"]
                .as_str()
                .unwrap()
                .contains("1 pending capture")
        );
        assert_eq!(pending(), 1);
    };
    let join = [
        "remote",
        "join",
        "--host",
        "127.0.0.1",
        "--port",
        &port,
        "--code-stdin",
        "--no-upload",
        "--yes",
        "--json",
    ];
    let missing = admin_output(home_command(terminal.path(), &join[..7]).arg("--json"), 64);
    assert!(
        missing["issues"][0]["message"]
            .as_str()
            .unwrap()
            .contains("--no-upload")
    );
    assert!(memnive::WorkerSettings::read(&paths).unwrap().is_none());
    admin_output(
        &mut home_command(
            server.path(),
            &["remote", "serve", "--port", &port, "--json"],
        ),
        0,
    );
    let response = admin_output(
        &mut home_command(server.path(), &["remote", "code", "--json"]),
        0,
    );
    create_log(&server);
    create_log(&terminal);
    hold();
    // Keep the default drain window here so the Worker has full time to attempt delivery.
    let mut child = home_command(terminal.path(), &join)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(
        child.stdin.take().unwrap(),
        "{}",
        response["data"]["code"].as_str().unwrap()
    )
    .unwrap();
    let output = child.wait_with_output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(78),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("1 pending capture"));
    assert_eq!(pending(), 1);
    let registered = memnive::WorkerSettings::read(&paths).unwrap().unwrap();
    assert!(registered.registration().is_some() && !registered.is_client());
    std::fs::remove_file(&directories).unwrap();
    admin_output(
        &mut home_command(
            terminal.path(),
            &["remote", "online", "--no-upload", "--yes", "--json"],
        ),
        0,
    );
    assert_eq!(pending(), 0);
    let created = admin_output(
        &mut home_command(
            terminal.path(),
            &[
                "admin", "scope", "create", "--name", "upstream", "--yes", "--json",
            ],
        ),
        0,
    );
    for scope in ["upstream", created["data"]["scopeId"].as_str().unwrap()] {
        let status = admin_output(
            &mut home_command(terminal.path(), &["status", "--scope", scope, "--json"]),
            0,
        );
        assert_eq!(status["data"]["upstream"]["state"], "connected");
    }
    let status = |mode: &str| {
        for args in [
            &["status", "--json"][..],
            &["status", "--diagnose", "--json"],
        ] {
            let output = home_command(terminal.path(), args).output().unwrap();
            let response: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(
                response["data"]["remote"],
                serde_json::json!({"registered":true,"mode":mode}),
                "{response}"
            );
        }
    };
    status("online");
    hold();
    blocked(&["remote", "leave", "--yes", "--json"]);
    stop_worker(server.path());
    let offline = ["remote", "offline", "--no-download", "--yes", "--json"];
    blocked(&offline);
    assert!(
        memnive::WorkerSettings::read(&paths)
            .unwrap()
            .unwrap()
            .is_client()
    );
    admin_output(stalled(&offline).arg("--keep-pending"), 0);
    assert_eq!(pending(), 0);
    status("offline");
    stop_worker(terminal.path());
    status("offline");
    admin_output(
        &mut home_command(terminal.path(), &["worker", "start", "--yes", "--json"]),
        0,
    );
    status("offline");
    admin_output(
        &mut home_command(
            terminal.path(),
            &["remote", "serve", "--port", &port, "--json"],
        ),
        78,
    );
    let online = ["remote", "online", "--no-upload", "--yes", "--json"];
    admin_output(&mut home_command(terminal.path(), &online), 78);
    status("offline");
    admin_output(
        &mut home_command(server.path(), &["worker", "start", "--yes", "--json"]),
        0,
    );
    admin_output(&mut home_command(terminal.path(), &online), 0);
    status("online");
    assert_eq!(pending(), 1);
    admin_output(stalled(&offline).arg("--keep-pending"), 0);
    let blocked = admin_output(
        &mut home_command(terminal.path(), &["remote", "leave", "--yes", "--json"]),
        78,
    );
    assert!(
        blocked["issues"][0]["message"]
            .as_str()
            .unwrap()
            .contains("1 pending capture")
    );
    let left = admin_output(
        &mut home_command(
            terminal.path(),
            &["remote", "leave", "--yes", "--discard-pending", "--json"],
        ),
        0,
    );
    assert_eq!(left["issues"][0]["code"], "DISCARD_PENDING");
    assert_eq!(pending(), 0);
    assert!(memnive::WorkerSettings::read(&paths).unwrap().is_none());
    stop_worker(terminal.path());
    stop_worker(server.path());
}

async fn failing_upstream(mut stream: tokio::net::TcpStream, state: &str) -> std::io::Result<()> {
    use memnive_protocol::{error::RpcError, frame::encode_frame};
    use serde_json::{Value, json};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    async fn read(stream: &mut tokio::net::TcpStream) -> std::io::Result<Value> {
        let len = stream.read_u32().await?;
        assert!(len <= 65536);
        let mut bytes = vec![0; len as usize];
        stream.read_exact(&mut bytes).await?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    let mut version = read(&mut stream).await?;
    if state == "incompatible" {
        version["contract"] = json!("different");
    }
    stream.write_all(&encode_frame(&version)?).await?;
    if state == "incompatible" {
        return Ok(());
    }
    let handshake = read(&mut stream).await?;
    let reply = if state == "rejected" {
        json!({"type":"rejected"})
    } else if handshake["type"] == "register" {
        json!({"type":"registered","databaseId":uuid::Uuid::new_v4(),"registrationId":uuid::Uuid::now_v7(),"token":"a".repeat(64)})
    } else {
        json!({"type":"accepted","databaseId":uuid::Uuid::new_v4()})
    };
    stream.write_all(&encode_frame(&reply)?).await?;
    if reply["type"] == "accepted" {
        let frame = read(&mut stream).await?;
        let reply = if handshake["type"] == "worker" {
            json!({"type":"policy","scopes":[]})
        } else {
            let hello = &frame["request"];
            let value = RpcError::internal().response(&hello["id"], Some(&hello["requestId"]));
            json!({"type":"response","closed":true,"value":value})
        };
        stream.write_all(&encode_frame(&reply)?).await?;
    }
    Ok(())
}

#[tokio::test]
async fn relay_join_keeps_registration_offline_on_hello_error_and_failed_diagnosis_warns() {
    for state in ["unreachable", "rejected", "incompatible"] {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let _ = failing_upstream(stream, state).await;
                });
            }
        });
        tokio::task::spawn_blocking(move || check_failed_relay(port, state))
            .await
            .unwrap();
        server.abort();
    }
}

fn check_failed_relay(port: u16, state: &str) {
    use std::{io::Write, os::unix::fs::OpenOptionsExt};
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    memnive::host_setup::bootstrap(home).unwrap();
    let paths = PlatformPaths::for_home(home).unwrap();
    if state == "unreachable" {
        let mut child = home_command(
            home,
            &[
                "remote",
                "join",
                "--host",
                "127.0.0.1",
                "--port",
                &port.to_string(),
                "--code-stdin",
                "--no-upload",
                "--yes",
                "--json",
            ],
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
        writeln!(child.stdin.take().unwrap(), "{}", "a".repeat(32)).unwrap();
        let output = child.wait_with_output().unwrap();
        assert_eq!(
            output.status.code(),
            Some(78),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("verify the upstream Worker"));
        let settings = memnive::WorkerSettings::read(&paths).unwrap().unwrap();
        assert!(settings.registration().is_some() && !settings.is_client());
        memnive::WorkerSettings::replace(&paths, None).unwrap();
    }
    let settings = serde_json::json!({"schemaVersion":1,"upstream":{"host":"127.0.0.1","port":port,"registrationId":uuid::Uuid::now_v7(),"token":"a".repeat(64)}});
    std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(paths.root.join("worker.v1.json"))
        .unwrap()
        .write_all(settings.to_string().as_bytes())
        .unwrap();
    admin_output(
        &mut home_command(home, &["worker", "start", "--yes", "--json"]),
        0,
    );
    admin_output(&mut home_command(home, &["worker", "status", "--json"]), 0);
    let diagnosis = admin_output(
        &mut home_command(home, &["status", "--diagnose", "--json"]),
        1,
    );
    assert_eq!(diagnosis["outcome"], "warning");
    assert_eq!(diagnosis["data"]["upstream"]["state"], state);
    admin_output(
        &mut home_command(home, &["remote", "leave", "--yes", "--json"]),
        0,
    );
    assert!(memnive::WorkerSettings::read(&paths).unwrap().is_none());
    stop_worker(home);
}

#[test]
fn remote_upload_reviews_pairs_preserves_permissions_and_skips_forgotten_memories() {
    use memnive::{WorkerSettings, transfer_ledger::TransferLedger};
    use memnive_core::{
        Cancel, ConversationId, Core, EnvironmentId, EnvironmentInfo, SaveInput, ScopeId,
    };
    use serde_json::json;
    use std::io::Write;
    use uuid::Uuid;

    let port = std::net::TcpListener::bind(("127.0.0.1", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
        .to_string();
    let server = tempfile::tempdir().unwrap();
    let terminal = tempfile::tempdir().unwrap();
    for home in [&server, &terminal] {
        memnive::host_setup::bootstrap(home.path()).unwrap();
    }
    let paths = PlatformPaths::for_home(terminal.path()).unwrap();
    let upstream = PlatformPaths::for_home(server.path()).unwrap();
    let cancel = Cancel::new();
    let environment_id = EnvironmentId::from_bytes([8; 16]);
    let conversation = ConversationId::from_bytes(*Uuid::new_v4().as_bytes());
    let save = |core: &Core, scope_id, body: &str| {
        core.save(
            &SaveInput {
                scope_id,
                environment_id,
                body: body.into(),
                speaker: None,
                source_tag: None,
                conversation_id: Some(conversation),
                time_zone: Some("UTC".into()),
                occurred_at: Some(12345),
                dedupe_key: None,
            },
            &cancel,
        )
        .unwrap()
    };
    std::fs::create_dir_all(paths.database.parent().unwrap()).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(
        paths.database.parent().unwrap(),
        std::fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    let core = Core::open(&paths.database).unwrap();
    core.register_environment(
        environment_id,
        &EnvironmentInfo {
            name: "Other".into(),
            os: "Linux".into(),
            os_version: "1".into(),
        },
        &cancel,
    )
    .unwrap();
    let main = core.create_scope("local", &[], &[], &cancel).unwrap();
    let log = core.create_scope("archive", &[], &[], &cancel).unwrap();
    let existing = core.create_scope("same", &[], &[], &cancel).unwrap();
    save(&core, log, "captured");
    save(&core, existing, "manual");
    drop(core);
    let config = paths.root.join("config.json");
    let mut value: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
    value["scopePermissions"] = json!({
        (main.to_string()):{"allowGeneration":true},
        (log.to_string()):{"logOf":main.to_string(),"allowCapture":true,"allowEmbedding":true},
        (existing.to_string()):{"allowGeneration":true}
    });
    std::fs::write(config, value.to_string()).unwrap();
    let run =
        |args: &[&str]| admin_output(&mut home_command(server.path(), args), 0)["data"].clone();
    run(&["remote", "serve", "--port", &port, "--json"]);
    let same = run(&[
        "admin", "scope", "create", "--name", "same", "--yes", "--json",
    ]);
    let code = run(&["remote", "code", "--json"]);
    let mut child = home_command(
        terminal.path(),
        &[
            "remote",
            "join",
            "--host",
            "127.0.0.1",
            "--port",
            &port,
            "--code-stdin",
            "--upload",
            "--map",
            "local=new",
            "--yes",
            "--json",
        ],
    )
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .spawn()
    .unwrap();
    writeln!(
        child.stdin.take().unwrap(),
        "{}",
        code["code"].as_str().unwrap()
    )
    .unwrap();
    let output = child.wait_with_output().unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    let notice = concat!(
        "2 local memories to upload.\n",
        "No transfer history for this upstream database. ",
        "All local memories are candidates, including memories forgotten upstream.\n"
    );
    assert!(
        stderr.contains(&format!(
            "Registered. If this stops before going online, run memnive remote online.\n{notice}"
        )),
        "{stderr}"
    );
    let message = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(64), "{message}");
    assert!(
        message.contains(&existing.to_string())
            && message.contains(same["scopeId"].as_str().unwrap()),
        "{message}"
    );
    assert!(!WorkerSettings::read(&paths).unwrap().unwrap().is_client());
    assert!(!paths.root.join("worker-transfers.v1.sqlite").exists());
    assert_eq!(
        run(&["admin", "scope", "ls", "--json"])["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let online = ["remote", "online", "--upload", "--yes", "--json"];
    let output = home_command(terminal.path(), &online)
        .args(["--map", "local=new", "--map", "same=same"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    let lines = result["data"]["upload"]["destinations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|line| line.as_str().unwrap())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(stderr.contains(&format!("{notice}{lines}\n")), "{stderr}");
    let report = &result["data"]["upload"];
    assert_eq!(report["saved"], 2, "{result}");
    assert!(
        report["reason"]
            .as_str()
            .unwrap()
            .contains("No transfer history")
    );
    let show = |name| run(&["admin", "scope", "show", name, "--json"]);
    assert_eq!(show("same")["allowGeneration"], false);
    let created = show("local");
    assert_eq!(created["allowGeneration"], true);
    let archive = show("archive");
    assert_eq!(archive["logOf"], created["scopeId"]);
    assert_eq!(archive["allowCapture"], true);
    assert_eq!(archive["allowEmbedding"], true);
    let database = WorkerSettings::read(&paths)
        .unwrap()
        .unwrap()
        .upstream_database_id()
        .unwrap();
    let ledger = TransferLedger::open(&paths, database).unwrap();
    assert_eq!(
        ledger
            .scope(Uuid::from_bytes(*log.as_bytes()))
            .unwrap()
            .unwrap()
            .to_string(),
        archive["scopeId"]
    );
    drop(ledger);
    let settings = WorkerSettings::read(&paths).unwrap().unwrap();
    let partial = paths
        .root
        .join(format!("download-{}", settings.registration().unwrap()));
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&partial)
            .unwrap();
    }
    admin_output(
        &mut home_command(
            terminal.path(),
            &["remote", "offline", "--no-download", "--yes", "--json"],
        ),
        0,
    );
    assert!(!partial.exists());
    stop_worker(server.path());
    let core = Core::open(&upstream.database).unwrap();
    let id: ScopeId = archive["scopeId"].as_str().unwrap().parse().unwrap();
    let page = core.export_memories(id, 10, None, &cancel).unwrap();
    let row = &page.memories[0];
    assert_eq!(row.attributes.conversation_id, Some(conversation));
    assert_eq!(row.attributes.environment_id, environment_id);
    core.forget(id, &[row.attributes.input_id], &cancel)
        .unwrap();
    drop(core);
    run(&["worker", "start", "--yes", "--json"]);
    stop_worker(terminal.path());
    let core = Core::open(&paths.database).unwrap();
    save(&core, log, "later");
    drop(core);
    let retry = admin_output(&mut home_command(terminal.path(), &online), 0);
    assert_eq!(retry["data"]["upload"]["candidates"], 1);
    assert_eq!(retry["data"]["upload"]["saved"], 1);
    stop_worker(terminal.path());
    stop_worker(server.path());
    let core = Core::open(&upstream.database).unwrap();
    let page = core.export_memories(id, 10, None, &cancel).unwrap();
    assert_eq!(page.memories.len(), 1);
    assert_eq!(page.memories[0].body, "later");
}

#[test]
fn remote_download_switches_the_cli_and_keeps_a_restorable_backup() {
    use std::io::Write;
    let server = tempfile::tempdir().unwrap();
    let terminal = tempfile::tempdir().unwrap();
    for home in [&server, &terminal] {
        memnive::host_setup::bootstrap(home.path()).unwrap();
    }
    let port = std::net::TcpListener::bind(("127.0.0.1", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
        .to_string();
    let run = |home: &tempfile::TempDir, args: &[&str]| {
        admin_output(
            home_command(home.path(), args)
                .arg("--json")
                .current_dir(home.path()),
            0,
        )["data"]
            .clone()
    };
    std::fs::write(
        server.path().join("seed.json"),
        r#"{"name":"yuki","profile":"star","beliefs":[]}"#,
    )
    .unwrap();
    run(
        &server,
        &["persona", "create", "yuki", "--seed", "seed.json", "--yes"],
    );
    let local = run(
        &terminal,
        &["admin", "scope", "create", "--name", "before", "--yes"],
    );
    run(&server, &["remote", "serve", "--port", &port]);
    let remote = run(
        &server,
        &["admin", "scope", "create", "--name", "after", "--yes"],
    );
    let code = run(&server, &["remote", "code"]);
    let mut child = home_command(
        terminal.path(),
        &[
            "remote",
            "join",
            "--host",
            "127.0.0.1",
            "--port",
            &port,
            "--code-stdin",
            "--no-upload",
            "--yes",
            "--json",
        ],
    )
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .spawn()
    .unwrap();
    writeln!(
        child.stdin.take().unwrap(),
        "{}",
        code["code"].as_str().unwrap()
    )
    .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(
        String::from_utf8(output.stderr).unwrap(),
        "Registered. If this stops before going online, run memnive remote online.\n"
    );
    run(
        &terminal,
        &["persona", "use", "yuki", "--directory", "--yes"],
    );
    let download = home_command(
        terminal.path(),
        &["remote", "offline", "--download", "--yes", "--json"],
    )
    .output()
    .unwrap();
    let stderr = String::from_utf8(download.stderr).unwrap();
    assert!(download.status.success(), "{stderr}");
    let lines: Vec<_> = stderr.lines().collect();
    assert!(lines[0].starts_with("Upstream database: "), "{stderr}");
    assert_eq!(
        lines[1],
        "0 local memories have not been uploaded. Backing up the local database and Scope permissions before replacement."
    );
    assert_eq!(lines[2], "Creating and compressing upstream snapshot…");
    assert!(lines[3].starts_with("Downloaded 0/"), "{stderr}");
    assert_eq!(
        lines.last(),
        Some(&"Verifying SHA-256 and preparing the local database…")
    );
    let response: serde_json::Value = serde_json::from_slice(&download.stdout).unwrap();
    let changed = &response["data"];
    assert_eq!(changed["mode"], "offline");
    let status = run(&terminal, &["persona", "status"]);
    assert_eq!(status["selected"], "yuki");
    assert_eq!(status["reason"], "disabled");
    let backup = changed["preRestoreBackupId"].as_str().unwrap();
    let check = |name: &str, id: &serde_json::Value| {
        let shown = run(&terminal, &["admin", "scope", "show", name]);
        assert_eq!(shown["scopeId"], *id);
    };
    check("after", &remote["scopeId"]);
    run(
        &terminal,
        &["admin", "backup", "restore", backup, "--confirm", backup],
    );
    check("before", &local["scopeId"]);
    run(&terminal, &["remote", "online", "--no-upload", "--yes"]);
    let status = run(&terminal, &["persona", "status"]);
    assert_eq!(status["source"], "directory");
    assert_eq!(status["selected"], "yuki");
    assert_eq!(status["serverConversation"], "active");
    stop_worker(terminal.path());
    stop_worker(server.path());
}

#[test]
fn remote_download_choices_conflict_before_connecting() {
    let terminal = tempfile::tempdir().unwrap();
    let output = home_command(
        terminal.path(),
        &["remote", "offline", "--download", "--no-download", "--yes"],
    )
    .output()
    .unwrap();
    assert_eq!(output.status.code(), Some(64));
    let diagnostic = String::from_utf8(output.stderr).unwrap();
    assert!(
        diagnostic.contains("--download") && diagnostic.contains("--no-download"),
        "{diagnostic}"
    );
}

#[test]
fn remote_upload_database_restores_empty_server_on_join_and_online() {
    use std::io::Write;
    for join in [true, false] {
        let server = tempfile::tempdir().unwrap();
        let terminal = tempfile::tempdir().unwrap();
        for home in [&server, &terminal] {
            memnive::host_setup::bootstrap(home.path()).unwrap();
        }
        let port = std::net::TcpListener::bind(("127.0.0.1", 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port()
            .to_string();
        let run = |home: &tempfile::TempDir, args: &[&str]| {
            admin_output(home_command(home.path(), args).arg("--json"), 0)["data"].clone()
        };
        let local = run(
            &terminal,
            &["admin", "scope", "create", "--name", "before", "--yes"],
        );
        run(&server, &["remote", "serve", "--port", &port]);
        let code = run(&server, &["remote", "code"]);
        let mut child = home_command(
            terminal.path(),
            &[
                "remote",
                "join",
                "--host",
                "127.0.0.1",
                "--port",
                &port,
                "--code-stdin",
                if join {
                    "--upload-database"
                } else {
                    "--no-upload"
                },
                "--yes",
                "--json",
            ],
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
        writeln!(
            child.stdin.take().unwrap(),
            "{}",
            code["code"].as_str().unwrap()
        )
        .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );

        let output = if join {
            output
        } else {
            run(&terminal, &["remote", "offline", "--no-download", "--yes"]);
            home_command(
                terminal.path(),
                &["remote", "online", "--upload-database", "--yes", "--json"],
            )
            .output()
            .unwrap()
        };
        assert!(output.status.success(), "{output:?}");
        let stderr = String::from_utf8(output.stderr).unwrap();
        let mut remaining = stderr.as_str();
        for text in [
            "Local database: ",
            "Vector targets differ or are not selected. Removing Vectors from the copy for rebuilding upstream.\n",
            "No transfer history. Uploading all 0 memories, including any forgotten upstream.\n",
            "Creating and compressing the local snapshot…\nUploaded 0/",
            " bytes.\nVerifying SHA-256 and restoring the upstream database…\n",
        ] {
            remaining = remaining
                .split_once(text)
                .unwrap_or_else(|| panic!("{stderr}"))
                .1;
        }
        let shown = run(&terminal, &["admin", "scope", "show", "before"]);
        assert_eq!(shown["scopeId"], local["scopeId"]);
        let shown = run(&server, &["admin", "scope", "show", "before"]);
        assert_eq!(shown["scopeId"], local["scopeId"]);
        stop_worker(terminal.path());
        stop_worker(server.path());
    }
}

#[test]
fn remote_upload_database_conflicts_before_connecting() {
    let terminal = tempfile::tempdir().unwrap();
    for extra in [
        vec!["--upload"],
        vec!["--no-upload"],
        vec!["--map", "work=new"],
    ] {
        let mut args = vec!["remote", "online", "--upload-database", "--yes"];
        args.extend(extra);
        let output = home_command(terminal.path(), &args).output().unwrap();
        assert_eq!(output.status.code(), Some(64));
        assert!(
            String::from_utf8(output.stderr)
                .unwrap()
                .contains("--upload-database")
        );
    }
}

#[cfg(feature = "dashboard-client")]
mod dashboard;

#[test]
fn backup_restore_discard_personas_previews_then_archives_the_local_persona() {
    let home = RestartHome::new();
    let run = |args: &[&str], status| admin_output(&mut home.admin(args), status);
    let seed = home.0.path().join("seed.json");
    std::fs::write(&seed, r#"{"name":"mira","profile":"star","beliefs":[]}"#).unwrap();
    run(
        &[
            "persona",
            "create",
            "mira",
            "--seed",
            seed.to_str().unwrap(),
            "--yes",
        ],
        0,
    );
    let db = home.0.path().join(".memnive/personas/mira/persona.db");
    let created = run(
        &[
            "admin",
            "backup",
            "create",
            "--yes",
            "--input",
            r#"{"kind":"manual","format":"database"}"#,
        ],
        0,
    );
    let id = created["data"]["backupId"].as_str().unwrap();
    let base = ["admin", "backup", "restore", id];
    let restore = |extra: &[&str], status| run(&[base.as_slice(), extra].concat(), status);
    let refusal = restore(&["--dry-run"], 2);
    assert!(
        refusal.to_string().contains("--discard-personas"),
        "{refusal}"
    );
    let plan = restore(&["--discard-personas", "--dry-run"], 0);
    assert_eq!(plan["data"]["discardPersonas"], serde_json::json!(["mira"]));
    restore(&["--discard-personas"], 2);
    assert!(db.exists());
    let result = restore(&["--discard-personas", "--confirm", id], 0);
    assert!(!db.exists());
    assert!(
        std::path::Path::new(result["data"]["archivePath"].as_str().unwrap())
            .join("personas/mira/persona.db")
            .exists()
    );
}

#[test]
fn unreadable_persona_inventory_rejects_serve_and_download_before_touching_settings() {
    use memnive::WorkerSettings;
    let home = RestartHome::new();
    let paths = PlatformPaths::for_home(home.0.path()).unwrap();
    std::fs::write(paths.root.join("personas"), b"inaccessible").unwrap();
    let serve = admin_output(&mut home.admin(&["remote", "serve", "--port", "12345"]), 78);
    assert!(serve.to_string().contains("personas"), "{serve}");
    assert!(WorkerSettings::read(&paths).unwrap().is_none());
    let settings = serde_json::from_value(serde_json::json!({"schemaVersion":1,"upstream":{"registrationId":uuid::Uuid::now_v7(),"token":"a".repeat(64),"host":"localhost","port":1}})).unwrap();
    WorkerSettings::replace(&paths, Some(&settings)).unwrap();
    let download = admin_output(
        &mut home.admin(&["remote", "offline", "--download", "--yes"]),
        78,
    );
    assert!(download.to_string().contains("--no-download"), "{download}");
    assert!(WorkerSettings::read(&paths).unwrap() == Some(settings));
}
