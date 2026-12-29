//! Agent selection, installation plans and refresh of owned integrations.
use super::{
    Error, Result, check_integration_recorded_paths, confirm, friendly_locators, integration_error,
    persona, request, unique_names,
    worker::{install_global_scope, request_result},
};
use crate::{
    cli_admin,
    cli_args::{Agent, Confirm, Install},
    cli_ui,
};
use memnive::{
    host_setup,
    platform::PlatformPaths,
    shortcut::{Action as ShortcutAction, Shortcut, SkipReason},
};
use memnive_protocol::access::PersonaSelection;
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path};

// Only explicit install flags change a saved selection. An omitted flag
// preserves an existing registration, even with MEMNIVE_PERSONA in the shell.
fn install_selection(options: &Install) -> Result<Option<PersonaSelection>> {
    let selection = options.selection.resolve(None).map_err(Error::usage)?;
    if selection == PersonaSelection::Inherit && !options.inherit_persona {
        return Ok(None);
    }
    if options.agent.is_none() {
        return Err(Error::usage(
            "--persona, --no-persona and --inherit-persona require --agent",
        ));
    }
    Ok(Some(selection))
}

fn with_selection(mut input: Value, selection: Option<&PersonaSelection>) -> Value {
    if let Some(selection) = selection {
        input["personaSelection"] = json!(selection);
    }
    input
}

async fn prepare_install(
    home: &Path,
    options: &Install,
    environment: &BTreeMap<String, String>,
) -> Result<(PlatformPaths, bool, Vec<Value>)> {
    let (paths, publish) = PlatformPaths::for_install(home, options.data_home.as_deref())?;
    if publish {
        let environment = memnive::release::installer_environment()?;
        let runtime = memnive::release::Paths::new(home, &environment)?.versions;
        if paths.root.starts_with(&runtime) {
            return Err(Error::usage(format!(
                "Choose a --data-home outside {}. Uninstall deletes that directory.",
                runtime.display()
            )));
        }
    }
    let source = if publish { paths.data_home() } else { home };
    // A first adoption must be checked before even repairing directory permissions.
    let records = if options.data_home.is_some() {
        let records = host_setup::integrations(source)?;
        for record in &records {
            if host_setup::integration_recorded_path_error(home, record, environment).is_some() {
                let agent = record["adapterId"].as_str().expect("validated Agent");
                return Err(Error::state(format!(
                    "The {agent} integration in {} belongs to another home. Run memnive --home {} connect remove {agent}, stop services and the Worker, then retry install and register the Agent again.",
                    paths.root.display(),
                    cli_ui::shell_quote(&paths.data_home().to_string_lossy())
                )));
            }
        }
        Some(records)
    } else {
        None
    };
    if !options.dry_run {
        if (options.agent.is_some()
            || options.confirm.interactive()
            || paths.root.join("integrations.v1.json").is_file())
            && paths.root.join("run").is_dir()
            && let Some(mut client) = super::existing_admin(source).await?
        {
            super::check_integration_home(&mut client, &paths).await?;
        }
        #[cfg(unix)]
        host_setup::prepare_existing_settings(source)?;
    }
    let records = match records {
        Some(records) => records,
        None => host_setup::integrations(source)?,
    };
    Ok((paths, publish, records))
}

pub(super) async fn refresh_integrations(
    home: &Path,
    options: &Install,
) -> Result<(Value, Vec<Value>)> {
    let environment = memnive::process_environment::read()?;
    let selected = options.agent.map(Agent::name);
    let selection = install_selection(options)?;
    let selection = selection.as_ref();
    let mut results = Vec::new();
    let mut issues = Vec::new();
    let (paths, _, records) = prepare_install(home, options, &environment).await?;
    for record in records {
        let agent = record["adapterId"].as_str().unwrap();
        if Agent::by_name(agent).is_none() || selected.is_some_and(|s| s != agent) {
            continue;
        }
        let id = &record["integrationId"];
        let mut result = json!({"adapterId":agent,"integrationId":id});
        let refreshed =
            refresh_components(&paths, &record, &environment, options.dry_run, selection)
                .await
                .map_err(RefreshSkip::from);
        match refreshed {
            Ok(components) if components.is_empty() => result["status"] = json!("unchanged"),
            Ok(components) => {
                result["status"] = json!("refreshed");
                result["components"] = json!(components);
            }
            Err(mut skip) => {
                result["status"] = json!("skipped");
                result["reason"] = json!(skip.reason);
                let message = format!(
                    "{} integration {id} was skipped. {}",
                    agent_label(agent),
                    skip.message
                );
                skip.details["integrationId"] = id.clone();
                issues.push(json!({"severity":"warning","code":skip.reason,"category":"FAILED_PRECONDITION","message":message,"details":skip.details}));
            }
        }
        results.push(result);
    }
    Ok((Value::Array(results), issues))
}

struct RefreshSkip {
    reason: String,
    message: String,
    details: Value,
}

impl From<Error> for RefreshSkip {
    fn from(error: Error) -> Self {
        let issue = error.issues.first().unwrap_or(&Value::Null);
        Self {
            reason: issue["details"]["integrationReason"]
                .as_str()
                .or_else(|| issue["code"].as_str())
                .unwrap_or("INTEGRATION_APPLY_FAILED")
                .into(),
            message: issue["message"]
                .as_str()
                .map_or(error.message, str::to_owned),
            details: issue["details"].clone(),
        }
    }
}

fn rechecks_hook_trust(record: &Value) -> bool {
    record["adapterId"] == "codex" && record["managed"]["hook"].is_object()
}

async fn refresh_components(
    paths: &PlatformPaths,
    record: &Value,
    environment: &BTreeMap<String, String>,
    dry_run: bool,
    selection: Option<&PersonaSelection>,
) -> Result<Vec<String>> {
    const UPDATE: &str = "admin.integration.update";
    let input = with_selection(
        json!({"integrationId":record["integrationId"],"action":"refresh"}),
        selection,
    );
    let mut plan = host_setup::integration_plan(paths, UPDATE, input.clone(), environment).await?;
    let preview = if plan["ok"] == true {
        plan["value"].take()
    } else {
        request_result(UPDATE, &json!({"result":plan}))?
    };
    let renew_trust = rechecks_hook_trust(record);
    let value = if !dry_run
        && (renew_trust
            || !preview["changePlan"]["changes"]
                .as_array()
                .unwrap()
                .is_empty())
    {
        request(&paths.home, UPDATE, input, None).await?
    } else {
        preview
    };
    let mut components = Vec::new();
    append_refresh_changes(&mut components, &value);
    Ok(components)
}

fn append_refresh_changes(refreshed: &mut Vec<String>, result: &Value) {
    for change in result["changePlan"]["changes"].as_array().unwrap() {
        let component = change["component"].as_str().unwrap();
        if !refreshed.iter().any(|c| c == component) {
            refreshed.push(component.into());
        }
    }
}

struct ExistingPlan {
    missing: Vec<String>,
    stale: Vec<String>,
}

impl ExistingPlan {
    fn preview(self, record: &Value, mut change: Value) -> Value {
        let renew_trust = rechecks_hook_trust(record);
        if !self.missing.is_empty() || !self.stale.is_empty() || renew_trust {
            change["action"] = json!("update");
            change["add"] = json!(self.missing);
            change["refresh"] = json!(self.stale);
            if renew_trust {
                change["hookTrust"] = json!("recheck");
            }
        }
        change
    }
}

fn add_component(id: &Value, component: &str) -> Value {
    json!({"integrationId":id,"action":"add","component":component})
}

async fn preview_new_agent(
    paths: &PlatformPaths,
    agent: &str,
    requested: &Value,
    environment: &BTreeMap<String, String>,
    selection: Option<&PersonaSelection>,
) -> Result<Value> {
    let plan = host_setup::integration_plan(
        paths,
        "admin.integration.add",
        with_selection(json!({"adapterId":agent,"components":requested}), selection),
        environment,
    )
    .await?;
    if plan["ok"] != true {
        return Ok(unavailable_plan(agent, &plan["error"]));
    }
    let targets: Vec<_> = plan["value"]["changePlan"]["changes"]
        .as_array()
        .expect("validated integration changes")
        .iter()
        .map(|change| json!({"component":change["component"],"action":change["action"],"path":change["path"]}))
        .collect();
    let mut change =
        json!({"kind":"integration","adapterId":agent,"action":"create","changes":targets});
    friendly_locators(&mut change);
    Ok(change)
}

pub(super) async fn install(
    home: &Path,
    options: &Install,
    warnings: &mut Vec<Value>,
) -> Result<Value> {
    let tui = cli_ui::interactive(options.confirm);
    let selected_agent = options.agent.map(Agent::name);
    let selection = install_selection(options)?;
    let selection = selection.as_ref();
    if let Some(agent) = selected_agent
        && options.confirm.json
        && !options.dry_run
        && !options.confirm.yes
    {
        return Err(Error::usage(format!(
            "Use memnive install --agent {agent} --yes --json to confirm installation."
        )));
    }

    let requested = options.components.as_deref().map(components).transpose()?;
    let environment = memnive::process_environment::read()?;
    let (paths, publish, records) = prepare_install(home, options, &environment).await?;
    let selected = match select_install_agents(options, &records) {
        Ok(selected) => selected,
        Err(error) if error.status == 130 => return Ok(json!({"outcome":"cancelled"})),
        Err(error) => return Err(error),
    };
    let shortcut = Shortcut::new(home, &memnive::release::installer_environment()?)?;
    let desktop = std::env::current_exe()?.with_file_name(memnive::release::desktop_executable());
    // The shortcut is a convenience: failing to write it must not stop Agent setup.
    let mut checked = |result: std::io::Result<ShortcutAction>| {
        result
            .inspect_err(|error| {
                warnings.push(json!({"severity":"warning","category":"FAILED_PRECONDITION","code":"SHORTCUT_FAILED",
                    "message":format!("Could not create the Dashboard shortcut: {error}"),
                    "details":{"path":shortcut.path()}}));
            })
            .ok()
    };
    let remote = memnive::WorkerSettings::read(&paths)?.is_some_and(|s| s.is_client());
    let (initialized, action) = if options.dry_run {
        (None, checked(shortcut.plan(&desktop)))
    } else {
        if publish {
            // Another setup may have finished while the prompts above were open.
            if !PlatformPaths::for_install(home, options.data_home.as_deref())?.1 {
                return Err(Error::state(
                    "The data directory was recorded by another setup. Retry the command.",
                ));
            }
            std::fs::create_dir_all(paths.data_home())?;
        }
        let mut initialized = if remote {
            // The upstream owns the configuration and may be unreachable here.
            json!({"status":"unchanged","changes":[]})
        } else {
            host_setup::bootstrap(if publish { paths.data_home() } else { home })?
        };
        if publish {
            if !remote {
                install_global_scope(paths.data_home()).await?;
            }
            paths.save_location()?;
            initialized["status"] = json!("applied");
        }
        initialized["dataDirectory"] = json!(paths.root);
        let action = checked(shortcut.install(&desktop));
        if matches!(
            action,
            Some(ShortcutAction::Create | ShortcutAction::Update)
        ) {
            initialized["status"] = json!("applied");
        }
        initialized["changes"]
            .as_array_mut()
            .expect("bootstrap returns changes")
            .push(shortcut_change(&shortcut, action));
        (Some(initialized), action)
    };
    if let Some(ShortcutAction::Skip {
        reason: SkipReason::NotOwned,
    }) = action
    {
        warnings.push(json!({"severity":"warning","category":"FAILED_PRECONDITION","code":"SHORTCUT_NOT_OWNED",
            "message":"The Dashboard shortcut location is already in use. Existing files were kept.",
            "details":{"path":shortcut.path()}}));
    }
    let shortcut_line = dashboard_shortcut_line(action, options.dry_run);
    if !options.confirm.json && !(tui && options.dry_run) {
        if tui {
            cli_ui::info(&shortcut_line)?;
        } else {
            println!("{shortcut_line}");
        }
    }
    let plan_existing =
        async |target, record: &Value, requested: &Value| -> Result<Option<ExistingPlan>> {
            check_integration_recorded_paths(home, record, &environment)?;
            if !selected.contains(&target) {
                return Ok(None);
            }
            let stale = refresh_components(&paths, record, &environment, true, selection).await?;
            let missing = missing_install_components(record, requested);
            // Check all target files before making the first change.
            for component in &missing {
                let plan = host_setup::integration_plan(
                    &paths,
                    "admin.integration.update",
                    add_component(&record["integrationId"], component),
                    &environment,
                )
                .await?;
                if plan["ok"] != true
                    && !(target == Agent::ClaudeCode
                        && plan["error"]["details"]["integrationReason"]
                            == "AGENT_HOST_VERSION_UNSUPPORTED")
                {
                    return Err(integration_error(&plan));
                }
            }
            Ok(Some(ExistingPlan { missing, stale }))
        };
    let targets = Agent::ALL
        .into_iter()
        .filter(|target| selected_agent.is_none_or(|name| name == target.name()))
        .map(|target| {
            let components = install_components(target, requested.as_ref());
            let record = records
                .iter()
                .find(|record| record["adapterId"] == target.name());
            (target, components, record)
        });
    let Some(initialized) = initialized else {
        let mut changes = Vec::new();
        if !remote {
            changes.push(json!({"kind":"config","action":"create-or-retain"}));
        }
        for (target, components, existing) in targets {
            let agent = target.name();
            if let Some(record) = existing {
                let retained = json!({"kind":"integration","adapterId":agent,"action":"retain"});
                let change = match plan_existing(target, record, &components).await {
                    Ok(Some(plan)) => plan.preview(record, retained.clone()),
                    Ok(None) => retained,
                    Err(error) => error
                        .issues
                        .first()
                        .map_or(retained, |issue| unavailable_plan(agent, issue)),
                };
                changes.push(change);
            } else if selected.contains(&target) {
                changes.push(
                    preview_new_agent(&paths, agent, &components, &environment, selection).await?,
                );
            }
        }
        changes.push(shortcut_change(&shortcut, action));
        if tui {
            install_preview(
                &paths,
                &changes,
                &records,
                requested.as_ref(),
                shortcut_line,
            )
            .await?;
        }
        return Ok(
            json!({"command":"install","outcome":"planned","dataDirectory":paths.root,"changes":changes}),
        );
    };
    let mut agent_results = Vec::new();
    let mut new_agents = Vec::new();
    for (target, requested, existing) in targets {
        let (agent, executable, label) = (target.name(), target.executable(), target.label());
        if let Some(existing) = existing {
            let id = &existing["integrationId"];
            let mut added = Vec::new();
            let mut refreshed = Vec::new();
            let mut verification_failed = false;
            let plan = match plan_existing(target, existing, &requested).await {
                Ok(plan) => plan,
                Err(error) => {
                    let id = id.as_str().unwrap();
                    let message =
                        format!("{label} integration {id} was skipped. {}", error.message);
                    integration_warning(
                        home,
                        options.confirm,
                        warnings,
                        &message,
                        error.issues.first(),
                    )?;
                    agent_results.push((label, "failed"));
                    continue;
                }
            };
            if let Some(ExistingPlan { missing, stale }) = plan {
                // The refresh plan already validated paths and file structure.
                if agent == "claude-code"
                    && !(missing.is_empty() && stale.is_empty())
                    && let Err(error) = request(
                        home,
                        "admin.integration.test",
                        json!({"integrationId":id}),
                        None,
                    )
                    .await
                    && !error
                        .issues
                        .iter()
                        .any(|issue| issue["code"] == "MANAGED_CONTENT_MODIFIED")
                    && !(stale.iter().any(|c| c == "hook")
                        && error
                            .issues
                            .iter()
                            .any(|i| i["details"]["warning"] == "CLAUDE_HOOK_PROGRAM_UNAVAILABLE"))
                {
                    verification_failed = true;
                    let message = if tui {
                        format!(
                            "{label} could not be verified; settings kept. Run memnive connect test {agent} for details, then install again."
                        )
                    } else {
                        format!(
                            "{label} could not be verified; configuration retained. Run memnive connect test {agent} for details, then install again."
                        )
                    };
                    integration_warning(
                        home,
                        options.confirm,
                        warnings,
                        &message,
                        error.issues.first(),
                    )?;
                }
                let add = if !missing.is_empty() && !verification_failed {
                    let names = missing.join(", ");
                    let prompt = if target == Agent::Codex {
                        format!(
                            "Add {names} to Codex and trust the added Memnive Hooks (if included)?"
                        )
                    } else {
                        format!("Add {names} to {label}?")
                    };
                    confirm(options.confirm, &prompt, true)?
                } else {
                    false
                };
                if !verification_failed && (!stale.is_empty() || rechecks_hook_trust(existing)) {
                    let updated = request(
                        home,
                        "admin.integration.update",
                        with_selection(json!({"integrationId":id,"action":"refresh"}), selection),
                        None,
                    )
                    .await?;
                    append_refresh_changes(&mut refreshed, &updated);
                }
                if add {
                    for component in missing {
                        request(
                            home,
                            "admin.integration.update",
                            add_component(id, &component),
                            None,
                        )
                        .await?;
                        added.push(component);
                    }
                }
            } else if tui {
                cli_ui::info(&format!("{label}: settings kept."))?;
                continue;
            }
            if tui {
                if verification_failed {
                    agent_results.push((label, "failed"));
                } else if added.is_empty() && refreshed.is_empty() {
                    cli_ui::info(&format!("{label}: already connected; settings kept."))?;
                    agent_results.push((label, "already connected"));
                } else {
                    cli_ui::success(&format!("{label} updated."))?;
                    agent_results.push((label, "updated"));
                }
            } else if !options.confirm.json {
                if added.is_empty() && refreshed.is_empty() {
                    println!(
                        "Agent integration: {label} already configured; configuration retained."
                    );
                } else {
                    let mut changes = Vec::new();
                    if !added.is_empty() {
                        changes.push(format!("added {}", added.join(", ")));
                    }
                    if !refreshed.is_empty() {
                        changes.push(format!("refreshed {}", refreshed.join(", ")));
                    }
                    println!("Agent integration: {label} {}.", changes.join("; "));
                }
            }
            continue;
        }
        if tui {
            if selected.contains(&target) {
                new_agents.push(target);
            } else {
                let state = if agent_on_path(executable) {
                    "skipped"
                } else {
                    "not found"
                };
                agent_results.push((label, state));
            }
            continue;
        }
        if !selected.contains(&target) {
            continue;
        }
        let input = with_selection(
            json!({"adapterId":agent,"components":requested,"dryRun":true}),
            selection,
        );
        match request(home, "admin.integration.add", input.clone(), None).await {
            Ok(mut plan) => {
                if let Some(fields) = plan.as_object_mut() {
                    fields.remove("integrationId");
                    if let Some(change_plan) =
                        fields.get_mut("changePlan").and_then(Value::as_object_mut)
                    {
                        change_plan.remove("integrationId");
                    }
                }
                let heading = format!("{label} connection plan");
                eprintln!("{heading}:\n{plan}");
                if let Some(message) = skills_caveat(agent, &requested) {
                    eprintln!("{message}");
                }
                if agent == "claude-code" {
                    eprintln!(
                        "Claude Code: settings.json Hooks apply immediately, including to running sessions. MCP applies in a new session or after reconnecting with /mcp."
                    );
                }
                let prompt = match target {
                    Agent::Codex => {
                        "Connect Codex with these settings and trust the listed Memnive Hooks (if included)?"
                    }
                    Agent::ClaudeCode => "Connect Claude Code with these settings?",
                    Agent::Gemini => "Connect Gemini CLI with these settings?",
                    Agent::Agy => "Connect Antigravity CLI with these settings?",
                };
                if confirm(options.confirm, prompt, true)? {
                    let mut applied = input;
                    applied["dryRun"] = json!(false);
                    let connected = request(home, "admin.integration.add", applied, None).await?;
                    // The integration is already registered; never fail on the display.
                    if !options.confirm.json
                        && let Some(integration_id) = connected["integrationId"].as_str()
                    {
                        println!(
                            "Agent integration: {label} connected (integration ID: {integration_id})."
                        );
                    }
                }
            }
            Err(e)
                if e.issues.iter().any(|i| {
                    i["details"]["integrationReason"] == "AGENT_HOST_VERSION_UNSUPPORTED"
                }) && (options.confirm.interactive() || agent == "claude-code") =>
            {
                let message = format!(
                    "{label} connection: a supported {label} CLI could not be detected. Run memnive install --agent {agent} --dry-run for details."
                );
                eprintln!("{message}");
                if !options.confirm.interactive() {
                    let mut error = e;
                    error.message = message;
                    return Err(error
                        .with_remediation(&format!("memnive install --agent {agent} --dry-run")));
                }
            }
            Err(e) => return Err(e),
        }
    }
    if tui {
        install_agents(
            &paths,
            options,
            requested.as_ref(),
            new_agents,
            selection,
            &mut agent_results,
        )
        .await?;
    }
    if !publish || remote {
        let global = install_global_scope(home).await;
        // Agent setup on a terminal is complete even while its upstream is down.
        if !remote {
            global?;
        }
    }
    if tui
        && selection.is_none()
        && let Err(error) = choose_persona(&paths, cli_ui::confirm, cli_ui::select).await
    {
        if error.status == 130 {
            return Err(error);
        }
        let _ = cli_ui::warning(&format!("Could not set the persona. {}", error.message));
    }
    if !options.confirm.json && !tui {
        println!(
            "Configuration and keys: ready. Run memnive init in a directory to set up memory access."
        );
    }
    Ok(initialized)
}

async fn choose_persona(
    paths: &PlatformPaths,
    ask: impl FnOnce(&str, bool) -> Result<bool>,
    select: impl FnOnce(
        &str,
        &[(Option<String>, String, String)],
        Option<Option<String>>,
    ) -> Result<Option<String>>,
) -> Result<()> {
    if memnive::platform::persona::remote(paths)? || !paths.has_personas() {
        return Ok(());
    }
    let inventory = persona::request(&paths.home, "admin.persona.inventory", json!({})).await?;
    let mut choices: Vec<_> = inventory["personas"]
        .as_array()
        .expect("validated persona inventory")
        .iter()
        .filter(|item| item["available"] == true)
        .map(|item| {
            let id = item["personaId"].as_str().unwrap().to_owned();
            let name = item["seedName"].as_str().unwrap_or(&id).to_owned();
            (Some(id.clone()), name, id)
        })
        .collect();
    let current = inventory["personaId"].as_str();
    if choices.is_empty() && current.is_none() {
        return Ok(());
    }
    let active = choices.iter().find(|(id, ..)| id.as_deref() == current);
    let prompt = match current {
        Some(id) => {
            let label = active.map_or_else(|| id.to_owned(), |(_, name, _)| format!("{name} ({id})"));
            format!("Current persona: {label}. Change the home default?")
        }
        None => "Use a persona as the home default? Directories using it share its conversation history and notes.".into(),
    };
    if ask(&prompt, false)? {
        let initial = active.map(|(id, ..)| id.clone());
        choices.push((None, "Off (do not use persona)".into(), String::new()));
        let id = select("Choose a persona", &choices, initial)?;
        if current != id.as_deref() {
            persona::request(
                &paths.home,
                "admin.persona.select",
                json!({"personaId":id,"dryRun":false,"expectedConfigRevision":inventory["configRevision"]}),
            )
            .await?;
        }
    }
    Ok(())
}

pub(super) fn agent_label(agent: &str) -> &str {
    Agent::by_name(agent).map_or(agent, |target| target.label())
}

fn component_label(component: &str) -> &str {
    match component {
        "mcp" => "MCP server",
        "hook" => "Hooks",
        "instructions" => "Instructions",
        "permissions" => "Permissions",
        "skills" => "Skills",
        _ => component,
    }
}

fn integration_location(home: &Path, locator: &str) -> Result<String> {
    if locator == "claude-mcp:user:memnive" {
        return Ok("user scope \"memnive\"".into());
    }
    Ok(cli_ui::short_path(
        home,
        &host_setup::integration_path(home, locator)?,
    ))
}

fn integration_guidance(home: &Path, details: &Value) -> [Option<String>; 2] {
    let location = details["path"]
        .as_str()
        .map(|path| cli_ui::short_path(home, Path::new(path)))
        .or_else(|| {
            details["locator"].as_str().map(|locator| {
                integration_location(home, locator).unwrap_or_else(|_| locator.into())
            })
        });
    let remediation = details["remediation"].as_str().map(str::to_owned);
    [location, remediation]
}

pub(super) fn integration_warning(
    home: &Path,
    mode: Confirm,
    warnings: &mut Vec<Value>,
    message: &str,
    issue: Option<&Value>,
) -> Result<()> {
    if mode.json
        && let Some(issue) = issue
    {
        let mut warning = issue.clone();
        warning["severity"] = json!("warning");
        if !warnings.contains(&warning) {
            warnings.push(warning);
        }
    }
    let tui = cli_ui::interactive(mode);
    let report = |line: &str| {
        if tui {
            cli_ui::warning(line)
        } else {
            eprintln!("Warning: {}", cli_admin::text(line));
            Ok(())
        }
    };
    report(message)?;
    if let Some(issue) = issue {
        let details = &issue["details"];
        let [location, remediation] = integration_guidance(home, details);
        if let Some(location) = location
            && !message.contains(&location)
            && !details["path"]
                .as_str()
                .is_some_and(|path| message.contains(path))
        {
            report(&location)?;
        }
        if let Some(remediation) = remediation
            && !message.contains(&remediation)
        {
            report(&remediation)?;
        }
    }
    Ok(())
}

fn integration_change_line(agent: &str, component: &str, action: &str, location: &str) -> String {
    let action = if action == "add" { "create" } else { action };
    format!(
        "{} — {}: {action} — {location}",
        agent_label(agent),
        component_label(component)
    )
}

fn integration_changes(home: &Path, agent: &str, changes: &Value) -> Result<Vec<String>> {
    changes
        .as_array()
        .into_iter()
        .flatten()
        .map(|change| {
            let location = if let Some(locator) = change["locator"].as_str() {
                integration_location(home, locator)?
            } else {
                let path = change["path"].as_str().unwrap_or("");
                if path.starts_with("Claude Code user MCP server")
                    || path == "claude-mcp:user:memnive"
                {
                    integration_location(home, "claude-mcp:user:memnive")?
                } else {
                    cli_ui::short_path(home, Path::new(path))
                }
            };
            Ok(integration_change_line(
                agent,
                change["component"].as_str().unwrap_or(""),
                change["action"].as_str().unwrap_or("update"),
                &location,
            ))
        })
        .collect()
}

fn skills_caveat(agent: &str, components: &Value) -> Option<&'static str> {
    let skills = components.as_array()?.iter().any(|c| c == "skills");
    (agent == "codex" && skills).then_some(
        "Gemini CLI also reads skills in ~/.agents/skills and can use the Memnive skills on its own.",
    )
}

fn install_caveats(agent: &str, components: &Value) -> Result<()> {
    if agent == "codex" && components.as_array().unwrap().iter().any(|c| c == "hook") {
        cli_ui::info("Codex will trust the listed Memnive Hooks.")?;
    }
    if let Some(message) = skills_caveat(agent, components) {
        cli_ui::info(message)?;
    }
    if agent == "claude-code" {
        cli_ui::info(
            "Claude Code: settings.json Hooks apply immediately, including to running sessions.",
        )?;
        cli_ui::info("Claude Code: MCP applies in a new session or after reconnecting with /mcp.")?;
    }
    Ok(())
}

fn install_summary(paths: &PlatformPaths, results: &[(&str, &str)]) -> Result<()> {
    cli_ui::success(&format!(
        "Configuration and keys ready: {}",
        cli_ui::short_path(&paths.home, &paths.root)
    ))?;
    // Connected, updated and failed Agents were reported as they happened.
    for (label, state) in results
        .iter()
        .filter(|(_, state)| matches!(*state, "skipped" | "not found"))
    {
        cli_ui::info(&format!("{label}: {state}."))?;
    }
    cli_ui::info("Start a new Agent session (or run /mcp in Claude Code) to load the MCP server.")?;
    cli_ui::info("Run memnive connect ls to see registered Agents.")
}

fn select_install_agents(options: &Install, integrations: &[Value]) -> Result<Vec<Agent>> {
    if let Some(agent) = options.agent {
        return Ok(vec![agent]);
    }
    if !cli_ui::interactive(options.confirm) {
        return Ok(Agent::ALL
            .into_iter()
            .filter(|agent| {
                if integrations.iter().any(|r| r["adapterId"] == agent.name()) {
                    options.confirm.yes
                } else {
                    options.confirm.interactive() && agent_on_path(agent.executable())
                }
            })
            .collect());
    }
    let mut items = Vec::new();
    let mut initial = Vec::new();
    for target in Agent::ALL {
        let (hint, preselected) = if integrations.iter().any(|r| r["adapterId"] == target.name()) {
            ("connected", true)
        } else if agent_on_path(target.executable()) {
            ("detected", true)
        } else {
            ("not found", false)
        };
        if preselected {
            initial.push(target);
        }
        items.push((target, target.label().into(), hint.into()));
    }
    if options.dry_run {
        return Ok(initial);
    }
    cli_ui::multiselect(
        "Which Agents should Memnive connect? (Space selects, Enter continues)",
        &items,
        initial,
        false,
    )
}

async fn install_agents(
    paths: &PlatformPaths,
    options: &Install,
    requested: Option<&Value>,
    new_agents: Vec<Agent>,
    selection: Option<&PersonaSelection>,
    results: &mut Vec<(&'static str, &'static str)>,
) -> Result<()> {
    let home = paths.home.as_path();
    let mut planned = Vec::new();
    let mut lines = Vec::new();
    let mut failure = None;
    for target in new_agents {
        let (agent, label) = (target.name(), target.label());
        let input = with_selection(
            json!({"adapterId":agent,"components":install_components(target, requested),"dryRun":true}),
            selection,
        );
        match request(home, "admin.integration.add", input.clone(), None).await {
            Ok(plan) => {
                lines.extend(integration_changes(
                    home,
                    agent,
                    &plan["changePlan"]["changes"],
                )?);
                planned.push((agent, label, input));
            }
            Err(error) => {
                let missing = error.issues.iter().any(|issue| {
                    issue["details"]["integrationReason"] == "AGENT_HOST_VERSION_UNSUPPORTED"
                });
                cli_ui::warning(&format!(
                    "{label}: {}",
                    if missing {
                        "a supported CLI could not be detected."
                    } else {
                        &error.message
                    }
                ))?;
                for issue in &error.issues {
                    if let Some(message) = issue["message"].as_str() {
                        cli_ui::warning(message)?;
                    }
                    for line in integration_guidance(home, &issue["details"])
                        .into_iter()
                        .flatten()
                    {
                        cli_ui::warning(&line)?;
                    }
                }
                results.push((label, if missing { "not found" } else { "failed" }));
                if !missing && failure.is_none() {
                    failure = Some(error);
                }
            }
        }
    }
    if !planned.is_empty() {
        cli_ui::note_lines("Planned changes", &lines)?;
        for (agent, _, input) in &planned {
            install_caveats(agent, &input["components"])?;
        }
        let confirmed = confirm(
            options.confirm,
            "Connect the selected Agents with these changes?",
            true,
        )?;
        for (_, label, mut input) in planned {
            if !confirmed {
                results.push((label, "skipped"));
                continue;
            }
            input["dryRun"] = json!(false);
            match request(home, "admin.integration.add", input, None).await {
                Ok(_) => {
                    cli_ui::success(&format!("{label} connected."))?;
                    results.push((label, "connected"));
                }
                Err(error) => {
                    results.push((label, "failed"));
                    install_summary(paths, results)?;
                    return Err(error);
                }
            }
        }
    }
    install_summary(paths, results)?;
    if let Some(error) = failure {
        return Err(error);
    }
    Ok(())
}

fn shortcut_change(shortcut: &Shortcut, action: Option<ShortcutAction>) -> Value {
    action.map_or_else(
        || json!({"kind":"shortcut","action":"skip","reason":"failed","path":shortcut.path()}),
        |action| shortcut.change(action),
    )
}

fn dashboard_shortcut_line(action: Option<ShortcutAction>, preview: bool) -> String {
    let Some(action) = action else {
        return "Dashboard shortcut: skipped (could not be written).".into();
    };
    let description = match action {
        ShortcutAction::Create if preview => "create",
        ShortcutAction::Update if preview => "update",
        ShortcutAction::Retain if preview => "retain",
        ShortcutAction::Create => "created",
        ShortcutAction::Update => "updated",
        ShortcutAction::Retain => "retained",
        ShortcutAction::Skip {
            reason: SkipReason::DesktopMissing,
        } => "skipped (Desktop not found)",
        ShortcutAction::Skip {
            reason: SkipReason::NotOwned,
        } => "skipped (location already in use)",
    };
    format!("Dashboard shortcut: {description}.")
}

async fn install_preview(
    paths: &PlatformPaths,
    changes: &[Value],
    records: &[Value],
    requested: Option<&Value>,
    shortcut_line: String,
) -> Result<()> {
    let home = paths.home.as_path();
    let mut lines = vec![
        format!(
            "Local storage: create or keep {}",
            cli_ui::short_path(&paths.home, &paths.root)
        ),
        shortcut_line,
    ];
    for change in changes.iter().filter(|c| c["kind"] == "integration") {
        let agent = change["adapterId"].as_str().unwrap();
        let action = change["action"].as_str().unwrap();
        if change["changes"].is_array() {
            lines.extend(integration_changes(home, agent, &change["changes"])?);
        } else if action == "update" {
            if let Some(record) = records.iter().find(|r| r["adapterId"] == agent) {
                for component in change["add"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .chain(change["refresh"].as_array().into_iter().flatten())
                {
                    let component = component.as_str().unwrap();
                    let locator = record["managed"][component]["locator"].as_str();
                    if let Some(locator) = locator {
                        lines.push(integration_change_line(
                            agent,
                            component,
                            "update",
                            &integration_location(home, locator)?,
                        ));
                    } else {
                        let plan = host_setup::integration_plan(
                            paths,
                            "admin.integration.update",
                            json!({"integrationId":record["integrationId"],"action":"add","component":component}),
                            &memnive::process_environment::read()?,
                        ).await?;
                        if plan["ok"] == true {
                            lines.extend(integration_changes(
                                home,
                                agent,
                                &plan["value"]["changePlan"]["changes"],
                            )?);
                        } else {
                            // Planning succeeded when only the CLI version is
                            // missing; install verifies the CLI before adding.
                            let error = &plan["error"];
                            lines.push(format!(
                                "{} — {}: {}",
                                agent_label(agent),
                                component_label(component),
                                if error["details"]["integrationReason"]
                                    == "AGENT_HOST_VERSION_UNSUPPORTED"
                                {
                                    "create (needs a supported CLI to apply)".to_owned()
                                } else {
                                    format!(
                                        "cannot be added — {}",
                                        error["message"].as_str().unwrap_or("planning failed")
                                    )
                                }
                            ));
                            lines.extend(
                                integration_guidance(home, &error["details"])
                                    .into_iter()
                                    .flatten(),
                            );
                        }
                    }
                }
                if change["hookTrust"] == "recheck" {
                    lines.push("Codex: recheck Memnive Hooks trust.".into());
                }
            }
        } else {
            lines.push(format!(
                "{}: {}",
                agent_label(agent),
                if action == "retain" {
                    "already connected; settings kept"
                } else {
                    "unavailable"
                }
            ));
            for key in ["message", "reason", "remediation"] {
                if let Some(message) = change[key].as_str() {
                    lines.push(message.into());
                }
            }
            if let Some(path) = change["path"].as_str() {
                lines.push(cli_ui::short_path(home, Path::new(path)));
            }
        }
    }
    cli_ui::note_lines("Planned changes", &lines)?;
    for change in changes
        .iter()
        .filter(|c| matches!(c["action"].as_str(), Some("create" | "update")))
    {
        if let Some(target) = change["adapterId"].as_str().and_then(Agent::by_name) {
            install_caveats(target.name(), &install_components(target, requested))?;
        }
    }
    Ok(())
}

/// A dry-run entry for a change install cannot make. Codex conflicts arrive
/// wrapped as INTEGRATION_APPLY_FAILED, with the specific reason in details.
fn unavailable_plan(agent: &str, error: &Value) -> Value {
    let details = &error["details"];
    let reason = details
        .get("reason")
        .filter(|reason| reason.is_string())
        .unwrap_or(&details["integrationReason"]);
    let mut change = json!({"kind":"integration","adapterId":agent,"action":"unavailable","reason":reason,"message":error["message"]});
    for key in ["path", "remediation"] {
        if let Some(value) = details.get(key) {
            change[key] = value.clone();
        }
    }
    change
}
fn missing_install_components(record: &Value, requested: &Value) -> Vec<String> {
    let order = match record["adapterId"].as_str() {
        // Report the unsupported component before applying any other updates.
        Some("codex") => ["permissions", "skills", "instructions", "hook"],
        Some("claude-code") => ["skills", "instructions", "hook", "permissions"],
        _ => ["instructions", "hook", "permissions", "skills"],
    };
    order
        .into_iter()
        .filter(|component| {
            requested.as_array().unwrap().iter().any(|c| c == component)
                && !record["components"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|c| c == component)
        })
        .map(str::to_owned)
        .collect()
}
fn components(text: &str) -> Result<Value> {
    let parts = unique_names(text, "Components must be non-empty and unique.")?;
    for &name in &parts {
        if !matches!(
            name,
            "mcp" | "hook" | "instructions" | "permissions" | "skills"
        ) {
            return Err(Error::usage(format!("Unknown component: {name}.")));
        }
    }
    Ok(json!(parts))
}
fn install_components(target: Agent, requested: Option<&Value>) -> Value {
    requested
        .cloned()
        .unwrap_or_else(|| json!(target.default_components().split(',').collect::<Vec<_>>()))
}

fn agent_on_path(executable: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|path| {
        #[cfg(windows)]
        let names = [format!("{executable}.exe"), format!("{executable}.cmd")];
        #[cfg(windows)]
        let candidates = [names[0].as_str(), names[1].as_str()];
        #[cfg(not(windows))]
        let candidates = [executable];
        memnive::platform::find_program(&path, &candidates).is_some()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dry_run_and_apply_select_the_same_noninteractive_agents() {
        use crate::cli_args::{Cli, Command, Setup};
        use clap::Parser;
        let records = [json!({"adapterId":"claude-code"})];
        for (flags, expected) in [
            (vec!["--yes"], vec![Agent::ClaudeCode]),
            (vec!["--json"], vec![]),
            (vec!["--yes", "--json"], vec![Agent::ClaudeCode]),
            (
                vec!["--yes", "--json", "--agent", "codex"],
                vec![Agent::Codex],
            ),
            (vec!["--agent", "codex"], vec![Agent::Codex]),
        ] {
            for dry_run in [true, false] {
                let args = ["memnive", "install"]
                    .into_iter()
                    .chain(flags.iter().copied())
                    .chain(dry_run.then_some("--dry-run"));
                let Command::Setup(Setup::Install(options)) =
                    Cli::try_parse_from(args).unwrap().command
                else {
                    unreachable!()
                };
                assert_eq!(
                    select_install_agents(&options, &records).unwrap(),
                    expected,
                    "{flags:?}, dry_run={dry_run}"
                );
            }
        }
    }

    #[test]
    fn install_persona_preserves_or_clears_the_saved_choice() {
        use crate::cli_args::{Cli, Command, Setup};
        use clap::Parser;
        let update = |flags: &[&str]| {
            let args = ["memnive", "install", "--agent", "codex"]
                .into_iter()
                .chain(flags.iter().copied());
            let Command::Setup(Setup::Install(options)) =
                Cli::try_parse_from(args).unwrap().command
            else {
                unreachable!()
            };
            let selected = install_selection(&options).unwrap();
            with_selection(json!({"action":"refresh"}), selected.as_ref())
        };
        assert!(update(&[]).get("personaSelection").is_none());
        assert_eq!(
            update(&["--inherit-persona"])["personaSelection"],
            json!({"mode":"inherit"})
        );
        assert_eq!(
            update(&["--no-persona"])["personaSelection"],
            json!({"mode":"disabled"})
        );
        assert_eq!(
            update(&["--persona", "mira"])["personaSelection"],
            json!({"mode":"explicit","personaId":"mira"})
        );
    }

    #[tokio::test]
    async fn install_persona_offers_only_ready_choices_and_keeps_a_declined_selection() {
        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        host_setup::bootstrap(home.path()).unwrap();
        let skip = async || {
            choose_persona(
                &paths,
                |_, _| panic!("unexpected prompt"),
                |_, _, _| unreachable!(),
            )
            .await
            .unwrap();
        };
        skip().await;
        let create = async |id: &str| {
            let seed = json!({"name":"Mira","profile":"test","beliefs":[]});
            persona::request(
                home.path(),
                "admin.persona.create",
                json!({"personaId":id,"seedJson":seed.to_string(),"dryRun":false}),
            )
            .await
            .unwrap();
        };
        create("broken").await;
        std::fs::write(paths.root.join("personas/broken/persona.db"), b"broken").unwrap();
        let pending = paths.root.join("personas/pending");
        std::fs::create_dir(&pending).unwrap();
        std::fs::write(pending.join("persona.db"), b"pending").unwrap();
        skip().await;
        create("star").await;
        choose_persona(
            &paths,
            |_, default| {
                assert!(!default);
                Ok(true)
            },
            |_, choices, initial| {
                assert_eq!(initial, None);
                assert_eq!(
                    choices,
                    &[
                        (Some("star".into()), "Mira".into(), "star".into()),
                        (None, "Off (do not use persona)".into(), String::new()),
                    ]
                );
                Ok(choices[0].0.clone())
            },
        )
        .await
        .unwrap();
        let config = || std::fs::read(paths.root.join("config.json")).unwrap();
        let saved = config();
        assert_eq!(
            serde_json::from_slice::<Value>(&saved).unwrap()["personaId"],
            "star"
        );
        choose_persona(
            &paths,
            |prompt, default| {
                assert!(prompt.contains("Mira (star)"));
                assert!(!default);
                Ok(false)
            },
            |_, _, _| unreachable!(),
        )
        .await
        .unwrap();
        assert_eq!(config(), saved);
        let client = serde_json::from_value(json!({"schemaVersion":1,"upstream":{
            "registrationId":uuid::Uuid::now_v7(),"token":"a".repeat(64),"host":"localhost","port":1
        }}))
        .unwrap();
        memnive::WorkerSettings::replace(&paths, Some(&client)).unwrap();
        skip().await;
        assert_eq!(config(), saved);
    }

    #[test]
    fn install_reports_the_components_changed_by_the_worker_once() {
        let reply = json!({"changePlan":{"changes":[
            {"component":"instructions"}, {"component":"skills"}, {"component":"skills"}
        ]}});
        let mut reported = Vec::new();
        append_refresh_changes(&mut reported, &reply);
        append_refresh_changes(&mut reported, &json!({"changePlan":{"changes":[]}}));
        assert_eq!(reported, ["instructions", "skills"]);
    }

    #[test]
    fn install_orders_missing_components_by_agent() {
        let requested = json!(["hook", "instructions", "permissions", "skills"]);
        for (agent, expected) in [
            (
                "claude-code",
                ["skills", "instructions", "hook", "permissions"],
            ),
            ("codex", ["permissions", "skills", "instructions", "hook"]),
        ] {
            let record = json!({"adapterId":agent,"components":["mcp"]});
            assert_eq!(missing_install_components(&record, &requested), expected);
        }
    }
}
