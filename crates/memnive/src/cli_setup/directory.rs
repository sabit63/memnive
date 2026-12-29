//! Scope selection, project aliases and init/uninit of a working directory.
use super::{
    Error, Result, ask, confirm, directory_hosts, finish, list_scopes, request, unique_names,
};
use crate::{
    cli_admin,
    cli_args::{Agent, Capture, Change, Confirm, InitAccess},
    cli_ui,
};
use memnive::host_setup;
use memnive_protocol::access::MemoryAccess;
use serde_json::{Value, json};
use std::{path::Path, time::Duration};

pub(super) async fn run_directory(home: &Path, access: Option<InitAccess>, change: Change) -> u8 {
    let command = if access.is_some() { "init" } else { "uninit" };
    let records = match host_setup::integrations(home) {
        Ok(records) => records,
        Err(error) => return finish(command, change.confirm, Err(error.into())),
    };
    if access.is_none() && records.is_empty() {
        if change.confirm.json {
            return finish(command, change.confirm, Ok(json!({"outcome":"unchanged"})));
        }
        println!("This directory is not set up for Memnive. Nothing to stop.");
        return 0;
    }
    let result = match cli_ui::start(command, change.confirm) {
        Ok(()) => directory(home, access, &change, &records).await,
        Err(error) => Err(error),
    };
    finish(command, change.confirm, result)
}

fn scope_names(text: &str) -> Result<Vec<String>> {
    if text.is_empty() {
        return Ok(Vec::new());
    }
    Ok(
        unique_names(text, "The Scope names must be non-empty and unique.")?
            .into_iter()
            .map(str::to_owned)
            .collect(),
    )
}

fn unique(values: Vec<String>) -> Vec<String> {
    let mut result = vec![];
    for value in values {
        if !result.contains(&value) {
            result.push(value);
        }
    }
    result
}

async fn project_aliases(directory: &Path) -> Vec<Value> {
    let mut aliases = Vec::new();
    let mut command = tokio::process::Command::new("git");
    command
        .current_dir(directory)
        .args(["config", "--get", "remote.origin.url"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    if let Ok(Ok(output)) = tokio::time::timeout(Duration::from_secs(2), command.output()).await
        && output.status.success()
        && let Ok(remote) = std::str::from_utf8(&output.stdout)
        && let Some(remote) = memnive::scope_host::remote_without_credentials(remote.trim())
        && let Some(remote) = memnive::scope_host::normalize_git_remote(&remote)
    {
        aliases.push(json!({"kind":"gitRemote","value":remote}));
    }
    aliases
}

struct AliasChange {
    name: String,
    id: Value,
    before: Vec<Value>,
    after: Vec<Value>,
    paths_before: Vec<Value>,
    paths_after: Vec<Value>,
}

fn project_alias_changes(
    scopes: &[Value],
    knowledge: &str,
    log: &str,
    directory: &str,
    aliases: &[Value],
) -> Result<Vec<AliasChange>> {
    let mut changes = Vec::new();
    for scope in scopes {
        let name = scope["name"].as_str().expect("validated Scope name");
        let before = scope["aliases"].as_array().expect("validated aliases");
        let paths_before: Vec<_> = local_paths(scope).cloned().collect();
        let mut paths_after = paths_before.clone();
        let mut after = before.clone();
        if name == log {
            if !paths_after.iter().any(|p| p == directory) {
                paths_after.push(json!(directory));
            }
            after.extend(
                aliases
                    .iter()
                    .filter(|alias| !before.contains(alias))
                    .cloned(),
            );
        } else if name == knowledge {
            paths_after.retain(|p| p != directory);
            after.retain(|alias| !aliases.contains(alias));
        } else if paths_before.iter().any(|p| p == directory)
            || before.iter().any(|alias| aliases.contains(alias))
        {
            return Err(Error::usage(format!(
                "Project path or alias already belongs to Scope {name}."
            )));
        }
        if &after != before || paths_after != paths_before {
            changes.push(AliasChange {
                name: name.to_owned(),
                id: scope["scopeId"].clone(),
                paths_after,
                paths_before,
                before: before.clone(),
                after,
            });
        }
    }
    // Release the knowledge Scope's aliases before assigning them to the log.
    changes.sort_by_key(|change| {
        change.after.len() > change.before.len()
            || change.paths_after.len() > change.paths_before.len()
    });
    Ok(changes)
}

async fn restore_project_aliases(
    worker: &mut impl AsyncFnMut(&'static str, Value) -> Result<Value>,
    changes: &[AliasChange],
    cause: &mut Error,
) {
    for prior in changes.iter().rev() {
        let restore = json!({"scopeId":prior.id,"expectedAliases":prior.after,"aliases":prior.before,"expectedPaths":prior.paths_after,"paths":prior.paths_before});
        if let Err(error) = worker("admin.scope.update", restore).await {
            cause
                .message
                .push_str(" Restoring the previous paths and aliases failed: ");
            cause.message.push_str(&error.message);
        }
    }
}

async fn update_project_aliases(
    worker: &mut impl AsyncFnMut(&'static str, Value) -> Result<Value>,
    changes: &[AliasChange],
) -> Result<()> {
    for (index, change) in changes.iter().enumerate() {
        let update = json!({"scopeId":change.id,"expectedAliases":change.before,"expectedPaths":change.paths_before,"aliases":change.after,"paths":change.paths_after});
        if let Err(mut cause) = worker("admin.scope.update", update).await {
            restore_project_aliases(worker, &changes[..index], &mut cause).await;
            return Err(cause);
        }
    }
    Ok(())
}

async fn create_paired_log(
    worker: &mut impl AsyncFnMut(&'static str, Value) -> Result<Value>,
    main: &Value,
    directory: &str,
    aliases: &[Value],
    embedding: bool,
    allow_capture: bool,
    changes: &[AliasChange],
) -> Result<Value> {
    update_project_aliases(worker, changes).await?;
    let input = json!({"logOf":main,"allowCapture":allow_capture,"aliases":aliases,"paths":[directory],"allowEmbedding":embedding});
    match worker("admin.scope.create", input).await {
        Ok(log) => Ok(log),
        Err(mut cause) => {
            restore_project_aliases(worker, changes, &mut cause).await;
            Err(cause)
        }
    }
}

pub(crate) async fn create_log_scope(home: &Path, directory: &str, name: &str) -> Result<Value> {
    let aliases = project_aliases(Path::new(directory)).await;
    history_log_scope(
        &mut async |method, input| request(home, method, input, None).await,
        directory,
        name,
        aliases,
    )
    .await
}

async fn history_log_scope(
    worker: &mut impl AsyncFnMut(&'static str, Value) -> Result<Value>,
    directory: &str,
    name: &str,
    aliases: Vec<Value>,
) -> Result<Value> {
    let scopes = list_scopes(worker).await?;
    let main = scopes.iter().find(|scope| scope["name"] == name);
    if let Some(main) = main
        && let Some(log) = main.get("logScopeId")
    {
        return Ok(json!({"scopeId":log}));
    }
    let label = planned_log_name(name, &scopes)?;
    let changes = project_alias_changes(&scopes, name, &label, directory, &aliases)?;
    let main_id = match main {
        Some(scope) => scope["scopeId"].clone(),
        None => worker("admin.scope.create", json!({"name":name})).await?["scopeId"].clone(),
    };
    create_paired_log(worker, &main_id, directory, &aliases, false, true, &changes).await
}

fn directory_review(
    hosts: &directory_hosts::Hosts,
    init_rows: Option<Vec<String>>,
    warning: Option<&str>,
) -> Result<()> {
    let mut lines = vec![
        format!(
            "Directory: {}",
            cli_ui::short_path(&hosts.home, &hosts.directory)
        ),
        format!("Agents: {}", hosts.app()),
    ];
    let uninit = init_rows.is_none();
    lines.extend(init_rows.into_iter().flatten());
    for path in hosts.storage_paths() {
        lines.push(format!("Write: {}", cli_ui::short_path(&hosts.home, &path)));
    }
    if uninit {
        lines.push(
            "Stops memory use for sessions started here and in inheriting subdirectories.".into(),
        );
        lines.push("Scopes and memories are kept.".into());
    }
    cli_ui::note_lines("Directory settings", &lines)?;
    if let Some(warning) = warning {
        cli_ui::warning(warning)?;
    }
    Ok(())
}

fn planned_log_name(name: &str, scopes: &[Value]) -> Result<String> {
    if !memnive::scope_host::is_work_scope(name) {
        return Err(Error::usage(
            "The main Scope name is reserved for personas.",
        ));
    }
    if let Some(main) = scopes.iter().find(|scope| scope["name"] == name) {
        if main.get("logOf").is_some() {
            return Err(Error::usage(format!("{name} is already a log Scope.")));
        }
        if let Some(id) = main.get("logScopeId") {
            return scope_name_by_id(scopes, id).map(str::to_owned);
        }
    }
    if name.is_empty() {
        return Err(Error::usage("Scope name cannot be empty."));
    }
    if name.contains('\0') || name.chars().count() + 11 > 64 {
        return Err(Error::usage(
            "Choose a main Scope name that fits in 64 characters with -log- and a six-character ID.",
        ));
    }
    let mut label = format!("Log for {name}");
    for i in 2.. {
        if label != name && !scopes.iter().any(|scope| scope["name"] == label) {
            break;
        }
        label = format!("Log {i} for {name}");
    }
    Ok(label)
}

#[derive(Clone, Copy, Default)]
struct ScopePermissions {
    generation: Option<bool>,
    embedding: Option<bool>,
}

struct SelectedProviders {
    generation: bool,
    vector: bool,
    embedding_endpoint: Option<String>,
}

async fn selected_providers(
    worker: &mut impl AsyncFnMut(&'static str, Value) -> Result<Value>,
) -> Result<SelectedProviders> {
    let mut input = json!({});
    let mut page = worker("admin.provider.list", input.clone()).await?;
    let generation_selected = page["selection"]["generation"].is_string();
    let vector = page["selection"]["vector"].as_str().map(str::to_owned);
    let mut endpoint = None;
    if let Some(vector) = &vector {
        loop {
            if let Some(provider) = page["items"]
                .as_array()
                .expect("validated providers")
                .iter()
                .find(|p| p["providerId"] == *vector)
            {
                endpoint = provider["endpoint"].as_str().map(str::to_owned);
                break;
            }
            let Some(cursor) = page.get("nextCursor") else {
                break;
            };
            input["cursor"] = cursor.clone();
            page = worker("admin.provider.list", input.clone()).await?;
        }
    }
    Ok(SelectedProviders {
        generation: generation_selected,
        vector: vector.is_some(),
        embedding_endpoint: endpoint,
    })
}

impl SelectedProviders {
    fn permissions(&self, options: &InitAccess, new_knowledge: bool) -> ScopePermissions {
        let generation = if new_knowledge {
            options
                .allow_generation
                .or(self.generation.then_some(false))
        } else {
            None
        };
        let default_embedding = self
            .embedding_endpoint
            .as_deref()
            .is_some_and(local_embedding_endpoint);
        let embedding = options
            .allow_embedding
            .or(self.vector.then_some(default_embedding));
        ScopePermissions {
            generation,
            embedding,
        }
    }

    fn customize(
        &self,
        permissions: &mut ScopePermissions,
        options: &InitAccess,
        mode: Confirm,
        main: &str,
    ) -> Result<()> {
        if options.allow_generation.is_none()
            && let Some(on) = &mut permissions.generation
        {
            *on = confirm(
                mode,
                &format!(
                    "Allow the generation provider to process memories in the new Scope {main}?"
                ),
                *on,
            )?;
        }
        if options.allow_embedding.is_none()
            && let Some(on) = &mut permissions.embedding
        {
            let prompt = if self
                .embedding_endpoint
                .as_deref()
                .is_some_and(local_embedding_endpoint)
            {
                "Allow sending memories, including original conversations, to the local embedding provider?"
            } else {
                "Allow sending memories, including original conversations, to the external embedding provider?"
            };
            *on = confirm(mode, prompt, *on)?;
        }
        Ok(())
    }
}

fn local_embedding_endpoint(endpoint: &str) -> bool {
    url::Url::parse(endpoint)
        .ok()
        .is_some_and(|url| matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")))
}

async fn directory(
    home: &Path,
    access: Option<InitAccess>,
    change: &Change,
    records: &[Value],
) -> Result<Value> {
    if access
        .as_ref()
        .and_then(|options| options.scope_name.as_deref())
        .is_some_and(|name| name.trim().is_empty())
    {
        return Err(Error::usage("Scope name cannot be empty."));
    }
    let tui = cli_ui::interactive(change.confirm);
    let targets = Agent::ALL
        .into_iter()
        .filter(|agent| {
            records
                .iter()
                .any(|record| record["adapterId"] == agent.name())
        })
        .collect::<Vec<_>>();
    if access.is_some()
        && !records.iter().any(|r| {
            r["adapterId"].as_str().and_then(Agent::by_name).is_some()
                && r["components"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|c| c == "mcp")
        })
    {
        return Err(Error::state(
            "Agent common MCP integration is missing. Run memnive install --agent <codex|claude-code|gemini|agy> first.",
        ).with_remediation("memnive install --agent <codex|claude-code|gemini|agy>"));
    }
    let directory = host_setup::directory(&std::env::current_dir()?)?;
    let directory_text = directory
        .to_str()
        .ok_or_else(|| Error::state("Directory is not valid Unicode."))?;
    let mut hosts = directory_hosts::Hosts::prepare(home, &directory, &targets)?;
    hosts.set_hooks(records);
    hosts.skill_agents = targets
        .into_iter()
        .filter(|agent| {
            records.iter().any(|record| {
                record["adapterId"] == agent.name() && record["managed"]["skills"].is_object()
            })
        })
        .collect();
    if access.is_none() {
        let mut data = json!({"directory":directory_text,"storage":hosts.storage(),"result":"Disable this directory's MCP connection; retain Scopes and memories. Reconnect to stop running MCP sessions.","scope":"Sessions started in this directory and its descendants.","app":hosts.app()});
        if tui {
            directory_review(&hosts, None, None)?;
        } else if change.confirm.interactive() && !change.dry_run {
            eprintln!("uninit plan:\n{}", cli_admin::format_data(&data, ""));
        }
        data["outcome"] = json!(if change.dry_run {
            "planned"
        } else if !confirm(
            change.confirm,
            "Stop using memories in this directory?",
            false
        )? {
            "cancelled"
        } else {
            hosts.apply(
                false,
                &MemoryAccess {
                    read_scopes: vec![],
                    write_scopes: vec![],
                    write_scope: None,
                    capture_scope: None,
                },
                false,
            )?;
            data["activation"] = json!(hosts.uninit_activation());
            if tui {
                hosts.show_uninit_result()?;
            }
            "applied"
        });
        return Ok(data);
    }
    init_directory(
        &hosts,
        access.expect("init access options"),
        change,
        &mut async |method, input| request(home, method, input, None).await,
    )
    .await
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DirectoryAction {
    Apply,
    Customize,
    Cancel,
}

fn directory_action(options: Confirm) -> Result<DirectoryAction> {
    let prompt = "Apply these directory settings?";
    if !options.interactive() {
        confirm(options, prompt, true)?;
        return Ok(DirectoryAction::Apply);
    }
    let actions = [
        (DirectoryAction::Apply, "Apply", "apply"),
        (DirectoryAction::Customize, "Customize", "customize"),
        (DirectoryAction::Cancel, "Cancel", "cancel"),
    ];
    if cli_ui::enabled() {
        let items = actions
            .iter()
            .map(|&(action, label, _)| (action, label.to_owned(), String::new()))
            .collect::<Vec<_>>();
        return cli_ui::select(prompt, &items, Some(DirectoryAction::Apply));
    }
    let choices = actions.iter().map(|&(_, _, key)| key).collect::<Vec<_>>();
    let answer = ask(
        &format!("{prompt} ({})", choices.join(" / ")),
        Some("apply"),
        &choices,
    )?;
    Ok(actions
        .into_iter()
        .find(|&(_, _, key)| key == answer)
        .expect("validated directory action")
        .0)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Binding {
    GitRemote,
    Directory,
}

struct DirectoryChoice {
    main: String,
    binding: Option<Binding>,
    read_only: bool,
    capture: bool,
    also_read: Vec<String>,
    also_save: Vec<String>,
}

fn scope_named<'a>(scopes: &'a [Value], name: &str) -> Option<&'a Value> {
    scopes.iter().find(|scope| scope["name"] == name)
}

fn scope_name_by_id<'a>(scopes: &'a [Value], id: &Value) -> Result<&'a str> {
    scopes
        .iter()
        .find(|scope| scope["scopeId"] == *id)
        .and_then(|scope| scope["name"].as_str())
        .ok_or_else(|| Error::state("Paired Scope is missing. Run init again."))
}

fn local_paths(scope: &Value) -> impl Iterator<Item = &Value> {
    scope["paths"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|p| p.get("environment").is_none())
        .map(|p| &p["path"])
}

impl DirectoryChoice {
    fn new(
        directory: &Path,
        scope_path: &str,
        aliases: &[Value],
        scopes: &[Value],
        own: Option<&MemoryAccess>,
        options: &InitAccess,
    ) -> Result<Self> {
        let bound = scopes
            .iter()
            .find(|scope| {
                scope["aliases"]
                    .as_array()
                    .expect("validated aliases")
                    .iter()
                    .any(|alias| alias["kind"] == "gitRemote" && aliases.contains(alias))
            })
            .map(|scope| (Binding::GitRemote, scope))
            .or_else(|| {
                scopes
                    .iter()
                    .find(|scope| local_paths(scope).any(|path| path == scope_path))
                    .map(|scope| (Binding::Directory, scope))
            });
        let requested = options.scope_name.as_deref().map(str::trim);
        let main = if let Some((binding, scope)) = bound {
            let name = match scope.get("logOf") {
                Some(id) => scope_name_by_id(scopes, id)?,
                None => scope["name"].as_str().expect("validated scope name"),
            };
            if requested.is_some_and(|n| n != name) {
                let (owner, argument) = match binding {
                    Binding::GitRemote => ("This Git remote", cli_ui::shell_quote(name)),
                    Binding::Directory => ("This directory", shell_argument(name)),
                };
                let command = format!("memnive init --scope-name {argument}");
                return Err(Error::usage(format!(
                    "{owner} already belongs to the {name} Scope pair. Run {command}."
                ))
                .with_remediation(&command));
            }
            name.to_owned()
        } else {
            requested
                .or_else(|| directory.file_name().and_then(|s| s.to_str()))
                .unwrap_or("root")
                .to_owned()
        };
        let mut choice = Self {
            main,
            binding: bound.map(|(binding, _)| binding),
            read_only: options.read_only
                || (options.write_scopes.as_deref().is_none_or(str::is_empty)
                    && own.is_some_and(|a| a.write_scopes.is_empty())),
            capture: options.capture != Some(Capture::Off),
            also_read: own
                .into_iter()
                .flat_map(|a| &a.read_scopes)
                .filter(|name| scope_named(scopes, name).is_some_and(|s| s.get("logOf").is_none()))
                .cloned()
                .collect(),
            also_save: own.map_or_default(|a| a.write_scopes.clone()),
        };
        choice.apply_scope_options(options, scopes)?;
        Ok(choice)
    }

    fn apply_scope_options(&mut self, options: &InitAccess, scopes: &[Value]) -> Result<()> {
        let writes = options
            .write_scopes
            .as_deref()
            .map(scope_names)
            .transpose()?;
        if options.read_scopes.is_some() || writes.is_some() {
            self.also_read = unique(
                options
                    .read_scopes
                    .as_deref()
                    .map(scope_names)
                    .transpose()?
                    .unwrap_or_default()
                    .into_iter()
                    .chain(writes.iter().flatten().cloned())
                    .collect(),
            );
        }
        if let Some(writes) = writes {
            self.also_save = writes;
        }
        self.also_read.retain(|name| name != &self.main);
        for name in &self.also_read {
            knowledge_scope(scopes, name)?;
        }
        self.also_save
            .retain(|n| !self.read_only && self.also_read.contains(n));
        Ok(())
    }

    fn access(&self, scopes: &[Value], log: &str) -> Result<MemoryAccess> {
        let mut reads = vec![self.main.clone(), log.to_owned()];
        for name in &self.also_read {
            let scope = knowledge_scope(scopes, name)?;
            reads.push(name.clone());
            if let Some(id) = scope.get("logScopeId") {
                reads.push(scope_name_by_id(scopes, id)?.to_owned());
            }
        }
        let write_scope = (!self.read_only).then(|| self.main.clone());
        let access = MemoryAccess {
            read_scopes: reads,
            write_scopes: write_scope.iter().chain(&self.also_save).cloned().collect(),
            write_scope,
            capture_scope: (!self.read_only).then(|| log.to_owned()),
        };
        access.validate().map_err(Error::usage)?;
        Ok(access)
    }

    fn review(
        &self,
        log: &str,
        create: &[String],
        permissions: ScopePermissions,
        missing_hooks: bool,
    ) -> Vec<String> {
        let main = &self.main;
        let suffix = if create.contains(main) {
            " (new)"
        } else if self.binding == Some(Binding::GitRemote) {
            " (matched by Git remote)"
        } else {
            ""
        };
        let destination = if self.read_only {
            format!("Read memories from: {main} (read-only){suffix}")
        } else {
            format!("Save memories to: {main}{suffix}")
        };
        let capture = if self.read_only || !self.capture {
            "off".into()
        } else if missing_hooks {
            "off (no connected Agent with hooks)".into()
        } else if create.iter().any(|n| n == log) {
            format!("log of {main} (new)")
        } else {
            log.to_owned()
        };
        let also_read = if self.also_read.is_empty() {
            "none".into()
        } else {
            self.also_read.join(", ")
        };
        let mut rows = vec![
            destination,
            format!("Save conversations to: {capture}"),
            format!("Also read: {also_read}"),
        ];
        if !self.also_save.is_empty() {
            rows.push(format!("Also save to: {}", self.also_save.join(", ")));
        }
        let providers = [
            ("generation", permissions.generation),
            ("embedding", permissions.embedding),
        ]
        .into_iter()
        .filter_map(|(kind, enabled)| {
            enabled.map(|on| format!("{kind} {}", if on { "on" } else { "off" }))
        })
        .collect::<Vec<_>>();
        if !providers.is_empty() {
            rows.push(format!("Send to providers: {}", providers.join(", ")));
        }
        rows
    }

    fn customize(&mut self, scopes: &[Value], options: &InitAccess) -> Result<()> {
        let previous_main = self.main.clone();
        let knowledge: Vec<_> = scopes
            .iter()
            .filter(|s| s.get("logOf").is_none())
            .map(|s| s["name"].as_str().expect("validated scope name").to_owned())
            .collect();
        if let Some(binding) = self.binding {
            let reason = match binding {
                Binding::GitRemote => "Fixed by this repository's Git remote.",
                Binding::Directory => "Fixed because this directory already uses it.",
            };
            cli_ui::info(&format!("Save memories to: {}. {reason}", self.main))?;
        } else if options.scope_name.is_none() {
            let label = if knowledge.contains(&self.main) {
                self.main.clone()
            } else {
                format!("{} (new)", self.main)
            };
            let mut items = vec![(Some(self.main.clone()), label, String::new())];
            items.extend(
                knowledge
                    .iter()
                    .filter(|n| *n != &self.main)
                    .map(|n| (Some(n.clone()), n.clone(), String::new())),
            );
            items.push((None, "New Scope with another name".into(), String::new()));
            self.main =
                match cli_ui::select("Save memories to", &items, Some(Some(self.main.clone())))? {
                    Some(name) => name,
                    None => loop {
                        let name = ask("New Scope name", None, &[])?;
                        if !name.is_empty() {
                            break name;
                        }
                        if cli_ui::enabled() {
                            cli_ui::warning("Scope name cannot be empty.")?;
                        } else {
                            eprintln!("Scope name cannot be empty.");
                        }
                    },
                };
            self.apply_scope_options(options, scopes)?;
        }
        if !self.read_only
            && options.capture.is_none()
            && scope_named(scopes, &planned_log_name(&self.main, scopes)?).is_none()
        {
            if previous_main != self.main {
                self.capture = true;
            }
            self.capture = ask(
                "Save conversations automatically",
                Some(if self.capture { "on" } else { "off" }),
                &["on", "off"],
            )? == "on";
        }
        let others: Vec<_> = knowledge.into_iter().filter(|n| n != &self.main).collect();
        if !others.is_empty() && options.read_scopes.is_none() && options.write_scopes.is_none() {
            self.also_read =
                select_other_scopes("Also read", &others, &self.also_read, &self.main, scopes)?;
        }
        self.also_save.retain(|n| self.also_read.contains(n));
        if !self.read_only && options.write_scopes.is_none() && !self.also_read.is_empty() {
            self.also_save = select_other_scopes(
                "Also allow saving to",
                &self.also_read,
                &self.also_save,
                &self.main,
                scopes,
            )?;
        }
        Ok(())
    }
}

fn knowledge_scope<'a>(scopes: &'a [Value], name: &str) -> Result<&'a Value> {
    let scope = scope_named(scopes, name).ok_or_else(|| {
        Error::usage(
            "Use memnive init --scope-name <name> to create a Scope before choosing it for access.",
        )
    })?;
    if let Some(id) = scope.get("logOf") {
        let main = scope_name_by_id(scopes, id)?;
        return Err(Error::usage(format!(
            "{name} is a conversation log. Name its Scope {main} instead."
        )));
    }
    Ok(scope)
}

fn select_other_scopes(
    prompt: &str,
    candidates: &[String],
    current: &[String],
    main: &str,
    scopes: &[Value],
) -> Result<Vec<String>> {
    if cli_ui::enabled() {
        let items = candidates
            .iter()
            .map(|n| (n.clone(), n.clone(), String::new()))
            .collect::<Vec<_>>();
        let prompt = format!("{prompt} (Space selects, Enter continues)");
        return cli_ui::multiselect(&prompt, &items, current.to_vec(), false);
    }
    let answer = ask(
        &format!(
            "{prompt} (comma-separated, empty for none; choices: {})",
            candidates.join(", ")
        ),
        None,
        &[],
    )?;
    let mut selected = scope_names(&answer)?;
    selected.retain(|n| n != main);
    for name in &selected {
        knowledge_scope(scopes, name)?;
        if !candidates.contains(name) {
            return Err(Error::usage(format!(
                "Select {name} in Also read before allowing saves."
            )));
        }
    }
    Ok(selected)
}

fn shell_argument(value: &str) -> String {
    if value
        .bytes()
        .all(|c| c.is_ascii_alphanumeric() || b"/._-".contains(&c))
    {
        value.to_owned()
    } else {
        cli_ui::shell_quote(value)
    }
}

fn scope_directory_path(directory: &Path, directory_text: &str) -> String {
    directory
        .canonicalize()
        .ok()
        .as_deref()
        .and_then(Path::to_str)
        .unwrap_or(directory_text)
        .to_owned()
}

async fn init_directory(
    hosts: &directory_hosts::Hosts,
    o: InitAccess,
    change: &Change,
    worker: &mut impl AsyncFnMut(&'static str, Value) -> Result<Value>,
) -> Result<Value> {
    let home = hosts.home.as_path();
    let directory = hosts.directory.as_path();
    let directory_text = directory
        .to_str()
        .ok_or_else(|| Error::state("Directory is not valid Unicode."))?;
    let scope_path = scope_directory_path(directory, directory_text);
    let tui = cli_ui::interactive(change.confirm);
    let scopes = list_scopes(worker).await?;
    let environment = memnive::process_environment::read()?;
    let (previous, configured) = hosts.previous_access(home, &environment).await?;
    let own = (configured && !previous.read_scopes.is_empty()).then_some(&previous);
    let aliases = project_aliases(directory).await;
    let can_capture = hosts.can_capture;
    let mut choice = DirectoryChoice::new(directory, &scope_path, &aliases, &scopes, own, &o)?;
    let warning = directory_hosts::includes_home(home, directory)?.then_some(
        "This directory contains your home directory. These permissions apply to all projects beneath it, except independently initialized children."
    );
    let mut providers = None;
    let mut permissions = None;
    let mut customizing = false;
    let (mut access, mut plan, mut created, mut alias_changes) = loop {
        if choice.main.contains(',') {
            return Err(Error::usage(
                "Choose a Scope name without a comma for directory settings.",
            ));
        }
        let log = planned_log_name(&choice.main, &scopes)?;
        if let Some(existing) = scope_named(&scopes, &log) {
            choice.capture = existing["allowCapture"] == true;
            if let Some(requested) = o.capture
                && (requested == Capture::On) != choice.capture
            {
                let command = format!(
                    "memnive admin scope update {} --allow-capture {}",
                    shell_argument(&log),
                    requested == Capture::On
                );
                return Err(
                    Error::usage(format!("The log Scope already exists. Run {command}."))
                        .with_remediation(&command),
                );
            }
        }
        let access = choice.access(&scopes, &log)?;
        let changes = project_alias_changes(&scopes, &choice.main, &log, &scope_path, &aliases)?;
        let create: Vec<_> = [&choice.main, &log]
            .into_iter()
            .filter(|n| scope_named(&scopes, n).is_none())
            .cloned()
            .collect();
        if create.is_empty() {
            permissions = None;
        } else {
            let selected = match &providers {
                Some(selected) => selected,
                None => providers.insert(selected_providers(worker).await?),
            };
            let current = permissions
                .get_or_insert_with(|| selected.permissions(&o, create.contains(&choice.main)));
            if customizing {
                selected.customize(current, &o, change.confirm, &choice.main)?;
            }
        }
        let allowed = permissions.unwrap_or_default();
        let mut plan = json!({
            "app":hosts.app(), "directory":directory_text, "storage":hosts.storage(),
            "access":access,"capture":can_capture && !choice.read_only && choice.capture, "outcome":"planned",
            "createScopes":create.iter().map(|n| json!({
                "name":n, "allowGeneration":n == &choice.main && allowed.generation.unwrap_or(false),
                "allowEmbedding":allowed.embedding.unwrap_or(false)
            })).collect::<Vec<_>>()
        });
        if let Some(i) = create.iter().position(|n| n == &log) {
            plan["createScopes"][i]["allowCapture"] = json!(choice.capture);
        }
        if !changes.is_empty() {
            plan["aliasUpdates"] = json!(changes.iter().map(|c| json!({"scopeId":c.id,"name":c.name,"aliases":c.after,"paths":c.paths_after})).collect::<Vec<_>>());
        }
        if let Some(warning) = warning {
            plan["warning"] = json!(warning);
        }
        if tui {
            directory_review(
                hosts,
                Some(choice.review(&log, &create, allowed, !can_capture)),
                warning,
            )?;
        } else if change.confirm.interactive() && !change.dry_run {
            eprintln!("init plan:\n{}", cli_admin::format_data(&plan, ""));
        }
        if change.dry_run {
            return Ok(plan);
        }
        match directory_action(change.confirm)? {
            DirectoryAction::Apply => break (access, plan, create, changes),
            DirectoryAction::Cancel => {
                plan["outcome"] = json!("cancelled");
                return Ok(plan);
            }
            DirectoryAction::Customize => {
                customizing = true;
                let previous_main = choice.main.clone();
                choice.customize(&scopes, &o)?;
                if previous_main != choice.main {
                    permissions = None;
                }
            }
        }
    };
    if list_scopes(worker).await? != scopes {
        return Err(Error::state(
            "The Scope settings changed during review. Run init again to review current settings.",
        ));
    }
    let allowed = permissions.unwrap_or_default();
    let mut main_id = scope_named(&scopes, &choice.main).map(|s| s["scopeId"].clone());
    if created.is_empty() {
        update_project_aliases(worker, &alias_changes).await?;
    }
    for (index, name) in created.iter_mut().enumerate() {
        if *name == choice.main {
            let input = json!({
                "name": name,
                "allowGeneration": allowed.generation.unwrap_or(false),
                "allowEmbedding": allowed.embedding.unwrap_or(false)
            });
            let scope = worker("admin.scope.create", input).await?;
            main_id = Some(scope["scopeId"].clone());
        } else {
            let log = create_paired_log(
                worker,
                main_id.as_ref().expect("main scope created before log"),
                &scope_path,
                &aliases,
                allowed.embedding.unwrap_or(false),
                choice.capture,
                &alias_changes,
            )
            .await?;
            // Release the new log's bindings before restoring the original owner.
            alias_changes.push(AliasChange {
                name: name.clone(),
                id: log["scopeId"].clone(),
                before: Vec::new(),
                after: aliases.clone(),
                paths_before: Vec::new(),
                paths_after: vec![json!(scope_path)],
            });
            let log = match worker("admin.scope.show", log).await {
                Ok(log) => log,
                Err(mut cause) => {
                    restore_project_aliases(worker, &alias_changes, &mut cause).await;
                    return Err(cause);
                }
            };
            let actual = log["name"].as_str().expect("validated scope name");
            for read in &mut access.read_scopes {
                if read == name {
                    *read = actual.to_owned();
                }
            }
            access.capture_scope = (!choice.read_only).then(|| actual.to_owned());
            *name = actual.to_owned();
            plan["createScopes"][index]["name"] = json!(actual);
        }
    }
    if let Err(mut cause) = hosts.apply(true, &access, choice.capture) {
        restore_project_aliases(worker, &alias_changes, &mut cause).await;
        return Err(cause);
    }
    let import = "memnive history import --directory .";
    let dashboard = "memnive dashboard";
    let has_history = hosts
        .targets
        .iter()
        .any(|agent| crate::cli_history::supports_source(agent.name()));
    plan["outcome"] = json!("applied");
    plan["access"] = json!(access);
    let activation = hosts.init_steps();
    plan["activation"] = json!(activation.join("\n"));
    plan["nextSteps"] = if has_history {
        json!([import, dashboard])
    } else {
        json!([dashboard])
    };
    if tui {
        cli_ui::success("Directory settings applied.")?;
        if !created.is_empty() {
            cli_ui::info(&format!("Created Scopes: {}", created.join(", ")))?;
        }
        let mut steps = activation;
        steps.push(if has_history {
            format!("Past conversations: {import}, or {dashboard}")
        } else {
            dashboard.into()
        });
        cli_ui::note_lines("Next steps", &steps)?;
    }
    Ok(plan)
}

#[cfg(test)]
mod scope_pair_tests {
    use super::*;
    use crate::cli_args::Setup;
    use crate::cli_setup::worker::{embedded_admin, embedded_request, ensure_global};

    fn git_project(directory: &Path) {
        for args in [
            &["init", "--quiet"][..],
            &[
                "remote",
                "add",
                "origin",
                "https://example.invalid/team/project.git",
            ],
        ] {
            assert!(
                std::process::Command::new("git")
                    .current_dir(directory)
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            );
        }
    }

    async fn preview_notes(
        home: &Path,
        directory: &Path,
        aliases: &[Value],
        args: &[&str],
    ) -> Result<Value> {
        preview_notes_with_records(
            home,
            directory,
            aliases,
            args,
            &[json!({"adapterId":"claude-code","components":["mcp","hook"]})],
        )
        .await
    }

    async fn preview_notes_with_records(
        home: &Path,
        directory: &Path,
        aliases: &[Value],
        args: &[&str],
        records: &[Value],
    ) -> Result<Value> {
        use crate::cli_args::{Cli, Command};
        use clap::Parser;
        let args = ["memnive", "init", "--dry-run", "--json"]
            .into_iter()
            .chain(args.iter().copied());
        let Command::Setup(Setup::Init(options)) = Cli::try_parse_from(args).unwrap().command
        else {
            panic!("init arguments")
        };
        let mut hosts = directory_hosts::Hosts::prepare(home, directory, &[Agent::ClaudeCode])?;
        hosts.set_hooks(records);
        init_directory(
            &hosts,
            options.access,
            &options.change,
            &mut async |method, _| {
                if method == "admin.provider.list" {
                    return Ok(json!({"selection": {}, "items":[]}));
                }
                assert_eq!(method, "admin.scope.list");
                Ok(json!({"items":[
                    {"scopeId":"0","name":"global","aliases":[]},
                    {"scopeId":"1","name":"notes","logScopeId":"2","aliases":[]},
                    {"scopeId":"2","name":"notes-log","logOf":"1","allowCapture":true,"aliases":aliases,"paths":[{"path":home.canonicalize().unwrap().join("registered")}]}
                ]}))
            },
        )
        .await
    }

    #[tokio::test]
    async fn init_reuses_the_scope_pair_for_the_git_remote() {
        let home = tempfile::tempdir().unwrap();
        let clone = home.path().join("second-clone");
        std::fs::create_dir(&clone).unwrap();
        git_project(&clone);
        let aliases = [json!({"kind":"gitRemote","value":"example.invalid/team/project"})];
        let plan = preview_notes(home.path(), &clone, &aliases, &[])
            .await
            .unwrap();
        assert_eq!(plan["createScopes"], json!([]));
        assert_eq!(plan["aliasUpdates"][0]["name"], "notes-log");
        assert_eq!(plan["access"]["writeScope"], "notes");
        assert_eq!(plan["access"]["captureScope"], "notes-log");
        let error = preview_notes(home.path(), &clone, &aliases, &["--scope-name", "other"])
            .await
            .unwrap_err();
        assert!(error.message.contains("--scope-name 'notes'"), "{error:?}");
    }

    #[tokio::test]
    async fn init_checks_the_main_scope_name_during_dry_run() {
        let home = tempfile::tempdir().unwrap();
        let project = home.path().join("psynive");
        std::fs::create_dir(&project).unwrap();
        let plan = preview_notes(home.path(), &project, &[], &["--scope-name", "psynive"])
            .await
            .unwrap();
        assert_eq!(plan["createScopes"].as_array().unwrap().len(), 2);
        let reserved = "psynive-0123456789abcdef0123456789abcdef";
        let error = preview_notes(home.path(), &project, &[], &["--scope-name", reserved])
            .await
            .unwrap_err();
        assert_eq!(error.status, 64);
        assert!(error.message.contains("reserved"));
    }

    #[tokio::test]
    async fn init_plans_the_main_pair_and_additional_knowledge_scopes() {
        let home = tempfile::tempdir().unwrap();
        let project = home.path().join("project");
        std::fs::create_dir(&project).unwrap();
        let preview = |args| preview_notes(home.path(), &project, &[], args);
        let first = preview(&[]).await.unwrap();
        assert_eq!(
            first["access"],
            json!({"readScopes":["project","Log for project"],"writeScopes":["project"],"writeScope":"project","captureScope":"Log for project"})
        );
        assert_eq!(first["createScopes"].as_array().unwrap().len(), 2);
        let combined = preview(&[
            "--scope-name",
            "other",
            "--read-scopes",
            "global,other",
            "--write-scopes",
            "notes,other",
        ])
        .await
        .unwrap();
        assert_eq!(
            combined["access"],
            json!({"readScopes":["other","Log for other","global","notes","notes-log"],"writeScopes":["other","notes"],"writeScope":"other","captureScope":"Log for other"})
        );
        for flag in ["--read-scopes", "--write-scopes"] {
            for (name, message) in [
                (
                    "notes-log",
                    "notes-log is a conversation log. Name its Scope notes instead.",
                ),
                (
                    "missing",
                    "Use memnive init --scope-name <name> to create a Scope before choosing it for access.",
                ),
            ] {
                let error = preview_notes(home.path(), &project, &[], &[flag, name])
                    .await
                    .unwrap_err();
                assert_eq!(error.status, 64);
                assert_eq!(error.message, message);
            }
        }
    }

    #[tokio::test]
    async fn init_reuses_the_directory_pair_and_supports_read_only() {
        let home = tempfile::tempdir().unwrap();
        let project = home.path().join("registered");
        std::fs::create_dir(&project).unwrap();
        let plan = preview_notes(home.path(), &project, &[], &["--read-only"])
            .await
            .unwrap();
        assert_eq!(
            plan["access"],
            json!({"readScopes":["notes","notes-log"],"writeScopes":[]})
        );
        assert_eq!(plan["createScopes"], json!([]));
        assert_eq!(plan["capture"], false);
        assert!(plan.get("aliasUpdates").is_none());
        let error = preview_notes(home.path(), &project, &[], &["--scope-name", "other"])
            .await
            .unwrap_err();
        assert_eq!(error.status, 64);
        assert!(
            error
                .message
                .starts_with("This directory already belongs to the notes Scope pair.")
        );
    }

    #[tokio::test]
    async fn explicit_writes_reenable_a_read_only_directory() {
        let home = tempfile::tempdir().unwrap();
        let project = home.path().join("registered");
        std::fs::create_dir(&project).unwrap();
        let access = MemoryAccess {
            read_scopes: vec!["notes".into(), "notes-log".into()],
            write_scopes: vec![],
            write_scope: None,
            capture_scope: None,
        };
        directory_hosts::Hosts::prepare(home.path(), &project, &[Agent::ClaudeCode])
            .unwrap()
            .apply(true, &access, false)
            .unwrap();
        let preview = preview_notes(home.path(), &project, &[], &[])
            .await
            .unwrap();
        assert_eq!(preview["access"]["writeScopes"], json!([]));
        let preview = preview_notes(home.path(), &project, &[], &["--write-scopes", "global"])
            .await
            .unwrap();
        assert_eq!(preview["access"]["writeScopes"], json!(["notes", "global"]));
        assert_eq!(preview["access"]["writeScope"], "notes");
    }

    #[tokio::test]
    async fn failed_host_write_restores_worker_paths_for_existing_and_new_logs() {
        use crate::cli_args::{Cli, Command};
        use clap::Parser;
        for existing in [true, false] {
            let temp = tempfile::tempdir().unwrap();
            let home = temp.path();
            let directory = home.join("notes");
            std::fs::create_dir(&directory).unwrap();
            let directory = host_setup::directory(&directory).unwrap();
            let (worker, mut client) = admin_worker(home).await;
            let mut invoke =
                async |method, input| embedded_request(&mut client, method, input).await;
            let main = invoke(
                "admin.scope.create",
                json!({"name":"notes","paths":[directory]}),
            )
            .await
            .unwrap();
            let expected_paths = list_scopes(&mut invoke)
                .await
                .unwrap()
                .into_iter()
                .find(|s| s["name"] == "notes")
                .unwrap()["paths"]
                .clone();
            if existing {
                invoke("admin.scope.create", json!({"logOf":main["scopeId"]}))
                    .await
                    .unwrap();
            }
            let hosts =
                directory_hosts::Hosts::prepare(home, &directory, &[Agent::ClaudeCode]).unwrap();
            // Change the store after review so the host's revision check fails.
            memnive::platform::directories::DirectoryStore::for_home(home)
                .unwrap()
                .upsert(None, home, false, &Default::default())
                .unwrap();
            let Command::Setup(Setup::Init(options)) =
                Cli::try_parse_from(["memnive", "init", "--yes", "--json"])
                    .unwrap()
                    .command
            else {
                unreachable!()
            };
            let error = init_directory(&hosts, options.access, &options.change, &mut invoke)
                .await
                .unwrap_err();
            assert!(
                error
                    .message
                    .contains("Directory settings changed during review"),
                "{}",
                error.message
            );
            assert!(
                !error.message.contains("Restoring the previous"),
                "{}",
                error.message
            );
            let scopes = list_scopes(&mut invoke).await.unwrap();
            assert_eq!(scopes.len(), 2);
            for scope in scopes {
                if scope["name"] == "notes" {
                    assert_eq!(scope["paths"], expected_paths);
                } else {
                    assert_eq!(scope["paths"], json!([]));
                }
            }
            worker.shutdown().await.unwrap();
        }
    }

    #[test]
    fn init_review_shows_only_the_selected_scopes_and_applicable_permissions() {
        let mut choice = DirectoryChoice {
            main: "notes".into(),
            binding: None,
            read_only: false,
            capture: true,
            also_read: vec![],
            also_save: vec![],
        };
        assert_eq!(
            choice.review(
                "Log for notes",
                &["notes".into(), "Log for notes".into()],
                ScopePermissions {
                    generation: Some(false),
                    embedding: None
                },
                false
            ),
            [
                "Save memories to: notes (new)",
                "Save conversations to: log of notes (new)",
                "Also read: none",
                "Send to providers: generation off"
            ]
        );
        choice.binding = Some(Binding::GitRemote);
        choice.also_read.push("shared".into());
        choice.also_save.push("shared".into());
        assert_eq!(
            choice.review("journal", &[], ScopePermissions::default(), false),
            [
                "Save memories to: notes (matched by Git remote)",
                "Save conversations to: journal",
                "Also read: shared",
                "Also save to: shared"
            ]
        );
        choice.read_only = true;
        choice.binding = Some(Binding::Directory);
        choice.capture = false;
        choice.also_save.clear();
        assert_eq!(
            choice.review(
                "journal",
                &["journal".into()],
                ScopePermissions {
                    generation: None,
                    embedding: Some(true)
                },
                false
            ),
            [
                "Read memories from: notes (read-only)",
                "Save conversations to: off",
                "Also read: shared",
                "Send to providers: embedding on"
            ]
        );
    }

    #[tokio::test]
    async fn init_capture_uses_the_log_permission_and_connected_hooks() {
        let home = tempfile::tempdir().unwrap();
        let directory = home.path().join("project");
        std::fs::create_dir(&directory).unwrap();
        for (args, on) in [(&[][..], true), (&["--capture", "off"][..], false)] {
            let plan = preview_notes(home.path(), &directory, &[], args)
                .await
                .unwrap();
            assert_eq!(plan["createScopes"][1]["allowCapture"], on);
            assert_eq!(plan["capture"], on);
        }
        let gemini = preview_notes_with_records(
            home.path(),
            &directory,
            &[],
            &[],
            &[json!({"adapterId":"gemini","components":["mcp","hook","instructions"]})],
        )
        .await
        .unwrap();
        assert_eq!(gemini["capture"], true);
        let plan = preview_notes_with_records(
            home.path(),
            &directory,
            &[],
            &["--capture", "on"],
            &[json!({"adapterId":"claude-code","components":["mcp"]})],
        )
        .await
        .unwrap();
        assert_eq!(plan["capture"], false);
        assert!(plan["access"]["captureScope"].is_string());
        assert_eq!(plan["createScopes"][1]["allowCapture"], true);
        let err = preview_notes(
            home.path(),
            &directory,
            &[],
            &["--scope-name", "notes", "--capture", "off"],
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, 64);
        assert!(
            err.message
                .contains("memnive admin scope update notes-log --allow-capture false")
        );
    }

    async fn admin_worker(home: &Path) -> (memnive::Worker, memnive::WorkerConnection) {
        host_setup::bootstrap(home).unwrap();
        let worker = memnive::Worker::start_initialized(home, None)
            .await
            .unwrap();
        let client = embedded_admin(&worker).await.unwrap();
        (worker, client)
    }

    #[tokio::test]
    async fn install_creates_global_once_and_history_new_scope_uses_the_pair() {
        let home = tempfile::tempdir().unwrap();
        let (worker, mut client) = admin_worker(home.path()).await;
        let mut invoke = async |method, input| embedded_request(&mut client, method, input).await;
        assert!(list_scopes(&mut invoke).await.unwrap().is_empty());
        ensure_global(&mut invoke).await.unwrap();
        let initial = list_scopes(&mut invoke).await.unwrap();
        assert_eq!(initial.len(), 1);
        assert_eq!(initial[0]["name"], "global");
        ensure_global(&mut invoke).await.unwrap();
        assert_eq!(list_scopes(&mut invoke).await.unwrap(), initial);
        for (name, subdir) in [("global", "first"), ("new", "second")] {
            let path = home.path().join(subdir);
            std::fs::create_dir(&path).unwrap();
            let path = path.canonicalize().unwrap();
            let directory = path.to_str().unwrap();
            if name == "global" {
                invoke(
                    "admin.scope.update",
                    json!({"scopeId":initial[0]["scopeId"],"paths":[directory]}),
                )
                .await
                .unwrap();
            }
            let log = history_log_scope(&mut invoke, directory, name, vec![])
                .await
                .unwrap();
            let scopes = list_scopes(&mut invoke).await.unwrap();
            let main = scopes.iter().find(|s| s["name"] == name).unwrap();
            assert_eq!(main["logScopeId"], log["scopeId"]);
            let shown = invoke("admin.scope.show", log.clone()).await.unwrap();
            assert_eq!(shown["logOf"], main["scopeId"]);
            assert_eq!(shown["allowCapture"], true);
            assert_eq!(shown["paths"], json!([{"path":directory}]));
            assert_eq!(
                history_log_scope(&mut invoke, directory, name, vec![])
                    .await
                    .unwrap(),
                log
            );
        }
        assert_eq!(list_scopes(&mut invoke).await.unwrap().len(), 4);
        worker.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn init_scope_pair_creates_the_reviewed_scopes_on_the_worker() {
        use crate::cli_args::{Cli, Command};
        use clap::Parser;
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let directory = home.join("my project");
        std::fs::create_dir(&directory).unwrap();
        let directory = host_setup::directory(&directory).unwrap();
        git_project(&directory);
        let (worker, mut client) = admin_worker(home).await;
        let mut invoke = async |method, input| embedded_request(&mut client, method, input).await;
        for first in [true, false] {
            let args = if first {
                vec![
                    "memnive",
                    "init",
                    "--scope-name",
                    "psynive",
                    "--yes",
                    "--json",
                ]
            } else {
                vec![
                    "memnive",
                    "init",
                    "--scope-name",
                    "psynive",
                    "--yes",
                    "--json",
                    "--allow-generation",
                    "true",
                    "--allow-embedding",
                    "true",
                ]
            };
            let Command::Setup(Setup::Init(options)) = Cli::try_parse_from(args).unwrap().command
            else {
                panic!("init arguments")
            };
            let mut hosts =
                directory_hosts::Hosts::prepare(home, &directory, &[Agent::ClaudeCode]).unwrap();
            hosts.set_hooks(&[json!({"adapterId":"claude-code","components":["mcp","hook"]})]);
            let plan = init_directory(&hosts, options.access, &options.change, &mut invoke)
                .await
                .unwrap();
            assert_eq!(
                plan["createScopes"].as_array().unwrap().len(),
                if first { 2 } else { 0 }
            );
            assert_eq!(
                plan["nextSteps"],
                json!(["memnive history import --directory .", "memnive dashboard"])
            );
            let scopes = list_scopes(&mut invoke).await.unwrap();
            let main = scopes.iter().find(|s| s["name"] == "psynive").unwrap();
            let log = scopes
                .iter()
                .find(|s| s["scopeId"] == main["logScopeId"])
                .unwrap();
            assert_eq!(log["logOf"], main["scopeId"]);
            assert_eq!(log["allowCapture"], true);
            assert_eq!(
                plan["access"],
                json!({"readScopes":["psynive",log["name"]],"writeScopes":["psynive"],"writeScope":"psynive","captureScope":log["name"]})
            );
            for scope in [main, log] {
                assert_eq!(scope["allowGeneration"], false);
                assert_eq!(scope["allowEmbedding"], false);
                let aliases = scope["aliases"].as_array().unwrap();
                if scope == log {
                    assert_eq!(aliases.len(), 1);
                    assert_eq!(
                        scope["paths"],
                        json!([{"path":directory.canonicalize().unwrap()}])
                    );
                    assert!(aliases.contains(
                        &json!({"kind":"gitRemote","value":"example.invalid/team/project"})
                    ));
                } else {
                    assert!(aliases.is_empty());
                }
            }
        }
        worker.shutdown().await.unwrap();
    }

    #[test]
    fn init_scope_pair_embedding_defaults_and_overrides() {
        use crate::cli_args::{Cli, Command};
        use clap::Parser;
        let Command::Setup(Setup::Init(mut init)) = Cli::parse_from(["memnive", "init"]).command
        else {
            panic!("expected init");
        };
        for endpoint in [
            "http://localhost:8080",
            "http://127.0.0.1",
            "http://[::1]",
            "https://localhost.example",
        ] {
            let providers = SelectedProviders {
                generation: true,
                vector: true,
                embedding_endpoint: Some(endpoint.into()),
            };
            init.access.allow_embedding = None;
            assert_eq!(
                providers.permissions(&init.access, true).embedding,
                Some(endpoint != "https://localhost.example")
            );
            for explicit in [false, true] {
                init.access.allow_embedding = Some(explicit);
                assert_eq!(
                    providers.permissions(&init.access, true).embedding,
                    Some(explicit)
                );
            }
        }
    }

    #[test]
    fn init_scope_pair_moves_only_its_project_aliases() {
        let path = json!({"path":"/project"});
        let remote = json!({"kind":"gitRemote","value":"example.test/project"});
        let display = json!({"kind":"displayName","value":"Project"});
        let scopes = [
            json!({"scopeId":"2","name":"notes-log","aliases":[]}),
            json!({"scopeId":"1","name":"notes","paths":[path],"aliases":[display]}),
        ];
        let changes = project_alias_changes(
            &scopes,
            "notes",
            "notes-log",
            "/project",
            std::slice::from_ref(&remote),
        )
        .unwrap();
        assert_eq!(changes.len(), 2);
        assert_eq!(changes[0].after, [display]);
        assert_eq!(changes[1].after, [remote]);
        assert_eq!(changes[1].paths_after, [json!("/project")]);
        assert!(project_alias_changes(&scopes, "other", "other-log", "/project", &[]).is_err());
    }

    #[test]
    fn init_plans_a_log_name_only_until_the_worker_creates_it() {
        assert_eq!(planned_log_name("global", &[]).unwrap(), "Log for global");
        assert!(planned_log_name(&"🙂".repeat(54), &[]).is_err());
        assert!(planned_log_name(&"🙂".repeat(53), &[]).is_ok());
        let scopes = [
            json!({"scopeId":"1","name":"proj","logScopeId":"2"}),
            json!({"scopeId":"2","name":"renamed","logOf":"1"}),
        ];
        assert_eq!(planned_log_name("proj", &scopes).unwrap(), "renamed");
        assert!(planned_log_name("renamed", &scopes).is_err());
    }
}
