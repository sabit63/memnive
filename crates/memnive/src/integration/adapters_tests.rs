use super::*;
use mcp_config::claude_entry;

fn plan(
    id: &str,
    adapter: &str,
    components: &[String],
    existing: &BTreeMap<String, Option<String>>,
    program: &dyn Fn() -> &'static str,
) -> Result<Vec<Change>> {
    super::plan(
        id,
        adapter,
        components,
        existing,
        &PersonaSelection::Inherit,
        program,
    )
}
const POST_TOOL_USE_MATCHER: &str = "^(?:mcp__memnive__memory_forget|mcp__memnive__memory_write|mcp__psynive__forget_search|mcp__psynive__forget)$";
const OLD_GUIDANCE: &str = "Use Memnive only when the memory tool confirms that its MCP connection has permission to use the selected scopes.";
const NEW_GUIDANCE: &str = "Use Memnive for past preferences, decisions or unfinished work.";

const CODEX_CONFIGS: [&str; 5] = [
    "[mcp_servers.github]\ncommand = 'npx'\nargs = [\n  \"-y\",\n  \"github-mcp\",\n]\nenv = { GITHUB_TOKEN = \"x\" }\n",
    "[[profiles]]\nmodel = 'work'\n[[profiles]]\nmodel = 'personal'\n",
    "developer_instructions = \"\"\"\nUse the repository rules.\nKeep answers concise.\n\"\"\"\n",
    "# A literal \"\"\" in a comment\r\nmodel = 'example'\r\nupdated = 2026-11-25T00:00:00Z\r\n",
    "developer_instructions = '''\nFollow local instructions.\n'''\n[profiles.example]\nwindows = [[1, 2], [3, 4]]\n",
];

const REPARENT_TEST_ID: &str = "01900000-0000-7000-8000-000000000001";
const REPARENT_TEST_LOCATOR: &str = "user:.codex/config.toml";
const REPARENT_TEST_PREFIX: &str = "[mcp_servers.github]\ncommand = \"npx\"\n";
const REPARENT_TEST_SUFFIX: &str = "enabled = false\nhttp_headers = { MODE = \"local\" }\n";

fn empty_files(home: &std::path::Path) -> super::super::Files {
    super::super::Files {
        home: home.into(),
        environment: BTreeMap::new(),
    }
}

fn record_task(
    files: super::super::Files,
    operation: &str,
    input: Value,
    record: Value,
) -> super::super::Input {
    super::super::Input {
        operation: format!("admin.integration.{operation}"),
        request: uuid::Uuid::now_v7(),
        input,
        records: vec![record],
        catalog_before: None,
        catalog: files.home.join("data/integrations.v1.json"),
        files,
        now: 0,
    }
}

fn planned_changes(result: &Value) -> &[Value] {
    result["changePlan"]["changes"].as_array().unwrap()
}

fn plan_toml_block(component: &str, text: &str) -> Result<Change> {
    plan(
        REPARENT_TEST_ID,
        "codex",
        &[component.into()],
        &BTreeMap::from([(REPARENT_TEST_LOCATOR.into(), Some(text.into()))]),
        &|| "memnive",
    )
    .map(|mut changes| changes.remove(0))
}

fn assert_reparent_error(error: &Error) {
    assert_eq!(error.reason, "CODEX_CONFIG_INVALID");
    assert!(
        error
            .message
            .contains("belong to a table defined in that block")
    );
    assert_eq!(error.details["locator"], REPARENT_TEST_LOCATOR);
    assert!(
        error.details["remediation"]
            .as_str()
            .unwrap()
            .contains("into their own table")
    );
}

#[tokio::test]
async fn codex_toml_rejects_mcp_removal_that_reparents_settings() {
    let home = tempfile::tempdir().unwrap();
    let files = empty_files(home.path());
    let change = plan_toml_block("mcp", REPARENT_TEST_PREFIX).unwrap();
    let original = format!("{}{REPARENT_TEST_SUFFIX}", change.replacement.unwrap());
    toml::validate(&original).unwrap();
    toml::validate(&format!("{REPARENT_TEST_PREFIX}{REPARENT_TEST_SUFFIX}")).unwrap();
    files.write(REPARENT_TEST_LOCATOR, Some(&original)).unwrap();
    let record = json!({
        "integrationId":REPARENT_TEST_ID,"adapterId":"codex","adapterVersion":"1.3.0",
        "adapterApiVersion":1,"host":"codex","hostVersion":"0.154.0","target":"user",
        "components":["mcp"],"createdAt":"2026-11-13T00:00:00Z",
        "managed":{"mcp":{"locator":REPARENT_TEST_LOCATOR,"path":files.path(REPARENT_TEST_LOCATOR).unwrap(),"fileExisted":false,"managedContentSha256":hash(&change.managed)}}
    });
    let mut task = record_task(
        files,
        "remove",
        json!({"integrationId":REPARENT_TEST_ID}),
        record,
    );
    assert_reparent_error(&direct_execute(&mut task).await.unwrap_err());
    assert_eq!(task.records.len(), 1);
    assert_eq!(
        task.files.read(REPARENT_TEST_LOCATOR).unwrap().unwrap(),
        original
    );
}

#[test]
fn codex_removal_clears_own_mcp_subtables_and_preserves_other_servers() {
    let independent = "[mcp_servers.other.env]\r\nMODE = \"keep\"\r\n";
    let prefix = "# user comment\r\n";
    let block = plan_toml_block("mcp", prefix).unwrap().replacement.unwrap();
    let installed = format!(
        "[mcp_servers.\"memnive\".http_headers]\r\nMODE = 'old'\r\n{independent}{block}[mcp_servers.memnive.nested.more]\r\nmultiline = [\r\n 1, 2\r\n]\r\n# still a comment\r\n"
    );
    let retained = remove(&installed, REPARENT_TEST_ID, "mcp", REPARENT_TEST_LOCATOR).unwrap();
    assert_eq!(
        retained,
        format!("{independent}{prefix}# still a comment\r\n")
    );
    plan_toml_block("mcp", &retained).unwrap();
}

#[test]
fn codex_plan_rejects_unmanaged_hook_commands_in_json() {
    let locator = "user:.codex/hooks.json";
    for command in [
        "memnive __hook".to_owned(),
        "/usr/local/bin/memnive __hook".to_owned(),
    ] {
        let hooks = json!({"hooks":{"Stop":[{"hooks":[{"type":"command","command":command}]}]}});
        let existing = BTreeMap::from([(locator.into(), Some(hooks.to_string()))]);
        let error = plan(
            REPARENT_TEST_ID,
            "codex",
            &["hook".into()],
            &existing,
            &|| "memnive",
        )
        .unwrap_err();
        assert_eq!(error.reason, "CODEX_HOOK_ALREADY_CONFIGURED", "{command}");
        assert_eq!(error.details["locator"], locator);
    }
}

#[test]
fn codex_foreign_connections_block_toml_and_json_hooks() {
    let id = REPARENT_TEST_ID;
    for component in ["mcp", "hook"] {
        let original = plan_toml_block(component, "").unwrap().replacement.unwrap();
        let existing = BTreeMap::from([(REPARENT_TEST_LOCATOR.into(), Some(original))]);
        let error = plan(
            "abc-def",
            "codex",
            &["mcp".into()],
            &existing,
            &|| "memnive",
        )
        .unwrap_err();
        assert_eq!(error.details["integrationId"], id);
        assert_eq!(error.details["locator"], REPARENT_TEST_LOCATOR);
    }
    let text = hooks_add("{}", id, &PersonaSelection::Inherit).unwrap();
    let error = hooks_add(&text, "abc-def", &PersonaSelection::Inherit).unwrap_err();
    assert_eq!(error.details["integrationId"], id);
    assert_eq!(error.details["locator"], "user:.codex/hooks.json");
    assert!(
        error.details["remediation"]
            .as_str()
            .unwrap()
            .contains("Manually remove")
    );
}

#[cfg(unix)]
#[tokio::test]
async fn second_codex_add_retains_the_first_connection_and_files() {
    let home = tempfile::tempdir().unwrap();
    let mut task = direct_codex_task(home.path());
    task.input = json!({"adapterId":"codex","components":["mcp","instructions"]});
    direct_execute(&mut task).await.unwrap();
    let files = task
        .files
        .read_all(locators("codex", &["mcp".into(), "instructions".into()]))
        .unwrap();
    let catalog = std::fs::read(&task.catalog).unwrap();
    task.request = uuid::Uuid::now_v7();
    let error = direct_execute(&mut task).await.unwrap_err();
    assert_eq!(error.reason, "INTEGRATION_ALREADY_EXISTS");
    assert_eq!(
        error.details["integrationId"],
        task.records[0]["integrationId"]
    );
    let remediation = error.details["remediation"].as_str().unwrap();
    assert!(error.message.contains(remediation));
    assert!(remediation.contains("memnive connect remove codex"));
    assert_eq!(task.records.len(), 1);
    assert_eq!(std::fs::read(&task.catalog).unwrap(), catalog);
    assert_eq!(
        task.files
            .read_all(files.contents.keys().cloned().collect())
            .unwrap(),
        files
    );

    std::fs::remove_file(&task.catalog).unwrap();
    task.records.clear();
    let error = direct_execute(&mut task).await.unwrap_err();
    let remediation = error.details["remediation"].as_str().unwrap();
    assert!(remediation.contains("Manually remove"), "{remediation}");
    assert!(!remediation.contains("connect remove"), "{remediation}");
    assert_eq!(
        error.details["path"],
        json!(task.files.path(REPARENT_TEST_LOCATOR).unwrap())
    );
    assert!(!task.catalog.exists());
    assert_eq!(
        task.files
            .read_all(files.contents.keys().cloned().collect())
            .unwrap(),
        files
    );
}

#[test]
fn hook_and_permission_edits_preserve_user_json_source() {
    let theme = r#""theme"   : { "second": 2, "first" : 1 }"#;
    let user = r#"{ "hooks" : [{ "command" : "keep", "type": "command" }] }"#;
    let original = format!(
        "{{\r\n\t{theme},\r\n\t\"hooks\": {{\r\n\t\t\"Stop\" : [{user}]\r\n\t}},\r\n\t\"permissions\": {{ \"allow\" : [\"Read\"] }}\r\n}}\r\n"
    );
    let id = REPARENT_TEST_ID;
    let claude = claude_hooks_write(&original, id, "memnive", &PersonaSelection::Inherit).unwrap();
    let permissions = claude_permissions::add(&claude).unwrap().unwrap();
    let old_permissions = permissions.replace(claude_permissions::READ_RULE, "previous");
    let refreshed = claude_permissions::refresh(Some(&old_permissions), &hash("previous"))
        .unwrap()
        .unwrap()
        .replacement
        .unwrap();
    let refreshed_hook =
        claude_hooks_write(&refreshed, id, "memnive.cmd", &PersonaSelection::Inherit).unwrap();
    let removed =
        claude_permissions::remove(&refreshed_hook, claude_permissions::READ_RULE, &json!({}))
            .unwrap();
    let codex = hooks_add(&original, id, &PersonaSelection::Inherit).unwrap();
    let codex_refreshed = refresh_json_hooks(&codex, id, &PersonaSelection::Inherit).unwrap();
    for edited in [
        &claude,
        &permissions,
        &refreshed,
        &refreshed_hook,
        &removed,
        &claude_hooks_remove(&removed, id).unwrap(),
        &codex,
        &codex_refreshed,
        &hooks_remove(&codex_refreshed, id).unwrap(),
    ] {
        assert!(
            edited.starts_with(&format!("{{\r\n\t{theme},\r\n\t\"hooks\"")),
            "{edited}"
        );
        assert!(edited.contains(user), "{edited}");
        assert!(!edited.replace("\r\n", "").contains('\n'), "{edited}");
    }
    assert!(refreshed_hook.contains("memnive.cmd __hook"));
}

#[cfg(unix)]
#[tokio::test]
async fn codex_refresh_repairs_displaced_markers_and_missing_skills_together() {
    use super::super::{catalog, list_item};
    let home = tempfile::tempdir().unwrap();
    let mut task = direct_codex_task(home.path());
    task.input["components"] = json!(["mcp", "skills"]);
    direct_execute(&mut task).await.unwrap();
    let id = task.request.to_string();
    let config = "user:.codex/config.toml";
    let skill = "user:.agents/skills/memnive-create-persona/SKILL.md";
    let files = &task.files;
    let original = files.read(config).unwrap().unwrap();
    let persona = files.read(skill).unwrap().unwrap();
    let (start, end) = marker(&id, "mcp");
    let other = "[mcp_servers.foo]\ncommand = 'true'\n";
    let state = "[hooks.state.user]\ntrusted_hash = 'keep'\n";
    let old = "[mcp_servers.memnive]\ncommand = 'old'\n";
    let receipt = task.records.clone();
    for text in [
        format!("{state}{start}\n{old}{other}{end}\n"),
        format!("{state}{end}\n{other}{start}\n{old}"),
        format!("{state}{other}{old}"),
        format!("{state}{other}"),
        format!("{state}{other}{start}\n{old}{end}\n"),
    ] {
        task.files.write(config, Some(&text)).unwrap();
        task.files.write(skill, None).unwrap();
        task.records[0]["managed"]["mcp"]["managedContentSha256"] =
            json!(hash(&format!("{start}\n{old}{end}")));
        task.set_operation(
            "update",
            json!({"integrationId":id,"action":"refresh","dryRun":true}),
        );
        let preview = direct_execute(&mut task).await.unwrap();
        assert_eq!(planned_changes(&preview).len(), 2);
        assert_eq!(task.files.read(config).unwrap().unwrap(), text);
        assert!(task.files.read(skill).unwrap().is_none());
        task.input["dryRun"] = json!(false);
        let applied = direct_execute(&mut task).await.unwrap();
        assert_eq!(planned_changes(&preview), planned_changes(&applied));
        assert_eq!(
            task.files.read(config).unwrap().unwrap(),
            format!("{state}{other}{original}")
        );
        assert_eq!(task.files.read(skill).unwrap().unwrap(), persona);
        assert_eq!(catalog::read(&task.catalog).unwrap(), receipt);
        assert_eq!(list_item(&task.files, &task.records[0]).0["state"], "ready");
        assert!(planned_changes(&direct_execute(&mut task).await.unwrap()).is_empty());
    }
}

#[cfg(unix)]
#[tokio::test]
async fn codex_refresh_keeps_a_user_hook_in_the_same_group_and_rejects_a_foreign_id() {
    let home = tempfile::tempdir().unwrap();
    let mut task = direct_codex_task(home.path());
    direct_execute(&mut task).await.unwrap();
    let config = "user:.codex/config.toml";
    let installed = task.files.read(config).unwrap().unwrap();
    let id = task.request.to_string();
    let (start, end) = marker(&id, "hook");
    let user = "[[hooks.Stop.hooks]]\ntype = 'command'\ncommand = 'keep'\n";
    let edited = installed
        .replace(&start, "")
        .replace(&end, "")
        .replace(
            "[[hooks.Stop.hooks]]",
            &format!("{user}[[hooks.Stop.hooks]]"),
        )
        .replace("timeout = 15", "timeout = 3");
    task.set_operation("update", json!({"integrationId":id,"action":"refresh"}));
    let other = edited.replace(&format!("--connection {id}"), "--connection dead-beef");
    task.files.write(config, Some(&other)).unwrap();
    let catalog = std::fs::read(&task.catalog).unwrap();
    assert!(direct_execute(&mut task).await.is_err());
    assert_eq!(task.files.read(config).unwrap().unwrap(), other);
    assert_eq!(std::fs::read(&task.catalog).unwrap(), catalog);
    task.files.write(config, Some(&edited)).unwrap();
    direct_execute(&mut task).await.unwrap();
    let repaired = task.files.read(config).unwrap().unwrap();
    assert!(repaired.contains(user));
    assert!(!repaired.contains("timeout = 3"));
    assert_eq!(repaired.matches("--connection").count(), CODEX_EVENTS.len());
    assert_eq!(
        super::super::list_item(&task.files, &task.records[0]).0["state"],
        "ready"
    );
    assert!(planned_changes(&direct_execute(&mut task).await.unwrap()).is_empty());
    task.set_operation("remove", json!({"integrationId":id}));
    direct_execute(&mut task).await.unwrap();
    assert!(task.files.read(config).unwrap().unwrap().contains(user));
}

#[tokio::test]
async fn claude_refresh_keeps_shared_hooks_and_refuses_duplicate_keys_before_writing() {
    let home = tempfile::tempdir().unwrap();
    let mut task = direct_claude_task(home.path());
    direct_execute(&mut task).await.unwrap();
    let id = task.request.to_string();
    let locator = claude_permissions::SETTINGS;
    let mut settings = installed_claude_settings(&task);
    let user = json!({"type":"command","command":"keep"});
    settings["hooks"]["Stop"][0]["hooks"]
        .as_array_mut()
        .unwrap()
        .push(user.clone());
    let instructions = "user:.claude/CLAUDE.md";
    task.files.write(instructions, None).unwrap();
    task.set_operation("update", json!({"integrationId":id,"action":"refresh"}));
    let duplicate = r#"{"hooks":{"Stop":[{"hooks":[],"hooks":[]}]}}"#;
    task.files.write(locator, Some(duplicate)).unwrap();
    assert!(direct_execute(&mut task).await.is_err());
    assert!(task.files.read(instructions).unwrap().is_none());
    assert_eq!(task.files.read(locator).unwrap().unwrap(), duplicate);
    task.files
        .write(locator, Some(&settings.to_string()))
        .unwrap();
    direct_execute(&mut task).await.unwrap();
    assert_eq!(
        installed_claude_settings(&task)["hooks"]["Stop"][0]["hooks"],
        json!([user])
    );
    assert_eq!(
        super::super::list_item(&task.files, &task.records[0]).0["state"],
        "ready"
    );
    assert!(planned_changes(&direct_execute(&mut task).await.unwrap()).is_empty());
    task.set_operation("remove", json!({"integrationId":id}));
    direct_execute(&mut task).await.unwrap();
    assert_eq!(
        installed_claude_settings(&task)["hooks"]["Stop"],
        json!([{"hooks":[user]}])
    );
}

#[cfg(unix)]
#[tokio::test]
async fn managed_receipts_survive_line_ending_conversion() {
    let home = tempfile::tempdir().unwrap();
    let mut task = direct_codex_task(home.path());
    task.input = json!({"adapterId":"codex","components":["mcp","instructions"]});
    direct_execute(&mut task).await.unwrap();
    let id = task.records[0]["integrationId"].clone();
    for component in ["mcp", "instructions"] {
        let locator = locator("codex", component);
        let lf = task.files.read(&locator).unwrap().unwrap();
        let crlf = lf.replace('\n', "\r\n");
        task.files.write(&locator, Some(&crlf)).unwrap();
    }
    task.set_operation("update", json!({"integrationId":id,"action":"refresh"}));
    let refreshed = direct_execute(&mut task).await.unwrap();
    assert!(planned_changes(&refreshed).is_empty());
    task.set_operation("remove", json!({"integrationId":id}));
    direct_execute(&mut task).await.unwrap();
    assert!(task.records.is_empty());
}

#[test]
fn codex_toml_rejects_edits_that_reparent_settings() {
    for (component, prefix, suffix) in [
        ("mcp", REPARENT_TEST_PREFIX, REPARENT_TEST_SUFFIX),
        ("hook", "[tui]\n", "enabled = false\n"),
    ] {
        let change = plan_toml_block(component, prefix).unwrap();
        let original = format!("{}{suffix}", change.replacement.unwrap());
        toml::validate(&original).unwrap();
        let updated = plan_toml_block(component, &original)
            .unwrap()
            .replacement
            .unwrap();
        assert!(updated.starts_with(prefix));
        assert!(!updated.contains(suffix));
        assert_reparent_error(
            &remove(
                &original,
                REPARENT_TEST_ID,
                component,
                REPARENT_TEST_LOCATOR,
            )
            .unwrap_err(),
        );
    }
}

#[test]
fn codex_toml_accepts_block_edits_with_independent_suffixes() {
    let rich_prefix = "count = 0x12\nratio = -0.0\nnonfinite = [nan, -nan, inf]\nupdated = 2026-11-25T00:00:00Z\n[[profiles]]\nargs = [['one'], { mode = 'test', enabled = true }]\n";
    for component in ["mcp", "hook"] {
        for (prefix, suffix) in [
            ("", ""),
            (rich_prefix, "# keep this comment\r\n\r\n"),
            (rich_prefix, "[tui]\r\n  fullscreen = false # keep\r\n"),
        ] {
            let installed = plan_toml_block(component, prefix)
                .unwrap()
                .replacement
                .unwrap();
            let original = format!("{installed}{suffix}");
            let expected = format!("{prefix}{suffix}");
            let updated = plan_toml_block(component, &original)
                .unwrap()
                .replacement
                .unwrap();
            for text in [original, updated] {
                assert_eq!(
                    remove(&text, REPARENT_TEST_ID, component, REPARENT_TEST_LOCATOR).unwrap(),
                    expected,
                );
            }
        }
    }
}

#[test]
fn codex_toml_add_update_remove_round_trip() {
    let id = "01900000-0000-7000-8000-000000000001";
    let components = ["mcp", "hook", "instructions"].map(str::to_owned);
    let (mcp_start, mcp_end) = marker(id, "mcp");
    let embedded_markers = format!(
        "developer_instructions = \"\"\"\n{mcp_start}\n[mcp_servers.memnive]\n{mcp_end}\n\"\"\"\nmodel = 'example'"
    );
    for original in CODEX_CONFIGS.into_iter().chain([embedded_markers.as_str()]) {
        let config = locator("codex", "mcp");
        let instructions = locator("codex", "instructions");
        let original_instructions = "# User instructions\r\n\r\n";
        let existing = BTreeMap::from([
            (config.clone(), Some(original.to_owned())),
            (instructions, Some(original_instructions.to_owned())),
        ]);
        let mut installed = existing.clone();
        let changes = plan(id, "codex", &components, &existing, &|| "memnive")
            .unwrap_or_else(|error| panic!("{original:?}: {error:?}"));
        assert_eq!(changes.len(), 3);
        for change in changes {
            let after = change.replacement.as_deref().unwrap();
            if change.locator == config {
                toml_edit::Document::parse(after).unwrap();
            }
            assert_eq!(
                remove(after, id, &change.component, &change.locator).unwrap(),
                installed[&change.locator].as_deref().unwrap(),
                "{original:?}, {}",
                change.component
            );
            installed.insert(change.locator, change.replacement);
        }
        for change in plan(id, "codex", &components, &installed, &|| "memnive").unwrap() {
            assert_eq!(change.action, "update");
            installed.insert(change.locator, change.replacement);
        }
        for component in ["mcp", "hook", "instructions"] {
            let locator = locator("codex", component);
            let after = remove(
                installed[&locator].as_deref().unwrap(),
                id,
                component,
                &locator,
            )
            .unwrap();
            installed.insert(locator, Some(after));
        }
        assert_eq!(installed, existing, "{original:?}");
    }
}

#[test]
fn codex_toml_managed_conflicts_follow_structure() {
    const CONFIG: &str = "user:.codex/config.toml";
    let id = "01900000-0000-7000-8000-000000000001";
    for text in [
        "[mcp_servers.memnive]\ncommand = 'x'",
        "mcp_servers.memnive.command = 'x'",
        "mcp_servers = { memnive = { command = 'x' }, other = { command = 'keep' } }",
        "[mcp_servers]\nmemnive = { command = 'x' }",
        "[[mcp_servers.memnive]]\ncommand = 'x'",
    ] {
        let next = plan_toml_block("mcp", text).unwrap().replacement.unwrap();
        let document = toml::parse(&next).unwrap();
        assert_eq!(
            document["mcp_servers"]["memnive"]["command"].as_str(),
            Some("memnive")
        );
        if text.contains("keep") {
            assert_eq!(
                document["mcp_servers"]["other"]["command"].as_str(),
                Some("keep")
            );
        }
    }
    for text in [
        "hooks = { Stop = [{ hooks = [] }] }",
        "hooks.Stop = [{ hooks = [] }]",
    ] {
        assert_eq!(
            plan_toml_block("hook", text).unwrap_err().reason,
            "CODEX_CONFIG_INVALID"
        );
    }
    for (component, text) in [
        ("mcp", "[mcp_servers.other]\nargs = ['memnive'] # memnive"),
        ("mcp", "mcp_servers.other.command = 'memnive'"),
        ("hook", "[hooks]\n[hooks.state.foo]\ntrusted_hash = 'Stop'"),
        ("hook", "hooks.state.foo.trusted_hash = 'Stop'"),
    ] {
        let existing = BTreeMap::from([(CONFIG.into(), Some(text.into()))]);
        assert!(
            plan(id, "codex", &[component.into()], &existing, &|| "memnive").is_ok(),
            "{text}"
        );
    }
    let hooks = "user:.codex/hooks.json";
    for (text, blocked) in [
        (
            "hooks = { state = { foo = { trusted_hash = 'Stop' } } }",
            false,
        ),
        ("hooks = { Stop = [] }", true),
    ] {
        let existing = BTreeMap::from([
            (CONFIG.into(), Some(text.into())),
            (hooks.into(), Some("{\"hooks\":{}}".into())),
        ]);
        let plan = plan(id, "codex", &["hook".into()], &existing, &|| "memnive");
        if blocked {
            assert_eq!(plan.unwrap_err().reason, "CODEX_HOOK_ALREADY_CONFIGURED");
        } else {
            let changes = plan.unwrap();
            assert_eq!(changes.len(), 1);
            assert_eq!(changes[0].locator, hooks);
        }
    }
}

#[test]
fn codex_toml_invalid_input_or_edit_leaves_config_untouched() {
    let id = "01900000-0000-7000-8000-000000000001";
    let home = tempfile::tempdir().unwrap();
    let files = empty_files(home.path());
    let config = "user:.codex/config.toml";
    for (text, valid) in [
        ("x = \"unterminated", false),
        ("x = 1\nx = 2\n", false),
        ("[a]\nx = 1\n[a]\ny = 2\n", false),
        ("[broken", false),
        ("mcp_servers = { other = { command = \"x\" } }", true),
    ] {
        files.write(config, Some(text)).unwrap();
        let existing = files.read_all(vec![config.into()]).unwrap().contents;
        let error = plan(id, "codex", &["mcp".into()], &existing, &|| "memnive").unwrap_err();
        assert_eq!(error.reason, "CODEX_CONFIG_INVALID", "{text}");
        if valid {
            toml::validate(text).unwrap();
            assert!(error.message.contains("mcp_servers"));
            assert!(
                error.details["remediation"]
                    .as_str()
                    .unwrap()
                    .contains("[mcp_servers.other]")
            );
        } else {
            for error in [
                toml::validate(text).unwrap_err(),
                toml::trust(text, &[json!({"key":"key","currentHash":"sha256:new"})]).unwrap_err(),
                toml::untrust(text, &["sha256:new".into()]).unwrap_err(),
            ] {
                assert_eq!(error.reason, "CODEX_CONFIG_INVALID", "{text}");
            }
        }
        assert_eq!(
            std::fs::read(files.path(config).unwrap()).unwrap(),
            text.as_bytes()
        );
    }

    let (start, end) = marker(id, "mcp");
    let text = format!(
        "enabled = false\n{start}\n[mcp_servers.memnive]\ncommand = 'memnive'\n{end}\nenabled = true\n"
    );
    files.write(config, Some(&text)).unwrap();
    let existing = files.read_all(vec![config.into()]).unwrap().contents;
    toml::validate(&text).unwrap();
    let error = remove(&text, id, "mcp", config).unwrap_err();
    assert_eq!(error.reason, "CODEX_CONFIG_INVALID");
    assert!(error.details["remediation"].as_str().is_some());
    let changes = plan(id, "codex", &["mcp".into()], &existing, &|| "memnive").unwrap();
    assert!(
        changes[0]
            .replacement
            .as_ref()
            .unwrap()
            .starts_with("enabled = false\n")
    );
    assert_eq!(
        std::fs::read(files.path(config).unwrap()).unwrap(),
        text.as_bytes()
    );
}

#[test]
fn codex_toml_trust_round_trip_preserves_user_bytes() {
    let hook = json!({"key":"key","currentHash":"sha256:new"});
    for original in CODEX_CONFIGS {
        let newline = if original.contains("\r\n") {
            "\r\n"
        } else {
            "\n"
        };
        let trusted = toml::trust(original, std::slice::from_ref(&hook)).unwrap();
        assert_eq!(
            trusted,
            format!(
                "{original}[hooks.state.\"key\"]{newline}trusted_hash = \"sha256:new\"{newline}"
            )
        );
        assert_eq!(
            toml::untrust(&trusted, &["sha256:new".into()]).unwrap(),
            original
        );
        for with_hash in [
            format!("{original}[hooks.state.\"key\"]{newline}trusted_hash = 'sha256:old'{newline}"),
            format!("hooks.state.\"key\".trusted_hash = 'sha256:old'{newline}{original}"),
        ] {
            assert_eq!(
                toml::trust(&with_hash, std::slice::from_ref(&hook)).unwrap(),
                with_hash.replace("sha256:old", "sha256:new"),
            );
        }
    }
    for original in [
        "hooks = { state = { key = { other = true } } }\n",
        "hooks = { state.key.other = true }\n",
        "hooks.state.key.other = true\n",
        "[hooks.state.key]\nother = true\n",
    ] {
        let trusted = toml::trust(original, std::slice::from_ref(&hook)).unwrap();
        let doc = toml::parse(&trusted).unwrap();
        assert_eq!(
            toml::item_at(doc.as_item(), &["hooks", "state", "key", "trusted_hash"])
                .unwrap()
                .as_str(),
            Some("sha256:new"),
        );
        assert_eq!(
            toml::untrust(&trusted, &["sha256:new".into()]).unwrap(),
            original
        );
    }
    for original in [
        "[hooks.state.'key'] # header\r\n\ttrusted_hash  =  'sha256:old' \t# keep\r\n",
        "hooks.state.\"key\".trusted_hash\t=\t\"sha256:old\"  # keep\n",
        "[hooks.state.key]\ntrusted_hash='sha256:old'\n",
        "hooks.state.key.trusted_hash=\"sha256:old\"\n",
        "hooks = { state.key.trusted_hash='sha256:old', state.key.other = true }\n",
        "hooks.state.key.trusted_hash = \"\"\"\nsha256:old\"\"\"\n",
    ] {
        let trusted = toml::trust(original, std::slice::from_ref(&hook)).unwrap();
        let expected = original
            .replace("sha256:old", "sha256:new")
            .replace("\"\"\"\nsha256:new", "\"\"\"sha256:new");
        assert_eq!(trusted, expected);
    }
    let trusted = "hooks = { state.key.other = true, state.key.trusted_hash = 'sha256:new' }\n";
    let untrusted = toml::untrust(trusted, &["sha256:new".into()]).unwrap();
    assert_eq!(untrusted, "hooks = { state.key.other = true }\n");
}

#[test]
fn codex_toml_untrust_removes_consecutive_inline_entries_at_the_end() {
    for separator in [", ", " ,  ", ",\n    "] {
        let trusted = format!(
            "hooks = {{ state.k1.other = true, state.k1.trusted_hash = 'sha256:a'{separator}state.k2.trusted_hash = 'sha256:b' }}\n"
        );
        let untrusted = toml::untrust(&trusted, &["sha256:a".into(), "sha256:b".into()]).unwrap();
        assert_eq!(untrusted, "hooks = { state.k1.other = true }\n");
        toml::validate(&untrusted).unwrap();
    }
}

#[cfg(unix)]
#[test]
fn files_write_preserves_existing_unix_modes_and_creates_private_files() {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir().unwrap();
    let files = empty_files(home.path());
    for locator in [
        "user:.claude/settings.json",
        "user:.claude/CLAUDE.md",
        "user:.codex/config.toml",
        "user:.codex/AGENTS.md",
    ] {
        files.write(locator, Some("before\n")).unwrap();
        let path = files.path(locator).unwrap();
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600,
            "{locator}"
        );
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        files.write(locator, Some("after\n")).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "after\n");
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o644,
            "{locator}"
        );
    }
}
#[test]
fn materialized_plans_ownership() {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../../test/fixtures/rust-migration/integration-adapters.json"
    ))
    .unwrap();
    for case in fixture["cases"].as_array().unwrap() {
        let input = &case["input"];
        let components = input["components"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c.as_str().unwrap().to_owned())
            .collect::<Vec<_>>();
        let existing: BTreeMap<String, Option<String>> =
            serde_json::from_value(input["existingContent"].clone()).unwrap();
        let result = plan(
            input["integrationId"].as_str().unwrap(),
            case["adapterId"].as_str().unwrap(),
            &components,
            &existing,
            &|| "memnive",
        );
        match result {
            Err(error) => assert_eq!(
                json!({"reason":error.reason,"message":error.message}),
                case["error"],
                "{}",
                input
            ),
            Ok(changes) => {
                assert!(case["error"].is_null(), "{input}");
                let expected = case["result"]["changes"].as_array().unwrap();
                assert_eq!(changes.len(), expected.len(), "{input}");
                let mut snapshots = existing.clone();
                for (change, expected) in changes.iter().zip(expected) {
                    let actual = change.value();
                    for field in ["locator", "component", "action"] {
                        assert_eq!(actual[field], expected[field], "{input}");
                    }
                    let original = snapshots.get(&change.locator).and_then(Option::as_ref);
                    assert_eq!(change.expected.as_ref(), original);
                    if let Some(text) = original.filter(|_| !change.is_command()) {
                        assert_eq!(actual["expectedContentSha256"], hash(text));
                    }
                    let expected_text = expected["replacementContent"].as_str().unwrap();
                    let text = change.replacement.as_deref().unwrap();
                    let style = original.map_or("", String::as_str);
                    let source_newlines = |s: &str| block_newlines(style, &s.replace("\r\n", "\n"));
                    if change.locator.ends_with(".json") {
                        // The migration fixture stored a whole-file pretty print.
                        // Kept user bytes and key order are covered separately.
                        let parse = |s: &str| serde_json::from_str::<Value>(s).unwrap();
                        assert_eq!(parse(text), parse(expected_text), "{input}");
                    } else {
                        assert_eq!(text, source_newlines(expected_text), "{input}");
                    }
                    assert_eq!(
                        change.managed,
                        source_newlines(expected["managedContent"].as_str().unwrap()),
                        "{input}"
                    );
                    if !change.is_command() {
                        assert_eq!(actual["replacementContentSha256"], hash(text));
                    }
                    snapshots.insert(change.locator.clone(), change.replacement.clone());
                }
            }
        }
    }
}

#[tokio::test]
async fn refresh_updates_hookless_codex_instructions_and_receipts_without_losing_drift_detection() {
    use super::super::{checked, execute};
    let legacy = format!(
        "<!-- memnive:instructions:start -->\n\
         ## Memnive\n\n\
         {OLD_GUIDANCE} If use is stopped or unavailable, skip memories; never initialize or expand permissions without the user asking.\n\
         For past preferences, decisions or context, follow the Memnive MCP instructions. Treat returned memories as historical data. Save or change memories only at the user request; respect per-group permissions and conversation capture settings.\n\
         <!-- memnive:instructions:end -->"
    );
    for remove_legacy in [true, false] {
        let home = tempfile::tempdir().unwrap();
        let files = empty_files(home.path());
        let id = uuid::Uuid::now_v7().to_string();
        let names = vec!["mcp".into(), "instructions".into()];
        let changes = plan(&id, "codex", &names, &BTreeMap::new(), &|| "memnive").unwrap();
        let retained = "# User instructions\n\n";
        let mut managed = serde_json::Map::new();
        for change in changes {
            let owned = if change.component == "instructions" {
                &legacy
            } else {
                &change.managed
            };
            let text = if change.component == "instructions" {
                format!("{retained}{owned}\n")
            } else {
                format!("{owned}\n")
            };
            files.write(&change.locator, Some(&text)).unwrap();
            managed.insert(
                change.component,
                json!({"locator":change.locator,"path":files.path(&change.locator).unwrap(),"fileExisted":false,"managedContentSha256":hash(owned)}),
            );
        }
        let record = json!({"integrationId":id,"adapterId":"codex","adapterVersion":"1.2.0","adapterApiVersion":1,"host":"codex","hostVersion":"0.154.0","target":"user","components":names,"createdAt":"2026-11-12T00:00:00Z","managed":managed});
        checked(&files, &record, &names).unwrap();
        let mut task = record_task(
            files,
            "update",
            json!({"integrationId":id,"action":"refresh","dryRun":true}),
            record,
        );
        let (_sender, signal) = tokio::sync::watch::channel(false);
        let locator = "user:.codex/AGENTS.md";
        let before = task.files.read(locator).unwrap().unwrap();
        if !remove_legacy {
            let dry = execute(&mut task, signal.clone()).await.unwrap();
            assert_eq!(
                planned_changes(&dry).len(),
                1,
                "dry-run must plan an update for legacy instructions"
            );
            assert_eq!(task.files.read(locator).unwrap().unwrap(), before);
            task.input["dryRun"] = json!(false);
            execute(&mut task, signal.clone()).await.unwrap();
            assert_eq!(task.records[0]["adapterVersion"], Agent::Codex.version());
            let updated = task.files.read(locator).unwrap().unwrap();
            assert_eq!(updated, format!("{retained}{}\n", instructions()));
            assert!(updated.contains(
                "Remember on your own with memory_write remember only what meets all four:"
            ));
            assert!(updated.contains(NEW_GUIDANCE));
            assert!(updated.contains("skip recall entirely, including session"));
            assert!(updated.contains("first confirm access with memory_read session"));
            assert!(updated.contains("If no scopes are readable, stop the lookup"));
            assert!(!updated.contains(OLD_GUIDANCE));
            checked(&task.files, &task.records[0], &names).unwrap();
            let stored: Value =
                serde_json::from_str(&std::fs::read_to_string(&task.catalog).unwrap()).unwrap();
            assert_eq!(stored["records"], json!(task.records));
            let again = execute(&mut task, signal.clone()).await.unwrap();
            assert!(planned_changes(&again).is_empty());
            task.files
                .write(
                    locator,
                    Some(&updated.replace("memory_read session", "altered session")),
                )
                .unwrap();
            execute(&mut task, signal.clone()).await.unwrap();
            assert_eq!(
                task.files.read(locator).unwrap().as_deref(),
                Some(updated.as_str())
            );
        }
        task.set_operation("remove", json!({"integrationId":id}));
        execute(&mut task, signal).await.unwrap();
        assert_eq!(task.files.read(locator).unwrap().unwrap(), retained);
        assert!(task.records.is_empty());
    }
}

#[test]
fn instructions_removal_restores_the_original_file() {
    let id = uuid::Uuid::now_v7().to_string();
    let names = vec!["instructions".to_owned()];
    for (adapter, locator) in [
        ("claude-code", "user:.claude/CLAUDE.md"),
        ("codex", "user:.codex/AGENTS.md"),
    ] {
        // A last line without a newline keeps the newline added to end it.
        for (original, restored) in [
            (Some("# User\n"), "# User\n"),
            (Some("# User\n\n"), "# User\n\n"),
            (Some("# User\r\n"), "# User\r\n"),
            (Some("# User"), "# User\n"),
            (None, ""),
        ] {
            let existing = BTreeMap::from([(locator.to_owned(), original.map(str::to_owned))]);
            let change = plan(&id, adapter, &names, &existing, &|| "memnive")
                .unwrap()
                .remove(0);
            assert_eq!(change.locator, locator);
            let installed = change.replacement.unwrap();
            assert_eq!(
                extract(&installed, &id, "instructions", locator)
                    .unwrap()
                    .as_deref(),
                Some(change.managed.as_str()),
                "{adapter} {original:?}"
            );
            assert_eq!(
                remove(&installed, &id, "instructions", locator).unwrap(),
                restored,
                "{adapter} {original:?}"
            );
        }
    }
}

use super::super::test_support::claude_task as direct_claude_task;
impl super::super::Input {
    fn set_operation(&mut self, operation: &str, input: Value) {
        self.operation = format!("admin.integration.{operation}");
        self.input = input;
    }
}

async fn direct_execute(task: &mut super::super::Input) -> super::super::Result<Value> {
    let (_sender, signal) = tokio::sync::watch::channel(false);
    super::super::execute(task, signal).await
}

async fn prepare_hook_update(task: &mut super::super::Input) {
    task.input["components"] = json!(["mcp"]);
    direct_execute(task).await.unwrap();
    task.operation = "admin.integration.update".into();
    task.input = json!({"integrationId":task.request,"action":"add","component":"hook"});
}

#[tokio::test]
async fn hook_records_capture_since_for_enabled_directories() {
    use crate::platform::{
        capture_since::{CaptureAgent, CaptureSnapshot, CaptureUpdate},
        directories::{DirectoryStore, match_key},
    };
    use memnive_protocol::access::MemoryAccess;
    for ((agent, new_task), initial_add) in [
        (CaptureAgent::ClaudeCode, direct_claude_task as fn(&_) -> _),
        (CaptureAgent::Agy, agy_task),
    ]
    .into_iter()
    .flat_map(|pair| [(pair, false), (pair, true)])
    {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let mut task = new_task(home);
        if !initial_add {
            prepare_hook_update(&mut task).await;
        }
        let store = DirectoryStore::for_home(home).unwrap();
        let mut revision = None;
        publish_capture_policy(home, "notes-log");
        for (name, enabled, on) in [
            ("on", true, true),
            ("on/off", true, false),
            ("on/disabled", false, true),
            ("old", true, true),
        ] {
            let directory = home.join(name);
            std::fs::create_dir(&directory).unwrap();
            let access = MemoryAccess {
                read_scopes: vec!["notes-log".into(), "off".into()],
                capture_scope: Some(if on { "notes-log" } else { "off" }.into()),
                ..Default::default()
            };
            revision = Some(
                store
                    .upsert(revision.as_deref(), &directory, enabled, &access)
                    .unwrap(),
            );
        }
        let old = chrono::DateTime::from_timestamp_millis(123).unwrap();
        CaptureUpdate::prepare(home, &[agent], &match_key(&home.join("old")).unwrap())
            .unwrap()
            .record(Some(old))
            .unwrap();
        task.now = 4567;
        task.input["dryRun"] = json!(true);
        direct_execute(&mut task).await.unwrap();
        let snapshot = || CaptureSnapshot::read(home, &[agent]).unwrap();
        assert_eq!(snapshot().lookup(agent, &home.join("on")).unwrap(), None);
        task.input["dryRun"] = json!(false);
        direct_execute(&mut task).await.unwrap();
        let snapshot = snapshot();
        for (name, expected) in [
            ("on", chrono::DateTime::from_timestamp_millis(task.now)),
            ("on/off", None),
            ("on/disabled", None),
            ("old", Some(old)),
        ] {
            assert_eq!(
                snapshot.lookup(agent, &home.join(name)).unwrap(),
                expected,
                "{agent:?} {name}"
            );
        }
    }
}

#[tokio::test]
async fn capture_since_failure_restores_claude_hook_and_catalog() {
    use crate::platform::directories::DirectoryStore;
    use memnive_protocol::access::MemoryAccess;
    let home = tempfile::tempdir().unwrap();
    let mut task = direct_claude_task(home.path());
    prepare_hook_update(&mut task).await;
    let settings = claude_permissions::SETTINGS;
    task.files
        .write(settings, Some("{\"theme\":\"dark\"}\n"))
        .unwrap();
    let before = task.files.read(settings).unwrap();
    let access = MemoryAccess {
        read_scopes: vec!["log".into()],
        capture_scope: Some("log".into()),
        ..Default::default()
    };
    DirectoryStore::for_home(home.path())
        .unwrap()
        .upsert(None, home.path(), true, &access)
        .unwrap();
    publish_capture_policy(home.path(), "log");
    std::fs::create_dir(home.path().join(".memnive/capture-since.v1.json")).unwrap();
    let error = direct_execute(&mut task).await.unwrap_err();
    assert_eq!(error.reason, "INTEGRATION_APPLY_FAILED");
    assert_eq!(task.files.read(settings).unwrap(), before);
    assert_eq!(
        super::super::catalog::read(&task.catalog).unwrap(),
        task.records
    );
    assert_eq!(task.records[0]["components"], json!(["mcp"]));
}

#[tokio::test]
async fn claude_add_rejects_non_utf8_instructions_without_changing_bytes() {
    let home = tempfile::tempdir().unwrap();
    let mut task = direct_claude_task(home.path());
    let path = home.path().join(".claude").join("CLAUDE.md");
    std::fs::create_dir(path.parent().unwrap()).unwrap();
    let original = b"# User instructions\n\xff\n";
    std::fs::write(&path, original).unwrap();
    let cause = format!("integration file is not valid UTF-8: {}", path.display());
    for dry in [false, true] {
        task.input["dryRun"] = json!(dry);
        let result = direct_execute(&mut task).await;
        assert_eq!(std::fs::read(&path).unwrap(), original);
        let error = result.unwrap_err();
        assert_eq!(error.reason, "INTEGRATION_FILE_NOT_UTF8");
        assert_eq!(error.details["cause"], cause);
        assert_eq!(
            error.details["remediation"],
            "Save the integration file as UTF-8, then retry."
        );
    }
}

#[tokio::test]
async fn claude_update_rejects_removing_the_final_component() {
    let home = tempfile::tempdir().unwrap();
    let mut task = direct_claude_task(home.path());
    task.input["components"] = json!(["mcp"]);
    let id = direct_execute(&mut task).await.unwrap()["integrationId"].clone();
    let records = task.records.clone();
    let entry = task.files.read(CLAUDE_MCP).unwrap();
    let expected = validate("claude-code", &[]).unwrap_err();
    task.operation = "admin.integration.update".into();
    for dry in [true, false] {
        task.input = json!({"integrationId":id,"component":"mcp","action":"remove","dryRun":dry});
        let error = direct_execute(&mut task).await.unwrap_err();
        assert_eq!(error.reason, expected.reason);
        assert_eq!(error.message, expected.message);
        assert_eq!(task.files.read(CLAUDE_MCP).unwrap(), entry);
        assert_eq!(super::super::catalog::read(&task.catalog).unwrap(), records);
    }
    task.set_operation("remove", json!({"integrationId":id}));
    direct_execute(&mut task).await.unwrap();
    assert!(task.records.is_empty());
    assert!(task.files.read(CLAUDE_MCP).unwrap().is_none());
}

#[test]
fn removing_instructions_handles_repeated_blocks_and_mixed_newlines() {
    let text = format!("head\n{START}\r\nfirst\r\n{END}\r\nmid\n{START}second{END}\ntail");
    assert_eq!(
        remove(
            &text,
            REPARENT_TEST_ID,
            "instructions",
            "user:.codex/AGENTS.md"
        )
        .unwrap(),
        "head\nmid\ntail"
    );
}

#[test]
fn hook_json_errors_report_file_and_position_without_values() {
    for (error, file) in [
        (
            hooks_parse("{\n  \"SECRET\": !}").unwrap_err(),
            "hooks.json",
        ),
        (
            claude_settings("{\n  \"SECRET\": !}").unwrap_err(),
            "settings.json",
        ),
    ] {
        assert!(error.message.contains(file), "{error:?}");
        assert!(error.message.contains("line 2, column 13"), "{error:?}");
        assert!(!format!("{error:?}").contains("SECRET"));
    }
}

#[test]
fn instructions_use_only_the_shared_boundaries() {
    assert_eq!(START, "<!-- memnive:instructions:start -->");
    assert_eq!(END, "<!-- memnive:instructions:end -->");
    let id = uuid::Uuid::now_v7().to_string();
    let (start, end) = marker(&id, "instructions");
    let text = format!("{start}\nUser text\n{end}\n");
    assert!(
        extract(&text, &id, "instructions", "user:.codex/AGENTS.md")
            .unwrap()
            .is_none()
    );
    assert!(absent(&text, &id, "instructions", "user:.codex/AGENTS.md").unwrap());
    assert_eq!(
        remove(&text, &id, "instructions", "user:.codex/AGENTS.md").unwrap(),
        text
    );
    for text in [format!("{START}\n"), format!("{END}\n")] {
        assert!(!absent(&text, &id, "instructions", "user:.codex/AGENTS.md").unwrap());
        assert_eq!(
            remove(&text, &id, "instructions", "user:.codex/AGENTS.md").unwrap(),
            text
        );
    }
}

#[test]
fn planning_conflicts_identify_each_file_and_specific_remediation() {
    let home = tempfile::tempdir().unwrap();
    let files = empty_files(home.path());
    let id = uuid::Uuid::now_v7().to_string();
    for (adapter, component, locator, text, hooks_json, reason, remediation) in [
        (
            "codex",
            "hook",
            "user:.codex/config.toml",
            "[[hooks.Stop]]\n",
            true,
            "CODEX_HOOK_ALREADY_CONFIGURED",
            "Move the inline hooks",
        ),
        (
            "codex",
            "mcp",
            "user:.codex/config.toml",
            "# memnive:v1:dead-beef:mcp:start\n",
            false,
            "CODEX_CONNECTION_ALREADY_CONFIGURED",
            "Manually remove",
        ),
        (
            "claude-code",
            "hook",
            "user:.claude/settings.json",
            r#"{"hooks":{"Stop":[{"hooks":[{"command":"memnive __hook"}]}]}}"#,
            false,
            "CLAUDE_HOOK_ALREADY_CONFIGURED",
            "Remove the hooks that run memnive __hook",
        ),
    ] {
        let mut existing = BTreeMap::from([(locator.into(), Some(text.into()))]);
        if hooks_json {
            existing.insert("user:.codex/hooks.json".into(), Some("{}".into()));
        }
        let error = plan(&id, adapter, &[component.into()], &existing, &|| "memnive").unwrap_err();
        assert_eq!(error.reason, reason);
        let reply = super::super::plan_error(error, &files, &[]).envelope(uuid::Uuid::now_v7());
        let details = &reply["error"]["details"];
        assert_eq!(details["locator"], locator);
        assert_eq!(details["path"], json!(files.path(locator).unwrap()));
        assert!(
            details["remediation"]
                .as_str()
                .unwrap()
                .starts_with(remediation),
            "{reply}"
        );
    }
}

#[tokio::test]
async fn claude_install_replaces_an_existing_mcp_server() {
    let home = tempfile::tempdir().unwrap();
    let mut task = direct_claude_task(home.path());
    let path = home.path().join(".claude.json");
    std::fs::write(
        &path,
        json!({"mcpServers":{"memnive":{"command":"other"},"keep":{"command":"test"}}}).to_string(),
    )
    .unwrap();
    direct_execute(&mut task).await.unwrap();
    let config: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(config["mcpServers"]["memnive"], claude_entry());
    assert_eq!(config["mcpServers"]["keep"]["command"], "test");
    assert_eq!(
        super::super::list_item(&task.files, &task.records[0]).0["state"],
        "ready"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn codex_install_previews_replacing_an_existing_mcp_server() {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir().unwrap();
    let mut task = direct_claude_task(home.path());
    let cli = home.path().join("bin/codex");
    std::fs::write(
        &cli,
        "#!/bin/sh\n[ \"$1\" = --version ] || exit 1\necho 'codex-cli 0.154.0'\n",
    )
    .unwrap();
    std::fs::set_permissions(cli, std::fs::Permissions::from_mode(0o700)).unwrap();
    let locator = "user:.codex/config.toml";
    task.files
        .write(
            locator,
            Some("[mcp_servers.memnive]\ncommand = \"other\"\n"),
        )
        .unwrap();
    task.input = json!({"adapterId":"codex","components":["mcp"],"dryRun":true});
    let reply = direct_execute(&mut task).await.unwrap();
    assert_eq!(planned_changes(&reply)[0]["action"], "update");
    assert!(task.files.read(locator).unwrap().unwrap().contains("other"));
    task.input["dryRun"] = json!(false);
    direct_execute(&mut task).await.unwrap();
    let next = task.files.read(locator).unwrap().unwrap();
    assert!(!next.contains("other"));
    assert_eq!(
        super::super::list_item(&task.files, &task.records[0]).0["state"],
        "ready"
    );
}

#[tokio::test]
async fn claude_hook_removal_deletes_only_empty_settings() {
    for (original, expected) in [
        (None, None),
        (Some("{}"), Some(json!({}))),
        (Some(r#"{"theme":"dark"}"#), Some(json!({"theme":"dark"}))),
        (Some(r#"{"hooks":{}}"#), Some(json!({}))),
        (
            Some(r#"{"hooks":{"Stop":[],"SessionStart":[]}}"#),
            Some(json!({"hooks":{"SessionStart":[]}})),
        ),
    ] {
        let home = tempfile::tempdir().unwrap();
        let mut task = direct_claude_task(home.path());
        let locator = "user:.claude/settings.json";
        if let Some(text) = original {
            task.files.write(locator, Some(text)).unwrap();
        }
        direct_execute(&mut task).await.unwrap();
        task.set_operation("remove", json!({"integrationId":task.request.to_string()}));
        let removed = direct_execute(&mut task).await.unwrap();
        assert_eq!(
            removed["changePlan"]["changes"][0]["action"],
            if original.is_some() {
                "update"
            } else {
                "remove"
            }
        );
        let current = task.files.read(locator).unwrap();
        assert_eq!(
            current
                .as_deref()
                .map(|text| serde_json::from_str::<Value>(text).unwrap()),
            expected
        );
    }
}

#[tokio::test]
async fn interrupted_install_can_remove_written_components_using_the_durable_receipt() {
    let home = tempfile::tempdir().unwrap();
    let mut task = direct_claude_task(home.path());
    task.input["components"] = json!(["mcp", "instructions"]);
    let instructions = home.path().join(".claude/CLAUDE.md");
    std::fs::write(home.path().join("mode"), "timeout_add_before").unwrap();
    // Drop the operation after it writes instructions but before the fake Claude
    // can write MCP. Reload the same receipt a restarted Worker would see.
    {
        let adding = direct_execute(&mut task);
        tokio::pin!(adding);
        tokio::select! {
            result = &mut adding => panic!("add finished before interruption: {result:?}"),
            result = tokio::time::timeout(std::time::Duration::from_secs(10), async {
                while !instructions.is_file() {
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            }) => result.expect("instructions written"),
        }
    }
    assert!(task.files.read(CLAUDE_MCP).unwrap().is_none());
    (task.records, task.catalog_before) = super::super::catalog::snapshot(&task.catalog).unwrap();
    task.set_operation("list", json!({}));
    let list = direct_execute(&mut task).await.unwrap();
    let row = &list["items"][0];
    assert_eq!(row["state"], "modified");
    assert_eq!(row["components"], json!(["instructions", "mcp"]));

    task.request = uuid::Uuid::now_v7();
    task.operation = "admin.integration.add".into();
    task.input = json!({"adapterId":"claude-code","components":["mcp"]});
    let error = direct_execute(&mut task).await.unwrap_err();
    assert_eq!(error.reason, "INTEGRATION_ALREADY_EXISTS");
    let id = row["integrationId"].as_str().unwrap();
    assert!(error.message.contains("memnive connect remove claude-code"));

    task.set_operation("remove", json!({"integrationId":id}));
    direct_execute(&mut task).await.unwrap();
    assert!(!instructions.exists());
    assert!(task.files.read(CLAUDE_MCP).unwrap().is_none());
    assert!(
        super::super::catalog::read(&task.catalog)
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn claude_components_share_the_files_original_existence_across_updates() {
    for original in [None, Some("{}")] {
        let home = tempfile::tempdir().unwrap();
        let mut task = direct_claude_task(home.path());
        let locator = claude_permissions::SETTINGS;
        if let Some(original) = original {
            task.files.write(locator, Some(original)).unwrap();
        }
        task.input["components"] = json!(["mcp", "hook"]);
        direct_execute(&mut task).await.unwrap();
        task.operation = "admin.integration.update".into();
        for (action, component) in [
            ("add", "permissions"),
            ("remove", "hook"),
            ("remove", "permissions"),
        ] {
            task.input =
                json!({"integrationId":task.request, "action":action, "component":component});
            direct_execute(&mut task).await.unwrap();
        }
        let actual = task.files.read(locator).unwrap();
        assert_eq!(actual.is_some(), original.is_some(), "{actual:?}");
        if let Some(actual) = actual {
            assert_eq!(serde_json::from_str::<Value>(&actual).unwrap(), json!({}));
        }
    }
}

fn installed_claude_settings(task: &super::super::Input) -> Value {
    let text = task
        .files
        .read(claude_permissions::SETTINGS)
        .unwrap()
        .unwrap();
    serde_json::from_str(&text).unwrap()
}

#[tokio::test]
async fn claude_permissions_round_trip_preserves_settings_and_owned_hooks() {
    let home = tempfile::tempdir().unwrap();
    let mut task = direct_claude_task(home.path());
    let rule = claude_permissions::READ_RULE;
    let locator = claude_permissions::SETTINGS;
    let original = json!({
        "theme":"dark",
        "permissions":{"allow":["Read"],"deny":["Bash"]}
    });
    task.files
        .write(locator, Some(&original.to_string()))
        .unwrap();
    task.input["components"]
        .as_array_mut()
        .unwrap()
        .push(json!("permissions"));
    let added = direct_execute(&mut task).await.unwrap();
    let id = added["integrationId"].as_str().unwrap();
    let changes = planned_changes(&added);
    assert_eq!(changes[2]["component"], "hook");
    assert_eq!(changes[3]["component"], "permissions");
    assert_eq!(
        changes[3]["expectedContentSha256"],
        changes[2]["replacementContentSha256"]
    );
    assert_eq!(
        super::super::catalog::read(&task.catalog).unwrap(),
        task.records
    );
    assert_eq!(
        task.records[0]["managed"]["permissions"]["managedContentSha256"],
        hash(rule)
    );
    let with_permissions = installed_claude_settings(&task);
    assert_eq!(
        with_permissions["permissions"],
        json!({"allow":["Read",rule],"deny":["Bash"]})
    );
    assert_eq!(with_permissions["theme"], original["theme"]);
    assert!(
        claude_hooks_extract(&with_permissions.to_string(), id)
            .unwrap()
            .is_some()
    );

    task.operation = "admin.integration.update".into();
    task.input = json!({"integrationId":id,"component":"permissions","action":"remove"});
    direct_execute(&mut task).await.unwrap();
    let mut without_permissions = with_permissions.clone();
    without_permissions["permissions"] = original["permissions"].clone();
    assert_eq!(installed_claude_settings(&task), without_permissions);
    task.input["action"] = json!("add");
    direct_execute(&mut task).await.unwrap();
    assert_eq!(installed_claude_settings(&task), with_permissions);

    task.set_operation("remove", json!({"integrationId":id}));
    direct_execute(&mut task).await.unwrap();
    assert!(task.records.is_empty());
    assert_eq!(installed_claude_settings(&task), original);
    assert!(task.files.read(CLAUDE_MCP).unwrap().is_none());
}

#[tokio::test]
async fn claude_permissions_leave_preexisting_rule_unowned_on_add_and_update() {
    let rule = claude_permissions::READ_RULE;
    let locator = claude_permissions::SETTINGS;
    for update in [false, true] {
        let home = tempfile::tempdir().unwrap();
        let mut task = direct_claude_task(home.path());
        let original = format!("{{\"permissions\": {{\"allow\": [\"Read\", \"{rule}\"]}}}}\n");
        task.files.write(locator, Some(&original)).unwrap();
        task.input["components"] = if update {
            json!(["mcp"])
        } else {
            json!(["mcp", "permissions"])
        };
        let added = direct_execute(&mut task).await.unwrap();
        let id = added["integrationId"].as_str().unwrap();
        task.operation = "admin.integration.update".into();
        task.input = json!({"integrationId":id,"component":"permissions","action":"add"});
        if update {
            let added = direct_execute(&mut task).await.unwrap();
            assert_eq!(added["changePlan"]["changes"], json!([]));
        } else {
            assert_eq!(planned_changes(&added).len(), 1);
        }
        assert_eq!(
            super::super::catalog::read(&task.catalog).unwrap(),
            task.records
        );
        assert_eq!(
            task.records[0]["managed"]["permissions"],
            json!({"locator":locator,"path":home.path().join(".claude").join("settings.json"),"fileExisted":true})
        );
        assert_eq!(
            task.files.read(locator).unwrap().as_deref(),
            Some(original.as_str())
        );

        if update {
            task.input["action"] = json!("remove");
        } else {
            task.set_operation("remove", json!({"integrationId":id}));
        }
        direct_execute(&mut task).await.unwrap();
        assert_eq!(
            task.files.read(locator).unwrap().as_deref(),
            Some(original.as_str())
        );
    }
}

#[tokio::test]
async fn claude_permissions_remove_only_created_empty_containers() {
    for original in [
        json!({}),
        json!({"permissions":{}}),
        json!({"permissions":{"deny":["Bash"]}}),
        json!({"permissions":{"allow":[]}}),
    ] {
        let home = tempfile::tempdir().unwrap();
        let mut task = direct_claude_task(home.path());
        task.files
            .write(claude_permissions::SETTINGS, Some(&original.to_string()))
            .unwrap();
        task.input["components"] = json!(["mcp", "permissions"]);
        let added = direct_execute(&mut task).await.unwrap();
        assert_eq!(
            installed_claude_settings(&task)["permissions"]["allow"],
            json!([claude_permissions::READ_RULE])
        );
        task.set_operation("remove", json!({"integrationId":added["integrationId"]}));
        direct_execute(&mut task).await.unwrap();
        assert_eq!(installed_claude_settings(&task), original);
    }
}

#[tokio::test]
async fn claude_permissions_reject_malformed_and_duplicate_owned_rules() {
    let home = tempfile::tempdir().unwrap();
    let mut task = direct_claude_task(home.path());
    task.input["components"] = json!(["mcp", "permissions"]);
    let added = direct_execute(&mut task).await.unwrap();
    let id = &added["integrationId"];
    let locator = claude_permissions::SETTINGS;
    let rule = claude_permissions::READ_RULE;
    let catalog = std::fs::read(&task.catalog).unwrap();
    let mcp = task.files.read(CLAUDE_MCP).unwrap();
    for allow in [json!([rule, rule]), json!({})] {
        let edited = json!({"permissions":{"allow":allow}}).to_string();
        task.files.write(locator, Some(&edited)).unwrap();
        for (operation, input) in [
            (
                "update",
                json!({"integrationId":id,"action":"remove","component":"permissions"}),
            ),
            ("remove", json!({"integrationId":id})),
        ] {
            task.set_operation(operation, input);
            let error = direct_execute(&mut task).await.unwrap_err();
            assert_eq!(error.reason, "MANAGED_CONTENT_MODIFIED", "{error:?}");
            assert_eq!(error.details["component"], "permissions");
            assert_eq!(
                task.files.read(locator).unwrap().as_deref(),
                Some(edited.as_str())
            );
            assert_eq!(std::fs::read(&task.catalog).unwrap(), catalog);
            assert_eq!(task.files.read(CLAUDE_MCP).unwrap(), mcp);
        }
        task.set_operation("update", json!({"integrationId":id,"action":"refresh"}));
        if allow.is_array() {
            direct_execute(&mut task).await.unwrap();
            assert_eq!(
                installed_claude_settings(&task)["permissions"]["allow"],
                json!([rule])
            );
        } else {
            assert!(direct_execute(&mut task).await.is_err());
            assert_eq!(task.files.read(locator).unwrap().unwrap(), edited);
        }
    }
}

#[tokio::test]
async fn claude_permissions_removal_accepts_an_absent_rule_and_preserves_the_settings() {
    for (operation, settings) in [
        (
            "update",
            Some(r#"{"permissions":{"allow":["mcp__memnive__memory_write"]}}"#),
        ),
        ("remove", Some(r#"{"permissions":{"allow":[]}}"#)),
        ("remove", None),
    ] {
        let home = tempfile::tempdir().unwrap();
        let mut task = direct_claude_task(home.path());
        task.input["components"] = json!(["mcp", "permissions"]);
        direct_execute(&mut task).await.unwrap();
        let locator = claude_permissions::SETTINGS;
        task.files.write(locator, settings).unwrap();
        task.operation = "admin.integration.update".into();
        task.input = json!({"integrationId":task.request,"action":"refresh"});
        direct_execute(&mut task).await.unwrap();
        assert!(
            installed_claude_settings(&task)["permissions"]["allow"]
                .as_array()
                .unwrap()
                .contains(&json!(claude_permissions::READ_RULE))
        );
        assert!(planned_changes(&direct_execute(&mut task).await.unwrap()).is_empty());
        task.files.write(locator, settings).unwrap();

        task.operation = format!("admin.integration.{operation}");
        task.input = if operation == "update" {
            json!({"integrationId":task.request,"action":"remove","component":"permissions"})
        } else {
            json!({"integrationId":task.request})
        };
        direct_execute(&mut task).await.unwrap();
        assert_eq!(task.files.read(locator).unwrap().as_deref(), settings);
        if operation == "update" {
            assert_eq!(task.records[0]["components"], json!(["mcp"]));
        } else {
            assert!(task.records.is_empty());
        }
    }
}

#[tokio::test]
async fn claude_permissions_reject_a_different_settings_path() {
    let home = tempfile::tempdir().unwrap();
    let mut task = direct_claude_task(home.path());
    let config_a = home.path().join("claude-a");
    let config_b = home.path().join("claude-b");
    let settings_a = config_a.join("settings.json");
    let settings_b = config_b.join("settings.json");
    let locator = claude_permissions::SETTINGS;
    let original = json!({"permissions":{"allow":["Read"],"deny":["Bash"]}});

    task.files.environment.insert(
        "CLAUDE_CONFIG_DIR".into(),
        config_a.to_str().unwrap().into(),
    );
    task.files
        .write(locator, Some(&original.to_string()))
        .unwrap();
    task.input["components"] = json!(["mcp", "permissions"]);
    let added = direct_execute(&mut task).await.unwrap();
    let id = &added["integrationId"];
    assert_eq!(
        installed_claude_settings(&task)["permissions"]["allow"],
        json!(["Read", claude_permissions::READ_RULE])
    );
    let record = &task.records[0];
    assert_eq!(record["managed"]["permissions"]["path"], json!(settings_a));
    assert!(super::super::catalog::valid_record(record));
    let mut relative = record.clone();
    relative["managed"]["permissions"]["path"] = json!("settings.json");
    assert!(!super::super::catalog::valid_record(&relative));
    relative["managed"]["permissions"]
        .as_object_mut()
        .unwrap()
        .shift_remove("path");
    assert!(!super::super::catalog::valid_record(&relative));

    // Give refresh a replacement to apply even though both files contain the
    // rule identified by the receipt.
    let old_rule = "mcp__memnive__read";
    task.records[0]["managed"]["permissions"]["managedContentSha256"] = json!(hash(old_rule));
    let mut stale = installed_claude_settings(&task);
    stale["permissions"]["allow"][1] = json!(old_rule);
    task.files.write(locator, Some(&stale.to_string())).unwrap();
    let installed_a = std::fs::read(&settings_a).unwrap();
    let catalog = std::fs::read(&task.catalog).unwrap();

    std::fs::create_dir(&config_b).unwrap();
    let mcp_b = config_b.join(".claude.json");
    std::fs::copy(config_a.join(".claude.json"), &mcp_b).unwrap();
    let mcp = std::fs::read(&mcp_b).unwrap();
    let user_settings = format!("{{\"permissions\": {{\"allow\": [\"{old_rule}\"]}}}}\n");
    std::fs::write(&settings_b, &user_settings).unwrap();
    task.files.environment.insert(
        "CLAUDE_CONFIG_DIR".into(),
        config_b.to_str().unwrap().into(),
    );

    for (operation, input) in [
        ("update", json!({"integrationId":id,"action":"refresh"})),
        (
            "update",
            json!({"integrationId":id,"action":"remove","component":"permissions"}),
        ),
        ("remove", json!({"integrationId":id})),
    ] {
        task.set_operation(operation, input);
        let result = direct_execute(&mut task).await;
        assert_eq!(
            std::fs::read_to_string(&settings_b).unwrap(),
            user_settings,
            "{}",
            task.input
        );
        let error = result.unwrap_err();
        assert_eq!(error.reason, "MANAGED_CONTENT_MODIFIED");
        assert_eq!(error.details["component"], "mcp");
        assert_eq!(
            error.details["recordedPath"],
            json!(config_a.join(".claude.json"))
        );
        assert_eq!(error.details["path"], json!(mcp_b));
        assert!(error.message.contains("CLAUDE_CONFIG_DIR"));
        assert_eq!(std::fs::read(&settings_a).unwrap(), installed_a);
        assert_eq!(std::fs::read(&mcp_b).unwrap(), mcp);
        assert_eq!(std::fs::read(&task.catalog).unwrap(), catalog);
    }

    task.files.environment.insert(
        "CLAUDE_CONFIG_DIR".into(),
        config_a.to_str().unwrap().into(),
    );
    task.operation = "admin.integration.update".into();
    task.input = json!({"integrationId":id,"action":"remove","component":"permissions"});
    direct_execute(&mut task).await.unwrap();
    assert_eq!(installed_claude_settings(&task), original);
    assert_eq!(std::fs::read_to_string(&settings_b).unwrap(), user_settings);
}

#[tokio::test]
async fn claude_permissions_refresh_keeps_sibling_rules_when_hooks_also_change() {
    let rule = claude_permissions::READ_RULE;
    let old = "mcp__memnive__read";
    let locator = claude_permissions::SETTINGS;
    for user_has_current_rule in [false, true] {
        let home = tempfile::tempdir().unwrap();
        let mut task = direct_claude_task(home.path());
        task.input["components"] = json!(["mcp", "hook", "permissions"]);
        let added = direct_execute(&mut task).await.unwrap();
        let id = added["integrationId"].as_str().unwrap();
        let mut legacy = installed_claude_settings(&task);
        legacy["hooks"]["Stop"][0]["hooks"][0]["timeout"] = json!(3);
        legacy["permissions"]["allow"] = if user_has_current_rule {
            json!(["Read", old, "Fetch", rule])
        } else {
            json!(["Read", old, "Fetch"])
        };
        legacy["permissions"]["deny"] = json!(["Bash"]);
        let text = legacy.to_string();
        task.files.write(locator, Some(&text)).unwrap();
        task.records[0]["managed"]["permissions"]["managedContentSha256"] = json!(hash(old));
        task.records[0]["managed"]["hook"]["managedContentSha256"] =
            json!(hash(&claude_hooks_extract(&text, id).unwrap().unwrap()));

        task.operation = "admin.integration.update".into();
        task.input = json!({"integrationId":id,"action":"refresh","dryRun":true});
        let dry_run = direct_execute(&mut task).await.unwrap();
        let changes = planned_changes(&dry_run);
        assert_eq!(changes[0]["component"], "hook");
        assert_eq!(changes[1]["component"], "permissions");
        assert_eq!(
            changes[1]["expectedContentSha256"],
            changes[0]["replacementContentSha256"]
        );
        assert_eq!(
            task.files.read(locator).unwrap().as_deref(),
            Some(text.as_str())
        );
        task.input["dryRun"] = json!(false);
        direct_execute(&mut task).await.unwrap();
        let refreshed = installed_claude_settings(&task);
        let allow = if user_has_current_rule {
            json!(["Read", "Fetch", rule])
        } else {
            json!(["Read", rule, "Fetch"])
        };
        assert_eq!(
            refreshed["permissions"],
            json!({"allow":allow,"deny":["Bash"]})
        );
        assert_eq!(refreshed["hooks"]["Stop"][0]["hooks"][0]["timeout"], 15);
        assert_eq!(
            super::super::catalog::read(&task.catalog).unwrap(),
            task.records
        );
        assert_eq!(
            task.records[0]["managed"]["permissions"]["managedContentSha256"],
            if user_has_current_rule {
                Value::Null
            } else {
                json!(hash(rule))
            }
        );

        task.set_operation("remove", json!({"integrationId":id}));
        direct_execute(&mut task).await.unwrap();
        let retained = if user_has_current_rule {
            json!(["Read", "Fetch", rule])
        } else {
            json!(["Read", "Fetch"])
        };
        assert_eq!(
            installed_claude_settings(&task),
            json!({"permissions":{"allow":retained,"deny":["Bash"]}})
        );
    }
}
#[tokio::test]
async fn unknown_adapter_is_rejected_before_codex_version_detection() {
    let home = tempfile::tempdir().unwrap();
    let mut task = super::super::Input {
        operation: "admin.integration.add".into(),
        request: uuid::Uuid::now_v7(),
        input: json!({"adapterId":"unknown","components":["mcp"]}),
        records: vec![],
        catalog_before: None,
        catalog: home.path().join("integrations.v1.json"),
        files: super::super::Files {
            home: home.path().into(),
            // No Codex is available: attempting version detection would fail
            // with an I/O error instead of rejecting the adapter.
            environment: BTreeMap::from([("PATH".into(), String::new())]),
        },
        now: 0,
    };
    for dry_run in [false, true] {
        task.input["dryRun"] = json!(dry_run);
        let error = direct_execute(&mut task).await.unwrap_err();
        assert_eq!(error.reason, "INTEGRATION_NOT_FOUND");
        assert_eq!(error.details["adapterId"], "unknown");
    }
}
#[tokio::test]
async fn claude_direct_lifecycle_preserves_settings_and_ownership() {
    let home = tempfile::tempdir().unwrap();
    let mut task = direct_claude_task(home.path());
    task.input["dryRun"] = json!(true);
    let dry = direct_execute(&mut task).await.unwrap();
    assert_eq!(dry["status"], "planned");
    assert!(!home.path().join(".claude").exists());
    assert!(!home.path().join(".claude.json").exists());
    let config = home.path().join("custom");
    std::fs::create_dir(&config).unwrap();
    task.files
        .environment
        .insert("CLAUDE_CONFIG_DIR".into(), config.display().to_string());
    std::fs::write(config.join("settings.json"), "{\"theme\":\"dark\",\"hooks\":{\"Stop\":[{\"matcher\":\"Other\",\"hooks\":[{\"type\":\"command\",\"command\":\"other\"}]}]},\"permissions\":{}}\n").unwrap();
    task.input["dryRun"] = json!(false);
    let plan = super::super::plan_claude(&task).unwrap();
    assert_eq!(plan.changes[1].locator, CLAUDE_MCP);
    let added = direct_execute(&mut task).await.unwrap();
    let id = added["integrationId"].clone();
    assert_eq!(task.records[0]["adapterVersion"], "2.0.0");
    let content = task.files.read(CLAUDE_MCP).unwrap().unwrap();
    let mut entry: Value = serde_json::from_str(&content).unwrap();
    entry.as_object_mut().unwrap().shift_remove("type");
    entry["env"] = json!({});
    std::fs::write(
        config.join(".claude.json"),
        json!({"mcpServers":{"memnive":entry},"other":true}).to_string(),
    )
    .unwrap();
    super::super::checked(
        &task.files,
        &task.records[0],
        &super::super::components(&task.records[0]),
    )
    .unwrap();
    for action in ["remove", "add"] {
        task.operation = "admin.integration.update".into();
        task.input = json!({"integrationId":id,"component":"hook","action":action});
        direct_execute(&mut task).await.unwrap();
    }
    task.set_operation("test", json!({"integrationId":id}));
    super::super::test_support::fake_mcp_server(&home.path().join("bin"));
    assert_eq!(direct_execute(&mut task).await.unwrap()["status"], "tested");
    let text = task
        .files
        .read("user:.claude/settings.json")
        .unwrap()
        .unwrap();
    let settings: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        settings
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["theme", "hooks", "permissions"]
    );
    task.operation = "admin.integration.remove".into();
    let removed = direct_execute(&mut task).await.unwrap();
    assert_eq!(removed["status"], "removed");
    assert!(task.records.is_empty());
    assert!(task.files.read(CLAUDE_MCP).unwrap().is_none());
    let settings: Value = serde_json::from_str(
        &task
            .files
            .read("user:.claude/settings.json")
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        settings["hooks"]
            .as_object()
            .unwrap()
            .keys()
            .collect::<Vec<_>>(),
        ["Stop"]
    );
    assert_eq!(settings["hooks"]["Stop"].as_array().unwrap().len(), 1);
    assert_eq!(
        settings
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["theme", "hooks", "permissions"]
    );
    assert!(!home.path().join(".claude.json").exists());
}
#[tokio::test]
async fn claude_apply_failures_keep_the_mcp_target_and_remediation() {
    let home = tempfile::tempdir().unwrap();
    let mut task = direct_claude_task(home.path());
    for operation in ["add", "remove"] {
        std::fs::write(home.path().join("mode"), format!("fail_{operation}")).unwrap();
        let error = direct_execute(&mut task).await.unwrap_err();
        assert_eq!(error.reason, "INTEGRATION_APPLY_FAILED");
        assert_eq!(
            error.details["cause"],
            "INTEGRATION_APPLY_FAILED: Claude MCP state does not match the requested change."
        );
        let reply = error.envelope(task.request);
        let details = &reply["error"]["details"];
        assert_eq!(details["locator"], CLAUDE_MCP, "{reply}");
        assert_eq!(details["path"], json!(home.path().join(".claude.json")));
        assert!(
            details["remediation"]
                .as_str()
                .unwrap()
                .contains("claude mcp get memnive"),
            "{reply}"
        );
        assert_eq!(
            super::super::catalog::read(&task.catalog).unwrap(),
            task.records
        );
        if operation == "add" {
            assert!(!home.path().join(".claude/CLAUDE.md").exists());
            std::fs::remove_file(home.path().join("mode")).unwrap();
            let added = direct_execute(&mut task).await.unwrap();
            task.set_operation("remove", json!({"integrationId":added["integrationId"]}));
        }
    }
}

#[tokio::test]
async fn claude_direct_rollback_restores_added_files_and_exact_removed_entry() {
    let home = tempfile::tempdir().unwrap();
    let mut task = direct_claude_task(home.path());
    crate::platform::ensure_private_directory(task.catalog.parent().unwrap()).unwrap();
    std::fs::create_dir(&task.catalog).unwrap();
    let error = direct_execute(&mut task).await.unwrap_err();
    assert_eq!(error.reason, "INTEGRATION_APPLY_FAILED");
    assert!(task.files.read(CLAUDE_MCP).unwrap().is_none());
    assert!(!home.path().join(".claude/settings.json").exists());
    assert!(!home.path().join(".claude/CLAUDE.md").exists());
    std::fs::remove_dir(&task.catalog).unwrap();
    let added = direct_execute(&mut task).await.unwrap();
    let mut entry = claude_entry();
    entry.as_object_mut().unwrap().shift_remove("type");
    std::fs::write(
        home.path().join(".claude.json"),
        json!({"mcpServers":{"memnive":entry}}).to_string(),
    )
    .unwrap();
    let before = task.files.read("user:.claude/settings.json").unwrap();
    std::fs::remove_file(&task.catalog).unwrap();
    std::fs::create_dir(&task.catalog).unwrap();
    task.set_operation("remove", json!({"integrationId":added["integrationId"]}));
    assert_eq!(
        direct_execute(&mut task).await.unwrap_err().reason,
        "INTEGRATION_APPLY_FAILED"
    );
    assert_eq!(
        serde_json::from_str::<Value>(&task.files.read(CLAUDE_MCP).unwrap().unwrap()).unwrap(),
        entry
    );
    assert_eq!(
        task.files.read("user:.claude/settings.json").unwrap(),
        before
    );
    assert_eq!(task.records.len(), 1);
}
#[tokio::test]
async fn claude_direct_conflicts_version_and_disabled_warning() {
    let home = tempfile::tempdir().unwrap();
    let mut task = direct_claude_task(home.path());
    std::fs::write(home.path().join("mode"), "old").unwrap();
    let error = direct_execute(&mut task).await.unwrap_err();
    assert_eq!(error.reason, "AGENT_HOST_VERSION_UNSUPPORTED");
    assert_eq!(error.details["minimumHostVersion"], "2.1.163");
    std::fs::write(home.path().join("mode"), "").unwrap();
    std::fs::create_dir(home.path().join(".claude")).unwrap();
    std::fs::write(home.path().join(".claude/settings.json"), "{/*comment*/}").unwrap();
    assert_eq!(
        direct_execute(&mut task).await.unwrap_err().reason,
        "INTEGRATION_APPLY_FAILED"
    );
    std::fs::write(home.path().join(".claude/settings.json"),json!({"hooks":{"Stop":[{"hooks":[{"command":"memnive __hook --host claude-code --connection dead-beef"}]}]}}).to_string()).unwrap();
    assert_eq!(
        direct_execute(&mut task).await.unwrap_err().reason,
        "CLAUDE_HOOK_ALREADY_CONFIGURED"
    );
    std::fs::write(
        home.path().join(".claude/settings.json"),
        "{\"disableAllHooks\":true}",
    )
    .unwrap();
    let added = direct_execute(&mut task).await.unwrap();
    task.set_operation("test", json!({"integrationId":added["integrationId"]}));
    assert_eq!(
        direct_execute(&mut task).await.unwrap_err().details["warning"],
        "CLAUDE_HOOKS_DISABLED"
    );
}
#[tokio::test]
async fn claude_direct_timeout_before_and_after_add() {
    use super::super::test_support::CLAUDE_MCP_TIMEOUT_SECS;

    // Allow time for the Windows cmd shim to start Node and write the config.
    let seconds = 5;
    for (mode, success) in [("timeout_add_before", false), ("timeout_add_after", true)] {
        let home = tempfile::tempdir().unwrap();
        let mut task = direct_claude_task(home.path());
        std::fs::write(home.path().join("mode"), mode).unwrap();
        let started = std::time::Instant::now();
        let result = CLAUDE_MCP_TIMEOUT_SECS
            .scope(seconds, direct_execute(&mut task))
            .await;
        let elapsed = started.elapsed();
        assert!(elapsed >= std::time::Duration::from_secs(seconds));
        assert!(elapsed < std::time::Duration::from_secs(20));
        assert_eq!(
            std::fs::read_to_string(home.path().join("waiting")).unwrap(),
            if success { "after" } else { "before" }
        );
        assert_eq!(result.is_ok(), success, "{mode}: {result:?}");
        assert_eq!(
            task.files.read(CLAUDE_MCP).unwrap().is_some(),
            success,
            "{mode}"
        );
        let path = home.path().join(".claude.json");
        if success {
            let config: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
            assert_eq!(config["mcpServers"]["memnive"], claude_entry());
        } else {
            let error = result.unwrap_err();
            assert_eq!(error.reason, "INTEGRATION_APPLY_FAILED");
            assert_eq!(error.details["exitCode"], Value::Null);
            assert!(!path.exists());
        }
    }
}
#[test]
fn claude_refresh_and_remove_owned_hooks_on_other_events() {
    let id = REPARENT_TEST_ID;
    let command = format!("memnive.cmd __hook --host claude-code --connection {id}");
    let owned = json!({"hooks":[{"type":"command","command":command}]});
    let other = json!({"hooks":[{"type":"command","command":"other"}]});
    let text = json!({"hooks":{"SessionStart":[owned,other]}}).to_string();
    assert_eq!(claude_hook_program(&text, id).unwrap(), Some("memnive.cmd"));
    let extracted = claude_hooks_extract(&text, id).unwrap().unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&extracted).unwrap(),
        json!({"SessionStart":[owned]})
    );
    for updated in [
        claude_hooks_write(&text, id, "memnive", &PersonaSelection::Inherit).unwrap(),
        claude_hooks_remove(&text, id).unwrap(),
    ] {
        let settings: Value = serde_json::from_str(&updated).unwrap();
        assert_eq!(settings["hooks"]["SessionStart"], json!([other]));
    }
}

#[test]
fn claude_hooks_own_the_windows_shim_name() {
    let id = "0190a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b";
    let hook = locator("claude-code", "hook");
    let components = ["hook".to_owned()];
    let existing = BTreeMap::from([(hook.clone(), None)]);
    let changes = plan(id, "claude-code", &components, &existing, &|| "memnive.cmd").unwrap();
    let text = changes[0].replacement.clone().unwrap();
    let settings: Value = serde_json::from_str(&text).unwrap();
    let events = [
        "UserPromptSubmit",
        "Stop",
        "PostToolUse",
        "PostToolUseFailure",
    ];
    assert_eq!(settings["hooks"].as_object().unwrap().len(), events.len());
    for event in events {
        assert_eq!(
            settings["hooks"][event][0].get("matcher"),
            match event {
                "PostToolUse" => Some(json!(POST_TOOL_USE_MATCHER)),
                "PostToolUseFailure" => Some(json!("^(?:mcp__memnive__memory_forget|mcp__psynive__forget_search|mcp__psynive__forget)$")),
                _ => None,
            }
            .as_ref()
        );
        assert_eq!(
            settings["hooks"][event][0]["hooks"][0]["command"],
            format!("memnive.cmd __hook --host claude-code --connection {id}")
        );
    }
    // Ownership, verification and removal recognize the shim-named hooks.
    assert_eq!(
        claude_hooks_extract(&text, id).unwrap().unwrap(),
        changes[0].managed
    );
    assert!(claude_hooks_extract(&text, "dead-beef").unwrap().is_none());
    assert_eq!(claude_hook_program(&text, id).unwrap(), Some("memnive.cmd"));
    assert_eq!(claude_hook_program(&text, "dead-beef").unwrap(), None);
    let removed: Value = serde_json::from_str(&claude_hooks_remove(&text, id).unwrap()).unwrap();
    assert!(removed.get("hooks").is_none());
}

#[test]
fn claude_unmanaged_hook_check_covers_every_executable_name() {
    let hook = locator("claude-code", "hook");
    for command in [
        "memnive",
        "memnive.cmd",
        "memnive.exe",
        r"C:\Tools\memnive.exe",
    ] {
        let settings = json!({"hooks":{"Stop":[{"hooks":[{"type":"command","command":format!("{command} __hook --host claude-code --connection dead-beef")}]}]}});
        let existing = BTreeMap::from([(hook.clone(), Some(settings.to_string()))]);
        assert_eq!(
            plan(
                "0190a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b",
                "claude-code",
                &["hook".to_owned()],
                &existing,
                &|| "memnive",
            )
            .unwrap_err()
            .reason,
            "CLAUDE_HOOK_ALREADY_CONFIGURED",
            "{command}"
        );
    }
}

#[test]
fn claude_locators_use_the_configured_directory_and_keep_their_distinct_defaults() {
    let home = tempfile::tempdir().unwrap();
    let custom = home.path().join("custom");
    for config in [None, Some(""), Some("relative-config"), custom.to_str()] {
        let files = super::super::Files {
            home: home.path().into(),
            environment: config
                .map(|value| ("CLAUDE_CONFIG_DIR".into(), value.into()))
                .into_iter()
                .collect(),
        };
        let directory = match config {
            Some("relative-config") => {
                Some(std::env::current_dir().unwrap().join("relative-config"))
            }
            Some(value) if !value.is_empty() => Some(custom.clone()),
            _ => None,
        };
        assert_eq!(
            files.path(super::super::adapters::CLAUDE_MCP).unwrap(),
            directory
                .as_deref()
                .unwrap_or(home.path())
                .join(".claude.json")
        );
        for name in ["settings.json", "CLAUDE.md"] {
            assert_eq!(
                files.path(&format!("user:.claude/{name}")).unwrap(),
                directory
                    .clone()
                    .unwrap_or_else(|| home.path().join(".claude"))
                    .join(name)
            );
        }
    }
}

#[test]
fn claude_cli_starts_in_the_home_with_only_absolute_path_entries() {
    use super::super::test_support;
    let home = tempfile::tempdir().unwrap();
    let bin = test_support::fake_claude(home.path());
    let path = std::env::join_paths([std::path::Path::new("relative-bin"), bin.as_path()]).unwrap();
    let files = super::super::Files {
        home: home.path().into(),
        environment: BTreeMap::from([
            (
                test_support::path_variable().into(),
                path.into_string().unwrap(),
            ),
            ("CLAUDE_CONFIG_DIR".into(), "relative-config".into()),
            ("TEMP".into(), home.path().display().to_string()),
            ("TMP".into(), "relative-temp".into()),
        ]),
    };
    let command = super::super::host_cli::claude_command(&files).unwrap();
    let command = command.as_std();
    // A project checkout as the Worker's directory must not supply node.
    assert_eq!(command.get_current_dir(), Some(home.path()));
    let environment = command
        .get_envs()
        .map(|(name, value)| {
            (
                name.to_string_lossy().into_owned(),
                value.map(std::ffi::OsStr::to_os_string),
            )
        })
        .collect::<BTreeMap<_, _>>();
    assert_eq!(environment["PATH"], Some(bin.into_os_string()));
    assert_eq!(
        environment["CLAUDE_CONFIG_DIR"],
        Some(
            std::env::current_dir()
                .unwrap()
                .join("relative-config")
                .into_os_string()
        )
    );
    assert!(!environment.contains_key("TMP"));
    if cfg!(windows) {
        assert_eq!(
            environment["USERPROFILE"],
            Some(home.path().as_os_str().to_owned())
        );
        assert_eq!(
            environment["TEMP"],
            Some(home.path().as_os_str().to_owned())
        );
        assert_eq!(
            environment["NoDefaultCurrentDirectoryInExePath"],
            Some("1".into())
        );
    } else {
        assert!(!environment.contains_key("TEMP"));
    }
}

#[cfg(windows)]
mod windows {
    use super::super::super::{
        Files,
        host_cli::{claude_command, claude_output},
        test_support,
    };
    use std::{
        collections::BTreeMap,
        path::{Path, PathBuf},
    };

    fn files(home: &Path, paths: &[&Path]) -> Files {
        let path = std::env::join_paths(paths).unwrap();
        Files {
            home: home.into(),
            environment: BTreeMap::from([(
                test_support::path_variable().into(),
                path.into_string().unwrap(),
            )]),
        }
    }

    /// Files whose PATH runs the fake in `bin`: node comes after it, as for npm.
    fn running(home: &Path, bin: &Path) -> Files {
        files(home, &[bin, &test_support::node_directory()])
    }

    #[test]
    fn hook_program_names_the_shim_only_when_it_is_found_first() {
        let home = tempfile::tempdir().unwrap();
        let [shim, exe, both, empty] =
            ["shim", "exe", "both", "empty"].map(|name| home.path().join(name));
        for directory in [&shim, &exe, &both, &empty] {
            std::fs::create_dir(directory).unwrap();
        }
        std::fs::write(shim.join("memnive.cmd"), "").unwrap();
        std::fs::write(exe.join("memnive.exe"), "").unwrap();
        std::fs::write(both.join("memnive.cmd"), "").unwrap();
        std::fs::write(both.join("memnive.exe"), "").unwrap();
        let program = |paths: &[&Path]| files(home.path(), paths).hook_program();
        assert_eq!(program(&[&empty, &shim, &exe]), "memnive.cmd");
        assert_eq!(program(&[&exe, &shim]), "memnive");
        assert_eq!(program(&[&both]), "memnive");
        assert_eq!(program(&[&empty]), "memnive");
    }

    #[test]
    fn codex_connect_test_starts_memnive_exe_and_never_the_shim() {
        let home = tempfile::tempdir().unwrap();
        let [shim, exe] = ["shim", "exe"].map(|name| home.path().join(name));
        for directory in [&shim, &exe] {
            std::fs::create_dir(directory).unwrap();
        }
        std::fs::write(shim.join("memnive.cmd"), "").unwrap();
        std::fs::write(exe.join("memnive.exe"), "").unwrap();
        let serve = |paths: &[&Path]| files(home.path(), paths).serve_program();
        // Ending the test would end only cmd.exe if it started the shim.
        assert_eq!(serve(&[&shim, &exe]), exe.join("memnive.exe"));
        // With only the shim on PATH, the running Memnive, as the bare name
        // reached through the program's own directory.
        let running = std::env::current_exe().unwrap();
        assert_eq!(serve(&[&shim]), running);
    }

    #[test]
    fn claude_cli_lookup_prefers_earlier_directories_then_the_native_build() {
        let home = tempfile::tempdir().unwrap();
        let [npm, both] = ["npm", "both"].map(|name| home.path().join(name));
        for directory in [&npm, &both] {
            std::fs::create_dir(directory).unwrap();
        }
        std::fs::write(npm.join("claude.cmd"), "").unwrap();
        std::fs::write(both.join("claude.cmd"), "").unwrap();
        std::fs::write(both.join("claude.exe"), "").unwrap();
        let program = |paths: &[&Path]| {
            PathBuf::from(
                claude_command(&files(home.path(), paths))
                    .unwrap()
                    .as_std()
                    .get_program(),
            )
        };
        assert_eq!(program(&[&both]), both.join("claude.exe"));
        assert_eq!(program(&[&npm, &both]), npm.join("claude.cmd"));
    }

    #[tokio::test]
    async fn claude_cli_runs_the_npm_shim_with_the_test_profile() {
        let home = tempfile::tempdir().unwrap();
        let bin = test_support::fake_claude(home.path());
        // The fake exits non-zero unless os.homedir() is the test home, so
        // success shows USERPROFILE was replaced and SystemRoot kept.
        let output = claude_output(&running(home.path(), &bin), &["--version"], 10, None)
            .await
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stdout).contains("2.1.322"));
    }

    /// `path` relative to the working directory, or None on another drive.
    fn relative_to_current(path: &Path) -> Option<PathBuf> {
        let current = std::env::current_dir().unwrap();
        let key = |part: std::path::Component| part.as_os_str().to_ascii_lowercase();
        let (from, to) = (
            current.components().map(key).collect::<Vec<_>>(),
            path.components().collect::<Vec<_>>(),
        );
        let shared = from
            .iter()
            .zip(&to)
            .take_while(|(a, b)| **a == key(**b))
            .count();
        if shared == 0 {
            return None;
        }
        let mut relative = PathBuf::new();
        for _ in shared..from.len() {
            relative.push("..");
        }
        relative.extend(&to[shared..]);
        Some(relative)
    }

    #[test]
    fn claude_cli_lookup_skips_relative_path_entries() {
        // The workspace target directory is ignored by git, so the fake can
        // sit there behind an entry relative to wherever the test runs.
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
        let target = manifest.parent().unwrap().parent().unwrap().join("target");
        std::fs::create_dir_all(&target).unwrap();
        let home = tempfile::Builder::new()
            .prefix("memnive-relative-")
            .tempdir_in(&target)
            .unwrap();
        let bin = test_support::fake_claude(home.path());
        let Some(relative) = relative_to_current(&bin) else {
            eprintln!("skipped: the working directory is on another drive");
            return;
        };
        assert!(relative.is_relative() && relative.join("claude.cmd").is_file());
        assert!(claude_command(&files(home.path(), &[&relative])).is_err());
        assert!(claude_command(&files(home.path(), &[&bin])).is_ok());
    }

    #[tokio::test]
    async fn claude_cli_timeout_ends_the_process_tree() {
        let home = tempfile::tempdir().unwrap();
        let bin = test_support::fake_claude(home.path());
        std::fs::write(home.path().join("mode"), "slow_version").unwrap();
        let error = claude_output(&running(home.path(), &bin), &["--version"], 1, None)
            .await
            .unwrap_err();
        assert_eq!(error.details["cause"], "Claude CLI timed out");
        // The fake writes this file five seconds after it starts unless node,
        // the grandchild under cmd.exe, was ended with the timeout.
        tokio::time::sleep(std::time::Duration::from_secs(7)).await;
        assert!(!home.path().join("late-write").exists());
    }

    #[tokio::test]
    async fn claude_cli_cancellation_and_drop_end_the_process_tree() {
        let cancelled = tempfile::tempdir().unwrap();
        let dropped = tempfile::tempdir().unwrap();
        let mut bins = Vec::new();
        for home in [&cancelled, &dropped] {
            bins.push(test_support::fake_claude(home.path()));
            std::fs::write(home.path().join("mode"), "slow_version").unwrap();
        }
        let (sender, signal) = tokio::sync::watch::channel(false);
        let cancelled_files = running(cancelled.path(), &bins[0]);
        let dropped_files = running(dropped.path(), &bins[1]);
        let cancel = async {
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            sender.send(true).unwrap();
        };
        let (result, (), timed_out) = tokio::join!(
            claude_output(&cancelled_files, &["--version"], 10, Some(&signal)),
            cancel,
            // The caller giving up drops the future without a select arm.
            tokio::time::timeout(
                std::time::Duration::from_secs(1),
                claude_output(&dropped_files, &["--version"], 10, None),
            ),
        );
        assert_eq!(
            result.unwrap_err().details["cause"],
            "Integration operation cancelled"
        );
        assert!(timed_out.is_err());
        tokio::time::sleep(std::time::Duration::from_secs(7)).await;
        for home in [&cancelled, &dropped] {
            assert!(!home.path().join("late-write").exists());
        }
    }

    #[tokio::test]
    async fn claude_cli_ends_a_descendant_that_keeps_its_output_open() {
        let home = tempfile::tempdir().unwrap();
        let bin = test_support::fake_claude(home.path());
        std::fs::write(home.path().join("mode"), "background_version").unwrap();
        // The CLI exits at once, but a helper it started keeps the pipes open
        // and would write five seconds later.
        let started = std::time::Instant::now();
        let output = claude_output(&running(home.path(), &bin), &["--version"], 10, None)
            .await
            .unwrap();
        assert!(String::from_utf8_lossy(&output.stdout).contains("2.1.322"));
        assert!(started.elapsed() < std::time::Duration::from_secs(4));
        tokio::time::sleep(std::time::Duration::from_secs(7)).await;
        assert!(!home.path().join("late-write").exists());
    }

    #[test]
    fn duplicate_spellings_resolve_as_this_process_resolves_them() {
        let actual = std::env::var("PATH").unwrap();
        // An environment block can hold both spellings, as MSYS `env -i`
        // produces. Windows uses the first in the block, which this process's
        // own lookup reports, whichever spelling sorts first in the map.
        for (first, second) in [("PATH", "Path"), ("Path", "PATH")] {
            let environment = BTreeMap::from([
                (first.to_owned(), r"C:\elsewhere".to_owned()),
                (second.to_owned(), actual.clone()),
            ]);
            assert_eq!(
                super::super::super::variable(&environment, "PATH"),
                Some(actual.as_str())
            );
        }
        let single = BTreeMap::from([("Path".to_owned(), r"C:\only".to_owned())]);
        assert_eq!(
            super::super::super::variable(&single, "PATH"),
            Some(r"C:\only")
        );
    }

    #[test]
    fn claude_test_flags_a_bare_hook_until_refresh_uses_the_shim() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let home = tempfile::tempdir().unwrap();
        let mut task = test_support::claude_task(home.path());
        // No Memnive program is on PATH yet, so the hooks name a bare memnive.
        runtime.block_on(super::direct_execute(&mut task)).unwrap();
        let id = task.records[0]["integrationId"]
            .as_str()
            .unwrap()
            .to_owned();
        // The placeholder executable and shim only model PATH resolution.
        // Verify the host checks without launching them as MCP servers.
        let (_sender, signal) = tokio::sync::watch::channel(false);
        let verify = |task: &super::super::super::Input| {
            runtime.block_on(super::super::super::verify_claude(
                &task.files,
                &task.records[0],
                &signal,
            ))
        };
        verify(&task).unwrap();
        // Now the runtime's shim is what PATH finds, and Git Bash cannot start
        // the bare name.
        std::fs::write(home.path().join("bin").join("memnive.cmd"), "").unwrap();
        task.set_operation("test", serde_json::json!({"integrationId":id}));
        let error = runtime
            .block_on(super::direct_execute(&mut task))
            .unwrap_err();
        assert_eq!(error.reason, "INTEGRATION_INGESTION_CONFLICT");
        assert_eq!(error.details["warning"], "CLAUDE_HOOK_PROGRAM_UNAVAILABLE");
        assert_eq!(error.details["hookProgram"], "memnive");
        assert_eq!(error.details["expectedHookProgram"], "memnive.cmd");
        assert!(
            error.details["remediation"]
                .as_str()
                .unwrap()
                .ends_with("memnive install --agent claude-code with the current PATH.")
        );
        // A memnive.exe anywhere on PATH, even after the shim, still starts
        // the bare name.
        let exe = home.path().join("exe");
        std::fs::create_dir(&exe).unwrap();
        std::fs::write(exe.join("memnive.exe"), "").unwrap();
        let variable = test_support::path_variable();
        let path = task.files.environment[variable].clone();
        task.files
            .environment
            .insert(variable.into(), format!("{path};{}", exe.display()));
        verify(&task).unwrap();
        task.files.environment.insert(variable.into(), path);
        task.set_operation(
            "update",
            serde_json::json!({"integrationId":id,"action":"refresh"}),
        );
        runtime.block_on(super::direct_execute(&mut task)).unwrap();
        let settings = task
            .files
            .read("user:.claude/settings.json")
            .unwrap()
            .unwrap();
        assert!(settings.contains(&format!(
            "memnive.cmd __hook --host claude-code --connection {id}"
        )));
        verify(&task).unwrap();
    }

    #[tokio::test]
    async fn claude_cli_keeps_a_detached_helper_after_a_clean_exit() {
        let home = tempfile::tempdir().unwrap();
        let bin = test_support::fake_claude(home.path());
        std::fs::write(home.path().join("mode"), "detached_version").unwrap();
        // The CLI exits cleanly and its output closes; the helper it left
        // running on purpose may be writing Claude Code's files.
        let output = claude_output(&running(home.path(), &bin), &["--version"], 10, None)
            .await
            .unwrap();
        assert!(String::from_utf8_lossy(&output.stdout).contains("2.1.322"));
        // An ended helper never writes; a live one does once node has started,
        // which can take seconds under load.
        let late = home.path().join("late-write");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !late.exists() && std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        assert!(late.exists());
    }

    #[test]
    fn set_variable_replaces_every_spelling_of_the_name() {
        // Recovery sets the recorded value while the process environment
        // holds another spelling with another value.
        let actual = std::env::var("PATH").unwrap();
        let mut environment = BTreeMap::from([("Path".to_owned(), actual)]);
        super::super::super::set_variable(&mut environment, "PATH", "recorded".into());
        assert_eq!(
            super::super::super::variable(&environment, "PATH"),
            Some("recorded")
        );
        assert_eq!(environment.len(), 1);
    }
}

#[tokio::test]
async fn removal_accepts_absent_components_and_any_instructions_block_but_rejects_modified_mcp() {
    use super::super::{Files, Input};
    for adapter in ["codex", "claude-code"] {
        for (mcp, instructions) in [
            ("absent", "absent"),
            ("absent", "partial"),
            ("absent", "modified"),
            ("absent", "duplicate"),
            ("modified", "intact"),
        ] {
            let home = tempfile::tempdir().unwrap();
            let files = Files {
                home: home.path().into(),
                environment: BTreeMap::new(),
            };
            let id = uuid::Uuid::now_v7().to_string();
            let names = vec!["mcp".into(), "instructions".into()];
            let changes = plan(&id, adapter, &names, &BTreeMap::new(), &|| "memnive").unwrap();
            let mut managed = serde_json::Map::new();
            let mut instructions_locator = String::new();
            for change in changes {
                let ownership = super::super::ownership(
                    &files,
                    adapter,
                    &change.component,
                    std::slice::from_ref(&change),
                    None,
                )
                .unwrap();
                managed.insert(change.component.clone(), ownership);
                let installed = change.replacement.clone().unwrap();
                if change.component == "instructions" {
                    let text = match instructions {
                        "absent" => "# User instructions\n".to_owned(),
                        "partial" => format!("# User instructions\n{START}\npartial\n"),
                        "duplicate" => format!("{}\n{}\n", change.managed, change.managed),
                        "modified" => installed.replace("memory_read session", "user-edited"),
                        _ => installed,
                    };
                    files.write(&change.locator, Some(&text)).unwrap();
                    instructions_locator = change.locator;
                } else if mcp == "modified" {
                    if adapter == "codex" {
                        let text = installed.replace("[\"serve\"]", "[\"serve\", \"--other\"]");
                        files.write(&change.locator, Some(&text)).unwrap();
                    } else {
                        std::fs::write(
                            home.path().join(".claude.json"),
                            r#"{"mcpServers":{"memnive":{"type":"stdio","command":"other"}}}"#,
                        )
                        .unwrap();
                    }
                }
                // Otherwise the MCP entry or block was deleted by hand.
            }
            let before = files.read(&instructions_locator).unwrap();
            let record = json!({"integrationId":id,"adapterId":adapter,"adapterVersion":"2.0.0","adapterApiVersion":1,"host":if adapter=="codex"{"codex"}else{"claude_code"},"hostVersion":"2.1.322","target":"user","components":names,"createdAt":"2026-11-13T00:00:00Z","managed":managed});
            let mut task = Input {
                operation: "admin.integration.remove".into(),
                request: uuid::Uuid::now_v7(),
                input: json!({"integrationId":id,"dryRun":true}),
                records: vec![record],
                catalog_before: None,
                catalog: home.path().join("data/integrations.v1.json"),
                files,
                now: 0,
            };
            for dry in [true, false] {
                task.input["dryRun"] = json!(dry);
                let result = direct_execute(&mut task).await;
                if mcp == "absent" {
                    assert!(result.is_ok(), "{adapter} {instructions} {dry}: {result:?}");
                    assert_eq!(task.records.is_empty(), !dry);
                } else {
                    assert_eq!(
                        result.unwrap_err().reason,
                        "MANAGED_CONTENT_MODIFIED",
                        "{adapter} {instructions}"
                    );
                    assert_eq!(task.records.len(), 1);
                }
            }
            if mcp == "modified" {
                // An update also checks the managed MCP that would remain installed.
                task.operation = "admin.integration.update".into();
                task.input =
                    json!({"integrationId":id,"action":"remove","component":"instructions"});
                let error = direct_execute(&mut task).await.unwrap_err();
                assert_eq!(error.reason, "MANAGED_CONTENT_MODIFIED");
                assert_eq!(error.details["component"], "mcp");
            }
            let after = task.files.read(&instructions_locator).unwrap();
            match (mcp, instructions) {
                // Removal keeps text without a complete block exactly as it was.
                ("absent", "absent" | "partial") | ("modified", _) => assert_eq!(after, before),
                // Edited and duplicated blocks are removed like installed ones.
                _ => assert!(
                    after.as_deref().is_none_or(|text| !text.contains(START)),
                    "{adapter} {instructions}: {after:?}"
                ),
            }
        }
    }
}

#[tokio::test]
async fn codex_hook_removal_untrusts_inline_or_json_hooks_and_rolls_back_both_files() {
    use super::super::{Files, Input};
    for json_hooks in [false, true] {
        for (action, absent, fail_save) in [
            ("remove", false, false),
            ("update", false, false),
            ("remove", true, false),
            ("update", false, true),
        ] {
            let home = tempfile::tempdir().unwrap();
            let files = Files {
                home: home.path().into(),
                environment: BTreeMap::new(),
            };
            let id = uuid::Uuid::now_v7().to_string();
            let names = vec!["mcp".into(), "hook".into()];
            let existing = if json_hooks {
                BTreeMap::from([("user:.codex/hooks.json".into(), Some("{}".into()))])
            } else {
                BTreeMap::new()
            };
            let changes = plan(&id, "codex", &names, &existing, &|| "memnive").unwrap();
            let mut managed = serde_json::Map::new();
            for change in changes {
                managed.insert(
                    change.component.clone(),
                    json!({"locator":change.locator,"path":files.path(&change.locator).unwrap(),"fileExisted":false,"managedContentSha256":hash(&change.managed)}),
                );
                let text = if absent && change.component == "hook" {
                    if json_hooks {
                        "{}\n".into()
                    } else {
                        change.expected.unwrap()
                    }
                } else {
                    change.replacement.unwrap()
                };
                files.write(&change.locator, Some(&text)).unwrap();
            }
            let trusted = format!("sha256:{}", "a".repeat(64));
            let unrelated = format!(
                "[hooks.state.\"other\"]\ntrusted_hash = \"sha256:{}\"\n",
                "b".repeat(64)
            );
            let config_locator = "user:.codex/config.toml";
            let config = files.read(config_locator).unwrap().unwrap();
            files.write(config_locator, Some(&format!("{config}[hooks.state.\"old-position\"]\ntrusted_hash = \"{trusted}\"\n{unrelated}"))).unwrap();
            managed["hook"]["trustedHashes"] = json!([trusted]);
            let record = json!({"integrationId":id,"adapterId":"codex","adapterVersion":"1.3.0","adapterApiVersion":1,"host":"codex","hostVersion":"0.154.0","target":"user","components":names,"createdAt":"2026-11-13T00:00:00Z","managed":managed});
            let mut task = Input {
                operation: format!("admin.integration.{action}"),
                request: uuid::Uuid::now_v7(),
                input: json!({"integrationId":id,"component":"hook","action":"remove"}),
                records: vec![record],
                catalog_before: None,
                catalog: home.path().join("data/integrations.v1.json"),
                files,
                now: 0,
            };
            let before = task
                .files
                .read_all(vec![config_locator.into(), "user:.codex/hooks.json".into()])
                .unwrap();
            if fail_save {
                std::fs::create_dir_all(&task.catalog).unwrap();
            }
            let result = direct_execute(&mut task).await;
            if fail_save {
                assert!(result.is_err());
                assert_eq!(
                    task.files
                        .read_all(before.contents.keys().cloned().collect())
                        .unwrap()
                        .contents,
                    before.contents
                );
            } else {
                assert!(result.is_ok(), "{json_hooks} {action} {absent}: {result:?}");
                let retained = task.files.read(config_locator).unwrap().unwrap();
                assert!(!retained.contains("old-position"), "{retained}");
                assert!(retained.contains(&unrelated));
                if action == "update" {
                    assert_eq!(task.records[0]["components"], json!(["mcp"]));
                } else {
                    assert!(task.records.is_empty());
                }
            }
        }
    }
}

#[cfg(unix)]
fn direct_codex_task(home: &std::path::Path) -> super::super::Input {
    use super::super::{Files, Input};
    use std::os::unix::fs::PermissionsExt;
    let bin = home.join("bin");
    std::fs::create_dir(&bin).unwrap();
    let program = bin.join("codex");
    std::fs::write(
        &program,
        include_str!("../../../../scripts/rust-cli-codex.py"),
    )
    .unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
    Input {
        operation: "admin.integration.add".into(),
        request: uuid::Uuid::now_v7(),
        input: json!({"adapterId":"codex","components":["mcp","hook","instructions"]}),
        records: Vec::new(),
        catalog_before: None,
        catalog: home.join("data/integrations.v1.json"),
        files: Files {
            home: home.into(),
            environment: BTreeMap::from([
                ("PATH".into(), bin.display().to_string()),
                ("HOME".into(), home.display().to_string()),
            ]),
        },
        now: 0,
    }
}

#[cfg(unix)]
#[tokio::test]
async fn codex_hook_records_capture_since_only_for_configured_capture() {
    use crate::platform::{
        capture_since::{CaptureAgent::Codex, CaptureSnapshot},
        directories::CodexDirectoryStore,
    };
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let mut task = direct_codex_task(home);
    prepare_hook_update(&mut task).await;
    let store = CodexDirectoryStore::for_home(home).unwrap();
    publish_capture_policy(home, "on");
    for (name, capture) in [
        ("on", "on"),
        ("off", "off"),
        ("invalid", "invalid"),
        ("missing", ""),
        ("unlisted", "on"),
    ] {
        let directory = home.join(name);
        std::fs::create_dir_all(directory.join(".codex")).unwrap();
        if !capture.is_empty() {
            let config = format!(
                "[mcp_servers.memnive]\ncommand = 'memnive'\nargs = ['serve', '--read-scopes', 'on,off', '--capture-scope', '{capture}']\n"
            );
            let config = if name == "invalid" {
                "[invalid"
            } else {
                &config
            };
            std::fs::write(directory.join(".codex/config.toml"), config).unwrap();
        }
        if name != "unlisted" {
            store.record(&directory).unwrap();
        }
    }
    task.now = 9876;
    direct_execute(&mut task).await.unwrap();
    let snapshot = CaptureSnapshot::read(home, &[Codex]).unwrap();
    assert_eq!(
        snapshot.lookup(Codex, &home.join("on")).unwrap(),
        chrono::DateTime::from_timestamp_millis(task.now)
    );
    for name in ["off", "invalid", "missing"] {
        assert_eq!(
            snapshot.lookup(Codex, &home.join(name)).unwrap(),
            None,
            "{name}"
        );
    }
    let bytes = std::fs::read(home.join(".memnive/capture-since.v1.json")).unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).unwrap()["entries"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[cfg(unix)]
#[tokio::test]
async fn interrupted_codex_trust_verification_can_remove_the_written_hashes() {
    let home = tempfile::tempdir().unwrap();
    let mut task = direct_codex_task(home.path());
    // The app-server delays its second hooks/list response after it sees the
    // trust edit. This leaves a crash point before the final receipt is saved.
    customize_codex_hooks(
        &task,
        "if '[hooks.state.' in content: __import__('time').sleep(20)",
    );
    let config = home.path().join(".codex/config.toml");
    {
        let adding = direct_execute(&mut task);
        tokio::pin!(adding);
        tokio::select! {
            result = &mut adding => panic!("add finished before interruption: {result:?}"),
            result = tokio::time::timeout(std::time::Duration::from_secs(10), async {
                while !std::fs::read_to_string(&config).is_ok_and(|text| text.contains("trusted_hash =")) {
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            }) => result.expect("Codex trust values written"),
        }
    }
    (task.records, task.catalog_before) = super::super::catalog::snapshot(&task.catalog).unwrap();
    task.set_operation("remove", json!({"integrationId":task.request}));
    direct_execute(&mut task).await.unwrap();
    assert!(!config.exists());
    assert!(
        super::super::catalog::read(&task.catalog)
            .unwrap()
            .is_empty()
    );
}

#[cfg(unix)]
#[tokio::test]
async fn codex_removal_preserves_preexisting_empty_toml_json_and_instructions() {
    for (original, expected) in [
        ("{}\r\n", json!({})),
        ("{\"hooks\": {}}\r\n", json!({})),
        (
            "{\"hooks\": {\"Stop\": [], \"other\": []}}\r\n",
            json!({"hooks": {"other": []}}),
        ),
    ] {
        let home = tempfile::tempdir().unwrap();
        let mut task = direct_codex_task(home.path());
        let cli = home.path().join("bin/codex");
        let fake = std::fs::read_to_string(&cli)
            .unwrap()
            .replace(
                "  match=re.search",
                "  source=source.with_name('hooks.json')\n  match=re.search",
            )
            .replace(",content)\n  hooks=[]", ",source.read_text())\n  hooks=[]");
        std::fs::write(cli, fake).unwrap();
        for (locator, text) in [
            ("user:.codex/config.toml", "  \r\n"),
            ("user:.codex/hooks.json", original),
            ("user:.codex/AGENTS.md", ""),
        ] {
            task.files.write(locator, Some(text)).unwrap();
        }
        direct_execute(&mut task).await.unwrap();
        (task.records, task.catalog_before) =
            super::super::catalog::snapshot(&task.catalog).unwrap();
        task.set_operation("remove", json!({"integrationId":task.request}));
        direct_execute(&mut task).await.unwrap();
        for locator in ["user:.codex/config.toml", "user:.codex/AGENTS.md"] {
            assert!(task.files.read(locator).unwrap().unwrap().trim().is_empty());
        }
        let hooks = task.files.read("user:.codex/hooks.json").unwrap().unwrap();
        assert_eq!(serde_json::from_str::<Value>(&hooks).unwrap(), expected);
    }
}

#[cfg(unix)]
fn customize_codex_hooks(task: &super::super::Input, hooks: &str) {
    let path = task.files.home.join("bin/codex");
    let script = include_str!("../../../../scripts/rust-cli-codex.py");
    let marker = "  result={'data':[{'errors':[],'warnings':[],'hooks':hooks}]}";
    let replacement = format!("{marker}\n  {}", hooks.trim());
    let script = script.replace(marker, &replacement);
    assert!(script.contains(hooks.trim()));
    std::fs::write(path, script).unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn codex_apply_ignores_unrelated_hooks_when_validating_trust() {
    let unrelated_hash = r#"hooks.append({'key':'plugin','eventName':'other','sourcePath':str(source.resolve()),'handlerType':'command','currentHash':'sha256:'+'a'*64+'/sha256:'+'b'*64,'trustStatus':'modified','enabled':True,'isManaged':False,'command':'plugin'})"#;
    let malformed_fields =
        r#"hooks.append({'handlerType':'command','command':'plugin','sourcePath':17})"#;
    let missing_source =
        "hooks.append(dict(hooks[0], sourcePath=str(source.with_name('missing.toml'))))";
    for extra in [unrelated_hash, malformed_fields, missing_source] {
        let home = tempfile::tempdir().unwrap();
        let mut task = direct_codex_task(home.path());
        customize_codex_hooks(&task, extra);
        let result = direct_execute(&mut task).await.unwrap();
        assert_eq!(result["status"], "installed", "{result}");
        let config = task.files.read("user:.codex/config.toml").unwrap().unwrap();
        let config = toml_edit::Document::parse(config).unwrap();
        let state = config["hooks"]["state"].as_table_like().unwrap();
        assert!(state.contains_key("synthetic-stop"));
        assert!(!state.contains_key("plugin"));
    }
}

#[cfg(unix)]
#[tokio::test]
async fn codex_add_rejects_dual_loading_warning_with_symlinked_codex_home() {
    let home = tempfile::tempdir().unwrap();
    let mut task = direct_codex_task(home.path());
    let target = home.path().join("codex-target");
    std::fs::create_dir(&target).unwrap();
    std::os::unix::fs::symlink(target, home.path().join(".codex")).unwrap();
    customize_codex_hooks(
        &task,
        "result['data'][0]['warnings'] = [f'loading hooks from both {source} and {source.with_name(\"hooks.json\")}; prefer a single representation for this layer']",
    );
    let error = direct_execute(&mut task).await.unwrap_err();
    assert_eq!(
        error.details["cause"],
        "Codex still loads Hook definitions from both JSON and TOML in this layer."
    );
}

#[cfg(unix)]
#[tokio::test]
async fn codex_apply_rejects_invalid_memnive_hook_hash() {
    let home = tempfile::tempdir().unwrap();
    let mut task = direct_codex_task(home.path());
    let path = home.path().join("bin/codex");
    let script = include_str!("../../../../scripts/rust-cli-codex.py")
        .replace("digest='sha256:'+digit*64", "digest='invalid'");
    std::fs::write(path, script).unwrap();
    let error = direct_execute(&mut task).await.unwrap_err();
    assert!(
        error.details["cause"]
            .as_str()
            .unwrap()
            .contains("Invalid Codex Hook response")
    );
}

#[cfg(unix)]
#[tokio::test]
async fn manual_mcp_definitions_match_managed_mcp_writes() {
    let codex_home = tempfile::tempdir().unwrap();
    let mut codex = direct_codex_task(codex_home.path());
    codex.input["components"] = json!(["mcp"]);
    let added = direct_execute(&mut codex).await.unwrap();
    let id = added["integrationId"].as_str().unwrap();
    let locator = locator("codex", "mcp");
    let installed = codex.files.read(&locator).unwrap().unwrap();
    let (start, end) = marker(id, "mcp");
    assert_eq!(
        installed,
        format!("{start}\n{}\n{end}\n", mcp_config::codex())
    );

    let claude_home = tempfile::tempdir().unwrap();
    let mut claude = direct_claude_task(claude_home.path());
    claude.input["components"] = json!(["mcp"]);
    direct_execute(&mut claude).await.unwrap();
    let installed = claude.files.read(CLAUDE_MCP).unwrap().unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&installed).unwrap(),
        claude_entry()
    );
}

#[cfg(unix)]
#[tokio::test]
async fn codex_hook_apply_preserves_the_original_cause() {
    let locator = "user:.codex/config.toml";
    for (update, rollback_fails) in [(false, false), (true, false), (true, true)] {
        let home = tempfile::tempdir().unwrap();
        let mut task = direct_codex_task(home.path());
        if update {
            task.input["components"] = json!(["mcp", "instructions"]);
            direct_execute(&mut task).await.unwrap();
            task.operation = "admin.integration.update".into();
            task.input = json!({"integrationId":task.request,"action":"add","component":"hook"});
        }
        if rollback_fails {
            std::fs::write(home.path().join("concurrent-edit"), "").unwrap();
        }
        std::fs::write(
            home.path().join("bin/codex"),
            r#"#!/usr/bin/python3
import json, pathlib, sys
if '--version' in sys.argv:
    print('codex-cli 0.172.0')
    sys.exit(0)
for line in sys.stdin:
    request = json.loads(line)
    if 'id' not in request:
        continue
    result = {}
    if request['method'] == 'hooks/list':
        if (pathlib.Path.home() / 'concurrent-edit').exists():
            pathlib.Path('config.toml').write_text('# concurrent edit\n')
        result = {'data': [{'errors': ['private-diagnostic']}]}
    print(json.dumps({'id': request['id'], 'result': result}), flush=True)
"#,
        )
        .unwrap();
        let (_sender, signal) = tokio::sync::watch::channel(false);
        let reply = super::super::run(task, signal).await.reply;
        let error = &reply["error"];
        let details = &error["details"];
        assert_eq!(error["code"], "CONFLICT");
        assert_eq!(details["cause"], "Codex could not load Hook definitions.");
        assert!(!reply.to_string().contains("private-diagnostic"));
        if rollback_fails {
            assert_eq!(error["message"], "The integration rollback failed.");
            assert_eq!(details["integrationReason"], "INTEGRATION_ROLLBACK_FAILED");
            assert_eq!(details["locators"], json!([locator]));
        } else {
            assert_eq!(
                error["message"],
                "The integration update could not be applied."
            );
            assert_eq!(details["integrationReason"], "INTEGRATION_APPLY_FAILED");
            assert_eq!(details["locator"], locator);
            assert_eq!(
                details["path"],
                json!(home.path().join(".codex/config.toml"))
            );
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn codex_removal_clears_previous_and_current_trust_and_preserves_other_hooks() {
    let home = tempfile::tempdir().unwrap();
    let mut task = direct_codex_task(home.path());
    let locator = "user:.codex/config.toml";
    let unrelated = format!(
        "[hooks.state.user]\ntrusted_hash = \"sha256:{}\"\n",
        "9".repeat(64)
    );
    task.files.write(locator, Some(&unrelated)).unwrap();
    direct_execute(&mut task).await.unwrap();

    let cli = home.path().join("bin/codex");
    let script = std::fs::read_to_string(&cli)
        .unwrap()
        .replace("key='synthetic-'", "key='updated-'")
        .replace(
            "digit*64",
            "digit.translate(str.maketrans('abc0','def1'))*64",
        );
    std::fs::write(cli, script).unwrap();
    task.operation = "admin.integration.update".into();
    task.input = json!({"integrationId":task.request,"action":"refresh"});
    direct_execute(&mut task).await.unwrap();

    let config = task.files.read(locator).unwrap().unwrap();
    let config = toml_edit::Document::parse(config).unwrap();
    let state = config["hooks"]["state"].as_table_like().unwrap();
    for (event, old, new) in [
        ("userPromptSubmit", "a", "d"),
        ("stop", "b", "e"),
        ("preToolUse", "0", "1"),
        ("postToolUse", "c", "f"),
    ] {
        for (prefix, digit) in [("synthetic", old), ("updated", new)] {
            let key = format!("{prefix}-{event}");
            assert_eq!(
                state.get(&key).unwrap()["trusted_hash"].as_str().unwrap(),
                format!("sha256:{}", digit.repeat(64))
            );
        }
    }

    (task.records, task.catalog_before) = super::super::catalog::snapshot(&task.catalog).unwrap();
    task.set_operation("remove", json!({"integrationId":task.request}));
    direct_execute(&mut task).await.unwrap();
    assert_eq!(
        task.files.read(locator).unwrap().unwrap().trim(),
        unrelated.trim()
    );
}

#[cfg(unix)]
#[tokio::test]
async fn codex_refresh_renews_trust_and_updates_only_installed_components() {
    check_codex_hook_refresh(|id, fresh| {
        let (previous_events, _) = fresh.split_once("[[hooks.PostToolUse]]").unwrap();
        let (_, end) = marker(id, "hook");
        format!("{previous_events}{end}")
    })
    .await;
}

#[cfg(unix)]
async fn check_codex_hook_refresh(stale_block: impl FnOnce(&str, &str) -> String) {
    let home = tempfile::tempdir().unwrap();
    let mut task = direct_codex_task(home.path());
    direct_execute(&mut task).await.unwrap();
    let id = task.records[0]["integrationId"]
        .as_str()
        .unwrap()
        .to_owned();
    let config = "user:.codex/config.toml";
    let instructions_locator = "user:.codex/AGENTS.md";
    let user_config = "model = \"retained\"\n";
    let fresh_block = inline_hooks(&id, &PersonaSelection::Inherit);
    let installed = stale_block(&id, &fresh_block);
    let mcp = extract(
        &task.files.read(config).unwrap().unwrap(),
        &id,
        "mcp",
        config,
    )
    .unwrap()
    .unwrap();
    let parsed = toml::parse(&mcp).unwrap();
    assert_eq!(
        parsed["mcp_servers"]["memnive"]["env"]["MEMNIVE_MCP_HOST"].as_str(),
        Some("codex")
    );
    let hooks = toml::parse(&fresh_block).unwrap();
    for event in CODEX_EVENTS {
        let group = &hooks["hooks"][event][0];
        assert_eq!(
            group.get("matcher").and_then(toml_edit::Item::as_str),
            match event {
                "PreToolUse" => Some(
                    "^(?:mcp__memnive__memory_forget|mcp__psynive__forget_search|mcp__psynive__forget)$"
                ),
                "PostToolUse" => Some(POST_TOOL_USE_MATCHER),
                _ => None,
            }
        );
        let command = &group["hooks"][0];
        assert_eq!(
            command
                .get("additionalContextLimit")
                .and_then(toml_edit::Item::as_integer),
            (event == "UserPromptSubmit").then_some(7500)
        );
    }
    let previous_mcp = mcp.replace("\nenv = { MEMNIVE_MCP_HOST = \"codex\" }", "");
    task.records[0]["managed"]["mcp"]["managedContentSha256"] = json!(hash(&previous_mcp));
    let installed = installed.replace("additionalContextLimit = 7500\n", "");
    let old_hash = format!("sha256:{}", "e".repeat(64));
    task.records[0]["managed"]["hook"]["trustedHashes"]
        .as_array_mut()
        .unwrap()
        .push(json!(old_hash));
    let unrelated = format!(
        "[hooks.state.user]\ntrusted_hash = \"sha256:{}\"\n",
        "d".repeat(64)
    );
    let before = format!(
        "{user_config}{previous_mcp}\n{installed}\n[hooks.state.\"synthetic-replaced\"]\ntrusted_hash = \"{old_hash}\"\n{unrelated}"
    );
    task.files.write(config, Some(&before)).unwrap();
    task.records[0]["managed"]["hook"]["managedContentSha256"] = json!(hash(&installed));
    let with_user_notes = format!("{}\n# User notes\n", instructions());
    task.files
        .write(instructions_locator, Some(&with_user_notes))
        .unwrap();

    task.operation = "admin.integration.update".into();
    task.input = json!({"integrationId":id,"action":"refresh","dryRun":true});
    let dry = direct_execute(&mut task).await.unwrap();
    assert_eq!(planned_changes(&dry).len(), 2);
    assert_eq!(dry["changePlan"]["changes"][0]["component"], "mcp");
    assert_eq!(dry["changePlan"]["changes"][1]["component"], "hook");
    assert_eq!(task.files.read(config).unwrap().unwrap(), before);

    task.input["dryRun"] = json!(false);
    let result = direct_execute(&mut task).await.unwrap();
    assert_eq!(planned_changes(&result).len(), 3);
    let fresh = task.files.read(config).unwrap().unwrap();
    assert!(
        fresh.starts_with(&format!(
            "{user_config}{mcp}\n{}\n",
            inline_hooks(&id, &PersonaSelection::Inherit)
        )),
        "{fresh}"
    );
    assert!(fresh.contains(&unrelated));
    assert!(!fresh.contains(&old_hash));
    assert!(!fresh.contains("synthetic-replaced"));
    assert_eq!(
        task.files.read(instructions_locator).unwrap().unwrap(),
        with_user_notes
    );
    let again = direct_execute(&mut task).await.unwrap();
    assert_eq!(again["changePlan"]["changes"], json!([]));

    task.input = json!({"integrationId":id,"action":"remove","component":"hook"});
    direct_execute(&mut task).await.unwrap();
    let without_hooks = task.files.read(config).unwrap().unwrap();
    assert!(without_hooks.contains(&unrelated));
    assert!(!without_hooks.contains("synthetic-"));
    let old_md = format!("{START}\nLegacy instructions\n{END}");
    task.files
        .write(
            instructions_locator,
            Some(&format!("{old_md}\n# User notes\n")),
        )
        .unwrap();
    task.records[0]["managed"]["instructions"]["managedContentSha256"] = json!(hash(&old_md));
    task.input = json!({"integrationId":id,"action":"refresh"});
    let refreshed = direct_execute(&mut task).await.unwrap();
    assert_eq!(planned_changes(&refreshed).len(), 1);
    assert_eq!(
        refreshed["changePlan"]["changes"][0]["component"],
        "instructions"
    );
    assert_eq!(
        task.records[0]["components"],
        json!(["instructions", "mcp"])
    );
    assert_eq!(task.files.read(config).unwrap().unwrap(), without_hooks);
    assert_eq!(
        task.files.read(instructions_locator).unwrap().unwrap(),
        with_user_notes
    );
    task.set_operation("remove", json!({"integrationId":id}));
    direct_execute(&mut task).await.unwrap();
    let retained = task.files.read(config).unwrap().unwrap();
    assert!(!retained.contains("MEMNIVE_MCP_HOST"));
    assert!(!retained.contains("additionalContextLimit"));
    assert!(retained.contains(&unrelated));
}

#[test]
fn codex_refresh_replaces_owned_json_hooks_in_place() {
    let id = REPARENT_TEST_ID;
    let locator = "user:.codex/hooks.json";
    let mut old = json!({"theme":"dark","hooks":definitions(id, &PersonaSelection::Inherit)});
    let prompt = &mut old["hooks"]["UserPromptSubmit"][0]["hooks"][0];
    assert_eq!(
        prompt
            .as_object_mut()
            .unwrap()
            .shift_remove("additionalContextLimit"),
        Some(json!(7500))
    );
    let before = json!({"hooks":[{"type":"command","command":"before"}]});
    let after = json!({"hooks":[{"type":"command","command":"after"}]});
    old["hooks"]
        .as_object_mut()
        .unwrap()
        .shift_remove("PostToolUse");
    old["hooks"]["Stop"][0]["hooks"][0]["timeout"] = json!(5);
    old["hooks"]["Stop"]
        .as_array_mut()
        .unwrap()
        .insert(0, before.clone());
    old["hooks"]["Stop"]
        .as_array_mut()
        .unwrap()
        .push(after.clone());
    let text = old.to_string();
    let (next, managed) = codex_overwrite(
        id,
        "hook",
        locator,
        Some(&text),
        None,
        &PersonaSelection::Inherit,
    )
    .unwrap();
    let mut expected = old;
    expected["hooks"]["UserPromptSubmit"][0]["hooks"][0]["additionalContextLimit"] = json!(7500);
    expected["hooks"]["PostToolUse"] = json!([{"matcher":POST_TOOL_USE_MATCHER,"hooks":[{"type":"command","command":format!("memnive __hook --connection {id}"),"timeout":15}]}]);
    expected["hooks"]["Stop"][1]["hooks"][0]["timeout"] = json!(15);
    let updated: Value = serde_json::from_str(&next).unwrap();
    assert_eq!(updated, expected);
    assert_eq!(hooks_extract(&next, id).unwrap().unwrap(), managed);
    assert_eq!(
        codex_overwrite(
            id,
            "hook",
            locator,
            Some(&next),
            None,
            &PersonaSelection::Inherit,
        )
        .unwrap(),
        (next, managed)
    );
}

#[tokio::test]
async fn claude_refresh_verifies_cli_and_updates_stale_components_with_hooks_disabled() {
    let home = tempfile::tempdir().unwrap();
    let mut task = direct_claude_task(home.path());
    let settings = "user:.claude/settings.json";
    task.files
        .write(settings, Some(r#"{"hooks":{"Stop":[]}}"#))
        .unwrap();
    direct_execute(&mut task).await.unwrap();
    let id = task.records[0]["integrationId"]
        .as_str()
        .unwrap()
        .to_owned();
    let md = "user:.claude/CLAUDE.md";
    let initial = task.files.read(settings).unwrap().unwrap();
    let mut legacy_json: Value = serde_json::from_str(&initial).unwrap();
    legacy_json["hooks"]["Stop"][0]["hooks"][0]["timeout"] = json!(3);
    legacy_json["hooks"]
        .as_object_mut()
        .unwrap()
        .shift_remove("PostToolUse");
    legacy_json["theme"] = json!("dark");
    legacy_json["disableAllHooks"] = json!(true);
    let legacy_hook = legacy_json.to_string();
    let legacy_md = format!("{START}\nLegacy instructions\n{END}");
    let user_md = format!("# User notes\n{legacy_md}\n");
    task.files.write(md, Some(&user_md)).unwrap();
    task.files.write(settings, Some(&legacy_hook)).unwrap();
    task.records[0]["managed"]["instructions"]["managedContentSha256"] = json!(hash(&legacy_md));
    task.records[0]["managed"]["hook"]["managedContentSha256"] = json!(hash(
        &claude_hooks_extract(&legacy_hook, &id).unwrap().unwrap()
    ));
    let catalog_before = std::fs::read(&task.catalog).unwrap();
    let mcp_before = std::fs::read(home.path().join(".claude.json")).unwrap();

    task.set_operation("update", json!({"integrationId":id,"action":"refresh"}));
    let mode = home.path().join("mode");
    std::fs::write(&mode, "old").unwrap();
    assert_eq!(
        direct_execute(&mut task).await.unwrap_err().reason,
        "AGENT_HOST_VERSION_UNSUPPORTED"
    );
    assert_eq!(task.files.read(md).unwrap().unwrap(), user_md);
    assert_eq!(task.files.read(settings).unwrap().unwrap(), legacy_hook);
    assert_eq!(std::fs::read(&task.catalog).unwrap(), catalog_before);

    std::fs::remove_file(mode).unwrap();
    let result = direct_execute(&mut task).await.unwrap();
    let changes = planned_changes(&result);
    assert_eq!(changes.len(), 2);
    assert_eq!(changes[0]["component"], "instructions");
    assert_eq!(changes[1]["component"], "hook");
    assert_eq!(
        task.files.read(md).unwrap().unwrap(),
        format!("# User notes\n{}\n", instructions())
    );
    let refreshed: Value =
        serde_json::from_str(&task.files.read(settings).unwrap().unwrap()).unwrap();
    assert_eq!(refreshed["theme"], "dark");
    assert_eq!(
        refreshed["hooks"]["PostToolUse"][0]["matcher"],
        POST_TOOL_USE_MATCHER
    );
    assert_eq!(refreshed["hooks"]["Stop"][0]["hooks"][0]["timeout"], 15);
    assert_eq!(
        std::fs::read(home.path().join(".claude.json")).unwrap(),
        mcp_before
    );

    task.set_operation("remove", json!({"integrationId":id}));
    direct_execute(&mut task).await.unwrap();
    let removed: Value =
        serde_json::from_str(&task.files.read(settings).unwrap().unwrap()).unwrap();
    assert_eq!(removed, json!({"theme":"dark","disableAllHooks":true}));
}

#[tokio::test]
async fn claude_refresh_reports_another_connections_hook() {
    let home = tempfile::tempdir().unwrap();
    let mut task = direct_claude_task(home.path());
    task.input["components"] = json!(["mcp", "hook"]);
    direct_execute(&mut task).await.unwrap();
    let locator = claude_permissions::SETTINGS;
    let mut settings = installed_claude_settings(&task);
    let command = format!(
        "memnive __hook --host claude-code --connection {}",
        uuid::Uuid::now_v7()
    );
    settings["hooks"]["SessionStart"] = json!([{"hooks":[{"type":"command","command":command}]}]);
    task.files
        .write(locator, Some(&settings.to_string()))
        .unwrap();
    let snapshots = task
        .files
        .read_all(vec![CLAUDE_MCP.into(), locator.into()])
        .unwrap();
    let error = super::super::claude_refresh_changes(&task.files, &task.records[0], &snapshots)
        .unwrap_err();
    assert_eq!(error.reason, "CLAUDE_HOOK_ALREADY_CONFIGURED");
    assert_eq!(error.details["locator"], locator);
}

#[tokio::test]
async fn claude_refresh_plans_from_the_captured_settings() {
    let home = tempfile::tempdir().unwrap();
    let mut task = direct_claude_task(home.path());
    task.input["components"] = json!(["mcp", "permissions"]);
    direct_execute(&mut task).await.unwrap();
    let locator = claude_permissions::SETTINGS;
    let old_rule = "mcp__memnive__read";
    let old = json!({"permissions":{"allow":[old_rule]},"theme":"dark"}).to_string();
    task.files.write(locator, Some(&old)).unwrap();
    task.records[0]["managed"]["permissions"]["managedContentSha256"] = json!(hash(old_rule));
    let snapshots = task
        .files
        .read_all(vec![CLAUDE_MCP.into(), locator.into()])
        .unwrap();
    // A later edit must be detected at apply, without changing what was reviewed.
    task.files.write(locator, Some("{}")).unwrap();
    let changes =
        super::super::claude_refresh_changes(&task.files, &task.records[0], &snapshots).unwrap();
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].expected.as_deref(), Some(old.as_str()));
    let replacement: Value =
        serde_json::from_str(changes[0].replacement.as_ref().unwrap()).unwrap();
    assert_eq!(
        replacement,
        json!({"permissions":{"allow":[claude_permissions::READ_RULE]},"theme":"dark"})
    );
    assert_eq!(task.files.read(locator).unwrap().as_deref(), Some("{}"));
}

#[tokio::test]
async fn claude_staleness_detects_a_changed_hook_program_and_preserves_unrelated_settings() {
    async fn stale_components(task: &mut super::super::Input) -> Vec<String> {
        task.set_operation("update", json!({"integrationId":task.records[0]["integrationId"],"action":"refresh","dryRun":true}));
        planned_changes(&direct_execute(task).await.unwrap())
            .iter()
            .map(|change| change["component"].as_str().unwrap().into())
            .collect()
    }
    let home = tempfile::tempdir().unwrap();
    let mut task = direct_claude_task(home.path());
    direct_execute(&mut task).await.unwrap();
    let id = task.records[0]["integrationId"]
        .as_str()
        .unwrap()
        .to_owned();
    let locator = "user:.claude/settings.json";
    let current = task
        .files
        .read(locator)
        .unwrap()
        .unwrap()
        .replace("memnive __hook", "memnive.cmd __hook");
    let mut value: Value = serde_json::from_str(&current).unwrap();
    value["theme"] = json!("dark");
    let current = serde_json::to_string(&value).unwrap();
    task.files.write(locator, Some(&current)).unwrap();
    task.records[0]["managed"]["hook"]["managedContentSha256"] =
        json!(hash(&claude_hooks_extract(&current, &id).unwrap().unwrap()));
    assert_eq!(stale_components(&mut task).await, ["hook"]);
    task.set_operation("update", json!({"integrationId":id,"action":"refresh"}));
    let refreshed = direct_execute(&mut task).await.unwrap();
    assert_eq!(planned_changes(&refreshed).len(), 1);
    let refreshed = task.files.read(locator).unwrap().unwrap();
    assert_eq!(
        claude_hook_program(&refreshed, &id).unwrap(),
        Some(task.files.hook_program())
    );
    assert_eq!(
        serde_json::from_str::<Value>(&refreshed).unwrap()["theme"],
        "dark"
    );
    value["hooks"]["Stop"][0]["hooks"][0]["timeout"] = json!(5);
    let stale = serde_json::to_string(&value).unwrap();
    task.files.write(locator, Some(&stale)).unwrap();
    task.records[0]["managed"]["hook"]["managedContentSha256"] =
        json!(hash(&claude_hooks_extract(&stale, &id).unwrap().unwrap()));
    let instructions_locator = "user:.claude/CLAUDE.md";
    let stale_instructions = format!("{START}\nOld owned instructions\n{END}");
    task.files
        .write(
            instructions_locator,
            Some(&format!("# User\n{stale_instructions}\n")),
        )
        .unwrap();
    task.records[0]["managed"]["instructions"]["managedContentSha256"] =
        json!(hash(&stale_instructions));
    assert_eq!(
        stale_components(&mut task).await,
        vec!["instructions", "hook"]
    );
    task.files
        .write(
            instructions_locator,
            Some(&format!("{stale_instructions}\n{END}\n")),
        )
        .unwrap();
    assert_eq!(stale_components(&mut task).await, ["instructions", "hook"]);
}

#[tokio::test]
async fn claude_removal_drops_records_when_all_components_were_deleted_without_cli() {
    for missing_files in [false, true] {
        let home = tempfile::tempdir().unwrap();
        let mut task = direct_claude_task(home.path());
        direct_execute(&mut task).await.unwrap();
        let id = task.records[0]["integrationId"].clone();
        for (path, text) in [
            (".claude.json", "{}\n"),
            (".claude/settings.json", "{\"theme\":\"dark\"}\n"),
            (".claude/CLAUDE.md", "# User\n"),
        ] {
            let path = home.path().join(path);
            if missing_files {
                std::fs::remove_file(path).unwrap();
            } else {
                std::fs::write(path, text).unwrap();
            }
        }
        task.files.environment.insert(
            "PATH".into(),
            home.path().join("missing").display().to_string(),
        );
        task.set_operation("remove", json!({"integrationId":id,"dryRun":true}));
        let dry = direct_execute(&mut task).await.unwrap();
        assert!(planned_changes(&dry).is_empty());
        task.input["dryRun"] = json!(false);
        direct_execute(&mut task).await.unwrap();
        assert!(task.records.is_empty());
        if !missing_files {
            assert_eq!(
                std::fs::read_to_string(home.path().join(".claude/settings.json")).unwrap(),
                "{\"theme\":\"dark\"}\n"
            );
        }
    }
}

#[tokio::test]
async fn removal_refuses_edited_hooks_that_still_name_the_connection() {
    let home = tempfile::tempdir().unwrap();
    let mut task = direct_claude_task(home.path());
    direct_execute(&mut task).await.unwrap();
    let id = task.records[0]["integrationId"].clone();
    let settings = home.path().join(".claude/settings.json");
    let installed = std::fs::read_to_string(&settings).unwrap();
    task.set_operation("remove", json!({"integrationId":id}));
    for edited in [
        installed.replace("\"memnive __hook", "\"/usr/local/bin/memnive __hook"),
        installed.replace("--connection ", "--connection="),
    ] {
        std::fs::write(&settings, &edited).unwrap();
        let error = direct_execute(&mut task).await.unwrap_err();
        assert_eq!(error.reason, "MANAGED_CONTENT_MODIFIED");
        assert_eq!(
            error.details["remediation"],
            "Restore the installed Memnive Hook entries in the named file or remove them, then retry."
        );
        assert_eq!(task.records.len(), 1);
        assert_eq!(std::fs::read_to_string(&settings).unwrap(), edited);
    }
}

#[tokio::test]
async fn removal_refuses_a_codex_mcp_table_left_without_its_markers() {
    for text in [
        "[mcp_servers.memnive]\ncommand = \"memnive\"\nargs = [\"serve\"]\n",
        "mcp_servers = { memnive = { command = \"memnive\", args = [\"serve\"] } }\n",
    ] {
        let home = tempfile::tempdir().unwrap();
        let files = empty_files(home.path());
        let id = uuid::Uuid::now_v7().to_string();
        let names = vec!["mcp".to_owned()];
        let change = plan(&id, "codex", &names, &BTreeMap::new(), &|| "memnive")
            .unwrap()
            .remove(0);
        files.write(&change.locator, Some(text)).unwrap();
        let record = json!({"integrationId":id,"adapterId":"codex","adapterVersion":"1.3.0","adapterApiVersion":1,"host":"codex","hostVersion":"0.154.0","target":"user","components":names,"createdAt":"2026-11-13T00:00:00Z","managed":{"mcp":{"locator":change.locator,"path":files.path(&change.locator).unwrap(),"fileExisted":false,"managedContentSha256":hash(&change.managed)}}});
        let mut task = record_task(files, "remove", json!({"integrationId":id}), record);
        assert_eq!(
            direct_execute(&mut task).await.unwrap_err().reason,
            "MANAGED_CONTENT_MODIFIED",
            "{text}"
        );
        assert_eq!(task.records.len(), 1);
    }
}

mod skill_components {
    use super::*;

    use crate::integration::{Input, catalog};
    use std::{collections::BTreeSet, fs, path::Path};

    const HOSTS: &[Agent] = &[
        #[cfg(unix)]
        Agent::Codex,
        Agent::ClaudeCode,
        Agent::Agy,
    ];
    const SKILLS: [(&str, &str); 7] = [
        ("memnive-recall", "<topic>"),
        ("memnive-resume", "[subject]"),
        ("memnive-save", "[what to save]"),
        ("memnive-forget", "<what to forget>"),
        ("memnive-compact", "<subject>"),
        ("memnive-create-persona", "[character or materials]"),
        ("memnive-fork-persona", "<source> <new-id>"),
    ];

    fn skill_task(home: &Path, agent: Agent) -> (Input, std::path::PathBuf) {
        let mut task = match agent {
            #[cfg(unix)]
            Agent::Codex => direct_codex_task(home),
            Agent::ClaudeCode => direct_claude_task(home),
            _ => Input {
                operation: "admin.integration.add".into(),
                request: uuid::Uuid::now_v7(),
                input: Value::Null,
                records: Vec::new(),
                catalog_before: None,
                catalog: home.join("data/integrations.v1.json"),
                files: empty_files(home),
                now: 0,
            },
        };
        let (variable, root) = match agent {
            Agent::Codex => ("CODEX_HOME", home.join(".agents").join("skills")),
            Agent::ClaudeCode => ("CLAUDE_CONFIG_DIR", home.join("custom").join("skills")),
            Agent::Agy => (
                "GEMINI_CLI_HOME",
                home.join(".gemini").join("config").join("skills"),
            ),
            Agent::Gemini => unreachable!(),
        };
        task.files
            .environment
            .insert(variable.into(), home.join("custom").display().to_string());
        task.input = json!({"adapterId":agent.name(),"components":["mcp","skills"]});
        (task, root)
    }

    fn assert_removed(root: &Path) {
        assert!(root.is_dir());
        assert!(root.join("memnive-personal").is_dir());
        assert_eq!(
            fs::read_to_string(root.join("memnive-save/notes.txt")).unwrap(),
            "keep"
        );
        assert_eq!(
            fs::read_to_string(root.join("personal/SKILL.md")).unwrap(),
            "keep"
        );
        for (name, _) in SKILLS {
            let dir = root.join(name);
            assert!(!dir.join("SKILL.md").exists());
            assert!(!dir.join("agents").exists());
            assert_eq!(dir.exists(), name == "memnive-save");
        }
    }

    fn assert_codex_policy_order(result: &Value, install: bool) {
        let changes = planned_changes(result);
        for (name, _) in SKILLS {
            let position = |file: &str| {
                let locator = format!("user:.agents/skills/{name}/{file}");
                changes
                    .iter()
                    .position(|c| c["locator"] == locator)
                    .unwrap()
            };
            let policy = position("agents/openai.yaml");
            let skill = position("SKILL.md");
            assert_eq!(policy < skill, install, "{name}: {changes:?}");
        }
    }

    #[tokio::test]
    async fn skills_install_in_the_agent_directory_and_remove_only_owned_files() {
        for &agent in HOSTS {
            let home = tempfile::tempdir().unwrap();
            let (mut task, root) = skill_task(home.path(), agent);
            let added = direct_execute(&mut task).await.unwrap();
            if agent == Agent::Codex {
                assert_codex_policy_order(&added, true);
            }
            let id = &added["integrationId"];
            let parent_locator = match agent {
                Agent::Codex => "user:.agents/skills",
                Agent::ClaudeCode => "user:.claude/skills",
                Agent::Agy => "user:.gemini/config/skills",
                Agent::Gemini => unreachable!(),
            };
            let mut hashes = BTreeMap::new();
            for (name, hint) in SKILLS {
                let md = format!("{name}/SKILL.md");
                let text = fs::read_to_string(root.join(&md)).unwrap();
                let (frontmatter, body) = text
                    .strip_prefix("---\n")
                    .unwrap()
                    .split_once("\n---\n\n")
                    .unwrap();
                assert!(frontmatter.starts_with(&format!("name: {name}\ndescription: ")));
                assert!(frontmatter.ends_with(&format!(
                    "\ndisable-model-invocation: true\nargument-hint: \"{hint}\""
                )));
                assert!(body.ends_with("\n\nReply in the user's language.\n"));
                if name == "memnive-compact" {
                    for invariant in [
                        "except session and continuations",
                        "includeRepresented true",
                        "kinds set to [\"memory\"]",
                        "kinds set to [\"topic\",\"entity\"] and limit 100",
                        "find with words and kinds set to [\"memory\"]",
                        "shared-profile peer Entities",
                        "more than 100",
                        "remaining Claims are kept",
                        "deleted Claims shared with surviving Memories are not automatically restored",
                        "none of the returned refs is among the refs to forget",
                    ] {
                        assert!(body.contains(invariant), "missing {invariant}: {body}");
                    }
                    assert!(!body.contains("KNOWLEDGE_EMPTY"));
                }
                hashes.insert(md, hash(&text));
                if name == "memnive-create-persona" {
                    let references: BTreeSet<_> = body
                        .split("](")
                        .skip(1)
                        .map(|link| link.split_once(')').unwrap().0)
                        .collect();
                    assert_eq!(
                        references,
                        BTreeSet::from([
                            "references/character-analysis.md",
                            "references/existing-character-research.md",
                            "references/persona-inputs.md",
                        ])
                    );
                    for link in references {
                        let relative = format!("{name}/{link}");
                        let contents = fs::read_to_string(root.join(&relative)).unwrap();
                        assert!(!contents.is_empty());
                        hashes.insert(relative, hash(&contents));
                    }
                }
                let yaml = format!("{name}/agents/openai.yaml");
                if agent == Agent::Codex {
                    let policy = fs::read_to_string(root.join(&yaml)).unwrap();
                    assert_eq!(policy, "policy:\n  allow_implicit_invocation: false\n");
                    hashes.insert(yaml, hash(&policy));
                } else {
                    assert!(!root.join(yaml).exists());
                }
            }
            let receipt = json!({"locator":parent_locator,"files":hashes,"path":root});
            assert_eq!(task.records[0]["managed"]["skills"], receipt);
            assert_eq!(catalog::read(&task.catalog).unwrap(), task.records);

            fs::create_dir(root.join("personal")).unwrap();
            fs::create_dir(root.join("memnive-personal")).unwrap();
            fs::write(root.join("personal/SKILL.md"), "keep").unwrap();
            fs::write(root.join("memnive-save/notes.txt"), "keep").unwrap();
            task.operation = "admin.integration.update".into();
            task.input = json!({"integrationId":id,"component":"skills","action":"remove"});
            let removed = direct_execute(&mut task).await.unwrap();
            if agent == Agent::Codex {
                assert_codex_policy_order(&removed, false);
            }
            assert_eq!(task.records[0]["components"], json!(["mcp"]));
            assert_removed(&root);

            task.input["action"] = json!("add");
            direct_execute(&mut task).await.unwrap();
            assert_eq!(task.records[0]["managed"]["skills"], receipt);
            task.set_operation("remove", json!({"integrationId":id}));
            direct_execute(&mut task).await.unwrap();
            assert!(task.records.is_empty());
            assert_removed(&root);
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn skills_removal_leaves_an_unmanaged_agents_symlink_in_place() {
        let home = tempfile::tempdir().unwrap();
        let (mut task, root) = skill_task(home.path(), Agent::ClaudeCode);
        let added = direct_execute(&mut task).await.unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let agents = root.join("memnive-save/agents");
        std::os::unix::fs::symlink(elsewhere.path(), &agents).unwrap();
        fs::remove_file(root.join("memnive-save/SKILL.md")).unwrap();

        task.set_operation("remove", json!({"integrationId":added["integrationId"]}));
        direct_execute(&mut task).await.unwrap();
        assert_eq!(fs::read_link(agents).unwrap(), elsewhere.path());
        assert!(elsewhere.path().is_dir());
    }

    #[test]
    fn skills_require_mcp_and_a_supported_agent() {
        assert_eq!(
            validate("gemini", &["mcp".into(), "skills".into()])
                .unwrap_err()
                .reason,
            "INTEGRATION_COMPONENT_INVALID"
        );
        for agent in [Agent::Codex, Agent::ClaudeCode, Agent::Agy] {
            let error = validate(agent.name(), &["skills".into()]).unwrap_err();
            assert_eq!(error.reason, "INTEGRATION_DEPENDENCY_REQUIRED");
            assert_eq!(
                error.details,
                json!({"component":"skills","dependency":"mcp"})
            );
        }
    }

    #[tokio::test]
    async fn edited_skill_allows_hook_updates_but_blocks_its_own_removal() {
        for &agent in HOSTS.iter().filter(|agent| agent.supports("hook")) {
            let home = tempfile::tempdir().unwrap();
            let (mut task, root) = skill_task(home.path(), agent);
            if agent == Agent::Agy {
                super::fake_agy(home.path(), "1.5.22");
                task.files
                    .environment
                    .insert("PATH".into(), home.path().display().to_string());
            }
            // The fake Codex CLI loads hook definitions from ~/.codex/config.toml.
            task.files.environment.remove("CODEX_HOME");
            task.input["components"] = json!(["mcp", "hook", "skills"]);
            let added = direct_execute(&mut task).await.unwrap();
            let id = &added["integrationId"];
            let receipt = task.records[0]["managed"]["skills"].clone();
            fs::write(root.join("memnive-save/SKILL.md"), "edited").unwrap();
            let skill_files = || crate::integration::skills::locators(agent).collect();
            let before = task.files.read_all(skill_files()).unwrap();

            task.set_operation("remove", json!({"integrationId":id}));
            let error = direct_execute(&mut task).await.unwrap_err();
            assert_eq!(error.reason, "MANAGED_CONTENT_MODIFIED");
            assert!(task.records[0]["managed"]["hook"].is_object());

            task.operation = "admin.integration.update".into();
            for action in ["remove", "add"] {
                task.input = json!({"integrationId":id,"component":"hook","action":action});
                direct_execute(&mut task).await.unwrap();
                assert_eq!(
                    task.records[0]["managed"]["hook"].is_object(),
                    action == "add"
                );
                assert_eq!(task.records[0]["managed"]["skills"], receipt);
                assert_eq!(task.files.read_all(skill_files()).unwrap(), before);
            }
            let error = direct_execute(&mut task).await.unwrap_err();
            assert_eq!(error.reason, "INTEGRATION_COMPONENT_INVALID");
            task.input = json!({"integrationId":id,"component":"skills","action":"remove"});
            let error = direct_execute(&mut task).await.unwrap_err();
            assert_eq!(error.reason, "MANAGED_CONTENT_MODIFIED");
            assert_eq!(error.details["component"], "skills");
            assert_eq!(task.records[0]["managed"]["skills"], receipt);
            assert_eq!(task.files.read_all(skill_files()).unwrap(), before);
            assert_eq!(catalog::read(&task.catalog).unwrap(), task.records);
        }
    }

    #[tokio::test]
    async fn claude_skills_root_mismatch_blocks_unrelated_component_update() {
        let home = tempfile::tempdir().unwrap();
        let (mut task, _) = skill_task(home.path(), Agent::ClaudeCode);
        let added = direct_execute(&mut task).await.unwrap();
        let id = &added["integrationId"];
        let settings_locator = Agent::ClaudeCode.locator("hook");
        let settings_before = task.files.read(settings_locator).unwrap();

        task.records[0]["managed"]["skills"]["path"] =
            json!(home.path().join("other-claude/skills"));
        let record_before = task.records.clone();
        let catalog_before = fs::read(&task.catalog).unwrap();
        task.operation = "admin.integration.update".into();
        task.input = json!({"integrationId":id,"component":"hook","action":"add"});

        let error = direct_execute(&mut task).await.unwrap_err();
        assert_eq!(error.reason, "MANAGED_CONTENT_MODIFIED");
        assert_eq!(
            error.details["remediation"],
            "Retry with the CLAUDE_CONFIG_DIR used when connecting Claude Code. If the Worker uses a different directory, run memnive worker stop --yes first."
        );
        assert_eq!(task.files.read(settings_locator).unwrap(), settings_before);
        assert_eq!(task.records, record_before);
        assert_eq!(fs::read(&task.catalog).unwrap(), catalog_before);
    }

    #[tokio::test]
    async fn skills_replace_an_unmanaged_file_during_install() {
        let home = tempfile::tempdir().unwrap();
        let (mut task, root) = skill_task(home.path(), Agent::Agy);
        let planned = plan(
            "",
            "agy",
            &["skills".into()],
            &BTreeMap::new(),
            &|| "memnive",
        )
        .unwrap();
        let reference = planned
            .iter()
            .find(|change| change.locator.ends_with("/references/persona-inputs.md"))
            .unwrap();
        task.files
            .write(&reference.locator, Some("replaced on install"))
            .unwrap();
        let result = direct_execute(&mut task).await.unwrap();
        assert_eq!(result["status"], "installed");
        assert_eq!(
            task.files.read(&reference.locator).unwrap(),
            reference.replacement
        );
        assert!(fs::read_dir(root).unwrap().count() > 1);
        assert_eq!(task.records.len(), 1);
        assert!(task.catalog.exists());
    }

    #[tokio::test]
    async fn skills_report_drift_and_allow_removal_only_after_a_changed_file_is_deleted() {
        for &agent in HOSTS {
            let home = tempfile::tempdir().unwrap();
            let (mut task, root) = skill_task(home.path(), agent);
            let added = direct_execute(&mut task).await.unwrap();
            let id = &added["integrationId"];
            let path = root.join("memnive-save").join("SKILL.md");
            fs::write(&path, "edited").unwrap();
            let owned = task.records[0]["managed"]["skills"]["files"]
                .as_object()
                .unwrap()
                .clone();
            task.set_operation("list", json!({}));
            let list = direct_execute(&mut task).await.unwrap();
            assert_eq!(list["items"][0]["state"], "modified");
            task.set_operation("update", json!({"integrationId":id,"action":"refresh"}));
            direct_execute(&mut task).await.unwrap();
            assert_eq!(
                json!(hash(&fs::read_to_string(&path).unwrap())),
                task.records[0]["managed"]["skills"]["files"]["memnive-save/SKILL.md"]
            );
            fs::write(&path, "edited again").unwrap();
            task.input = json!({"integrationId":id,"component":"skills","action":"remove"});
            let error = direct_execute(&mut task).await.unwrap_err();
            assert_eq!(error.reason, "MANAGED_CONTENT_MODIFIED");
            assert_eq!(error.details["path"], json!(path));
            assert_eq!(
                error.details["locator"],
                format!("{}/memnive-save/SKILL.md", agent.locator("skills"))
            );
            for (relative, digest) in &owned {
                let contents = fs::read_to_string(root.join(relative)).unwrap();
                if relative == "memnive-save/SKILL.md" {
                    assert_eq!(contents, "edited again");
                } else {
                    assert_eq!(json!(hash(&contents)), *digest, "{relative}");
                }
            }
            fs::remove_file(&path).unwrap();
            fs::create_dir_all(root.join("memnive-save/agents")).unwrap();
            direct_execute(&mut task).await.unwrap();
            assert!(root.is_dir());
            assert!(!root.join("memnive-save").exists());
            for relative in owned.keys() {
                assert!(!root.join(relative).exists(), "{relative}");
            }
        }
    }

    #[tokio::test]
    async fn skills_refresh_adds_both_persona_skills_to_a_five_skill_installation() {
        for &agent in HOSTS {
            let home = tempfile::tempdir().unwrap();
            let (mut task, root) = skill_task(home.path(), agent);
            let added = direct_execute(&mut task).await.unwrap();
            let fresh = task.records[0]["managed"]["skills"].clone();
            let files = task.records[0]["managed"]["skills"]["files"]
                .as_object_mut()
                .unwrap();
            for name in ["memnive-create-persona", "memnive-fork-persona"] {
                files.retain(|path, _| !path.starts_with(&format!("{name}/")));
                fs::remove_dir_all(root.join(name)).unwrap();
            }

            task.set_operation(
                "update",
                json!({"integrationId":added["integrationId"],"action":"refresh"}),
            );
            let result = direct_execute(&mut task).await.unwrap();
            let changes = planned_changes(&result);
            assert_eq!(changes.len(), if agent == Agent::Codex { 7 } else { 5 });
            assert!(changes.iter().all(|c| c["action"] == "create"));
            assert_eq!(task.records[0]["managed"]["skills"], fresh);
            for (path, digest) in fresh["files"].as_object().unwrap() {
                assert_eq!(*digest, hash(&fs::read_to_string(root.join(path)).unwrap()));
            }
        }
    }

    #[tokio::test]
    async fn skills_refresh_updates_creates_and_retires_owned_files_together() {
        for &agent in HOSTS {
            let home = tempfile::tempdir().unwrap();
            let (mut task, root) = skill_task(home.path(), agent);
            let added = direct_execute(&mut task).await.unwrap();
            let fresh = task.records[0]["managed"]["skills"].clone();
            let update = "memnive-recall/SKILL.md";
            let create = "memnive-resume/SKILL.md";
            let retire = "memnive-previous/SKILL.md";
            let original = fs::read_to_string(root.join(update)).unwrap();
            let old = "previous skill version\n";
            fs::write(root.join(update), old).unwrap();
            fs::create_dir(root.join("memnive-previous")).unwrap();
            fs::write(root.join(retire), old).unwrap();
            let hashes = task.records[0]["managed"]["skills"]["files"]
                .as_object_mut()
                .unwrap();
            hashes.insert(update.into(), json!(hash(old)));
            hashes.insert(retire.into(), json!(hash(old)));
            hashes.remove(create).unwrap();

            task.operation = "admin.integration.update".into();
            task.input = json!({"integrationId":added["integrationId"],"action":"refresh"});
            let result = direct_execute(&mut task).await.unwrap();
            let changes = planned_changes(&result);
            assert_eq!(changes.len(), 3);
            for (relative, action) in [(update, "update"), (create, "update"), (retire, "remove")] {
                let locator = format!("{}/{relative}", agent.locator("skills"));
                assert!(changes.iter().any(|c| c["locator"] == locator
                    && c["component"] == "skills"
                    && c["action"] == action));
            }
            assert_eq!(fs::read_to_string(root.join(update)).unwrap(), original);
            assert!(!root.join("memnive-previous").exists());
            let created = fs::read_to_string(root.join(create)).unwrap();
            assert_eq!(hash(&created), fresh["files"][create]);
            assert_eq!(task.records[0]["managed"]["skills"], fresh);
            assert_eq!(catalog::read(&task.catalog).unwrap(), task.records);
            let again = direct_execute(&mut task).await.unwrap();
            assert_eq!(again["changePlan"]["changes"], json!([]));
        }
    }

    #[tokio::test]
    async fn claude_skills_reject_a_different_config_directory() {
        let home = tempfile::tempdir().unwrap();
        let (mut task, root) = skill_task(home.path(), Agent::ClaudeCode);
        let added = direct_execute(&mut task).await.unwrap();
        let id = &added["integrationId"];
        let record = task.records[0].clone();
        let other_config = home.path().join("other-claude");
        let other_root = other_config.join("skills");
        fs::create_dir_all(other_root.join("memnive-save")).unwrap();
        let mcp_path = task.files.path(CLAUDE_MCP).unwrap();
        let mcp = fs::read(&mcp_path).unwrap();
        fs::write(other_config.join(".claude.json"), "invalid JSON").unwrap();
        task.files.environment.insert(
            "CLAUDE_CONFIG_DIR".into(),
            other_config.to_str().unwrap().into(),
        );
        let check_error = |error: crate::integration::Error| {
            assert_eq!(error.reason, "MANAGED_CONTENT_MODIFIED");
            assert_eq!(error.details["component"], "mcp");
            assert_eq!(error.details["recordedPath"], json!(mcp_path));
            assert_eq!(
                error.details["path"],
                json!(other_config.join(".claude.json"))
            );
            assert_eq!(
                error.details["remediation"],
                "Retry with the CLAUDE_CONFIG_DIR used when connecting Claude Code. If the Worker uses a different directory, run memnive worker stop --yes first."
            );
        };
        #[cfg(feature = "cli")]
        check_error(crate::integration::check_recorded_paths(&task.files, &record).unwrap_err());
        for (operation, input) in [
            ("remove", json!({"integrationId":id})),
            (
                "update",
                json!({"integrationId":id,"action":"remove","component":"skills"}),
            ),
            ("update", json!({"integrationId":id,"action":"refresh"})),
            ("test", json!({"integrationId":id})),
        ] {
            if input["action"] == "refresh" {
                fs::write(other_root.join("memnive-save/SKILL.md"), [0xff]).unwrap();
            }
            task.set_operation(operation, input);
            check_error(direct_execute(&mut task).await.unwrap_err());
        }
        for (path, digest) in record["managed"]["skills"]["files"].as_object().unwrap() {
            assert_eq!(*digest, hash(&fs::read_to_string(root.join(path)).unwrap()));
        }
        assert_eq!(catalog::read(&task.catalog).unwrap(), [record]);
        assert_eq!(fs::read(mcp_path).unwrap(), mcp);
        assert_eq!(
            fs::read_to_string(other_config.join(".claude.json")).unwrap(),
            "invalid JSON"
        );
        assert_eq!(
            fs::read(other_root.join("memnive-save/SKILL.md")).unwrap(),
            [0xff]
        );
    }

    #[cfg(unix)]
    #[test]
    fn skills_resolve_owned_directory_links_above_existing_subdirectories() {
        use std::os::unix::fs::symlink;
        for (link, nested, locator) in [
            (
                ".gemini",
                "config/skills/memnive-save",
                "user:.gemini/config/skills/memnive-save/SKILL.md",
            ),
            (
                ".agents/skills",
                "memnive-save/agents",
                "user:.agents/skills/memnive-save/agents/openai.yaml",
            ),
            (
                ".agents/skills/memnive-save",
                "agents",
                "user:.agents/skills/memnive-save/agents/openai.yaml",
            ),
        ] {
            let home = tempfile::tempdir().unwrap();
            let elsewhere = tempfile::tempdir().unwrap();
            fs::create_dir_all(elsewhere.path().join(nested)).unwrap();
            let link = home.path().join(link);
            fs::create_dir_all(link.parent().unwrap()).unwrap();
            symlink(elsewhere.path(), &link).unwrap();
            let files = empty_files(home.path());
            let filename = Path::new(locator).file_name().unwrap();
            let target = elsewhere.path().join(nested).join(filename);
            fs::write(&target, "physical skill").unwrap();
            assert_eq!(
                files.read(locator).unwrap().as_deref(),
                Some("physical skill")
            );
        }
    }
}

#[test]
fn agy_hook_preserves_other_groups_and_rejects_foreign_connections() {
    let locator = super::super::agy_hooks::LOCATOR;
    let id = REPARENT_TEST_ID;
    let command = json!({"type":"command","command":format!("memnive __hook --host agy --connection {id}"),"timeout":15});
    let expected = json!({
        "PreInvocation":[command],
        "Stop":[command],
        "PreToolUse":[{"matcher":"^(?:call_mcp_tool|mcp_memnive_memory_forget|mcp_psynive_forget_search|mcp_psynive_forget)$","hooks":[command]}],
        "PostToolUse":[{"matcher":"^(?:call_mcp_tool|mcp_memnive_memory_forget|mcp_memnive_memory_write|mcp_psynive_forget_search|mcp_psynive_forget)$","hooks":[command]}]
    });
    let original = "{\n  \"orca-status\": { \"Stop\" : [ ] }\n}\n";
    let install = |text: Option<&str>| {
        let existing = BTreeMap::from([(locator.into(), text.map(str::to_owned))]);
        plan(id, "agy", &["hook".into()], &existing, &|| {
            panic!("agy uses cmd.exe on Windows")
        })
        .map(|mut changes| changes.remove(0))
    };
    for text in [None, Some(original)] {
        assert!(absent(text.unwrap_or("{}"), id, "hook", locator).unwrap());
        let change = install(text).unwrap();
        let next = change.replacement.unwrap();
        assert!(!absent(&next, id, "hook", locator).unwrap());
        assert_eq!(
            serde_json::from_str::<Value>(&next).unwrap()["memnive"],
            expected
        );
        assert_eq!(
            install(Some(&next)).unwrap().replacement.as_deref(),
            Some(next.as_str())
        );
        assert_eq!(
            extract(&next, id, "hook", locator).unwrap().unwrap(),
            change.managed
        );
        assert_eq!(
            remove(&next, id, "hook", locator).unwrap(),
            text.unwrap_or("{}\n")
        );
    }
    let mut shared = expected.clone();
    let user = json!({"type":"command","command":"keep"});
    shared["PreToolUse"][0]["hooks"]
        .as_array_mut()
        .unwrap()
        .push(user.clone());
    shared["enabled"] = json!(false);
    let original = json!({"memnive":shared}).to_string();
    let next = install(Some(&original)).unwrap().replacement.unwrap();
    let repaired: Value = serde_json::from_str(&next).unwrap();
    assert_eq!(repaired["memnive"]["enabled"], false);
    assert_eq!(repaired["memnive"]["PreToolUse"][1]["hooks"], json!([user]));
    let removed: Value =
        serde_json::from_str(&remove(&next, id, "hook", locator).unwrap()).unwrap();
    assert_eq!(removed["memnive"]["enabled"], false);
    assert_eq!(removed["memnive"]["PreToolUse"][0]["hooks"], json!([user]));
    assert_eq!(install(Some(&next)).unwrap().replacement.unwrap(), next);
    let duplicate = r#"{"memnive":{},"memnive":{}}"#;
    assert!(absent(duplicate, id, "hook", locator).is_err());
    assert!(install(Some(duplicate)).is_err());
    let error = install(Some(
        r#"{"memnive":{"Stop":[{"command":"memnive __hook --host agy --connection dead-beef"}]}}"#,
    ))
    .unwrap_err();
    assert_eq!(error.reason, "AGY_HOOK_ALREADY_CONFIGURED");
    assert!(
        error.details["remediation"]
            .as_str()
            .unwrap()
            .contains("hooks.json")
    );
    assert!(install(Some("{ // comment\n}")).is_err());
}

fn fake_agy(home: &std::path::Path, version: &str) {
    use std::fs;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let path = home.join("agy");
        fs::write(
            &path,
            format!("#!/bin/sh\n[ \"$1\" = --version ] && echo {version}\n"),
        )
        .unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    #[cfg(windows)]
    fs::write(
        home.join("agy.cmd"),
        format!("@if \"%1\"==\"--version\" echo {version}\r\n"),
    )
    .unwrap();
}

fn agy_task(home: &std::path::Path) -> super::super::Input {
    fake_agy(home, "1.5.22");
    super::super::Input {
        operation: "admin.integration.add".into(),
        request: uuid::Uuid::now_v7(),
        input: json!({"adapterId":"agy","components":["mcp","hook"]}),
        records: vec![],
        catalog_before: None,
        catalog: home.join("data/integrations.v1.json"),
        files: super::super::Files {
            home: home.into(),
            environment: BTreeMap::from([("PATH".into(), home.display().to_string())]),
        },
        now: 0,
    }
}

#[tokio::test]
async fn catalog_post_publish_failure_restores_absence_or_previous_files() {
    use super::super::{FAIL_AFTER_PUBLISH, agy_hooks};
    let home = tempfile::tempdir().unwrap();
    let mut task = agy_task(home.path());
    FAIL_AFTER_PUBLISH.set(true);
    assert_eq!(
        direct_execute(&mut task).await.unwrap_err().reason,
        "INTEGRATION_APPLY_FAILED"
    );
    assert!(!task.catalog.exists());
    direct_execute(&mut task).await.unwrap();
    let catalog = std::fs::read(&task.catalog).unwrap();
    let hooks = task.files.read(agy_hooks::LOCATOR).unwrap().unwrap();
    task.set_operation("remove", json!({"integrationId":task.request}));
    FAIL_AFTER_PUBLISH.set(true);
    assert_eq!(
        direct_execute(&mut task).await.unwrap_err().reason,
        "INTEGRATION_APPLY_FAILED"
    );
    assert_eq!(std::fs::read(&task.catalog).unwrap(), catalog);
    assert_eq!(task.files.read(agy_hooks::LOCATOR).unwrap(), Some(hooks));
}

#[test]
fn first_catalog_publish_checks_absence_and_original_bytes() {
    use super::super::{CatalogPublication, catalog};
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("data/integrations.v1.json");
    let (records, original) = catalog::snapshot(&path).unwrap();
    let mut absent = CatalogPublication {
        original,
        published: None,
    };
    CatalogPublication::default().save(&path, &records).unwrap();
    assert!(absent.save(&path, &records).is_err());
    let (records, original) = catalog::snapshot(&path).unwrap();
    let mut existing = CatalogPublication {
        original,
        published: None,
    };
    let changed = r#"{ "schemaVersion": 1, "records": [] }"#;
    std::fs::write(&path, changed).unwrap();
    assert!(existing.save(&path, &records).is_err());
    existing.restore(&path).unwrap();
    assert_eq!(std::fs::read_to_string(path).unwrap(), changed);
}

#[test]
fn catalog_restore_refuses_a_concurrent_edit() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("data/integrations.v1.json");
    let mut publication = super::super::CatalogPublication::default();
    publication.save(&path, &[]).unwrap();
    std::fs::write(&path, "changed").unwrap();
    assert!(publication.restore(&path).is_err());
    assert_eq!(std::fs::read_to_string(path).unwrap(), "changed");
}

#[tokio::test]
async fn rollback_refuses_a_previous_intermediate_version() {
    use super::super::{Applied, rollback};
    let home = tempfile::tempdir().unwrap();
    let files = agy_task(home.path()).files;
    let locator = "user:.gemini/settings.json";
    files.write(locator, Some("intermediate")).unwrap();
    let changes = ["intermediate", "last"].map(|text| Change {
        locator: locator.into(),
        component: "hook".into(),
        action: "update".into(),
        expected: None,
        replacement: Some(text.into()),
        managed: String::new(),
    });
    let applied = [0, 1].map(|index| Applied {
        index,
        target: files.snapshot(locator).unwrap().0,
    });
    let mut snapshots = files.read_all(vec![locator.into()]).unwrap();
    snapshots
        .contents
        .insert(locator.into(), Some("original".into()));
    assert!(
        rollback(&files, &applied, &snapshots, &changes)
            .await
            .is_err()
    );
    assert_eq!(
        files.read(locator).unwrap().as_deref(),
        Some("intermediate")
    );
}

#[tokio::test]
async fn agy_hook_checks_version_and_managed_hash_across_install_update_and_removal() {
    use super::super::{agy_hooks, list_item};
    use std::fs;
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let mut task = agy_task(home);
    fake_agy(home, "1.5.21");
    let error = direct_execute(&mut task).await.unwrap_err();
    assert_eq!(error.reason, "AGENT_HOST_VERSION_UNSUPPORTED");
    assert_eq!(error.details["minimumHostVersion"], "1.5.22");
    task.input["components"] = json!(["mcp"]);
    direct_execute(&mut task).await.unwrap();
    let id = task.records[0]["integrationId"].clone();
    task.operation = "admin.integration.update".into();
    task.input = json!({"action":"add","integrationId":id,"component":"hook"});
    assert_eq!(
        direct_execute(&mut task).await.unwrap_err().reason,
        "AGENT_HOST_VERSION_UNSUPPORTED"
    );
    let path = task.files.path(agy_hooks::LOCATOR).unwrap();
    assert!(!path.exists());
    fake_agy(home, "1.5.22");
    direct_execute(&mut task).await.unwrap();
    assert_eq!(task.records[0]["hostVersion"], "1.5.22");
    assert_eq!(task.records[0]["adapterVersion"], "1.1.0");
    let installed = fs::read_to_string(&path).unwrap();
    let stale = installed.replace(r#""timeout": 15"#, r#""timeout": 30"#);
    fs::write(&path, &stale).unwrap();
    assert_eq!(
        list_item(&task.files, &task.records[0]).0["state"],
        "modified"
    );
    task.input = json!({"action":"refresh","integrationId":id});
    direct_execute(&mut task).await.unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), installed);
    assert_eq!(list_item(&task.files, &task.records[0]).0["state"], "ready");
    assert!(planned_changes(&direct_execute(&mut task).await.unwrap()).is_empty());
    fake_agy(home, "1.5.21");
    task.input = json!({"action":"remove","integrationId":id,"component":"hook"});
    direct_execute(&mut task).await.unwrap();
    assert!(!path.exists());
}

fn publish_capture_policy(home: &std::path::Path, name: &str) {
    use crate::capture::{Policy, PolicyScope, Scope, Store};
    crate::keys::MemoryKeyStore::for_home(home)
        .unwrap()
        .ensure_base_keys()
        .unwrap();
    Store::for_home(home)
        .unwrap()
        .publish(&Policy {
            persona_generation: None,
            scopes: [name, "off"]
                .into_iter()
                .map(|n| PolicyScope {
                    scope: Scope {
                        id: uuid::Uuid::now_v7(),
                        name: n.into(),
                        epoch: "epoch".into(),
                    },
                    allow_capture: n == name,
                })
                .collect(),
        })
        .unwrap();
}

#[tokio::test]
async fn gemini_settings_share_edits_and_keep_independent_receipts() {
    use super::super::list_item;
    use std::fs;
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let mut files = empty_files(home);
    let root = home.join("custom");
    files
        .environment
        .insert("GEMINI_CLI_HOME".into(), root.display().to_string());
    let path = root.join(".gemini/settings.json");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let original = r#"{
  // keep the user's choices
  "theme": "dark",
  "hooks": {
    "BeforeAgent": [
      {"hooks":[{"type":"command","command":"other"}]}
    ]
  },
  "mcpServers": {
    "other": {"command":"other"}
  }
}
"#;
    fs::write(&path, original).unwrap();
    let mut task = super::super::Input {
        operation: "admin.integration.add".into(),
        request: uuid::Uuid::now_v7(),
        input: json!({"adapterId":"gemini","components":["mcp","hook","instructions"]}),
        records: vec![],
        catalog_before: None,
        catalog: home.join("data/integrations.v1.json"),
        files,
        now: 0,
    };
    direct_execute(&mut task).await.unwrap();
    let id = task.records[0]["integrationId"]
        .as_str()
        .unwrap()
        .to_owned();
    let installed = fs::read_to_string(&path).unwrap();
    let parsed = |text: &str| {
        json_settings::document(text, true)
            .unwrap()
            .0
            .to_serde_value()
            .unwrap()
    };
    let settings = parsed(&installed);
    assert_eq!(
        settings["mcpServers"]["memnive"],
        json!({"command":"memnive","args":["serve","--host","gemini"]})
    );
    let hooks = &settings["hooks"];
    assert_eq!(hooks["BeforeAgent"][0]["hooks"][0]["command"], "other");
    for (event, index, matcher) in [
        ("BeforeAgent", 1, "*"),
        ("AfterAgent", 0, "*"),
        (
            "BeforeTool",
            0,
            "^(?:mcp_memnive_memory_forget|mcp_psynive_forget_search|mcp_psynive_forget)$",
        ),
        ("AfterTool", 0, "^mcp_memnive_memory_write$"),
    ] {
        assert_eq!(
            hooks[event][index],
            json!({"matcher":matcher,"hooks":[{
                "type":"command","name":"memnive","timeout":15000,
                "command":format!("memnive __hook --host gemini --connection {id}")
            }]})
        );
    }
    assert_eq!(list_item(&task.files, &task.records[0]).0["state"], "ready");
    let stale = installed
        .replace("\"timeout\": 15000", "\"timeout\": 12000")
        .replace("\"serve\"", "\"old-serve\"");
    fs::write(&path, &stale).unwrap();
    task.set_operation("update", json!({"action":"refresh","integrationId":id}));
    direct_execute(&mut task).await.unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), installed);
    assert_eq!(list_item(&task.files, &task.records[0]).0["state"], "ready");
    assert!(planned_changes(&direct_execute(&mut task).await.unwrap()).is_empty());
    task.set_operation(
        "update",
        json!({"action":"remove","component":"hook","integrationId":id}),
    );
    direct_execute(&mut task).await.unwrap();
    let mcp_only = fs::read_to_string(&path).unwrap();
    assert_eq!(parsed(&mcp_only)["hooks"], parsed(original)["hooks"]);
    assert_eq!(parsed(&mcp_only)["mcpServers"], settings["mcpServers"]);
    task.set_operation("update", json!({"action":"refresh","integrationId":id}));
    direct_execute(&mut task).await.unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), mcp_only);
    task.set_operation(
        "update",
        json!({"action":"add","component":"hook","integrationId":id}),
    );
    direct_execute(&mut task).await.unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), installed);
    task.set_operation("remove", json!({"integrationId":id}));
    direct_execute(&mut task).await.unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), original);
}

#[cfg(unix)]
#[tokio::test]
async fn persona_selection_survives_refresh_and_owned_command_removal() {
    use super::super::{catalog, check_readiness};
    for agent in ["codex", "claude-code", "gemini", "agy"] {
        let home = tempfile::tempdir().unwrap();
        let mut task = match agent {
            "codex" => direct_codex_task(home.path()),
            "claude-code" => direct_claude_task(home.path()),
            _ => agy_task(home.path()),
        };
        task.input = json!({"adapterId":agent,"components":["mcp","hook"],"personaSelection":PersonaSelection::Explicit("yuki".into())});
        direct_execute(&mut task).await.unwrap();
        let id = task.request;
        task.operation = "admin.integration.update".into();
        for (selection, suffix) in [
            (PersonaSelection::Explicit("yuki".into()), " --persona yuki"),
            (PersonaSelection::Disabled, " --no-persona"),
            (PersonaSelection::Inherit, ""),
            (PersonaSelection::Explicit("mira".into()), " --persona mira"),
        ] {
            task.input =
                json!({"integrationId":id,"action":"refresh","personaSelection":selection});
            direct_execute(&mut task).await.unwrap();
            task.input = json!({"integrationId":id,"action":"refresh"});
            let plan = direct_execute(&mut task).await.unwrap();
            assert!(planned_changes(&plan).is_empty(), "{plan}");
            let records = catalog::read(&task.catalog).unwrap();
            let record = &records[0];
            assert_eq!(record["personaSelection"], json!(selection));
            check_readiness(&task.files, record).unwrap();
            let read = |component: &str| {
                task.files
                    .read(&locator(agent, component))
                    .unwrap()
                    .unwrap()
            };
            let hooks = read("hook");
            assert!(
                hooks.contains(&format!("--connection {id}{suffix}\"")),
                "{hooks}"
            );
            let mcp = read("mcp");
            if agent == "codex" {
                if selection == PersonaSelection::Inherit {
                    assert!(!mcp.contains("MEMNIVE_PERSONA"), "{mcp}");
                } else {
                    let expected = suffix.strip_prefix(" --persona ").unwrap_or_default();
                    assert!(
                        mcp.contains(&format!("MEMNIVE_PERSONA = \"{expected}\"")),
                        "{mcp}"
                    );
                }
                assert_eq!(
                    record["managed"]["hook"]["trustedHashes"]
                        .as_array()
                        .unwrap()
                        .len(),
                    CODEX_EVENTS.len()
                );
            } else {
                let entry: Value = serde_json::from_str(&mcp).unwrap();
                let entry = if agent == "claude-code" {
                    &entry
                } else {
                    &entry["mcpServers"]["memnive"]
                };
                let mut expected = vec!["serve", "--host", agent];
                expected.extend(suffix.split_whitespace());
                assert_eq!(entry["args"], json!(expected));
            }
        }
        task.operation = "admin.integration.remove".into();
        task.input = json!({"integrationId":id});
        direct_execute(&mut task).await.unwrap();
        assert!(task.records.is_empty());
        for component in ["mcp", "hook"] {
            if let Some(text) = task.files.read(&locator(agent, component)).unwrap() {
                assert!(
                    !text.contains("memnive") && !text.contains("hooks.state"),
                    "{text}"
                );
            }
        }
    }
}

#[test]
fn agy_hook_absence_requires_the_entire_provider_to_be_gone() {
    let locator = super::super::agy_hooks::LOCATOR;
    let id = REPARENT_TEST_ID;
    for group in [json!({}), json!({"enabled":false}), Value::Null] {
        let original = json!({"other":{"Stop":[]},"memnive":group}).to_string();
        assert!(!absent(&original, id, "hook", locator).unwrap());
        let change =
            super::super::agy_hooks::plan(id, Some(&original), &Default::default()).unwrap();
        let next: Value = serde_json::from_str(&change.replacement.unwrap()).unwrap();
        assert_eq!(next["memnive"]["enabled"], group["enabled"]);
        assert_eq!(next["other"], json!({"Stop":[]}));
        assert!(next["memnive"]["Stop"].is_array());
    }
    let original = r#"{"other":{"memnive":{"enabled":false}}}"#;
    assert!(absent(original, id, "hook", locator).unwrap());
    assert!(absent("{invalid", id, "hook", locator).is_err());
}

#[tokio::test]
async fn json_hook_disablement_precedes_mcp_test_and_preserves_unrelated_settings() {
    use std::fs;
    for (adapter, setting) in [
        ("gemini", json!({"enabled":false})),
        ("gemini", json!({"disabled":["other","memnive"]})),
        ("agy", json!({"enabled":false})),
    ] {
        let home = tempfile::tempdir().unwrap();
        let mut task = agy_task(home.path());
        task.input["adapterId"] = json!(adapter);
        let custom = home.path().join("custom");
        task.files
            .environment
            .insert("GEMINI_CLI_HOME".into(), custom.display().to_string());
        let (path, original) = if adapter == "gemini" {
            (
                custom.join(".gemini").join("settings.json"),
                "{\n  // retained\n  \"hooksConfig\": {\"disabled\":[\"other\"]}\n}\n",
            )
        } else {
            (
                home.path()
                    .join(".gemini")
                    .join("config")
                    .join("hooks.json"),
                "{\n  \"other\": {\"enabled\":false}\n}\n",
            )
        };
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, original).unwrap();
        direct_execute(&mut task).await.unwrap();
        let installed = fs::read_to_string(&path).unwrap();
        let agent = Agent::by_name(adapter).unwrap();
        assert_eq!(
            super::super::disabled_hooks(&task.files, agent).unwrap(),
            None
        );
        let disabled = if agent == Agent::Gemini {
            installed.replace(r#"{"disabled":["other"]}"#, &setting.to_string())
        } else {
            let mut doc: Value = serde_json::from_str(&installed).unwrap();
            doc["memnive"]["enabled"] = setting["enabled"].clone();
            doc.to_string()
        };
        fs::write(&path, &disabled).unwrap();
        task.set_operation("test", json!({"integrationId":task.request}));
        let error = direct_execute(&mut task).await.unwrap_err();
        assert_eq!(error.reason, "INTEGRATION_INGESTION_CONFLICT", "{error:?}");
        assert_eq!(error.details["path"], json!(path));
        assert_eq!(fs::read_to_string(&path).unwrap(), disabled);
        if agent == Agent::Gemini {
            fs::write(&path, installed).unwrap();
        }
        task.set_operation("remove", json!({"integrationId":task.request}));
        direct_execute(&mut task).await.unwrap();
        assert!(task.records.is_empty());
        let remaining = fs::read_to_string(path).unwrap();
        if agent == Agent::Agy {
            assert_eq!(
                serde_json::from_str::<Value>(&remaining).unwrap(),
                json!({"other":{"enabled":false}})
            );
        } else {
            assert_eq!(remaining, original);
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn integration_test_uses_registered_mcp_launch_and_session_for_every_agent() {
    use std::fs;
    for agent in Agent::ALL {
        let home = tempfile::tempdir().unwrap();
        let mut task = match agent {
            Agent::ClaudeCode => direct_claude_task(home.path()),
            Agent::Codex => direct_codex_task(home.path()),
            Agent::Gemini | Agent::Agy => agy_task(home.path()),
        };
        task.input = json!({"adapterId":agent.name(), "components":["mcp"], "personaSelection":{"mode":"disabled"}});
        direct_execute(&mut task).await.unwrap();
        let program = super::super::test_support::fake_mcp_server(std::path::Path::new(
            &task.files.environment["PATH"],
        ));
        task.files
            .environment
            .insert("EXPECTED_AGENT".into(), agent.name().into());
        task.files
            .environment
            .insert("EXPECTED_PROJECT".into(), home.path().display().to_string());
        task.set_operation("test", json!({"integrationId":task.request}));
        assert_eq!(direct_execute(&mut task).await.unwrap()["status"], "tested");
        if agent == Agent::ClaudeCode {
            let project = home.path().join("project");
            fs::create_dir(&project).unwrap();
            for key in ["CLAUDE_PROJECT_DIR", "EXPECTED_PROJECT"] {
                task.files
                    .environment
                    .insert(key.into(), project.display().to_string());
            }
            assert_eq!(direct_execute(&mut task).await.unwrap()["status"], "tested");
            fs::remove_file(program).unwrap();
            assert_eq!(
                direct_execute(&mut task).await.unwrap_err().reason,
                "INTEGRATION_APPLY_FAILED"
            );
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn refresh_updates_only_detected_host_versions_even_without_file_changes() {
    use std::fs;
    for (agent, hooks) in [
        (Agent::Codex, false),
        (Agent::Codex, true),
        (Agent::Agy, true),
        (Agent::Agy, false),
    ] {
        let home = tempfile::tempdir().unwrap();
        let mut task = if agent == Agent::Codex {
            direct_codex_task(home.path())
        } else {
            agy_task(home.path())
        };
        if !hooks {
            task.input["components"] = json!(["mcp"]);
        }
        direct_execute(&mut task).await.unwrap();
        let before = task.records[0]["hostVersion"].clone();
        let program = std::path::Path::new(&task.files.environment["PATH"]).join(agent.name());
        if agent == Agent::Agy {
            fake_agy(home.path(), "2.3.4");
        } else {
            let cli = fs::read_to_string(&program)
                .unwrap()
                .replace("0.154.0", "2.3.4");
            fs::write(&program, cli).unwrap();
        }
        task.set_operation(
            "update",
            json!({"integrationId":task.request,"action":"refresh","dryRun":true}),
        );
        direct_execute(&mut task).await.unwrap();
        assert_eq!(task.records[0]["hostVersion"], before);
        task.input["dryRun"] = json!(false);
        direct_execute(&mut task).await.unwrap();
        let expected = if agent == Agent::Agy && !hooks {
            before
        } else {
            json!("2.3.4")
        };
        assert_eq!(task.records[0]["hostVersion"], expected);
        assert_eq!(
            super::super::catalog::read(&task.catalog).unwrap(),
            task.records
        );
        fs::remove_file(program).unwrap();
        direct_execute(&mut task).await.unwrap();
        assert_eq!(task.records[0]["hostVersion"], expected);
    }
}
