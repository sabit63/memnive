use super::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};

const CODEX_INTEGRATION: &str = "01900000-0000-7000-8000-000000000001";
const CLAUDE_INTEGRATION: &str = "01900000-0000-7000-8000-000000000002";
const USER_CONFIG: &str = "user:.codex/config.toml";

fn codex_record(id: &str, created_at: &str, mcp: &Value) -> Value {
    json!({
        "integrationId":id,"adapterId":"codex","adapterVersion":"1.3.0",
        "adapterApiVersion":1,"host":"codex","hostVersion":"0.154.0","target":"user",
        "components":["mcp"],"createdAt":created_at,"managed":{"mcp":mcp}
    })
}

fn codex_listing_task(home: &std::path::Path) -> Input {
    let files = Files {
        home: home.into(),
        environment: BTreeMap::new(),
    };
    let change = adapters::plan(
        CODEX_INTEGRATION,
        "codex",
        &["mcp".into()],
        &BTreeMap::new(),
        &Default::default(),
        &|| "memnive",
    )
    .unwrap()
    .remove(0);
    let owned = ownership(&files, "codex", "mcp", std::slice::from_ref(&change), None).unwrap();
    files
        .write(&change.locator, change.replacement.as_deref())
        .unwrap();
    let record = codex_record(CODEX_INTEGRATION, "2026-11-13T00:00:00Z", &owned);
    assert!(catalog::valid_record(&record), "{record}");
    Input {
        operation: "admin.integration.list".into(),
        request: Uuid::now_v7(),
        input: json!({}),
        records: vec![record],
        catalog_before: None,
        catalog: home.join("integrations.v1.json"),
        files,
        now: 0,
    }
}

async fn add_claude(task: &mut Input, signal: watch::Receiver<bool>) {
    let mut claude = test_support::claude_task(&task.files.home);
    claude.request = Uuid::parse_str(CLAUDE_INTEGRATION).unwrap();
    claude.input["components"] = json!(["mcp", "hook", "instructions"]);
    execute(&mut claude, signal).await.unwrap();
    task.records.extend(claude.records);
}

fn break_user_config(files: &Files) -> String {
    let original = files.read(USER_CONFIG).unwrap().unwrap();
    let broken = format!("{original}[broken\n");
    files.write(USER_CONFIG, Some(&broken)).unwrap();
    broken
}

#[tokio::test]
async fn list_keeps_other_integrations_visible_with_invalid_codex_config() {
    let home = tempfile::tempdir().unwrap();
    let mut task = codex_listing_task(home.path());
    let (_sender, signal) = watch::channel(false);
    add_claude(&mut task, signal.clone()).await;
    let before = execute(&mut task, signal.clone()).await.unwrap();
    assert_eq!(before["items"][0]["state"], "ready");
    assert_eq!(before["items"][1]["state"], "ready");
    let broken = break_user_config(&task.files);

    let result = execute(&mut task, signal).await.unwrap();
    let items = result["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["integrationId"], CODEX_INTEGRATION);
    assert_eq!(items[0]["state"], "degraded");
    assert_eq!(items[1], before["items"][1]);
    assert_eq!(items[1]["integrationId"], CLAUDE_INTEGRATION);
    assert_eq!(
        task.files.read(USER_CONFIG).unwrap().as_deref(),
        Some(broken.as_str())
    );
}

#[tokio::test]
async fn list_keeps_codex_ready_with_non_utf8_claude_instructions() {
    let home = tempfile::tempdir().unwrap();
    let mut task = codex_listing_task(home.path());
    let (_sender, signal) = watch::channel(false);
    add_claude(&mut task, signal.clone()).await;

    let before = execute(&mut task, signal.clone()).await.unwrap();
    assert_eq!(before["items"][0]["state"], "ready");
    assert_eq!(before["items"][1]["state"], "ready");
    let path = home.path().join(".claude/CLAUDE.md");
    let broken = b"# User instructions\n\xff\n";
    std::fs::write(&path, broken).unwrap();

    let result = execute(&mut task, signal).await.unwrap();
    let items = result["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0], before["items"][0]);
    assert_eq!(items[0]["integrationId"], CODEX_INTEGRATION);
    assert_eq!(items[1]["integrationId"], CLAUDE_INTEGRATION);
    assert_eq!(items[1]["adapterId"], "claude-code");
    assert_eq!(items[1]["state"], "degraded");
    assert_eq!(std::fs::read(path).unwrap(), broken);
}

#[tokio::test]
async fn test_reports_modified_and_remove_rejects_invalid_codex_config() {
    let home = tempfile::tempdir().unwrap();
    let mut task = codex_listing_task(home.path());
    let (_sender, signal) = watch::channel(false);
    let broken = break_user_config(&task.files);
    let records = task.records.clone();
    task.input = json!({"integrationId":CODEX_INTEGRATION});
    task.operation = "admin.integration.test".into();
    let error = execute(&mut task, signal.clone()).await.unwrap_err();
    assert_eq!(error.reason, "MANAGED_CONTENT_MODIFIED");
    assert_eq!(error.details["integrationId"], CODEX_INTEGRATION);
    assert!(error.message.contains("invalid TOML"));

    task.operation = "admin.integration.remove".into();
    let error = execute(&mut task, signal).await.unwrap_err();
    assert_eq!(error.reason, "CODEX_CONFIG_INVALID");
    assert_eq!(
        task.files.read(USER_CONFIG).unwrap().as_deref(),
        Some(broken.as_str())
    );
    assert_eq!(task.records, records);
}

#[tokio::test]
async fn emitted_cursor_fetches_the_next_integration_page() {
    let home = tempfile::tempdir().unwrap();
    let first_id = "01900000-0000-7000-8000-000000000001";
    let second_id = "01900000-0000-7000-8000-000000000002";
    let records = [second_id, first_id].map(|id| {
        codex_record(
            id,
            "2026-11-13T00:00:00.000Z",
            &json!({
                "locator": "user:.codex/config.toml",
                "path": home.path().join(".codex/config.toml"),
                "fileExisted":false,
                "managedContentSha256": "a".repeat(64)
            }),
        )
    });
    let mut task = Input {
        operation: "admin.integration.list".into(),
        request: Uuid::now_v7(),
        input: json!({"limit": 1}),
        records: records.into(),
        catalog_before: None,
        catalog: home.path().join("integrations.v1.json"),
        files: Files {
            home: home.path().into(),
            environment: BTreeMap::new(),
        },
        now: 0,
    };
    let (_sender, signal) = watch::channel(false);
    let first = execute(&mut task, signal.clone()).await.unwrap();
    assert_eq!(first["items"][0]["integrationId"], first_id);
    assert_eq!(first["nextCursor"], "MQ");

    task.input = json!({"limit": 1, "cursor": first["nextCursor"]});
    let second = execute(&mut task, signal.clone()).await.unwrap();
    assert_eq!(second["items"][0]["integrationId"], second_id);
    assert!(second.get("nextCursor").is_none());

    let end = URL_SAFE_NO_PAD.encode(usize::MAX.to_string());
    task.input = json!({"limit": 1, "cursor": end});
    assert_eq!(
        execute(&mut task, signal).await.unwrap(),
        json!({"items": []})
    );
}

#[test]
fn cursor_rejects_noncanonical_offsets() {
    for cursor in ["", "MQ=", "MQ==ignored", "M!Q", "MR", "MTIzA", "M+", "M/"] {
        let error = offset(Some(cursor)).expect_err(cursor);
        assert_eq!(error.reason, "INVALID_ARGUMENT", "{cursor:?}");
        assert_eq!(error.message, "invalid cursor", "{cursor:?}");
    }
    let overflow = format!("{}0", usize::MAX);
    for bytes in [
        b"+1".as_slice(),
        b"-0",
        b"01",
        b" 1 ",
        b"0x10",
        b"1e3",
        b"12.0",
        b"\xff",
        overflow.as_bytes(),
    ] {
        let cursor = URL_SAFE_NO_PAD.encode(bytes);
        let error = offset(Some(&cursor)).expect_err(&format!("decoded cursor {bytes:?}"));
        assert_eq!(error.reason, "INVALID_ARGUMENT", "{bytes:?}");
        assert_eq!(error.message, "invalid cursor", "{bytes:?}");
    }
}

#[tokio::test]
async fn codex_remove_requires_the_recorded_home_in_both_cli_and_worker() {
    let home = tempfile::tempdir().unwrap();
    let mut task = codex_listing_task(home.path());
    let original_path = task.files.path(USER_CONFIG).unwrap();
    let original = std::fs::read(&original_path).unwrap();
    let other = home.path().join("alternate-codex");
    task.files
        .environment
        .insert("CODEX_HOME".into(), other.display().to_string());
    let other_path = task.files.path(USER_CONFIG).unwrap();
    task.input = json!({"integrationId":CODEX_INTEGRATION});
    task.operation = "admin.integration.remove".into();
    #[cfg(feature = "cli")]
    {
        let error = crate::host_setup::integration_recorded_path_error(
            home.path(),
            &task.records[0],
            &task.files.environment,
        )
        .unwrap();
        assert_eq!(
            error["error"]["details"]["recordedPath"],
            json!(original_path)
        );
        assert!(
            error["error"]["details"]["remediation"]
                .as_str()
                .unwrap()
                .contains("CODEX_HOME")
        );
    }
    let (_sender, signal) = watch::channel(false);
    let error = execute(&mut task, signal).await.unwrap_err();
    assert_eq!(error.details["recordedPath"], json!(original_path));
    assert_eq!(error.details["path"], json!(other_path));
    assert_eq!(std::fs::read(original_path).unwrap(), original);
    assert!(!other.exists());
    assert_eq!(task.records.len(), 1);
}

#[tokio::test]
async fn invalid_claude_json_degrades_only_its_record_and_test_names_the_file() {
    let home = tempfile::tempdir().unwrap();
    let mut task = codex_listing_task(home.path());
    let (_sender, signal) = watch::channel(false);
    add_claude(&mut task, signal.clone()).await;
    for locator in [adapters::CLAUDE_MCP, claude_permissions::SETTINGS] {
        let path = task.files.path(locator).unwrap();
        let original = std::fs::read(&path).unwrap();
        std::fs::write(&path, b"malformed").unwrap();
        task.operation = "admin.integration.list".into();
        task.input = json!({});
        let result = execute(&mut task, signal.clone()).await.unwrap();
        assert_eq!(result["items"][0]["state"], "ready");
        assert_eq!(result["items"][1]["state"], "degraded");
        assert!(memnive_protocol::contract::operation_output(
            "admin.integration.list",
            &result
        ));
        task.operation = "admin.integration.test".into();
        task.input = json!({"integrationId":CLAUDE_INTEGRATION});
        let error = execute(&mut task, signal.clone()).await.unwrap_err();
        assert_eq!(error.details["path"], json!(path));
        std::fs::write(path, original).unwrap();
    }
}

#[cfg(unix)]
#[tokio::test]
async fn registered_config_accepts_a_new_or_redirected_owned_link() {
    let home = tempfile::tempdir().unwrap();
    let mut task = codex_listing_task(home.path());
    task.catalog = home.path().join(".memnive/integrations.v1.json");
    let (_sender, signal) = watch::channel(false);
    let path = task.files.path(USER_CONFIG).unwrap();
    let first = home.path().join("first.toml");
    std::fs::rename(&path, &first).unwrap();
    std::os::unix::fs::symlink(&first, &path).unwrap();
    let contents = std::fs::read(&first).unwrap();
    let result = execute(&mut task, signal.clone()).await.unwrap();
    assert_eq!(result["items"][0]["state"], "ready");

    let second = home.path().join("second.toml");
    std::fs::write(&second, &contents).unwrap();
    std::fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink(&second, &path).unwrap();
    task.input = json!({"integrationId":CODEX_INTEGRATION});
    task.operation = "admin.integration.remove".into();
    execute(&mut task, signal).await.unwrap();
    assert_eq!(std::fs::read_link(path).unwrap(), second);
    assert!(!second.exists());
    assert_eq!(std::fs::read(first).unwrap(), contents);
    assert!(task.records.is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn an_invalid_link_degrades_only_its_integration_and_blocks_removal() {
    let home = tempfile::tempdir().unwrap();
    let mut task = codex_listing_task(home.path());
    let (_sender, signal) = watch::channel(false);
    add_claude(&mut task, signal.clone()).await;
    let path = task.files.path(USER_CONFIG).unwrap();
    let missing = home.path().join("missing.toml");
    std::fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink(&missing, &path).unwrap();
    let result = execute(&mut task, signal.clone()).await.unwrap();
    assert_eq!(result["items"][0]["state"], "degraded");
    assert_eq!(result["items"][1]["state"], "ready");
    task.input = json!({"integrationId":CODEX_INTEGRATION});
    for method in ["admin.integration.test", "admin.integration.remove"] {
        task.operation = method.into();
        let error = execute(&mut task, signal.clone()).await.unwrap_err();
        assert_eq!(error.details["path"], json!(path));
    }
    assert_eq!(std::fs::read_link(path).unwrap(), missing);
    assert!(!missing.exists());
    assert_eq!(task.records.len(), 2);
}
