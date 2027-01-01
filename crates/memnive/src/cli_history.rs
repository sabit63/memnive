//! Review working directories and import history against the reviewed configuration.
mod prompts;
#[path = "history/roots.rs"]
mod roots;
mod scan;

use super::{
    cli_admin::{self, invocation},
    cli_args::{
        Confirm, HistoryImport,
        admin::{HistoryFilters, Input},
    },
    cli_setup::{self, Error, Result},
    cli_ui,
};
use memnive::process_environment::InvalidEnvironment;
use prompts::Prompts;
pub(super) use scan::agent_name;
use scan::{Group, Scan, agent_summary, counted};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    ffi::OsString,
    io,
    ops::ControlFlow,
    path::Path,
    time::Duration,
};

const COMMAND: &str = "history import";
const IMPORT_METHOD: &str = "admin.history.import";
const INTERRUPT_GRACE: Duration = Duration::from_secs(2);
const FORGET_NOTICE: &str = "Importing history can restore forgotten events.";
pub(super) const IMPORT_PROGRESS: &str = "Importing history";
const SOURCES: [&str; 3] = ["codex", "claude-code", "agy"];

pub(super) fn scan_session_summary(groups: &Value) -> String {
    use serde::Deserialize;
    // The contract checks timestamp spelling only, so a date can still fail to parse.
    Vec::<Group>::deserialize(groups).map_or_else(|_| "-".into(), |groups| agent_summary(&groups))
}

pub(super) fn supports_source(source: &str) -> bool {
    SOURCES.contains(&source)
}

trait History {
    async fn scan(&mut self, input: Value) -> Result<Scan>;
    async fn scopes(&mut self) -> Result<Vec<Value>>;
    async fn create(&mut self, directory: &str, name: &str) -> Result<Value>;
    async fn import(&mut self, input: Value) -> Result<Value>;
}

struct Worker<'a> {
    home: &'a Path,
    mode: Confirm,
}

fn source_selected(input: &Value, source: &str) -> bool {
    input["sources"]
        .as_array()
        .is_none_or(|selected| selected.iter().any(|entry| entry == source))
}

fn with_cli_roots(
    home: &Path,
    mut input: Value,
    variable: impl Fn(&str) -> Option<OsString>,
) -> Result<Value> {
    if !input.is_object() || input.get("roots").is_some_and(|roots| !roots.is_object()) {
        return Err(Error::usage("Invalid command arguments."));
    }
    for source in SOURCES {
        if input["roots"].get(source).is_some() || !source_selected(&input, source) {
            continue;
        }
        let path = roots::default_root(source, home, &variable)?;
        let root = path.to_str().ok_or_else(|| {
            Error::state(format!(
                "The {source} history path must contain valid UTF-8."
            ))
        })?;
        input["roots"][source] = json!(root);
    }
    Ok(input)
}

fn scan_request(home: &Path, input: Value, json: bool, styled: bool) -> Result<Value> {
    let input = with_cli_roots(home, input, |name| std::env::var_os(name))?;
    if json {
        return Ok(input);
    }
    for source in SOURCES {
        if source_selected(&input, source)
            && let Some(root) = input["roots"][source].as_str()
        {
            let message = format!(
                "Scanning {} history: {}",
                agent_name(source),
                cli_admin::text(&home.join(root).to_string_lossy())
            );
            if styled {
                let _ = cli_ui::info(&message);
            } else {
                eprintln!("{message}");
            }
        }
    }
    Ok(input)
}

pub(super) fn prepare_scan(
    home: &Path,
    filters: &HistoryFilters,
    request: Input,
) -> ControlFlow<u8, Value> {
    let input = request
        .input
        .map_or_else(|| invocation::history_scan(filters), Ok)
        .map_err(Error::usage)
        .and_then(|input| scan_request(home, input, request.output.json, false));
    match input {
        Ok(input) => ControlFlow::Continue(input),
        Err(error) => ControlFlow::Break(cli_setup::finish(
            "history scan",
            Confirm {
                yes: false,
                json: request.output.json,
            },
            Err(error),
        )),
    }
}

type ImportReply = (Value, Vec<Value>, u8);

pub(super) async fn import_with_signal(
    home: &Path,
    input: Value,
    request: &str,
    signal: impl Future<Output = ()>,
) -> io::Result<ImportReply> {
    tokio::pin!(signal);
    let mut client = tokio::select! {
        biased;
        () = &mut signal => return Ok((Value::Null, vec![], 130)),
        client = super::cli_worker::connect_admin(home) => client?,
    };
    let pending = client.request(IMPORT_METHOD, input, request);
    wait_for_import(pending, signal, INTERRUPT_GRACE).await
}

async fn wait_for_import(
    pending: impl Future<Output = io::Result<Value>>,
    signal: impl Future<Output = ()>,
    grace: Duration,
) -> io::Result<ImportReply> {
    let response = async {
        cli_admin::interpret_reply(IMPORT_METHOD, &pending.await?)
            .ok_or_else(|| io::Error::other("Invalid Worker response"))
    };
    tokio::pin!(response);
    tokio::select! {
        biased;
        result = &mut response => return result,
        () = signal => {}
    }
    // IPC cancels by disconnecting, which also closes the reply channel.
    // Allow a racing final reply before dropping the in-flight request.
    let (data, mut issues) = match tokio::time::timeout(grace, response).await {
        Ok(Ok(reply @ (_, _, 0))) => return Ok(reply),
        Ok(Ok((data, issues, _))) => (data, issues),
        _ => (Value::Null, vec![]),
    };
    if data.get("confirmedRows").is_none() {
        issues.insert(
            0,
            json!({
                "severity":"error","code":"CANCELLED","category":"CANCELLED",
                "message":"History import interrupted. Some history may already have been saved."
            }),
        );
    }
    Ok((data, issues, 130))
}

impl History for Worker<'_> {
    async fn scan(&mut self, input: Value) -> Result<Scan> {
        let pending = cli_setup::request(self.home, "admin.history.scan", input, None);
        let result = if self.mode.interactive() {
            let interrupt = super::shutdown_signal()?;
            let _spinner =
                cli_ui::interactive(self.mode).then(|| cli_ui::Spinner::start("Scanning history"));
            tokio::select! {
                result = pending => result?,
                () = interrupt => return Err(Error::cancelled()),
            }
        } else {
            pending.await?
        };
        Ok(serde_json::from_value(result).map_err(io::Error::other)?)
    }
    async fn scopes(&mut self) -> Result<Vec<Value>> {
        let scopes = cli_setup::scopes(self.home).await?;
        Ok(scopes
            .iter()
            .filter_map(|log| {
                let main_id = log.get("logOf")?;
                let main = scopes.iter().find(|s| s["scopeId"] == *main_id)?;
                Some(json!({"scopeId":log["scopeId"],"name":main["name"]}))
            })
            .collect())
    }
    async fn create(&mut self, directory: &str, name: &str) -> Result<Value> {
        cli_setup::create_log_scope(self.home, directory, name).await
    }
    async fn import(&mut self, input: Value) -> Result<Value> {
        if !memnive_protocol::contract::operation_input(IMPORT_METHOD, &input) {
            return Err(Error::usage("Invalid command arguments."));
        }
        let signal = super::shutdown_signal()?;
        let _spinner =
            cli_ui::interactive(self.mode).then(|| cli_ui::Spinner::start(IMPORT_PROGRESS));
        let id = uuid::Uuid::now_v7().to_string();
        let (data, issues, status) = import_with_signal(self.home, input, &id, signal).await?;
        if status == 0 {
            return Ok(data);
        }
        Err(Error {
            message: issues
                .first()
                .and_then(|issue| issue["message"].as_str())
                .unwrap_or("History import cancelled.")
                .into(),
            status,
            issues,
            data: Box::new(data),
        })
    }
}

pub(super) async fn prepare_import(
    home: &Path,
    args: HistoryImport,
) -> ControlFlow<u8, (Confirm, Value)> {
    let mode = Confirm {
        yes: args.confirm.yes,
        json: args.confirm.request.output.json,
    };
    if let Some(input) = args.confirm.request.input {
        return match with_cli_roots(home, input, |name| std::env::var_os(name)) {
            Ok(input) => ControlFlow::Continue((mode, input)),
            Err(error) => ControlFlow::Break(cli_setup::finish(COMMAND, mode, Err(error))),
        };
    }
    let mut worker = Worker { home, mode };
    let request = invocation::history_scan(&args.filters).map_err(Error::usage);
    let result = match request {
        Ok(request) => prepare(home, &mut worker, request, args.mappings.as_deref(), mode).await,
        Err(error) => Err(error),
    };
    match result {
        Ok(ControlFlow::Continue(input)) => ControlFlow::Continue((mode, input)),
        Ok(ControlFlow::Break(status)) => ControlFlow::Break(status),
        Err(error) => ControlFlow::Break(cli_setup::finish(COMMAND, mode, Err(error))),
    }
}

async fn prepare(
    home: &Path,
    worker: &mut impl History,
    request: Value,
    mappings: Option<&str>,
    mode: Confirm,
) -> Result<ControlFlow<u8, Value>> {
    if let Some(mappings) = mappings {
        let mappings = invocation::history_mappings(mappings).map_err(Error::usage)?;
        if !mode.yes && !mode.interactive() {
            return Err(Error::usage(
                "Use --yes to confirm a noninteractive import.",
            ));
        }
        let request = scan_request(home, request, mode.json, cli_ui::interactive(mode))?;
        let scan = worker.scan(request.clone()).await?;
        return scan
            .mapped_import(request, mappings)
            .map(ControlFlow::Continue);
    }
    if !mode.interactive() {
        return Err(Error::usage(
            "Provide --mappings '<group keys to Scope IDs or null>' --yes for a noninteractive import.",
        ));
    }
    cli_ui::start(COMMAND, mode)?;
    let mut ui = Prompts {
        input: &mut io::stdin().lock(),
        output: &mut io::stderr(),
        styled: cli_ui::interactive(mode),
    };
    let request = scan_request(home, request, mode.json, ui.styled)?;
    let selection = match select(home, worker, request, &mut ui).await {
        Err(error) if ui.styled && error.status == 130 => ControlFlow::Break(130),
        other => other?,
    };
    let (outro, status) = match selection {
        ControlFlow::Continue(input) => {
            let result = match worker.import(input).await {
                Err(error) if error.status == 130 => {
                    if ui.styled {
                        cliclack::outro_cancel(&error.message)?;
                    } else {
                        ui.line(&error.message)?;
                    }
                    return Ok(ControlFlow::Break(130));
                }
                other => other?,
            };
            let summary = import_summary(&result, &mut ui)?;
            ui.line(&summary)?;
            ("History import complete.", 0)
        }
        ControlFlow::Break(status) => ("No history selected.", status),
    };
    if ui.styled {
        if status == 130 {
            cliclack::outro_cancel("Cancelled. Nothing was imported.")?;
        } else {
            cliclack::outro(outro)?;
        }
    }
    Ok(ControlFlow::Break(status))
}

fn scope_changed() -> Error {
    Error::state("Scope settings changed. Run history scan again and review the destinations.")
}

fn scope_name<'a>(scopes: &'a [Value], id: &str) -> Result<&'a str> {
    scopes
        .iter()
        .find(|scope| scope["scopeId"] == id)
        .and_then(|scope| scope["name"].as_str())
        .ok_or_else(scope_changed)
}

async fn select(
    home: &Path,
    worker: &mut impl History,
    request: Value,
    ui: &mut Prompts<'_>,
) -> Result<ControlFlow<u8, Value>> {
    let mut scan = worker.scan(request.clone()).await?;
    if scan.rows.is_empty() {
        ui.line("No importable history found.")?;
        return Ok(ControlFlow::Break(0));
    }
    let mut scopes = worker.scopes().await?;
    let mut defaults = Vec::new();
    let mut labels = Vec::new();
    for (index, row) in scan.rows.iter().enumerate() {
        let id = row.suggestion.scope_id.as_deref();
        let destination = match id {
            Some(id) => {
                defaults.push(index);
                scope_name(&scopes, id)?
            }
            None => "Skip",
        };
        let path = cli_ui::short_path(home, Path::new(&row.directory));
        let label = format!("{path} → {destination}");
        ui.line(&label)?;
        ui.line(&format!(
            "  {} ({})",
            agent_summary(&row.groups),
            row.suggestion.reason
        ))?;
        labels.push(label);
    }
    let choice = if defaults.is_empty() {
        Some(1)
    } else {
        ui.one(
            "Use suggested destinations?",
            &["Yes", "Review", "Cancel"],
            1,
        )?
    };
    let mappings = match choice {
        Some(0) => scan
            .rows
            .iter()
            .flat_map(|row| {
                row.groups
                    .iter()
                    .map(|g| (g.key.clone(), json!(row.suggestion.scope_id)))
            })
            .collect(),
        Some(1) => {
            let Some(selected) = ui.many("Working directories to import", &labels, &defaults)?
            else {
                return Ok(ControlFlow::Break(130));
            };
            let Some(mappings) =
                review(worker, ui, &request, &mut scan, &mut scopes, selected).await?
            else {
                return Ok(ControlFlow::Break(130));
            };
            mappings
        }
        _ => return Ok(ControlFlow::Break(130)),
    };
    Ok(confirm_import(ui, request, &scan, &scopes, &mappings)?
        .map_or(ControlFlow::Break(130), ControlFlow::Continue))
}

async fn review(
    worker: &mut impl History,
    ui: &mut Prompts<'_>,
    request: &Value,
    scan: &mut Scan,
    scopes: &mut Vec<Value>,
    selected: Vec<usize>,
) -> Result<Option<Map<String, Value>>> {
    let pending: Vec<_> = selected
        .into_iter()
        .map(|i| {
            scan.rows[i]
                .groups
                .iter()
                .map(|g| g.key.clone())
                .collect::<HashSet<_>>()
        })
        .collect();
    // A rescan may reorder rows. Track only keys that survived every scan since selection.
    let mut positions = group_positions(scan);
    let mut mappings = Map::new();
    for keys in pending {
        let Some(&index) = keys.iter().find_map(|key| positions.get(key)) else {
            continue;
        };
        let row = &scan.rows[index];
        let existing = scopes.len();
        let mut destinations: Vec<_> = scopes
            .iter()
            .map(|s| s["name"].as_str().expect("validated Scope name"))
            .collect();
        destinations.extend(["New Scope", "Skip"]);
        let initial = scopes
            .iter()
            .position(|s| s["scopeId"].as_str() == row.suggestion.scope_id.as_deref())
            .unwrap_or(existing + 1);
        let Some(choice) = ui.one(
            &format!("Destination for {}", row.directory),
            &destinations,
            initial,
        )?
        else {
            return Ok(None);
        };
        if choice > existing {
            continue;
        }
        let id = if choice == existing {
            let default = Path::new(&row.directory)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("root");
            let Some(name) = ui.name(default)? else {
                return Ok(None);
            };
            let created = worker.create(&row.directory, &name).await?;
            *scan = worker.scan(request.clone()).await?;
            *scopes = worker.scopes().await?;
            let mut fresh = group_positions(scan);
            fresh.retain(|key, _| positions.contains_key(key));
            positions = fresh;
            mappings.retain(|key, _| positions.contains_key(key));
            created["scopeId"].clone()
        } else {
            scopes[choice]["scopeId"].clone()
        };
        let Some(&index) = keys.iter().find_map(|key| positions.get(key)) else {
            continue;
        };
        let groups = scan.rows[index]
            .groups
            .iter()
            .filter(|g| keys.contains(&g.key) && positions.contains_key(&g.key))
            .collect::<Vec<_>>();
        let Some(agents) = choose_agents(&groups, ui, groups.len() > 1)? else {
            return Ok(None);
        };
        for g in groups
            .into_iter()
            .filter(|g| agents.contains(g.source.as_str()))
        {
            mappings.insert(g.key.clone(), id.clone());
        }
    }
    Ok(Some(mappings))
}

fn group_positions(scan: &Scan) -> HashMap<String, usize> {
    scan.rows
        .iter()
        .enumerate()
        .flat_map(|(i, row)| row.groups.iter().map(move |g| (g.key.clone(), i)))
        .collect()
}

fn confirm_import(
    ui: &mut Prompts<'_>,
    request: Value,
    scan: &Scan,
    scopes: &[Value],
    mappings: &Map<String, Value>,
) -> Result<Option<Value>> {
    let mut totals = BTreeMap::<&str, u64>::new();
    let mut reviewed = Map::new();
    for g in scan.groups() {
        let id = mappings.get(&g.key).unwrap_or(&Value::Null);
        if let Some(id) = id.as_str() {
            *totals.entry(id).or_default() += g.sessions;
        }
        reviewed.insert(g.key.clone(), id.clone());
    }
    if totals.is_empty() {
        return Ok(None);
    }
    let mut summary = Vec::new();
    let mut warnings = Vec::new();
    if !ui.styled {
        ui.line("Selected import:")?;
    }
    for (id, sessions) in totals {
        let name = scope_name(scopes, id)?;
        let line = format!("{name}: {}", counted(sessions, "session"));
        let warning = scan.provider_warning(id, name)?;
        if ui.styled {
            summary.push(line);
            warnings.extend(warning);
        } else {
            ui.line(&line)?;
            if let Some(warning) = warning {
                ui.line(&warning)?;
            }
        }
    }
    if ui.styled {
        cli_ui::note_lines("Selected import", &summary)?;
        for warning in warnings {
            cli_ui::warning(&warning)?;
        }
        cli_ui::warning(FORGET_NOTICE)?;
    } else {
        ui.line(FORGET_NOTICE)?;
    }
    if !ui.confirm()? {
        return Ok(None);
    }
    scan.mapped_import(request, Value::Object(reviewed))
        .map(Some)
}

fn choose_agents<'a>(
    groups: &[&'a Group],
    ui: &mut Prompts<'_>,
    prompt: bool,
) -> Result<Option<BTreeSet<&'a str>>> {
    let agents: BTreeSet<_> = groups.iter().map(|g| g.source.as_str()).collect();
    if !prompt {
        return Ok(Some(agents));
    }
    let agents: Vec<_> = agents.into_iter().collect();
    let defaults: Vec<_> = (0..agents.len()).collect();
    let labels: Vec<_> = agents.iter().map(|a| agent_name(a)).collect();
    Ok(ui
        .many("Agents to import", &labels, &defaults)?
        .map(|selected| selected.into_iter().map(|i| agents[i]).collect()))
}

fn import_summary(result: &Value, ui: &mut Prompts<'_>) -> Result<String> {
    for source in result["sources"]
        .as_array()
        .expect("validated import sources")
    {
        for (reason, count) in source["issues"]
            .as_object()
            .expect("validated source issues")
        {
            ui.line(&format!(
                "{}: {reason}: {count}",
                source["source"].as_str().expect("validated source")
            ))?;
        }
    }
    let saved: u64 = result["scopes"]
        .as_array()
        .expect("validated import scopes")
        .iter()
        .map(|scope| scope["saved"].as_u64().expect("validated saved count"))
        .sum();
    let chunks = counted(saved, "chunk");
    Ok(format!("History import saved {chunks}."))
}

#[tokio::test]
async fn interrupt_reports_a_late_worker_reply_or_warns_when_counts_are_unknown() {
    let counts = json!({"confirmedRows":4,"confirmedSaved":3});
    let pending = async {
        tokio::task::yield_now().await;
        Ok(
            json!({"jsonrpc":"2.0","id":"id","error":{"code":-32009,"message":"Interrupted",
            "data":{"code":"CANCELLED","retryable":false,"values":counts}}}),
        )
    };
    let (data, issues, status) = wait_for_import(pending, async {}, INTERRUPT_GRACE)
        .await
        .unwrap();
    assert_eq!(status, 130);
    assert_eq!(data, counts);
    assert!(
        issues[0]["message"]
            .as_str()
            .unwrap()
            .contains("4 rows processed, 3 saved")
    );

    let (data, issues, status) = wait_for_import(std::future::pending(), async {}, Duration::ZERO)
        .await
        .unwrap();
    assert_eq!(status, 130);
    assert!(data.is_null());
    assert!(
        issues[0]["message"]
            .as_str()
            .unwrap()
            .contains("may already have been saved")
    );
}

#[cfg(test)]
#[path = "cli_history_tests.rs"]
mod tests;
