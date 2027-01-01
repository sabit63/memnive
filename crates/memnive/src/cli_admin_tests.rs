use super::*;
use crate::cli_args::{Cli, Command};
use clap::{CommandFactory, Parser};
use std::ffi::OsString;

#[test]
fn long_admin_operations_wait_until_completion() {
    for method in [
        "admin.history.scan",
        "admin.history.import",
        "admin.provider.test",
        "admin.data.import",
        "admin.data.export",
        "admin.data.purge",
        "admin.backup.create",
        "admin.backup.restore",
        "admin.persona.discard",
        "admin.scope.delete",
        "admin.scope.delete.preview",
    ] {
        assert_eq!(request_timeout(method, &json!({})), None, "{method}");
    }
    assert_eq!(
        request_timeout("admin.scope.list", &json!({})),
        Some(Duration::from_secs(30))
    );
    assert_eq!(
        request_timeout("admin.worker.stop", &json!({"timeoutMilliseconds": 1200.0})),
        Some(Duration::from_millis(6200))
    );
}

#[derive(Clone, Copy, Debug)]
struct ConfirmationTerminal {
    interactive: bool,
    input_tty: bool,
    error_tty: bool,
}

impl ConfirmationTerminal {
    fn combinations() -> impl Iterator<Item = Self> {
        [false, true].into_iter().flat_map(|interactive| {
            [false, true].into_iter().flat_map(move |input_tty| {
                [false, true].into_iter().map(move |error_tty| Self {
                    interactive,
                    input_tty,
                    error_tty,
                })
            })
        })
    }

    fn can_prompt(self) -> bool {
        self.interactive && self.input_tty && self.error_tty
    }
}

fn ordinary_confirmation_cases(mut check: impl FnMut(bool, ConfirmationTerminal, &str, bool)) {
    let answers = [
        ("y", true),
        (" YES ", true),
        ("no", false),
        ("\u{feff}yes", true),
        ("\u{0085}y", false),
    ];
    for yes in [false, true] {
        for terminal in ConfirmationTerminal::combinations() {
            for (answer, affirmative) in answers {
                let accepted = yes || (terminal.can_prompt() && affirmative);
                check(yes, terminal, answer, accepted);
            }
        }
    }
}

fn exact_confirmation_cases(
    mut check: impl FnMut(&str, Option<&str>, ConfirmationTerminal, &str, bool),
) {
    for expected in ["synthetic-名前", "01900000-0000-7000-8000-000000000001"] {
        let padded = format!(" {expected} ");
        let answers = [(expected, true), (padded.as_str(), false), ("wrong", false)];
        for provided in [None, Some(expected), Some("wrong"), Some("")] {
            for terminal in ConfirmationTerminal::combinations() {
                for (answer, matches_expected) in answers {
                    let accepted = provided
                        .map_or(terminal.can_prompt() && matches_expected, |arg| {
                            arg == expected
                        });
                    check(expected, provided, terminal, answer, accepted);
                }
            }
        }
    }
}

#[test]
fn ordinary_confirmation_accepts_yes_or_an_affirmative_tty_answer() {
    ordinary_confirmation_cases(|yes, terminal, answer, accepted| {
        let confirmation = Confirmation::Ordinary {
            prompt: "Synthetic confirmation".into(),
            yes,
        };
        assert_eq!(
            confirmation.accepts(Some(answer), terminal.can_prompt()),
            accepted,
            "yes={yes}, {terminal:?}, answer={answer:?}"
        );
    });
}

#[test]
fn exact_confirmation_prefers_the_argument_and_requires_a_literal_match() {
    exact_confirmation_cases(|expected, provided, terminal, answer, accepted| {
        let confirmation = Confirmation::Exact {
            expected: Some(expected.into()),
            provided: provided.map(Into::into),
            action: ExactAction::DeleteScope,
        };
        assert_eq!(
            confirmation.accepts(Some(answer), terminal.can_prompt()),
            accepted,
            "expected={expected:?}, provided={provided:?}, {terminal:?}, answer={answer:?}"
        );
    });
}

#[cfg(unix)]
#[tokio::test]
async fn claude_status_and_diagnose_render_read_only_host_diagnostics() {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let home = tempfile::tempdir().unwrap();
    // Host configuration checks run only with a Claude Code integration.
    let root = home.path().join(".memnive");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&root)
        .unwrap();
    let catalog = root.join("integrations.v1.json");
    let settings = home.path().join(".claude/settings.json");
    let record = json!({
        "integrationId":"018f0000-0000-7000-8000-000000000001","adapterId":"claude-code",
        "adapterVersion":"2.0.0","adapterApiVersion":1,"host":"claude_code","hostVersion":"2.1.322",
        "target":"user","components":["hook"],"createdAt":"2026-11-12T00:00:00Z",
        "managed":{"hook":{"locator":"user:.claude/settings.json","path":settings,
            "fileExisted":true,"managedContentSha256":"0".repeat(64)}}
    });
    std::fs::write(
        &catalog,
        json!({"schemaVersion":1,"records":[record]}).to_string(),
    )
    .unwrap();
    std::fs::set_permissions(&catalog, std::fs::Permissions::from_mode(0o600)).unwrap();
    let before = std::fs::read(&catalog).unwrap();
    std::fs::create_dir(home.path().join(".claude")).unwrap();
    std::fs::write(settings, r#"{"disableAllHooks":true}"#).unwrap();
    for diagnose in [false, true] {
        let mut data = if diagnose {
            json!({"checks":[]})
        } else {
            json!({"workerState":"stopped"})
        };
        add_host_diagnostics(
            home.path(),
            Some(home.path()),
            &Default::default(),
            diagnose,
            &mut data,
        )
        .await;
        assert_eq!(data["claudeCode"], data["hosts"]["claude-code"]);
        assert_eq!(data["claudeCode"]["directory"]["initialized"], false);
        if diagnose {
            assert_eq!(data["checks"], data["claudeCode"]["checks"]);
            assert_eq!(data["checks"][0]["id"], "claude-code.hooks.disabled");
        }
        for json_mode in [false, true] {
            let (stdout, _) = render(
                if diagnose {
                    "status --diagnose"
                } else {
                    "status"
                },
                "request",
                &data,
                &[],
                json_mode,
                "ok",
                "2026-11-12T00:00:00Z",
            );
            assert!(
                stdout.contains(if json_mode {
                    "claudeCode"
                } else {
                    "Claude Code"
                }),
                "{stdout}"
            );
            assert_eq!(
                stdout.contains("disableAllHooks"),
                json_mode || diagnose,
                "{stdout}"
            );
            if !json_mode && !diagnose {
                assert!(
                    stdout.lines().any(|line| line == "Claude Code: warning"),
                    "{stdout}"
                );
            }
        }
    }
    // Read-only: nothing besides the catalog appears, and it is unchanged.
    let entries = std::fs::read_dir(&root)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect::<Vec<_>>();
    assert_eq!(entries, ["integrations.v1.json"]);
    assert_eq!(std::fs::read(&catalog).unwrap(), before);
}

#[test]
fn worker_environment_issue_exposes_only_the_variable_name() {
    let reply = json!({"jsonrpc":"2.0","id":"id","error":{
        "code":-32002,"message":"private-body","data":{
            "code":"FAILED_PRECONDITION","reason":"PROCESS_ENVIRONMENT_INVALID","retryable":false,
            "values":{"variableName":"CODEX_HOME","other":"private-value"}
        }
    }});
    let (_, issues, status) = interpret_reply("admin.history.scan", &reply).unwrap();
    assert_eq!(status, 2);
    assert_eq!(issues[0]["code"], "PROCESS_ENVIRONMENT_INVALID");
    assert!(
        issues[0]["message"]
            .as_str()
            .unwrap()
            .contains("CODEX_HOME")
    );
    assert!(!issues[0].to_string().contains("private"));
}

#[test]
fn capture_on_a_knowledge_scope_names_the_log_to_change() {
    for (log, expected) in [
        (json!("notes-log"), "notes-log"),
        (Value::Null, "no paired log"),
    ] {
        let reply = json!({"jsonrpc":"2.0","id":"id","error":{
            "code":-32602,"message":"private-body","data":{
                "code":"INVALID_ARGUMENT","reason":"SCOPE_ROLE_MISMATCH","retryable":false,
                "values":{"logScope":log}
            }
        }});
        let (_, issues, status) = interpret_reply("admin.scope.update", &reply).unwrap();
        assert_eq!(status, 2);
        assert_eq!(issues[0]["code"], "SCOPE_ROLE_MISMATCH");
        assert!(issues[0]["message"].as_str().unwrap().contains(expected));
    }
}

#[test]
fn integration_apply_cause_reaches_json_and_text_output() {
    let id = Uuid::now_v7().to_string();
    let cause = "Codex could not load Hook definitions.";
    let reply = json!({"jsonrpc":"2.0","id":id,"result":{"ok":false,"requestId":id,"error":{
        "code":"CONFLICT","message":"The integration update could not be applied.","retryable":false,
        "details":{"integrationReason":"INTEGRATION_APPLY_FAILED","cause":cause}
    }}});
    let (data, issues, status) = interpret_reply("admin.integration.update", &reply).unwrap();
    assert_eq!(status, 2);
    let output = |json| render("connect update", &id, &data, &issues, json, "error", "now").0;
    let json: Value = serde_json::from_str(&output(true)).unwrap();
    assert_eq!(json["issues"][0]["details"]["cause"], cause);
    assert!(output(false).contains(&format!("Cause: {cause}")));
}

#[test]
fn import_issues_render_fixed_messages_and_safe_locations() {
    for (code, message, pointer) in [
        (
            "JSONL_HEADER_INVALID",
            "Invalid JSONL header.",
            Some("/version"),
        ),
        (
            "JSONL_LINE_INVALID",
            "The JSONL line exceeds 8 MiB or is missing its newline.",
            Some(""),
        ),
        (
            "JSONL_FILE_UNREADABLE",
            "Could not read the JSONL file.",
            None,
        ),
        ("JSONL_MEMORY_ROW_INVALID", "Invalid JSONL row.", None),
    ] {
        let values = json!({"line":3,"pointer":pointer.unwrap_or("/private-field"),"private-key":"private-value"});
        let reply = json!({"jsonrpc":"2.0","id":"id","error":{"code":-32602,"message":"private-body",
            "data":{"code":"INVALID_ARGUMENT","reason":code,"retryable":false,"values":values}}});
        let (value, issues, status) = interpret_reply("admin.data.import", &reply).unwrap();
        assert_eq!(status, 2);
        for json_mode in [true, false] {
            let (stdout, stderr) = render(
                "admin data import",
                "id",
                &value,
                &issues,
                json_mode,
                "error",
                "now",
            );
            assert!(!format!("{stdout}{stderr}").contains("private-"));
            if json_mode {
                let output: Value = serde_json::from_str(&stdout).unwrap();
                let issue = &output["issues"][0];
                assert_eq!(issue["code"], code);
                assert_eq!(issue["category"], "INVALID_ARGUMENT");
                assert_eq!(issue["message"], message);
                assert_eq!(
                    issue.get("details").cloned(),
                    pointer.map(|p| json!({"line":3,"pointer":p}))
                );
            } else {
                assert!(
                    stdout.contains(code) && stdout.contains(message),
                    "{stdout}"
                );
                if let Some(p) = pointer {
                    assert!(stdout.contains("Line: 3"));
                    assert!(stdout.contains(&format!(
                        "Pointer: {}",
                        if p.is_empty() { "\"\"" } else { p }
                    )));
                }
            }
        }
    }
}

#[test]
fn confirmation_failure_explains_decline_or_missing_terminal() {
    let confirmation = Confirmation::Ordinary {
        prompt: "Continue?".into(),
        yes: false,
    };
    assert_eq!(confirmation.check(Some("no"), true), Ok(false));
    assert_eq!(
        confirmation.check(None, false),
        Err(CONFIRMATION_REQUIRED.into())
    );
    for (action, label, prompt) in [
        (
            ExactAction::DeleteScope,
            "Scope name",
            "Type sample to delete this Scope and its memories (conversations saved in persona memory are kept)",
        ),
        (
            ExactAction::PurgeData,
            "Scope name",
            "Type sample to purge this Scope's data (conversations saved in persona memory are kept)",
        ),
        (
            ExactAction::RestoreBackup,
            "Backup ID",
            "Type sample to restore this backup (this may bring back forgotten memories)",
        ),
    ] {
        let mut exact = Confirmation::Exact {
            action,
            expected: Some("sample".into()),
            provided: None,
        };
        assert_eq!(exact.prompt(), prompt);
        assert_eq!(exact.check(Some("wrong"), true), Ok(false));
        assert_eq!(
            exact.check(None, false),
            Err(format!(
                "Confirmation required. Run it in a terminal or pass --confirm <{label}>."
            ))
        );
        let Confirmation::Exact { provided, .. } = &mut exact else {
            unreachable!()
        };
        *provided = Some("wrong".into());
        for interactive in [true, false] {
            assert_eq!(
                exact.check(None, interactive),
                Err(format!("The --confirm value does not match the {label}."))
            );
        }
    }
    assert_eq!(
        safe_rpc_message("CONFLICT", "CONFIRMATION_REQUIRED", &Value::Null),
        "The command could not be completed."
    );
    assert_eq!(
        safe_rpc_message("FAILED_PRECONDITION", "OTHER", &Value::Null),
        "The command prerequisites are not satisfied."
    );
}

#[test]
fn provider_test_failure_preserves_admin_cli_guidance() {
    let reply = json!({"result":{"ok":true,"requestId":Uuid::now_v7(),"value":{"providerId":"synthetic","status":"failed","diagnostic":{"code":"TIMEOUT","providerKind":"http_embedding"}}}});
    let (value, issues, status) = interpret_reply("admin.provider.test", &reply).unwrap();
    assert_eq!(status, 1);
    assert_eq!(
        value["diagnostic"]["remediation"],
        "Check service availability and model readiness, then review --timeout-seconds."
    );
    assert_eq!(
        issues[0]["message"],
        "The provider diagnostic timed out. Check service availability and model readiness, then review --timeout-seconds."
    );
}

fn args(home: &Path, parts: &[&str]) -> Vec<OsString> {
    [
        OsString::from("memnive"),
        "--home".into(),
        home.as_os_str().to_owned(),
    ]
    .into_iter()
    .chain(parts.iter().map(OsString::from))
    .collect()
}

async fn prepare(cli: Cli) -> Result<Invocation, String> {
    let home = cli.home.unwrap();
    match cli.command {
        Command::Admin(action) => invocation::admin(&home, action),
        Command::Provider(action) => invocation::provider(&home, action)
            .await
            .continue_value()
            .ok_or("provider command exited")?,
        Command::History(action) => invocation::history(&home, action)
            .await
            .continue_value()
            .ok_or("command exited before preparing a Worker request")?,
        Command::Config(args) => invocation::config(&home, args.action),
        Command::Connect(action) => invocation::connect(&home, action)
            .continue_value()
            .ok_or("integration lookup failed")?,
        Command::Status(args) => invocation::status(&home, args),
        Command::Worker(action) => invocation::worker(&home, action),
        _ => unreachable!("expected a command backed by an Invocation"),
    }
    .map_err(|error| error.message.into())
}

async fn parse(args: &[OsString]) -> Result<Invocation, String> {
    prepare(Cli::try_parse_from(args).map_err(|error| error.to_string())?).await
}

#[tokio::test]
async fn rebuild_requires_one_target_and_explicit_confirmation() {
    let home = tempfile::tempdir().unwrap();
    let base = ["admin", "knowledge", "rebuild", "--scope", "project"];
    for flags in [&[][..], &["--all", "--session", "first"]] {
        let command = [&base[..], flags].concat();
        assert!(Cli::try_parse_from(args(home.path(), &command)).is_err());
    }
    let command = [
        &base[..],
        &["--session", "first", "--session", "second", "--json"],
    ]
    .concat();
    let inv = parse(&args(home.path(), &command)).await.unwrap();
    assert_eq!(inv.input["sessions"], json!({"ids":["first","second"]}));
    assert!(needs_confirmation(&inv));
    assert!(confirm_invocation(&inv).is_err());
}

#[tokio::test]
async fn usage_takes_one_scope_or_persona_and_preserves_the_period() {
    let home = tempfile::tempdir().unwrap();
    let command = |flags: &[&str]| args(home.path(), &[&["admin", "usage"][..], flags].concat());
    for flags in [&[][..], &["--scope", "work", "--persona", "mira"]] {
        assert!(Cli::try_parse_from(command(flags)).is_err());
    }
    let from = "2026-01-01T00:00:00Z";
    let input = json!({"personaId":"mira","period":{"from":from}});
    let raw = input.to_string();
    for flags in [
        &["--persona", "mira", "--from", from, "--json"][..],
        &["--input", &raw],
    ] {
        let inv = parse(&command(flags)).await.unwrap();
        assert_eq!(inv.method, "admin.persona.usage.show");
        assert_eq!(inv.command, "admin usage");
        assert_eq!(inv.json, flags.contains(&"--json"));
        assert_eq!(inv.input, input);
        assert!(inv.unresolved_scope.is_none());
        assert!(contract::operation_input(&inv.method, &inv.input));
    }
    let scope = parse(&command(&["--scope", "work"])).await.unwrap();
    assert_eq!(scope.method, "admin.usage.show");
    assert_eq!(scope.unresolved_scope, Some("scopeId"));
}

#[test]
fn usage_intervals_has_no_cli_command() {
    let error = Cli::try_parse_from(["memnive", "admin", "usage", "intervals"])
        .err()
        .expect("Dashboard-only usage operation must be rejected by the CLI");
    assert_eq!(error.kind(), clap::error::ErrorKind::UnknownArgument);
}

fn leaves<'a>(
    command: &'a clap::Command,
    prefix: &mut Vec<&'a str>,
    paths: &mut Vec<(Vec<&'a str>, &'a clap::Command)>,
) {
    prefix.push(command.get_name());
    if !command.has_subcommands() {
        paths.push((prefix.clone(), command));
    }
    for child in command.get_subcommands() {
        leaves(child, prefix, paths);
    }
    prefix.pop();
}

#[tokio::test]
async fn administrative_clap_commands_accept_current_worker_inputs() {
    let command = Cli::command();
    let mut paths = Vec::new();
    for name in ["admin", "history", "provider"] {
        leaves(
            command.find_subcommand(name).unwrap(),
            &mut Vec::new(),
            &mut paths,
        );
    }
    let paths = paths
        .into_iter()
        .map(|(path, _)| path)
        .chain([vec!["worker", "clear-cache"]]);
    let inputs: Value = serde_json::from_str(include_str!("worker/operation_inputs.json")).unwrap();
    let home = tempfile::tempdir().unwrap();
    for mut path in paths {
        let operation = match path.as_slice() {
            ["admin", "work", "status"] => "system.work".into(),
            ["admin", "usage"] => "admin.usage.show".into(),
            ["admin", "scope", "ls"] => "admin.scope.list".into(),
            ["admin", "backup", "ls"] => "admin.backup.list".into(),
            ["provider", "ls"] => "admin.provider.list".into(),
            ["provider", "add" | "update"] => continue,
            ["admin", "knowledge", "rebuild" | "rejudge"] => {
                let mut flags = path.clone();
                flags.extend([
                    "--scope",
                    "01900000-0000-4000-8000-000000000001",
                    "--dry-run",
                ]);
                if path[2] == "rebuild" {
                    flags.push("--all");
                }
                let inv = parse(&args(home.path(), &flags)).await.unwrap();
                assert_eq!(inv.input, inputs[path.join(".")]);
                assert!(inv.dry_run);
                continue;
            }
            [group @ ("history" | "provider"), action] => format!("admin.{group}.{action}"),
            ["worker", "clear-cache"] => "admin.search.cache.clear".into(),
            _ => path.join("."),
        };
        let mut input = inputs
            .get(&operation)
            .unwrap_or_else(|| panic!("missing fixture for {operation}"))
            .clone();
        if matches!(
            operation.as_str(),
            "admin.history.scan" | "admin.history.import"
        ) {
            input["roots"] = json!({"codex":"/codex","claude-code":"/claude","agy":"/agy"});
        }
        let input_arg = input.to_string();
        let command_path = path.join(" ");
        path.extend(["--input", &input_arg, "--json"]);
        let invocation = parse(&args(home.path(), &path))
            .await
            .unwrap_or_else(|error| panic!("{operation}: {error}"));
        assert_eq!(invocation.command, command_path);
        assert_eq!(invocation.method, operation);
        assert_eq!(invocation.input, input, "{operation}");
        assert!(
            contract::operation_input(&operation, &invocation.input),
            "{operation}"
        );
    }
}

#[test]
fn administrative_input_commands_show_contract_fields_in_long_help() {
    let command = Cli::command();
    let mut paths = Vec::new();
    for name in ["admin", "provider", "history", "worker"] {
        leaves(
            command.find_subcommand(name).unwrap(),
            &mut Vec::new(),
            &mut paths,
        );
    }

    for (path, command) in paths {
        let accepts_input = command
            .get_arguments()
            .any(|arg| arg.get_long() == Some("input"));
        let help = command.clone().render_long_help().to_string();
        if path == ["admin", "scope", "create"] {
            for field in [
                "name",
                "logOf",
                "aliases",
                "paths",
                "allowGeneration",
                "allowEmbedding",
                "allowCapture",
            ] {
                assert!(help.contains(field), "missing {field} in {help}");
            }
            assert!(help.contains("Only logOf accepts allowCapture"));
        }
        assert_eq!(
            help.contains("Fields for --input JSON:"),
            accepts_input,
            "{}",
            path.join(" ")
        );
    }
}

#[tokio::test]
async fn registered_cli_arguments_match_current_worker_contracts() {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../test/fixtures/rust-migration/cli-admin.json"
    ))
    .unwrap();
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join(".memnive");
    memnive::host_setup::bootstrap(home.path()).unwrap();
    let catalog = tempfile::NamedTempFile::new_in(&root).unwrap();
    let record = json!({
        "integrationId":"01900000-0000-7000-8000-000000000001", "adapterId":"codex",
        "adapterApiVersion":1,"adapterVersion":"1.3.0","host":"codex","hostVersion":"1",
        "target":"user","components":["mcp"],"createdAt":"2026-11-12T00:00:00Z",
        "managed":{"mcp":{"locator":"user:.codex/config.toml","path":home.path().join(".codex/config.toml"),
            "fileExisted":false,"managedContentSha256":"0".repeat(64)}}
    });
    serde_json::to_writer(
        catalog.as_file(),
        &json!({"schemaVersion":1,"records":[record]}),
    )
    .unwrap();
    catalog.persist(root.join("integrations.v1.json")).unwrap();
    #[cfg(windows)]
    crate::test_private::protect(&root.join("integrations.v1.json"));
    for case in fixture["cases"].as_array().unwrap() {
        let parts: Vec<_> = case["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|arg| arg.as_str().unwrap())
            .collect();
        let cli = Cli::try_parse_from(args(home.path(), &parts))
            .unwrap_or_else(|error| panic!("{parts:?}: {error}"));
        let cli = match cli {
            Cli {
                command: Command::Provider(crate::cli_args::Provider::Add(args)),
                ..
            } => {
                let kind = if args.kind.generation {
                    "generation"
                } else {
                    "http_embedding"
                };
                let input =
                    crate::cli_provider::registration_input(args.registration, kind).unwrap();
                assert_eq!(case["operation"], "admin.provider.add");
                assert_eq!(input, case["input"], "{parts:?}");
                assert_eq!(args.change.confirm.yes, case["confirmed"], "{parts:?}");
                continue;
            }
            cli => cli,
        };
        let mut parsed = prepare(cli)
            .await
            .unwrap_or_else(|error| panic!("{parts:?}: {error}"));
        assert_eq!(parsed.method, case["operation"], "{parts:?}");
        let mut expected = case["input"].clone();
        if parsed.method == "admin.history.import" {
            let base = |name: &str, default: &str| {
                home.path().join(
                    std::env::var_os(name)
                        .filter(|value| !value.is_empty())
                        .unwrap_or_else(|| default.into()),
                )
            };
            expected["roots"] = json!({
                "codex": base("CODEX_HOME", ".codex").join("sessions"),
                "claude-code": base("CLAUDE_CONFIG_DIR", ".claude").join("projects"),
                "agy": home.path().join(".gemini").join("antigravity-cli"),
            });
        }
        if case["confirmed"] == true {
            complete_exact_confirmation(&parsed.confirmation, &mut parsed.input);
        }
        assert_eq!(parsed.input, expected, "{parts:?}");
        assert!(
            contract::operation_input(&parsed.method, &parsed.input),
            "{parts:?}: {}",
            parsed.input
        );
        assert_eq!(
            parsed
                .confirmation
                .as_ref()
                .is_some_and(|confirmation| confirmation.accepts(None, false)),
            case["confirmed"] == true,
            "{parts:?}"
        );
    }
}

#[tokio::test]
async fn worker_restart_parses_stop_inputs_and_preserves_confirmation() {
    let home = tempfile::tempdir().unwrap();
    for (options, input, confirmed) in [
        (&[][..], json!({}), false),
        (
            &["--timeout", "2s", "--yes"][..],
            json!({"timeoutMilliseconds":2000}),
            true,
        ),
        (
            &["--timeout", "10m"][..],
            json!({"timeoutMilliseconds":600000}),
            false,
        ),
    ] {
        let mut parts = vec!["worker", "restart"];
        parts.extend(options);
        let parsed = parse(&args(home.path(), &parts)).await.unwrap();
        assert!(parsed.restart_worker);
        assert_eq!(parsed.method, "admin.worker.stop");
        assert_eq!(parsed.input, input);
        assert!(contract::operation_input(&parsed.method, &parsed.input));
        let confirmation = parsed.confirmation.unwrap();
        assert_eq!(confirmation.accepts(None, false), confirmed);
        assert!(confirmation.accepts(Some("yes"), true));
    }
    for option in ["--timeout=999ms", "--timeout=601s", "--force"] {
        assert!(
            parse(&args(home.path(), &["worker", "restart", option]))
                .await
                .is_err()
        );
    }
}

#[tokio::test]
async fn restart_interrupt_before_stop_cancels_the_operation() {
    let stop_started = Cell::new(false);
    let (prepared, preparing) = tokio::sync::oneshot::channel();
    let restart = async {
        prepared.send(()).unwrap();
        std::future::pending::<()>().await;
        stop_started.set(true);
        Ok::<_, ()>(())
    };
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        await_restart(async { preparing.await.unwrap() }, &stop_started, restart),
    )
    .await
    .unwrap();
    assert_eq!(result, None);
    assert!(!stop_started.get());
}

#[tokio::test]
async fn restart_interrupt_after_stop_defers_until_the_replacement_is_started() {
    for outcome in [Ok(()), Err("start timed out")] {
        let stop_started = Cell::new(false);
        let (notify_stop, wait_for_stop) = tokio::sync::oneshot::channel();
        let (notify_interrupt, wait_for_interrupt) = tokio::sync::oneshot::channel();
        let launched = Cell::new(false);
        let start_finished = Cell::new(false);
        let signal = async {
            wait_for_stop.await.unwrap();
            notify_interrupt.send(()).unwrap();
        };
        let restart = async {
            stop_started.set(true);
            notify_stop.send(()).unwrap();
            wait_for_interrupt.await.unwrap();
            launched.set(true);
            start_finished.set(true);
            outcome
        };

        let result = tokio::time::timeout(
            Duration::from_secs(5),
            await_restart(signal, &stop_started, restart),
        )
        .await
        .unwrap();
        assert!(
            launched.get() && start_finished.get(),
            "restart was dropped before start finished"
        );
        assert_eq!(result, outcome.err().map(Err));
    }
}

#[test]
fn restart_exit_timeout_returns_retryable_reply() {
    let failure = restart_exit_failure(io::ErrorKind::TimedOut.into());
    let RestartFailure::Reply((data, issues, status)) = failure else {
        panic!("expected a retryable reply for an exit timeout, got {failure:?}");
    };
    assert_eq!(status, 75);
    assert!(data.is_null());
    assert_eq!(
        issues,
        [json!({
            "severity":"error",
            "code":"DEADLINE_EXCEEDED",
            "category":"DEADLINE_EXCEEDED",
            "message":"The Worker accepted the stop request but has not exited yet. Run memnive worker restart again after it exits."
        })]
    );
}

#[test]
fn restart_rejects_a_worker_with_a_different_pid() {
    let status = json!({"state":"ready", "processId":456, "activeRequestCount":0});
    verify_launched_worker(456, &status).unwrap();
    let RestartFailure::Reply((data, issues, status)) =
        verify_launched_worker(123, &status).unwrap_err()
    else {
        panic!("expected a conflict when a different Worker wins ownership");
    };
    assert_eq!(status, 2);
    assert!(data.is_null());
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0]["code"], "CONFLICT");
    assert_eq!(issues[0]["category"], "CONFLICT");
    assert_eq!(
        issues[0]["message"],
        "Another process started the Worker first. Run memnive worker restart again."
    );
}

#[test]
fn restart_reports_both_unusable_and_missing_credentials() {
    let issues = restart_credential_issues(
        &["INVALID_KEY".into(), "NON_UTF8_KEY".into()],
        Ok(vec!["WORKER_MISSING_KEY".into()]),
    );
    assert_eq!(
        issues,
        [
            json!({
                "severity":"warning",
                "code":"CREDENTIAL_UNUSABLE",
                "category":"FAILED_PRECONDITION",
                "message":"The following environment variables are set but cannot be used as API keys: INVALID_KEY, NON_UTF8_KEY. Set each one to the key itself, with no spaces or control characters, then run memnive worker restart again."
            }),
            json!({
                "severity":"warning",
                "code":"CREDENTIAL_MISSING",
                "category":"FAILED_PRECONDITION",
                "message":"The Worker could not read the following environment variables: WORKER_MISSING_KEY. Another process may have started the Worker first. Run memnive worker restart again from this environment."
            }),
        ]
    );
}

#[test]
fn restart_credential_check_error_becomes_one_sanitized_warning() {
    let error = "synthetic provider catalog error at /fixture/private with value TEST_VALUE";
    let issues = restart_credential_issues(&[], Err(io::Error::other(error)));
    assert_eq!(issues.len(), 1);
    let issue = &issues[0];
    assert_eq!(issue["severity"], "warning");
    assert_eq!(issue["code"], "CREDENTIAL_CHECK_UNAVAILABLE");
    assert!(
        issue["message"]
            .as_str()
            .unwrap()
            .contains("memnive worker restart")
    );
    assert!(!issue.to_string().contains("/fixture/private"));
    assert!(!issue.to_string().contains("TEST_VALUE"));
}

#[test]
fn persona_recovery_error_reports_partial_discard_and_requests_another_preview() {
    for reason in [Some("CONFIRMATION_REQUIRED"), None] {
        let mut reply = json!({"jsonrpc":"2.0","id":"id","error":{"code":-32009,"message":"Conflict",
        "data":{"code":"CONFLICT","retryable":false,"values":{"discardedCount":16}}}});
        if let Some(reason) = reason {
            reply["error"]["data"]["reason"] = json!(reason);
        }
        let (_, issues, status) = checked_reply("admin.persona.recover", &reply).unwrap();
        assert_eq!(status, 2);
        let message = issues[0]["message"].as_str().unwrap();
        assert!(message.contains("16 turns were already discarded"));
        assert!(message.contains("memnive persona recover --dry-run"));
    }
}

#[test]
fn bundle_restore_preview_discloses_persona_and_scope_data_destinations() {
    let mut plan = json!({"status":"planned","backup":{"format":"local-bundle"},
        "notices":[{"code":"FORGOTTEN_MEMORIES_RETURN","values":{}}],
        "restoredLearning":[],"restoredEmbedding":[],
        "restoredScopeGeneration":["docs","work"],"restoredScopeEmbedding":["log"],
        "generationModel":null,"vectorProvider":null});
    let preview = human_output("admin backup restore preview", &plan);
    for phrase in [
        "all local personas",
        "Restoring Scope permissions for docs, work enables generation. Memories and related knowledge will be sent to the generation model you select later.",
        "Restoring Scope permissions for log enables embedding. Memories, related knowledge and search queries will be sent to the Vector provider you select later.",
        "No generation model is selected yet",
        "No Vector provider is selected yet",
    ] {
        assert!(preview.contains(phrase), "{preview}");
    }
    plan["restoredLearning"] = json!(["mira"]);
    plan["restoredEmbedding"] = json!(["yuki"]);
    plan["generationModel"] = json!("gpt-6-luna");
    plan["vectorProvider"] =
        json!({"providerId":"local","endpoint":"http://localhost:8080/v1","model":"embed"});
    let preview = human_output("admin backup restore", &plan);
    for phrase in [
        "Learning for mira will send conversations and thoughts",
        "Memories and related knowledge will be sent to the currently selected generation model gpt-6-luna",
        "Memories, related knowledge and search queries will be sent to the currently selected Vector provider local at http://localhost:8080/v1 (model embed)",
        "Embedding for yuki will send background texts and every message (including inspection queries)",
        "Vector provider local at http://localhost:8080/v1 (model embed)",
    ] {
        assert!(preview.contains(phrase), "{preview}");
    }
    plan["restoredScopeGeneration"] = json!([]);
    plan["restoredScopeEmbedding"] = json!([]);
    let preview = human_output("admin backup restore preview", &plan);
    assert!(!preview.contains("Restoring Scope permissions for"));
}

#[test]
fn persona_learning_and_bundle_recovery_explain_blocked_operations() {
    let status = json!({"state":"blocked","reason":"FORGETTING_INVALID"});
    let output = human_output("persona learning status", &status);
    assert!(output.contains("capture/persona/forgetting for invalid or unexpected files"));
    assert!(output.contains("hidden files such as .DS_Store"));
    let reply = json!({"jsonrpc":"2.0","id":"id","error":{
        "code":-32004, "message":"Storage failure",
        "data":{"code":"STORAGE_UNAVAILABLE","reason":"RESTORE_PENDING","retryable":false,
            "values":{"kind":"Io"}}
    }});
    let (_, issues, status) = checked_reply("admin.backup.restore", &reply).unwrap();
    assert_eq!(status, 2);
    let message = issues[0]["message"].as_str().unwrap();
    assert!(message.contains("bundle restore may already have completed"));
    assert!(message.contains("Restart the Worker and check whether the restore completed"));
    assert!(message.contains("Do not repeat the restore unless it was rolled back"));
}

#[test]
fn backup_restore_displays_database_cleanup_notice() {
    let result = json!({"status":"restored","notices":[
        {"code":"RESTORE_CLEANUP_PENDING","values":{}}
    ]});
    let output = human_output("admin backup restore", &result);
    assert!(output.contains("The database was restored. Cleanup is pending."));
    assert!(output.contains("Do not repeat the restore"));
}

#[test]
fn backup_restore_displays_raw_persona_archive_path() {
    let result = json!({"status":"restored","notices":[{
        "code":"DAMAGED_PERSONAS_PRESERVED","values":{"path":"/data/aside-123"}
    },{"code":"INCOMPLETE_PERSONAS_PRESERVED","values":{"path":"/data/incomplete/123"}},
    {"code":"BUNDLE_CLEANUP_PENDING","values":{}}]});
    let output = human_output("admin backup restore", &result);
    assert!(output.contains("incomplete persona archive was preserved at /data/incomplete/123"));
    assert!(output.contains("Cleanup is pending"));
    assert!(output.contains("Do not repeat the restore"));
    assert!(
        output
            .contains("The previous database and persona files were preserved at /data/aside-123.")
    );
}

#[test]
fn discard_execution_requires_reviewed_personas_and_revision() {
    let id = Uuid::now_v7();
    for ids in [json!(["mira"]), Value::Null] {
        let mut input = json!({"backupId": id, "confirmedBackupId": id});
        assert!(!contract::operation_input("admin.persona.discard", &input));
        bind_persona_discard(
            &mut input,
            &json!({"discardPersonas": ids, "configRevision": 9}),
        );
        assert_eq!(input["confirmedPersonaIds"], ids);
        assert_eq!(input["expectedConfigRevision"], 9);
        assert!(contract::operation_input("admin.persona.discard", &input));
        strip_restore_confirmation(&mut input);
        assert_eq!(input, json!({"backupId":id}));
    }
}

#[tokio::test]
async fn backup_bundle_cli_round_trip_with_embedded_worker() {
    let home = tempfile::tempdir().unwrap();
    memnive::host_setup::bootstrap(home.path()).unwrap();
    let worker = memnive::Worker::start_initialized(home.path(), None)
        .await
        .unwrap();
    let mut client = worker.connect().await.unwrap();
    let rpc = |method: &str, input: Value| {
        json!({"jsonrpc":"2.0","id":1,"requestId":Uuid::now_v7(),
        "method":method,"params":input})
    };
    let hello = client
        .request(rpc(
            "system.hello",
            json!({
                "protocolVersion":1,"connectionKind":"global-admin","client":{"kind":"cli"}
            }),
        ))
        .await
        .unwrap();
    assert_eq!(hello.value["result"]["connectionKind"], "global-admin");
    let mut run = async |options: &[&str], plan: Option<&Value>| {
        let mut inv = parse(&args(
            home.path(),
            &[&["admin", "backup"][..], options].concat(),
        ))
        .await
        .unwrap();
        if let Some(plan) = plan {
            bind_bundle_restore(&mut inv.input, plan);
        }
        assert!(confirm_invocation(&inv).unwrap());
        complete_exact_confirmation(&inv.confirmation, &mut inv.input);
        assert!(contract::operation_input(&inv.method, &inv.input));
        let response = client.request(rpc(&inv.method, inv.input)).await.unwrap();
        let (data, issues, status) = checked_reply(&inv.method, &response.value).unwrap();
        assert_eq!(status, 0, "{issues:?}");
        data
    };
    let backup = run(&["create", "--yes"], None).await;
    assert_eq!(backup["format"], "local-bundle");
    assert_eq!(backup["personaCount"], 0);
    let id = backup["backupId"].as_str().unwrap();
    assert_eq!(run(&["ls"], None).await["items"][0], backup);
    assert_eq!(run(&["show", id], None).await, backup);
    let plan = run(&["restore", id, "--dry-run"], None).await;
    assert_eq!(plan["status"], "planned");
    assert!(human_output("admin backup restore", &plan).contains("Memories forgotten"));
    let result = run(&["restore", id, "--confirm", id], Some(&plan)).await;
    assert_eq!(result["status"], "restored");
    assert!(result["preRestoreBackupId"].is_string());
    drop(client);
    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn backup_restore_discard_personas_is_local_and_requires_exact_confirmation() {
    let home = tempfile::tempdir().unwrap();
    let id = "01900000-0000-7000-8000-000000000001";
    let command = ["admin", "backup", "restore", id, "--discard-personas"];
    for extra in [vec![], vec!["--dry-run"], vec!["--confirm", id]] {
        let inv = parse(&args(home.path(), &[command.as_slice(), &extra].concat()))
            .await
            .unwrap();
        assert_eq!(inv.method, "admin.persona.discard");
        assert_eq!(inv.command, "admin backup restore");
        assert_eq!(needs_confirmation(&inv), extra.is_empty());
        assert!(preview_before_confirmation(&inv));
    }
    assert!(
        parse(&args(
            home.path(),
            &[
                "admin",
                "backup",
                "restore",
                "--discard-personas",
                "--abandon"
            ]
        ))
        .await
        .is_err()
    );
}

#[tokio::test]
async fn backup_restore_abandon_uses_ordinary_confirmation_and_preserves_conflicts() {
    let home = tempfile::tempdir().unwrap();
    for (options, expected_yes) in [
        (&["admin", "backup", "restore", "--abandon"][..], false),
        (
            &["admin", "backup", "restore", "--abandon", "--yes"][..],
            true,
        ),
    ] {
        let parsed = parse(&args(home.path(), options)).await.unwrap();
        assert_eq!(parsed.method, "admin.backup.restore");
        let Some(Confirmation::Ordinary { prompt, yes }) = parsed.confirmation else {
            panic!("expected an ordinary restore confirmation");
        };
        assert_eq!(prompt, "Abandon the interrupted restore?");
        assert_eq!(yes, expected_yes);
    }

    for options in [
        &["admin", "backup", "restore", "backup-1", "--abandon"][..],
        &["admin", "backup", "restore", "--abandon", "--dry-run"][..],
        &[
            "admin",
            "backup",
            "restore",
            "--abandon",
            "--confirm",
            "backup-1",
        ][..],
    ] {
        assert!(
            parse(&args(home.path(), options)).await.is_err(),
            "{options:?}"
        );
    }
}

#[tokio::test]
async fn selection_preserves_the_difference_between_unset_and_clearing_a_provider() {
    let home = tempfile::tempdir().unwrap();
    let preview = parse(&args(
        home.path(),
        &["provider", "select", "--vector", "none", "--dry-run"],
    ))
    .await
    .unwrap();
    assert!(preview.prepare_selection && preview.dry_run);
    assert_eq!(preview.input, json!({"vector":null}));
    assert!(preview.confirmation.is_none());
    assert!(
        parse(&args(home.path(), &["provider", "select", "--dry-run"]))
            .await
            .is_err()
    );
}

#[test]
fn scope_delete_preserves_an_explicit_preview_even_when_a_log_appears() {
    let mut input = json!({"scopeId":Uuid::new_v4(),"confirmedName":"work"});
    bind_scope_deletion(&mut input, &json!({"configRevision":1}));
    assert!(contract::operation_input("admin.scope.delete", &input));
    let original = input.clone();
    let log = Uuid::new_v4();
    let changed = json!({"configRevision":2,"logScope":{"scopeId":log}});
    bind_scope_deletion(&mut input, &changed);
    assert_eq!(input, original);
    let mut fresh = json!({});
    bind_scope_deletion(&mut fresh, &changed);
    assert_eq!(
        fresh,
        json!({"expectedConfigRevision":2,"expectedLogScopeId":log})
    );
    let reply = json!({"jsonrpc":"2.0","id":"id","error":{
        "code":-32003,"message":"conflict","data":{
            "code":"CONFLICT","reason":"CONFIRMATION_REQUIRED","retryable":false
        }
    }});
    let (_, issues, _) = interpret_reply("admin.scope.delete", &reply).unwrap();
    assert!(issues[0]["message"].as_str().unwrap().contains("--dry-run"));
}

#[tokio::test]
async fn destructive_scope_commands_bind_the_confirmed_name() {
    let home = tempfile::tempdir().unwrap();
    let id = Uuid::new_v4();
    for (group, action) in [("data", "purge"), ("knowledge", "delete")] {
        let mut inv = parse(&args(
            home.path(),
            &[
                "admin",
                group,
                action,
                "--scope",
                "project",
                "--confirm",
                "project",
            ],
        ))
        .await
        .unwrap();
        apply_scope(
            &mut inv,
            &[json!({"scopeId":id,"name":"project"})],
            "request",
        )
        .unwrap();
        assert!(confirm_invocation(&inv).unwrap());
        complete_exact_confirmation(&inv.confirmation, &mut inv.input);
        assert_eq!(inv.input["confirmedName"], "project");
        assert!(contract::operation_input(&inv.method, &inv.input));
    }
    let input = json!({"scopeId":id,"confirmedScopeId":id});
    let mut inv = parse(&args(
        home.path(),
        &["admin", "data", "purge", "--input", &input.to_string()],
    ))
    .await
    .unwrap();
    assert!(confirm_invocation(&inv).unwrap());
    complete_exact_confirmation(&inv.confirmation, &mut inv.input);
    assert_eq!(inv.input, input);
}

#[tokio::test]
async fn scope_delete_checks_a_preview_name_even_in_scripts() {
    let home = tempfile::tempdir().unwrap();
    let id = "01900000-0000-4000-8000-000000000001";
    let preview = parse(&args(
        home.path(),
        &["admin", "scope", "delete", id, "--dry-run"],
    ))
    .await
    .unwrap();
    assert_eq!(preview.method, "admin.scope.delete.preview");
    assert_eq!(preview.input, json!({"scopeId":id}));
    let mut deletion = parse(&args(
        home.path(),
        &["admin", "scope", "delete", id, "--confirm", "project"],
    ))
    .await
    .unwrap();
    let confirmation = deletion.confirmation.as_mut().unwrap();
    let Confirmation::Exact { expected, .. } = confirmation else {
        panic!("expected an exact confirmation");
    };
    assert!(expected.is_none());
    *expected = Some("other project".into());
    assert!(!confirmation.accepts(None, false));
}

#[tokio::test]
async fn unconfirmed_writes_do_not_create_home() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("not-created");
    assert_eq!(
        run(Ok(parse(&args(
            &home,
            &["admin", "scope", "create", "--name", "test", "--json"]
        ))
        .await
        .unwrap()))
        .await,
        2
    );
    assert!(!home.exists());
}

#[tokio::test]
async fn offline_status_matches_the_worker_contract() {
    let home = tempfile::tempdir().unwrap();
    memnive::host_setup::bootstrap(home.path()).unwrap();
    let invocation = parse(&args(home.path(), &["status"])).await.unwrap();
    let value = stopped_system(&invocation).await.unwrap();
    assert!(
        contract::operation_output(&invocation.method, &value),
        "{value}"
    );
}

#[tokio::test]
async fn offline_status_reports_pending_capture_counts() {
    let home = tempfile::tempdir().unwrap();
    memnive::host_setup::bootstrap(home.path()).unwrap();
    let invocation = parse(&args(home.path(), &["status"])).await.unwrap();
    let pending = home.path().join(".memnive/capture/pending");
    std::fs::create_dir_all(&pending).unwrap();
    std::fs::write(
        pending.join(format!(
            "{}-{:020}-01900000-0000-7000-8000-000000000001.json",
            "a".repeat(64),
            1
        )),
        b"123",
    )
    .unwrap();
    std::fs::write(
        pending.join(format!(
            "{}-{:020}-01900000-0000-7000-8000-000000000002.json",
            "b".repeat(64),
            2
        )),
        b"4567",
    )
    .unwrap();

    let value = stopped_system(&invocation).await.unwrap();
    assert_eq!(value["workerState"], "stopped");
    assert_eq!(
        value["ingestion"],
        json!({"pendingCount":2,"pendingBytes":7})
    );

    #[cfg(unix)]
    {
        std::fs::remove_dir_all(&pending).unwrap();
        std::fs::write(&pending, b"not a directory").unwrap();
        assert_eq!(
            stopped_system(&invocation).await.unwrap_err().kind(),
            io::ErrorKind::NotADirectory,
        );
    }
}

#[test]
fn diagnose_suggests_failed_check_remediations_once_in_order() {
    let data = json!({"checks":[
        {"state":"ok","remediationCommand":"memnive status"},
        {"state":"error","remediationCommand":"memnive status --diagnose"},
        {"state":"error","remediationCommand":"memnive install"},
        {"state":"error","remediationCommand":"memnive worker start"},
        {"state":"error","remediationCommand":"memnive install"}
    ]});
    let (_, stderr) = render(
        "status --diagnose",
        "request",
        &data,
        &[],
        false,
        "error",
        "now",
    );
    assert_eq!(
        stderr,
        "\nTry next:\n  memnive install\n  memnive worker start\n  memnive status --help\n"
    );
}

#[test]
fn history_scan_json_prints_the_worker_response() {
    let data = json!({"version":3,"configRevision":7,"rows":[],"sources":[],"scopes":[]});
    let (out, err) = render("history scan", "request", &data, &[], true, "ok", "now");
    assert!(err.is_empty());
    assert_eq!(serde_json::from_str::<Value>(&out).unwrap(), data);
}

#[tokio::test]
async fn history_scan_filters_sources_and_absolutizes_directory() {
    let home = tempfile::tempdir().unwrap();
    let codex_root = home.path().join("sessions");
    let scan = parse(&args(
        home.path(),
        &[
            "history",
            "scan",
            "--sources",
            "codex",
            "--directory",
            "project",
            "--codex-root",
            codex_root.to_str().unwrap(),
        ],
    ))
    .await
    .unwrap();
    assert_eq!(
        scan.input,
        json!({"version":3,"sources":["codex"],"directory":std::env::current_dir().unwrap().join("project"),"roots":{"codex":codex_root}})
    );
    for action in ["scan", "import"] {
        assert!(
            Cli::try_parse_from(args(
                home.path(),
                &["history", action, "--sources", "codex,other"]
            ))
            .is_err()
        );
    }
}

#[tokio::test]
async fn standalone_history_scan_completes_roots_for_named_arguments_and_full_input() {
    let home = tempfile::tempdir().unwrap();
    let base = std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| ".claude".into());
    let codex = home.path().join("explicit-sessions");
    let roots = json!({"codex":codex, "claude-code":home.path().join(base).join("projects"),
        "agy":home.path().join(".gemini").join("antigravity-cli")});
    let raw = json!({"version":3,"roots":{"codex":codex}}).to_string();
    for flags in [["--codex-root", codex.to_str().unwrap()], ["--input", &raw]] {
        let scan = parse(&args(home.path(), &["history", "scan", flags[0], flags[1]]))
            .await
            .unwrap();
        assert_eq!(scan.input, json!({"version":3, "roots":roots}));
    }
}

#[test]
fn history_import_config_conflict_requests_another_scan() {
    let reply = json!({"jsonrpc":"2.0","id":"id","error":{"code":-32009,"message":"Conflict","data":{"code":"CONFLICT","retryable":false}}});
    let (_, issues, status) = interpret_reply("admin.history.import", &reply).unwrap();
    assert_ne!(status, 0);
    assert_eq!(
        issues[0]["message"],
        "Data or configuration changed. Run history scan again and review the mappings."
    );
}

#[test]
fn history_import_reports_committed_counts_in_human_and_json_errors() {
    let counts = json!({"confirmedRows":4,"confirmedSaved":3});
    for code in ["CONFLICT", "CANCELLED"] {
        let reply = json!({"jsonrpc":"2.0","id":"id","error":{"code":-32009,"message":"Interrupted","data":{"code":code,"retryable":false,"values":counts}}});
        let (data, issues, status) = interpret_reply("admin.history.import", &reply).unwrap();
        assert_ne!(status, 0);
        let output = |json| {
            render(
                "history import",
                "request",
                &data,
                &issues,
                json,
                "error",
                "now",
            )
            .0
        };
        assert!(output(false).contains("Confirmed 4 rows processed, 3 saved."));
        assert_eq!(
            serde_json::from_str::<Value>(&output(true)).unwrap()["data"],
            counts
        );
    }
}

fn human_output(command: &str, data: &Value) -> String {
    render(command, "request", data, &[], false, "ok", "now").0
}

#[test]
fn persona_recovery_preview_shows_damaged_personas() {
    let plan =
        json!({"dryRun":true,"damagedPersonas":[{"personaId":"mira","reason":"Missing database"}]});
    for output in [
        human_output("persona recover", &plan),
        format_data(&plan, ""),
    ] {
        assert!(output.contains("Damaged Personas:"));
        assert!(output.contains("Persona Id: mira"));
        assert!(output.contains("Reason: Missing database"));
    }
}

#[test]
fn table_aligns_display_width_after_escaping_and_shows_the_cursor() {
    let rows =
        [["日本語", "a\nb"], ["x\t", ""], ["e\u{301}", "end"]].map(|row| row.map(str::to_owned));
    assert_eq!(
        display::table(["name", "value"], rows, Some("Empty."), Some("page_2")),
        "NAME     VALUE\n日本語   a\\nb\nx\\u0009\ne\u{301}        end\nMore results: run the same command with --cursor page_2"
    );
    assert_eq!(display::table(["NAME"], [], Some("Empty."), None), "Empty.");
}

#[test]
fn empty_lists_show_the_command_specific_message() {
    for (command, message) in [
        ("admin scope ls", "No Scopes."),
        ("admin work status", "No work items."),
        (
            "connect ls",
            "No Agent integrations. Run memnive install --agent <agent>.",
        ),
        ("provider ls", "No providers. Run memnive provider add."),
        ("admin backup ls", "No backups."),
    ] {
        assert_eq!(
            human_output(command, &json!({"items":[]})),
            format!("Memnive {command}: ok\n{message}\n")
        );
    }
    // install --refresh reports a bare list of integrations.
    assert_eq!(
        human_output("install", &json!([])),
        "Memnive install: ok\nNo Agent integrations.\n"
    );
}

#[tokio::test]
async fn work_retry_rejects_input_with_any_named_selector() {
    let home = tempfile::tempdir().unwrap();
    let base = [
        "admin",
        "work",
        "retry",
        "--input",
        r#"{"kind":"vector","confirmAllScopes":true}"#,
    ];
    assert!(parse(&args(home.path(), &base)).await.is_ok());
    for selector in [
        &["--kind", "vector"][..],
        &["--scope", "team"],
        &["--stage", "plan"],
        &["--target-id", &"a".repeat(64)],
        &["--selected"],
    ] {
        let command = args(home.path(), &[&base[..], selector].concat());
        assert!(parse(&command).await.is_err(), "{selector:?}");
    }
}

#[tokio::test]
async fn vector_retry_requires_an_explicit_target_choice() {
    let home = tempfile::tempdir().unwrap();
    let base = ["admin", "work", "retry", "--kind", "vector"];
    let command = |flags: &[&str]| args(home.path(), &[&base[..], flags].concat());
    for flags in [
        &[][..],
        &["--selected", "--target-id", &"a".repeat(64)],
        &["--selected", "--scope", "team"],
        &["--selected", "--stage", "plan"],
        &["--selected", "--input", "{}"],
    ] {
        assert!(parse(&command(flags)).await.is_err(), "{flags:?}");
    }
    let inv = parse(&command(&["--selected", "--json"])).await.unwrap();
    assert_eq!(inv.input, json!({"kind":"vector","confirmAllScopes":true}));
    assert!(needs_confirmation(&inv));
    assert!(confirm_invocation(&inv).is_err());
}

#[test]
fn work_status_lists_distinct_targets_and_displays_disabled_work_as_off() {
    let items = ["a", "b", "a"].map(|id| {
        json!({
            "scopeId":"team","kind":"vector","subject":"memory","targetId":id.repeat(64),
            "pending":{"count":0},"blocked":{"code":"SCOPE_PERMISSION_REQUIRED"}
        })
    });
    let output = human_output("admin work status", &json!({"items":items}));
    assert_eq!(
        output.lines().filter(|line| line.ends_with(" off")).count(),
        3
    );
    assert!(!output.contains("SCOPE_PERMISSION_REQUIRED"));
    for id in ["a", "b"] {
        assert_eq!(
            output
                .matches(&format!("Vector target ID: {}", id.repeat(64)))
                .count(),
            1
        );
    }
}

#[test]
fn work_status_shows_one_row_per_item() {
    let data = json!({"items":[
        {"scopeId":"id1","scopeName":"team","kind":"llm","stage":"plan","pending":{"count":100,"more":true},"running":true,"blocked":{"code":"PAUSED","values":{"hidden":true}}},
        {"scopeId":"id2","kind":"vector","subject":"memory","pending":{"count":1,"more":false},"running":true},
        {"scopeId":"id3","kind":"llm","stage":"entity","pending":{"count":0,"more":false},"running":false}
    ]});
    assert_eq!(
        human_output("admin work status", &data),
        concat!(
            "Memnive admin work status: ok\n",
            "SCOPE  KIND    STAGE   PENDING  STATE\n",
            "team   llm     plan    100+     blocked (PAUSED)\n",
            "id2    vector  memory  1        running\n",
            "id3    llm     entity  0        idle\n"
        )
    );
}

#[test]
fn history_scan_shows_source_issues_and_session_counts() {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../test/fixtures/rust-migration/cli-history.json"
    ))
    .unwrap();
    let mut data = fixture["cases"][0]["scan"].clone();
    data["sources"]
        .as_array_mut()
        .unwrap()
        .push(json!({"source":"claude-code","found":false,"issues":{}}));
    let output = human_output("history scan", &data);
    assert_eq!(
        output,
        concat!(
            "Memnive history scan: ok\n",
            "SOURCE       FOUND  ISSUES\n",
            "Codex        yes    RECORD_INVALID: 1\n",
            "Claude Code  no     -\n\n",
            "DIRECTORY             SESSIONS                                       REASON\n",
            "/synthetic/project-1  Codex 1 session · 2000-01-01 – 2000-01-01 UTC  init\n",
            "/synthetic/project-2  Codex 1 session · 2000-01-01 – 2000-01-01 UTC  init\n\n",
            "Run memnive history scan --json for group keys and suggested Scope IDs.\n"
        )
    );
}

#[test]
fn history_scan_without_rows_still_shows_why_sources_were_empty() {
    let data = json!({"sources":[{"source":"codex","found":false,"issues":{"SOURCE_MISSING":1}}],"rows":[]});
    assert_eq!(
        human_output("history scan", &data),
        concat!(
            "Memnive history scan: ok\n",
            "SOURCE  FOUND  ISSUES\n",
            "Codex   no     SOURCE_MISSING: 1\n\n",
            "No importable history found.\n"
        )
    );
}

#[test]
fn scope_list_shows_permissions_and_pagination() {
    let data = json!({"items":[{"name":"研究","logOf":"main-id","logOfName":"main",
        "allowGeneration":true,"allowEmbedding":false,"scopeId":"scope-1",
        "aliases":[{"kind":"displayName","value":"alias"}]}],"nextCursor":"more"});
    assert_eq!(
        human_output("admin scope ls", &data),
        concat!(
            "Memnive admin scope ls: ok\n",
            "NAME  LOG OF  CAPTURE  GENERATION  EMBEDDING  ID\n",
            "研究  main    no       yes         no         scope-1\n",
            "More results: run the same command with --cursor more\n"
        )
    );
}

#[test]
fn connect_list_joins_components_in_order() {
    let data = json!({"items":[{"adapterId":"codex","state":"ready","components":["hook","mcp"]}]});
    assert_eq!(
        human_output("connect ls", &data),
        "Memnive connect ls: ok\nAGENT  STATE  COMPONENTS\ncodex  ready  hook, mcp\n"
    );
}

#[test]
fn provider_list_shows_model_selection_and_observed_health() {
    let mut data = json!({"selection":{"generation":"gen","vector":"vec"},"items":[
        {"providerId":"gen","kind":"generation","model":"gpt-6-luna","state":"ready","observation":{"state":"ok"}},
        {"providerId":"vec","kind":"http_embedding","modelId":"埋込","endpoint":"https://example.org/v1"},
        {"providerId":"new","kind":"generation","model":"gpt-6-luna"}
    ]});
    crate::cli_provider::attach_states(
        &mut data,
        &json!({"providers":[{"providerId":"gen","credentialState":"saved"},{"providerId":"new","credentialState":"missing"}]}),
    );
    assert_eq!(
        human_output("provider ls", &data),
        concat!(
            "Memnive provider ls: ok\n",
            "ID   KIND            MODEL       SELECTED    KEY      HEALTH  ENDPOINT\n",
            "gen  Generation      gpt-6-luna  generation  saved    ok\n",
            "vec  HTTP Embedding  埋込        vector      none             https://example.org/v1\n",
            "new  Generation      gpt-6-luna              missing\n"
        )
    );
}

#[test]
fn database_backups_distinguish_scope_permission_replacement() {
    let plain = json!({"backupId":"plain","format":"database","includesScopePermissions":false});
    let saved = json!({"backupId":"saved","format":"database","includesScopePermissions":true});
    let list = human_output("admin backup ls", &json!({"items":[plain,saved]}));
    assert!(
        list.lines()
            .any(|line| line.contains("plain") && line.contains("Database only"))
    );
    assert!(
        list.lines()
            .any(|line| line.contains("saved") && line.contains("Database + Scope permissions"))
    );
    let mut plan = json!({"status":"planned","backup":plain,"scopePermissionReplacement":null,
        "notices":[{"code":"FORGOTTEN_MEMORIES_RETURN","values":{}}]});
    assert!(
        human_output("admin backup restore", &plan).contains("Restore replaces the database only.")
    );
    plan["backup"] = saved;
    plan["scopePermissionReplacement"] = json!({"added":1,"changed":2,"removed":3});
    let preview = human_output("admin backup restore preview", &plan);
    assert!(preview.contains("overwrites all current Scope permissions"));
    assert!(preview.contains("1 added, 2 changed, 3 removed"));
}

#[test]
fn backup_list_uses_local_time_and_keeps_corrupt_backup_ids() {
    use chrono::{Local, TimeZone, Utc};
    let local = Local
        .with_ymd_and_hms(2026, 12, 7, 12, 34, 56)
        .single()
        .unwrap();
    let data = json!({"items":[{"backupId":"b1","createdAt":local.with_timezone(&Utc).to_rfc3339(),
        "kind":"manual","format":"local-bundle","personaCount":2,"applicationVersion":"0.1.0","bytes":1536},{"backupId":"b2","status":"corrupt"}]});
    assert_eq!(
        human_output("admin backup ls", &data),
        concat!(
            "Memnive admin backup ls: ok\n",
            "ID  CREATED           KIND    FORMAT        PERSONAS  VERSION  SIZE    STATE\n",
            "b1  2026-12-07 12:34  manual  local-bundle  2         0.1.0    1.5 KB  ok\n",
            "b2  -                 -       -             -         -        -       corrupt\n"
        )
    );
}

#[test]
fn config_lists_render_scalar_values() {
    let data = json!({"values":[{"key":"text","value":"a\rb"},{"key":"null","value":null},
        {"key":"num","value":2.0},{"key":"flag","value":false}]});
    for command in ["config", "config ls"] {
        assert_eq!(
            human_output(command, &data),
            format!(
                "Memnive {command}: ok\nKEY   VALUE\ntext  a\\rb\nnull  -\nnum   2\nflag  false\n"
            )
        );
    }
}

#[test]
fn status_aligns_selected_fields_and_shows_optional_rows() {
    let data = json!({"workerState":"ready","storage":{"state":"unavailable","reason":"CAPABILITY_UNAVAILABLE"},
        "capabilities":{"fts":"degraded","vector":"disabled"},"providerHealth":[
            {"capability":"generation","providerId":"one","observation":{"state":"ok"}},
            {"capability":"vector","providerId":"two","observation":{"state":"error"}}],
        "work":{"pending":true,"running":false,"blocked":true},"ingestion":{"pendingCount":3,"pendingBytes":1048576},
        "pendingScopeDeletions":2,"runtime":{"receipt":{"current":{"version":"2"},"previous":{"version":"1"}}},
        "claudeCode":{"state":"unavailable","message":"first\nsecond"},"reasons":["PROVIDER_UNAVAILABLE","WORKER_STOPPING"]});
    assert_eq!(
        human_output("status", &data),
        concat!(
            "Memnive status: ok\n",
            "Worker:          ready\n",
            "Storage:         unavailable (CAPABILITY_UNAVAILABLE)\n",
            "Search:          FTS degraded, Vector disabled\n",
            "Providers:       generation one (ok), vector two (error)\n",
            "Work:            pending, blocked\n",
            "Ingestion:       3 pending (1.0 MB)\n",
            "Scope deletions: 2\n",
            "Runtime:         2 (update --rollback returns to 1)\n",
            "Claude Code:     unavailable - first\\nsecond\n",
            "Reasons:         PROVIDER_UNAVAILABLE, WORKER_STOPPING\n"
        )
    );
}

#[test]
fn idle_status_omits_empty_rows_and_handles_runtime_states() {
    let mut data = json!({"workerState":"ready","storage":{"state":"available"},
        "capabilities":{"fts":"ready","vector":"disabled"},"providerHealth":[],
        "work":{"pending":false,"running":false,"blocked":false},
        "ingestion":{"pendingCount":0,"pendingBytes":0},"pendingScopeDeletions":0,"reasons":[]});
    for (runtime, expected) in [
        (
            json!({"receipt":null}),
            "not installed by the release installer",
        ),
        (json!({"receipt":{"current":{"version":"1"}}}), "1"),
        (
            json!({"receipt":null,"recoveryRequired":true}),
            "recovery required; run memnive update --recover",
        ),
        (
            json!({"state":"unavailable","reason":"read failed"}),
            "unavailable: read failed",
        ),
    ] {
        data["runtime"] = runtime;
        assert_eq!(
            human_output("status", &data),
            format!(
                "Memnive status: ok\nWorker:    ready\nStorage:   available\nSearch:    FTS ready, Vector disabled\nProviders: none selected\nWork:      idle\nIngestion: 0 pending (0 B)\nRuntime:   {expected}\n"
            )
        );
    }
    data["workerState"] = json!("stopped");
    data["reasons"] = json!(["WORKER_STOPPED"]);
    assert_eq!(
        human_output("status", &data),
        "Memnive status: ok\nWorker:    stopped (starts when needed)\nWork:      idle\nIngestion: 0 pending (0 B)\nRuntime:   unavailable: read failed\nRun memnive status --diagnose to check storage.\n"
    );
}

#[test]
fn diagnose_lists_checks_and_keeps_remediation_in_try_next() {
    let mut data = json!({"pathDisplay":"/db","sizeBytes":1073741824,"storage":{"state":"available"},
        "checks":[{"id":"database","state":"pass"},{"id":"vector","state":"error","reason":"PROVIDER_UNAVAILABLE",
        "message":"detail","remediationCommand":"memnive provider ls"},{"id":"capture","state":"warning","message":"a\nb"}],
        "claudeCode":{"state":"unavailable","message":"path missing"}});
    let (out, err) = render(
        "status --diagnose",
        "request",
        &data,
        &[],
        false,
        "error",
        "now",
    );
    assert_eq!(
        out,
        concat!(
            "Memnive status --diagnose: error\n",
            "Database: /db (1.0 GB)\nStorage: available\n",
            "CHECK     STATE    DETAIL\ndatabase  pass\nvector    error    PROVIDER_UNAVAILABLE\ncapture   warning  a\\nb\n",
            "Claude Code: unavailable - path missing\n"
        )
    );
    assert!(err.contains("Try next:\n  memnive provider ls\n"));
    data.as_object_mut().unwrap().remove("sizeBytes");
    data.as_object_mut().unwrap().remove("claudeCode");
    let out = human_output("status --diagnose", &data);
    assert!(out.contains("Database: /db\n"));
    assert!(!out.contains("Claude Code:"));
}

#[tokio::test]
async fn capture_permission_is_an_explicit_boolean_on_scope_update() {
    let home = tempfile::tempdir().unwrap();
    for on in [true, false] {
        let invocation = parse(&args(
            home.path(),
            &[
                "admin",
                "scope",
                "update",
                "journal",
                "--allow-capture",
                &on.to_string(),
            ],
        ))
        .await
        .unwrap();
        assert_eq!(
            invocation.input,
            json!({"scopeId":"journal","allowCapture":on})
        );
    }
    assert!(Cli::try_parse_from(["memnive", "init", "--read-only", "--capture", "off"]).is_err());
    assert!(Cli::try_parse_from(["memnive", "serve", "--capture", "on"]).is_err());
}

#[test]
fn claude_collection_failure_is_an_error_only_when_diagnosed_and_not_skipped() {
    let hosts = json!({
        "claude-code":{"state":"unavailable","message":"collection failed"},
        "codex":{"checks":[{"id":"codex.capture.dropped","state":"warning"}]}
    });
    for (directory, diagnose) in [
        (Some(Path::new(".")), true),
        (None, true),
        (Some(Path::new(".")), false),
    ] {
        let mut data = json!({"checks":[]});
        merge_host_diagnostics(
            Ok(hosts.as_object().unwrap().clone()),
            directory,
            diagnose,
            &mut data,
        );
        assert_eq!(data["hosts"], hosts);
        let checks = data["checks"].as_array().unwrap();
        assert_eq!(checks.contains(&json!({"id":"claude-code.integration","state":"error","message":"collection failed"})), diagnose && directory.is_some());
        assert_eq!(checks.contains(&hosts["codex"]["checks"][0]), diagnose);
    }
}

#[tokio::test]
async fn status_and_diagnose_show_each_host_once_and_keep_existing_checks() {
    use memnive::{
        capture::{RejectionReason, Store},
        hook::Host,
    };
    let home = tempfile::tempdir().unwrap();
    let store = Store::for_home(home.path()).unwrap();
    let now = chrono::Utc::now().timestamp_millis();
    let agents = [
        (Host::Codex, "Codex:"),
        (Host::ClaudeCode, "Claude Code:"),
        (Host::Gemini, "Gemini CLI:"),
        (Host::Agy, "Antigravity CLI:"),
    ];
    for (host, _) in agents {
        store
            .record_rejection(host.source(), RejectionReason::InvalidEvent, now)
            .unwrap();
        if host != Host::ClaudeCode {
            store
                .record_rejection(host.source(), RejectionReason::MissingPromptId, now)
                .unwrap();
        }
    }
    for diagnose in [false, true] {
        let mut data = json!({"workerState":"stopped", "checks":[{"id":"storage","state":"ok"}]});
        add_host_diagnostics(
            home.path(),
            Some(home.path()),
            &Default::default(),
            diagnose,
            &mut data,
        )
        .await;
        assert_eq!(data["hosts"].as_object().unwrap().len(), 4);
        assert_eq!(data["claudeCode"], data["hosts"]["claude-code"]);
        assert_eq!(
            data["checks"].as_array().unwrap().len(),
            if diagnose { 5 } else { 1 }
        );
        assert_eq!(data["checks"][0]["id"], "storage");
        let output = human_output(
            if diagnose {
                "status --diagnose"
            } else {
                "status"
            },
            &data,
        );
        for (host, label) in agents {
            let checks = data["hosts"][host.source()]["checks"].as_array().unwrap();
            assert_eq!(checks.len(), 1);
            assert_eq!(
                checks[0]["id"],
                format!("{}.capture.dropped", host.source())
            );
            assert_eq!(checks[0]["rejectionReason"], "invalidEvent");
            assert_eq!(
                output
                    .lines()
                    .filter(|line| line.starts_with(label) && line.ends_with("warning"))
                    .count(),
                1,
                "{output}"
            );
            if diagnose {
                assert!(data["checks"].as_array().unwrap().contains(&checks[0]));
            }
        }
    }
}

#[test]
fn status_separates_permission_from_failures_and_suggests_the_scope_specific_fix() {
    let mut data = json!({"work":{"blocked":true},"reasons":["MODEL_UNAVAILABLE"]});
    let items = [
        json!({"scopeId":"one","kind":"llm","stage":"entity","blocked":{"code":"EMBEDDING_REQUIRED"}}),
        json!({"scopeId":"two","kind":"llm","stage":"entity","blocked":{"code":"EMBEDDING_REQUIRED"}}),
        json!({"scopeId":"one","kind":"vector","subject":"memory","pending":{"count":1},"blocked":{"code":"SCOPE_PERMISSION_REQUIRED"}}),
        json!({"scopeId":"two","kind":"llm","stage":"plan","pending":{"count":0},"blocked":{"code":"SCOPE_PERMISSION_REQUIRED"}}),
        json!({"scopeId":"one","kind":"llm","stage":"plan","blocked":{"code":"TIMEOUT","values":{"count":2}}}),
    ];
    add_work_details(
        &mut data,
        &items,
        &[json!({"scopeId":"one","name":"team's"})],
    );
    status_commands(&mut data, None);
    let work = &data["work"];
    assert_eq!(work["blocked"], true);
    assert_eq!(work["noPermission"].as_array().unwrap().len(), 1);
    let rows = &work["blockedItems"];
    assert_eq!(
        rows[0]["remediationCommand"],
        work["noPermission"][0]["remediationCommand"]
    );
    assert_eq!(
        rows[1]["remediationCommand"],
        "memnive provider select --vector=<provider-id>"
    );
    assert!(
        rows[2]["remediationCommand"]
            .as_str()
            .unwrap()
            .ends_with("--stage plan")
    );
    assert_eq!(
        data["remediations"][0]["remediationCommand"],
        "memnive provider ls"
    );
}

#[test]
fn status_commands_target_the_explicit_home_and_use_ids_for_control_characters() {
    let mut data = json!({"work":{"blocked":true},"reasons":["MODEL_UNAVAILABLE"]});
    let items = [
        json!({"scopeId":"one","kind":"llm","stage":"plan","pending":{"count":2},"blocked":{"code":"SCOPE_PERMISSION_REQUIRED"}}),
        json!({"scopeId":"one","kind":"llm","stage":"contents","blocked":{"code":"TIMEOUT","values":{"count":1}}}),
    ];
    add_work_details(&mut data, &items, &[json!({"scopeId":"one","name":"a\nb"})]);
    status_commands(&mut data, Some(Path::new("/home/other profile")));
    let text = human_output("status", &data);
    for (row, command) in [
        (
            &data["work"]["noPermission"][0],
            "admin scope update 'one' --allow-generation true",
        ),
        (
            &data["work"]["blockedItems"][0],
            "admin work retry --kind llm --scope 'one' --stage contents",
        ),
        (&data["remediations"][0], "provider ls"),
    ] {
        let command = format!("memnive --home '/home/other profile' {command}");
        assert_eq!(row["remediationCommand"], command);
        assert!(text.contains(&command), "{text}");
    }
}
