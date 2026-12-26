#![cfg(unix)]

use super::*;
use serde_json::json;

#[tokio::test(flavor = "current_thread")]
async fn failed_initialize_reaps_child_before_returning() {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir().unwrap();
    let executable = home.path().join("codex");
    std::fs::write(
        &executable,
        "#!/bin/sh\necho $$ > pid\nread -r request\necho '{\"id\":1,\"error\":{}}'\nexec /bin/sleep 30\n",
    )
    .unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
    let environment = BTreeMap::from([("PATH".into(), home.path().display().to_string())]);
    assert!(matches!(
        Session::start(home.path(), &environment, None, Duration::from_secs(5)).await,
        Err(Error::Protocol)
    ));
    let pid = std::fs::read_to_string(home.path().join("pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    // SAFETY: signal 0 checks for the existence of this child without sending a signal.
    assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ESRCH)
    );
}
#[cfg(unix)]
fn mock(
    fixture: &Value,
    case: &Value,
) -> (
    tempfile::TempDir,
    BTreeMap<String, String>,
    std::path::PathBuf,
) {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir().unwrap();
    let node = std::process::Command::new("node")
        .args(["-p", "process.execPath"])
        .output()
        .unwrap();
    assert!(node.status.success());
    let node = String::from_utf8(node.stdout).unwrap().trim().to_owned();
    let module = home.path().join("app-server.mjs");
    std::fs::write(&module, fixture["mockSource"].as_str().unwrap()).unwrap();
    let executable = home.path().join("codex");
    let quote = |s: &str| format!("'{}'", s.replace('\'', "'\\''"));
    std::fs::write(
        &executable,
        format!(
            "#!/bin/sh\nexec {} {} \"$@\"\n",
            quote(&node),
            quote(module.to_str().unwrap())
        ),
    )
    .unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
    let trace = home.path().join("trace.jsonl");
    let environment = BTreeMap::from([
        ("PATH".into(), home.path().display().to_string()),
        ("MOCK_SPEC".into(), case["spec"].to_string()),
        ("MOCK_TRACE".into(), trace.display().to_string()),
        ("RETAINED".into(), "accepted".into()),
        ("SECRET".into(), "retained-unfiltered".into()),
    ]);
    (home, environment, trace)
}
#[cfg(unix)]
#[tokio::test]
async fn rpc_protocol_limits_and_global_deadline_match_actual_typescript() {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../../test/fixtures/rust-migration/codex-app-server.json"
    ))
    .unwrap();
    for case in fixture["cases"].as_array().unwrap() {
        let (home, environment, trace) = mock(&fixture, case);
        let timeout = Duration::from_millis(case["timeoutMs"].as_u64().unwrap_or(15_000));
        let result: Result<Value> = async {
            let mut session = Session::start(home.path(), &environment, None, timeout).await?;
            let mut values = Vec::new();
            for request in case["requests"].as_array().unwrap() {
                if let Some(delay) = request["delayMs"].as_u64() {
                    tokio::time::sleep(Duration::from_millis(delay)).await;
                }
                values.push(
                    match session
                        .request(request["method"].as_str().unwrap(), &request["params"])
                        .await?
                    {
                        Some(value) => json!({"value":value}),
                        None => json!({"missing":true}),
                    },
                );
            }
            session.close().await;
            Ok(json!(values))
        }
        .await;
        let projected = match result {
            Ok(value) => json!({"ok":true,"value":value}),
            Err(_) => json!({"ok":false}),
        };
        assert_eq!(projected, case["result"], "{}", case["name"]);
        if case.get("timeoutMs").is_none() {
            let text = std::fs::read_to_string(&trace).unwrap();
            let mut calls: Vec<Value> = text
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            calls[0]["cwd"] = json!("$HOME");
            assert_eq!(json!(calls), case["calls"], "{}", case["name"]);
        }
    }
}
#[cfg(unix)]
#[tokio::test]
async fn retained_environment_empty_cwd_cancel_and_process_cleanup_are_fail_closed() {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../../test/fixtures/rust-migration/codex-app-server.json"
    ))
    .unwrap();
    let case = json!({"spec":{"hang":true}});
    let (home, environment, _) = mock(&fixture, &case);
    let (cancel, signal) = watch::channel(false);
    let mut session = Session::start(
        home.path(),
        &environment,
        Some(signal),
        Duration::from_secs(5),
    )
    .await
    .unwrap();
    cancel.send(true).unwrap();
    assert_eq!(
        session.request("hooks/list", &json!({})).await.unwrap_err(),
        Error::Cancelled
    );
    session.close().await;
    let (cancel, signal) = watch::channel(true);
    assert!(matches!(
        Session::start(
            home.path(),
            &environment,
            Some(signal),
            Duration::from_secs(5)
        )
        .await,
        Err(Error::Cancelled)
    ));
    drop(cancel);
    assert!(matches!(
        Session::start(Path::new(""), &environment, None, Duration::from_secs(5)).await,
        Err(Error::Process)
    ));
}
