use super::*;
use crate::cli_args::{Cli, Command, History as CommandHistory};
use clap::Parser;
use std::collections::VecDeque;

const FIRST: &str = "01900000-0000-4000-8000-000000000001";
const SECOND: &str = "01900000-0000-4000-8000-000000000002";
const NEW: &str = "01900000-0000-4000-8000-000000000003";
const DIRECTORY: &str = "/synthetic/project-1";
#[test]
fn cli_history_roots_follow_selected_sources_environment_and_explicit_roots() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let codex = home.join("alternate-codex");
    let env = |name: &str| match name {
        "CODEX_HOME" => Some(codex.as_os_str().to_owned()),
        "CLAUDE_CONFIG_DIR" => Some("relative-claude".into()),
        _ => panic!("unexpected variable {name}"),
    };
    let both = with_cli_roots(home, json!({"version": 3}), env).unwrap();
    assert_eq!(
        both["roots"],
        json!({"codex":codex.join("sessions"),"claude-code":home.join("relative-claude").join("projects"),"agy":home.join(".gemini").join("antigravity-cli")})
    );
    let selected = json!({"version":3,"sources":["codex"],"roots":{"codex":"/explicit"}});
    assert_eq!(
        with_cli_roots(home, selected.clone(), env).unwrap(),
        selected
    );
    let defaults = with_cli_roots(home, json!({"version":3}), |name| {
        (name == "CLAUDE_CONFIG_DIR").then(OsString::new)
    })
    .unwrap();
    assert_eq!(
        defaults["roots"],
        json!({"codex":home.join(".codex").join("sessions"),"claude-code":home.join(".claude").join("projects"),"agy":home.join(".gemini").join("antigravity-cli")})
    );
}

fn fixture() -> Value {
    serde_json::from_str(include_str!(
        "../../../test/fixtures/rust-migration/cli-history.json"
    ))
    .unwrap()
}

struct FakeHistory {
    scans: VecDeque<Value>,
    scopes: Vec<Value>,
    calls: Vec<(&'static str, Value)>,
    import_result: Result<Value>,
}

impl FakeHistory {
    fn from_case(case: &Value) -> Self {
        Self {
            scans: VecDeque::from([case["scan"].clone()]),
            scopes: case["scopes"].as_array().unwrap().clone(),
            calls: vec![],
            import_result: Ok(
                json!({"version":3,"scopes":[{"scopeId":FIRST,"saved":4,"duplicates":1,"conflicts":0,"invalid":0}],"sources":[]}),
            ),
        }
    }

    fn example() -> Self {
        Self::from_case(&fixture()["cases"][0])
    }

    async fn select(&mut self, answers: &str) -> (ControlFlow<u8, Value>, String) {
        let request = json!({"version":3,"roots":{"codex":"/synthetic/history"}});
        let mut output = vec![];
        let result = select(
            Path::new("/synthetic"),
            self,
            request,
            &mut Prompts {
                input: &mut answers.as_bytes(),
                output: &mut output,
                styled: false,
            },
        )
        .await
        .unwrap();
        (result, String::from_utf8(output).unwrap())
    }

    fn methods(&self) -> Vec<&'static str> {
        self.calls.iter().map(|(method, _)| *method).collect()
    }
}

impl History for FakeHistory {
    async fn scan(&mut self, input: Value) -> Result<Scan> {
        self.calls.push(("scan", input));
        let value = self
            .scans
            .pop_front()
            .ok_or_else(|| Error::usage("Scan failed."))?;
        Ok(serde_json::from_value(value).unwrap())
    }
    async fn scopes(&mut self) -> Result<Vec<Value>> {
        self.calls.push(("scopes", Value::Null));
        Ok(self.scopes.clone())
    }
    async fn create(&mut self, directory: &str, name: &str) -> Result<Value> {
        self.calls
            .push(("create", json!({"directory":directory,"name":name})));
        self.scopes.push(json!({"scopeId":NEW,"name":name}));
        Ok(json!({"scopeId":NEW}))
    }
    async fn import(&mut self, input: Value) -> Result<Value> {
        self.calls.push(("import", input));
        std::mem::replace(
            &mut self.import_result,
            Err(Error::usage("Unexpected second import.")),
        )
    }
}

#[tokio::test]
async fn maps_scanned_groups_to_scope_ids_and_handles_cancellation() {
    for case in fixture()["cases"].as_array().unwrap() {
        let mut answers = String::new();
        for answer in case["answers"].as_array().unwrap() {
            answers.push_str(answer.as_str().unwrap());
            answers.push('\n');
        }
        let mut worker = FakeHistory::from_case(case);
        let (result, output) = worker.select(&answers).await;
        if case["result"].is_null() {
            let expected = if case["name"] == "no importable events" {
                0
            } else {
                130
            };
            assert_eq!(result, ControlFlow::Break(expected), "{}", case["name"]);
        }
        assert_eq!(json!(worker.methods()), case["calls"], "{}", case["name"]);
        assert_eq!(
            result.continue_value().map_or(Value::Null, |input| {
                assert!(output.contains("Selected import:"));
                assert_eq!(input["expectedConfigRevision"], 7);
                assert_eq!(input["roots"], worker.calls[0].1["roots"]);
                input["mappings"].clone()
            }),
            case["result"],
            "{}",
            case["name"]
        );
        assert_eq!(
            worker.calls[0].1,
            json!({"version":3,"roots":{"codex":"/synthetic/history"}})
        );
    }
}

fn multi_agent_scan(scan: &mut Value) {
    let first = &mut scan["rows"][0]["groups"][0];
    first["sessions"] = json!(5);
    let mut other = first.clone();
    other["source"] = json!("claude-code");
    other["key"] = json!("3".repeat(64));
    other["firstAt"] = json!("2000-01-01T01:00:00+02:00");
    other["lastAt"] = json!("2001-01-01T00:00:00Z");
    scan["rows"][0]["groups"]
        .as_array_mut()
        .unwrap()
        .push(other);
    scan["rows"][1]["suggestion"] = json!({"scopeId":null,"reason":"disabled"});
}

#[tokio::test]
async fn suggested_rows_show_session_counts_and_map_all_groups() {
    let mut worker = FakeHistory::example();
    multi_agent_scan(&mut worker.scans[0]);
    worker.scans[0]["scopes"][0]["embedding"] = json!(true);
    let (import, output) = worker.select("1\ny\n").await;
    let input = import.continue_value().unwrap();
    assert_eq!(
        input["mappings"],
        json!({("1".repeat(64)):FIRST, ("3".repeat(64)):FIRST, ("2".repeat(64)):null})
    );
    assert_eq!(input["expectedConfigRevision"], 7);
    let path = Path::new("~").join("project-1");
    let path = path.display();
    assert!(output.contains(&format!("{path} → common\n  Claude Code 5 sessions, Codex 5 sessions · 1999-12-31 – 2001-01-01 UTC (init)")), "{output}");
    assert!(output.contains("→ Skip\n  ") && output.contains(" (disabled)"));
    assert!(output.contains("common: 10 sessions"));
    assert!(
        output.contains("common sends imported memories to the selected provider for embedding.")
    );
    assert!(output.contains(FORGET_NOTICE));
    assert_eq!(
        FakeHistory::example().select("1\n\n").await.0,
        ControlFlow::Break(130)
    );
}

#[tokio::test]
async fn review_selects_agents_and_skips_a_row() {
    let mut worker = FakeHistory::example();
    multi_agent_scan(&mut worker.scans[0]);
    let scan = &mut worker.scans[0];
    scan["rows"][0]["suggestion"] = json!({"scopeId":null,"reason":"none"});
    let (import, output) = worker.select("all\n2\n1\n4\ny\n").await;
    assert!(!output.contains("Use suggested destinations?"));
    assert_eq!(
        import.continue_value().unwrap()["mappings"],
        json!({("1".repeat(64)):null, ("2".repeat(64)):null, ("3".repeat(64)):SECOND})
    );
}

#[tokio::test]
async fn scope_creation_reconciles_keys_counts_and_permissions_before_confirmation() {
    let mut worker = FakeHistory::example();
    worker.scans[0]["scopes"][0]["generation"] = json!(true);
    let mut refreshed = worker.scans[0].clone();
    let mut disappeared = worker.scans[0]["rows"][1]["groups"][0].clone();
    disappeared["key"] = json!("d".repeat(64));
    disappeared["source"] = json!("claude-code");
    worker.scans[0]["rows"][1]["groups"]
        .as_array_mut()
        .unwrap()
        .push(disappeared);
    refreshed["scopes"][0]["generation"] = json!(false);
    refreshed["scopes"]
        .as_array_mut()
        .unwrap()
        .push(json!({"scopeId":NEW,"generation":true,"embedding":true}));
    refreshed["configRevision"] = json!(19);
    let original = &mut refreshed["rows"][0]["groups"][0];
    original["sessions"] = json!(7);
    let mut fresh_group = original.clone();
    fresh_group["key"] = json!("f".repeat(64));
    refreshed["rows"][0]["groups"]
        .as_array_mut()
        .unwrap()
        .push(fresh_group);
    refreshed["rows"].as_array_mut().unwrap().reverse();
    worker.scans.push_back(refreshed);
    let (import, output) = worker.select("2\n2,1\n\n\n3\n\ny\n").await;
    assert_eq!(
        worker.methods(),
        ["scan", "scopes", "create", "scan", "scopes"]
    );
    assert_eq!(
        worker.calls[2].1,
        json!({"directory":DIRECTORY,"name":"project-1"})
    );
    assert_eq!(worker.calls[0].1, worker.calls[3].1);
    let input = import.continue_value().unwrap();
    assert_eq!(
        input["mappings"],
        json!({("1".repeat(64)):NEW, ("2".repeat(64)):FIRST, ("f".repeat(64)):null})
    );
    assert_eq!(input["expectedConfigRevision"], 19);
    assert!(output.contains("project-1: 7 sessions"));
    assert!(output.contains(
        "project-1 sends imported memories to the selected provider for generation and embedding."
    ));
    assert!(output.contains("common: 1 session"));
    assert!(!output.contains("common sends imported"));
}

#[tokio::test]
async fn warnings_only_cover_selected_scopes_that_send_memories() {
    let mut worker = FakeHistory::example();
    worker.scans[0]["rows"][1]["suggestion"]["scopeId"] = json!(SECOND);
    worker.scans[0]["scopes"][1]["generation"] = json!(true);
    let (_, output) = worker.select("1\ny\n").await;
    assert!(
        output.contains("private sends imported memories to the selected provider for generation.")
    );
    assert!(!output.contains("common sends imported"));
}

#[tokio::test]
async fn nonterminal_preflight_does_not_start_worker() {
    let directory = tempfile::tempdir().unwrap();
    let home = directory.path().join("not-created");
    let cli = Cli::try_parse_from(["memnive", "history", "import", "--json"]).unwrap();
    let Command::History(CommandHistory::Import(args)) = cli.command else {
        panic!("expected history import");
    };
    assert_eq!(prepare_import(&home, args).await.break_value(), Some(64));
    assert!(!home.exists());
}

#[tokio::test]
async fn full_import_input_fills_a_missing_cli_root_before_dispatch() {
    let home = tempfile::tempdir().unwrap();
    let cli = Cli::try_parse_from([
        "memnive",
        "history",
        "import",
        "--input",
        r#"{"version":3,"sources":["claude-code"],"expectedConfigRevision":1,"mappings":{}}"#,
        "--yes",
    ])
    .unwrap();
    let Command::History(CommandHistory::Import(args)) = cli.command else {
        panic!("expected history import");
    };
    let (_, request) = prepare_import(home.path(), args)
        .await
        .continue_value()
        .unwrap();
    let claude = std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|path| !path.is_empty())
        .unwrap_or_else(|| ".claude".into());
    assert_eq!(
        request["roots"],
        json!({"claude-code":home.path().join(claude).join("projects")})
    );
}

#[tokio::test]
async fn supplied_mappings_use_filtered_scan_revision_and_reject_unknown_groups() {
    let roots = tempfile::tempdir().unwrap();
    let root = |name: &str| roots.path().join(name).to_str().unwrap().to_owned();
    let (agy, projects, logs) = (root("agy"), root("projects"), root("logs"));
    let cli = Cli::try_parse_from([
        "memnive",
        "history",
        "import",
        "--directory",
        "project",
        "--sources",
        "agy",
        "--agy-root",
        agy.as_str(),
        "--claude-code-root",
        projects.as_str(),
        "--codex-root",
        logs.as_str(),
        "--mappings",
        "{}",
        "--yes",
    ])
    .unwrap();
    let Command::History(CommandHistory::Import(args)) = cli.command else {
        panic!("expected import");
    };
    let request = invocation::history_scan(&args.filters).unwrap();
    let mut worker = FakeHistory::example();
    worker.scans[0]["configRevision"] = json!(41);
    let mode = Confirm {
        yes: true,
        json: false,
    };
    let mappings = json!({("1".repeat(64)):FIRST}).to_string();
    let home = Path::new(DIRECTORY);
    let input = prepare(home, &mut worker, request.clone(), Some(&mappings), mode)
        .await
        .unwrap()
        .continue_value()
        .unwrap();
    assert_eq!(
        worker.calls[0].1,
        json!({"version":3,"roots":{"codex":logs,"claude-code":projects,"agy":agy},"directory": std::env::current_dir().unwrap().join("project"),"sources":["agy"]})
    );
    let mut expected = worker.calls[0].1.clone();
    expected["mappings"] = json!({("1".repeat(64)):FIRST});
    expected["expectedConfigRevision"] = json!(41);
    assert_eq!(input, expected);
    let unknown = json!({("b".repeat(64)):null}).to_string();
    let error = prepare(
        home,
        &mut FakeHistory::example(),
        request,
        Some(&unknown),
        mode,
    )
    .await
    .unwrap_err();
    assert_eq!(error.status, 64);
    assert!(error.message.contains("group changed"));
}
