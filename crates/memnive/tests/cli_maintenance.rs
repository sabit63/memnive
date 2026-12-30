#![cfg(feature = "cli")]
use super::cli_invoke::invoke;
use serde_json::json;

#[tokio::test]
async fn cli_rejects_removed_call_and_unknown_tools_before_starting_worker() {
    let home = tempfile::tempdir().unwrap();
    let output = invoke(home.path(), &["call", "session.get"], None).await;
    assert_eq!(output.status.code(), Some(64));
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("unrecognized subcommand 'call'"));
    for args in [
        &["tool", "call"][..],
        &["tool", "call", "memory_admin", "--json", "{}"],
        &["tool", "call", "system.status"],
        &["tool", "call", "unknown"],
    ] {
        let output = invoke(home.path(), args, None).await;
        assert_eq!(output.status.code(), Some(1), "{args:?}: {output:?}");
        let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert!(memnive_protocol::contract::cui_tool_call().is_valid(&result));
        assert_eq!(result["error"]["code"], "INVALID_ARGUMENT");
    }
    assert_eq!(std::fs::read_dir(home.path()).unwrap().count(), 0);
}

#[tokio::test]
async fn cli_provider_and_knowledge_admin_round_trip() {
    let (home, mut worker) = super::worker_fixture::started_worker(None).await;
    worker.listen().await.unwrap();
    let run = async |args: &[&str]| {
        let mut flags = args.to_vec();
        flags.push("--json");
        let key = json!(1234567890123456_u64);
        let out = invoke(
            home.path(),
            &flags,
            flags.contains(&"--api-key-stdin").then_some(&key),
        )
        .await;
        for stream in [&out.stdout, &out.stderr] {
            assert!(!String::from_utf8_lossy(stream).contains(&key.to_string()));
        }
        assert!(out.status.success(), "{args:?} {out:?}");
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()["data"].clone()
    };
    run(&[
        "provider",
        "add",
        "--vector",
        "--provider-id",
        "vec",
        "--endpoint",
        "http://localhost:8000/v1/embeddings",
        "--model-id",
        "test",
        "--dimensions",
        "8",
        "--max-chars",
        "100",
        "--api-key-stdin",
        "--yes",
    ])
    .await;
    assert_eq!(
        run(&["provider", "ls"]).await["items"][0]["credentialState"],
        "saved"
    );
    for mode in ["--dry-run", "--yes"] {
        let args = [
            "provider",
            "update",
            "vec",
            "--endpoint",
            "https://other.test/v1",
            mode,
            "--json",
        ];
        let denied = invoke(home.path(), &args, None).await;
        assert_eq!(denied.status.code(), Some(64), "{denied:?}");
        let output = String::from_utf8(denied.stdout).unwrap();
        assert!(output.contains("--remove-api-key"), "{output}");
        assert!(!output.contains("1234567890123456"));
    }
    for (action, key_flags) in [
        ("keep", &[][..]),
        ("save", &["--api-key-stdin"]),
        ("remove", &["--remove-api-key"]),
    ] {
        let mut args = vec![
            "provider",
            "update",
            "vec",
            "--max-chars",
            "500",
            "--dry-run",
        ];
        args.extend_from_slice(key_flags);
        assert_eq!(
            run(&args).await,
            json!({"status":"planned","providerId":"vec","changes":{"maxChars":500},"savedKey":action})
        );
    }
    let page = run(&["provider", "ls"]).await;
    assert_eq!(page["items"][0]["maxChars"], 100);
    assert_eq!(page["items"][0]["credentialState"], "saved");
    let updated = run(&["provider", "update", "vec", "--max-chars", "500", "--yes"]).await;
    assert_eq!(updated["provider"]["maxChars"], 500);
    assert_eq!(updated["provider"]["dimensions"], 8);
    run(&["provider", "update", "vec", "--remove-api-key", "--yes"]).await;
    assert_eq!(
        run(&["provider", "ls"]).await["items"][0]["credentialState"],
        "none"
    );
    run(&["provider", "update", "vec", "--api-key-stdin", "--yes"]).await;
    assert_eq!(
        run(&["provider", "ls"]).await["items"][0]["credentialState"],
        "saved"
    );
    run(&["admin", "scope", "create", "--name", "project", "--yes"]).await;
    for action in ["outdated", "sessions"] {
        assert_eq!(
            run(&["admin", "knowledge", action, "--scope", "project"]).await["items"],
            json!([])
        );
    }
    for action in ["rebuild", "rejudge"] {
        let mut args = vec!["admin", "knowledge", action, "--scope", "project"];
        if action == "rebuild" {
            args.push("--all");
        }
        args.push("--dry-run");
        let preview = run(&args).await;
        assert_eq!(preview["mode"], "preview");
        assert!(preview.get("confirmation").is_none());

        args.pop();
        args.push("--json");
        let denied = invoke(home.path(), &args, None).await;
        assert_eq!(denied.status.code(), Some(2), "{denied:?}");
        let error: serde_json::Value = serde_json::from_slice(&denied.stdout).unwrap();
        assert_eq!(error["issues"][0]["code"], "CONFIRMATION_REQUIRED");
    }
    let executed = run(&[
        "admin",
        "knowledge",
        "rejudge",
        "--scope",
        "project",
        "--yes",
    ])
    .await;
    assert_eq!(executed["mode"], "execute");
    worker.shutdown().await.unwrap();
}
