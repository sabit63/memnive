//! Agent selection, installation plans and refresh of owned integrations.
use super::{
    Error, Result, confirm, friendly_locators, integration_error, integration_readiness, persona,
    request, unique_names,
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
    for record in host_setup::integrations(home)? {
        let agent = record["adapterId"].as_str().unwrap();
        if Agent::by_name(agent).is_none() || selected.is_some_and(|s| s != agent) {
            continue;
        }
        let id = &record["integrationId"];
        let mut result = json!({"adapterId":agent,"integrationId":id});
        let refreshed = match integration_readiness(home, &record, &environment) {
            Err(error) => {
                let mut skip = RefreshSkip::from(error);
                if skip.reason == "MANAGED_CONTENT_MODIFIED" {
                    if skip.details.get("recordedPath").is_none() {
                        skip.message =
                        "Managed integration content or its ownership boundaries were modified."
                            .into();
                    }
                } else {
                    skip.reason = "INTEGRATION_UNAVAILABLE".into();
                    skip.message = "The integration is not ready.".into();
                }
                Err(skip)
            }
            Ok(()) => refresh_components(home, &record, &environment, options.dry_run, selection)
                .await
                .map_err(RefreshSkip::from),
        };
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
    home: &Path,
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
    let mut plan = host_setup::integration_plan(home, UPDATE, input.clone(), environment).await?;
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
        request(home, UPDATE, input, None).await?
    } else {
        preview
    };
    let mut components = Vec::new();
    append_refresh_changes(&mut components, &value, &[]);
    Ok(components)
}

fn append_refresh_changes(refreshed: &mut Vec<String>, result: &Value, added: &[String]) {
    for change in result["changePlan"]["changes"].as_array().unwrap() {
        let component = change["component"].as_str().unwrap();
        if !added.iter().chain(refreshed.iter()).any(|c| c == component) {
            refreshed.push(component.into());
        }
    }
}

fn stale_install_components(
    home: &Path,
    agent: Agent,
    record: &Value,
    environment: &BTreeMap<String, String>,
) -> Result<Vec<String>> {
    if agent != Agent::ClaudeCode {
        return Ok(Vec::new());
    }
    let mut stale = host_setup::claude_code::stale_components(home, record, environment)
        .map_err(|error| integration_error(&error))?;
    if host_setup::skills_stale(record) {
        stale.push("skills".into());
    }
    Ok(stale)
}

struct ExistingPlan {
    missing: Vec<String>,
    stale: Vec<String>,
    refresh: bool,
}

impl ExistingPlan {
    async fn preview(
        self,
        home: &Path,
        target: Agent,
        record: &Value,
        environment: &BTreeMap<String, String>,
        mut change: Value,
        selection: Option<&PersonaSelection>,
    ) -> Result<Value> {
        let add = self.missing;
        let renew_trust = rechecks_hook_trust(record);
        let refresh = if self.refresh {
            refresh_components(home, record, environment, true, selection).await?
        } else {
            Vec::new()
        };
        // Test each component independently, in the same order as installation.
        for component in &add {
            let plan = host_setup::integration_plan(
                home,
                "admin.integration.update",
                add_component(&record["integrationId"], component),
                environment,
            )
            .await?;
            // Claude Code's install verifies its CLI version separately.
            if plan["ok"] != true
                && !(target == Agent::ClaudeCode
                    && plan["error"]["details"]["integrationReason"]
                        == "AGENT_HOST_VERSION_UNSUPPORTED")
            {
                return Ok(unavailable_plan(target.name(), &plan["error"]));
            }
        }
        if !add.is_empty() || !refresh.is_empty() || renew_trust {
            change["action"] = json!("update");
            change["add"] = json!(add);
            change["refresh"] = json!(refresh);
            if renew_trust {
                change["hookTrust"] = json!("recheck");
            }
        }
        Ok(change)
    }
}

fn add_component(id: &Value, component: &str) -> Value {
    json!({"integrationId":id,"action":"add","component":component})
}

async fn preview_new_agent(
    home: &Path,
    agent: &str,
    requested: &Value,
    environment: &BTreeMap<String, String>,
    selection: Option<&PersonaSelection>,
) -> Result<Value> {
    let plan = host_setup::integration_plan(
        home,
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
    let records = host_setup::integrations(home)?;
    let selected = if tui && options.agent.is_none() {
        match select_install_agents(&records, options.dry_run) {
            Ok(selected) => selected,
            Err(error) if error.status == 130 => return Ok(json!({"outcome":"cancelled"})),
            Err(error) => return Err(error),
        }
    } else {
        options.agent.into_iter().collect()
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
    let paths = PlatformPaths::for_home(home)?;
    let remote = memnive::WorkerSettings::read(&paths)?.is_some_and(|s| s.is_client());
    let (initialized, action) = if options.dry_run {
        (None, checked(shortcut.plan(&desktop)))
    } else {
        let mut initialized = if remote {
            // The upstream owns the configuration and may be unreachable here.
            json!({"status":"unchanged","changes":[]})
        } else {
            host_setup::bootstrap(home)?
        };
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
        |target, record: &Value, requested: &Value| -> Result<Option<ExistingPlan>> {
            if !selected.contains(&target) && !options.confirm.yes {
                return Ok(None);
            }
            let planned = with_selection(record.clone(), selection);
            let stale = stale_install_components(home, target, &planned, &environment)?;
            Ok(Some(ExistingPlan {
                missing: missing_install_components(record, requested),
                refresh: target != Agent::ClaudeCode || !stale.is_empty(),
                stale,
            }))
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
                let plan = integration_readiness(home, record, &environment)
                    .and_then(|()| plan_existing(target, record, &components));
                let change = match plan {
                    Ok(Some(plan)) => {
                        plan.preview(home, target, record, &environment, retained, selection)
                            .await?
                    }
                    Ok(None) => retained,
                    Err(error) => error
                        .issues
                        .first()
                        .map_or(retained, |issue| unavailable_plan(agent, issue)),
                };
                changes.push(change);
            } else if selected_agent == Some(agent) {
                changes.push(
                    preview_new_agent(home, agent, &components, &environment, selection).await?,
                );
            }
        }
        changes.push(shortcut_change(&shortcut, action));
        if tui {
            install_preview(home, &changes, &records, requested.as_ref(), shortcut_line).await?;
        }
        return Ok(json!({"command":"install","outcome":"planned","changes":changes}));
    };
    let mut agent_results = Vec::new();
    let mut new_agents = Vec::new();
    for (target, requested, existing) in targets {
        let (agent, executable, label) = (target.name(), target.executable(), target.label());
        if let Some(existing) = existing {
            let id = &existing["integrationId"];
            // Judged per record, so a broken configuration of another Agent
            // cannot fail this one.
            if let Err(error) = integration_readiness(home, existing, &environment) {
                warn_unready_integration(home, options.confirm, existing, &error, warnings);
                agent_results.push((label, "failed"));
                continue;
            }
            let mut added = Vec::new();
            let mut refreshed = Vec::new();
            let mut verification_failed = false;
            let plan = match plan_existing(target, existing, &requested) {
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
            if let Some(ExistingPlan {
                missing,
                stale,
                refresh,
            }) = plan
            {
                // A stale hook command can be repaired by the planned refresh.
                if agent == "claude-code"
                    && !(missing.is_empty() && stale.is_empty())
                    && let Err(error) = request(
                        home,
                        "admin.integration.test",
                        json!({"integrationId":id}),
                        None,
                    )
                    .await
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
                if !missing.is_empty() && !verification_failed {
                    let names = missing.join(", ");
                    let prompt = if target == Agent::Codex {
                        format!(
                            "Add {names} to Codex and trust the added Memnive Hooks (if included)?"
                        )
                    } else {
                        format!("Add {names} to {label}?")
                    };
                    if confirm(options.confirm, &prompt, true)? {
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
                }
                if !verification_failed && !stale.is_empty() {
                    let updated = request(
                        home,
                        "admin.integration.update",
                        with_selection(json!({"integrationId":id,"action":"refresh"}), selection),
                        None,
                    )
                    .await?;
                    append_refresh_changes(&mut refreshed, &updated, &added);
                }
                if refresh && stale.is_empty() {
                    refreshed.extend(
                        refresh_components(home, existing, &environment, false, selection).await?,
                    );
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
        if selected_agent.is_none()
            && (!options.confirm.interactive() || !agent_on_path(executable))
        {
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
            home,
            options,
            requested.as_ref(),
            new_agents,
            selection,
            &mut agent_results,
        )
        .await?;
    }
    let global = install_global_scope(home).await;
    // Agent setup on a terminal is complete even while its upstream is down.
    if !remote {
        global?;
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
    select: impl FnOnce(&str, &[(String, String, String)], Option<String>) -> Result<String>,
) -> Result<()> {
    if memnive::platform::persona::remote(paths)? || !paths.has_personas() {
        return Ok(());
    }
    let inventory = persona::request(&paths.home, "admin.persona.inventory", json!({})).await?;
    let choices: Vec<_> = inventory["personas"]
        .as_array()
        .expect("validated persona inventory")
        .iter()
        .filter(|item| item["available"] == true)
        .map(|item| {
            let id = item["personaId"].as_str().unwrap().to_owned();
            let name = item["seedName"].as_str().unwrap_or(&id).to_owned();
            (id.clone(), name, id)
        })
        .collect();
    if choices.is_empty() {
        return Ok(());
    }
    let current = inventory["personaId"].as_str();
    let active = choices.iter().find(|(id, ..)| Some(id.as_str()) == current);
    let prompt = match current {
        Some(id) => {
            let label = active.map_or_else(|| id.to_owned(), |(_, name, _)| format!("{name} ({id})"));
            format!("Current persona: {label}. Change it across all directories?")
        }
        None => "Use a persona across all directories where memory is not stopped? They will share its conversation history and notes.".into(),
    };
    if ask(&prompt, false)? {
        let id = select(
            "Choose a persona",
            &choices,
            active.map(|(id, ..)| id.clone()),
        )?;
        if current != Some(&id) {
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

fn install_summary(home: &Path, results: &[(&str, &str)]) -> Result<()> {
    cli_ui::success(&format!(
        "Configuration and keys ready: {}",
        cli_ui::short_path(home, &home.join(".memnive"))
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

fn select_install_agents(integrations: &[Value], dry_run: bool) -> Result<Vec<Agent>> {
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
    if dry_run {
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
    home: &Path,
    options: &Install,
    requested: Option<&Value>,
    new_agents: Vec<Agent>,
    selection: Option<&PersonaSelection>,
    results: &mut Vec<(&'static str, &'static str)>,
) -> Result<()> {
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
                    install_summary(home, results)?;
                    return Err(error);
                }
            }
        }
    }
    install_summary(home, results)?;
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
    home: &Path,
    changes: &[Value],
    records: &[Value],
    requested: Option<&Value>,
    shortcut_line: String,
) -> Result<()> {
    let mut lines = vec![
        format!(
            "Local storage: create or keep {}",
            cli_ui::short_path(home, &home.join(".memnive"))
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
                            home,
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
/// Removal refuses content that is present but changed, so the user first
/// restores or deletes it; deleted content counts as already removed.
fn warn_unready_integration(
    home: &Path,
    mode: Confirm,
    record: &Value,
    error: &Error,
    warnings: &mut Vec<Value>,
) {
    let agent = record["adapterId"].as_str().unwrap();
    let label = agent_label(agent);
    let id = record["integrationId"].as_str().unwrap();
    let issue = error.issues.first();
    let message = if let Some(issue) = issue.filter(|i| i["details"]["recordedPath"].is_string()) {
        format!(
            "{label} integration {id} was skipped. {}",
            issue["message"].as_str().unwrap()
        )
    } else if cli_ui::interactive(mode) {
        format!(
            "{label} is not ready; settings kept. Run memnive connect ls for details, restore or delete the changed Memnive settings, then run memnive connect remove {agent} and install again."
        )
    } else {
        format!(
            "{label} integration {id} is not ready; configuration retained. Run memnive connect ls for details, restore or delete the changed Memnive settings, then run memnive connect remove {agent} and install again."
        )
    };
    let _ = integration_warning(home, mode, warnings, &message, issue);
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
                assert_eq!(choices, &[("star".into(), "Mira".into(), "star".into())]);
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
        append_refresh_changes(&mut reported, &reply, &["instructions".into()]);
        append_refresh_changes(&mut reported, &json!({"changePlan":{"changes":[]}}), &[]);
        assert_eq!(reported, ["skills"]);
    }

    #[test]
    fn install_checks_for_skill_conflicts_before_adding_other_components() {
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
