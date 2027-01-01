use super::{Confirmation, ExactAction, Invocation};
use crate::cli_args::{
    Admin, Agent, Backup, Change, ConfigCommand, Connect, Data, History, Knowledge, Output, Page,
    Provider, Scope, Status, Work, Worker, WorkerRestart,
    admin::{HistoryFilters, Input, InputChange, InputConfirm, WorkKind},
};
use clap::ValueEnum;
use serde_json::{Map, Value, json};
use std::{ops::ControlFlow, path::Path};

const INVALID: &str = "Invalid command arguments.";

pub(crate) struct UsageError {
    pub command: String,
    pub message: &'static str,
    pub json: bool,
}

pub(crate) type Prepared = Result<Invocation, UsageError>;
type Payload = Result<Value, &'static str>;

impl Invocation {
    fn new(
        home: &Path,
        command: impl Into<String>,
        method: &str,
        output: Output,
        input: Payload,
    ) -> Prepared {
        let command = command.into();
        let input = match input {
            Ok(input) => input,
            Err(message) => {
                return Err(UsageError {
                    command,
                    message,
                    json: output.json,
                });
            }
        };
        Ok(Self {
            command,
            method: method.into(),
            json: output.json,
            home: home.to_owned(),
            explicit_home: false,
            dry_run: input["dryRun"] == true,
            input,
            confirmation: None,
            unresolved_scope: None,
            follow_logs: false,
            prepare_selection: false,
            restart_worker: false,
        })
    }

    fn usage(&self, message: &'static str) -> UsageError {
        UsageError {
            command: self.command.clone(),
            message,
            json: self.json,
        }
    }

    fn ordinary(mut self, prompt: &str, yes: bool) -> Self {
        if !self.dry_run && self.input["mode"] != "preview" {
            self.confirmation = Some(Confirmation::Ordinary {
                prompt: prompt.into(),
                yes,
            });
        }
        self
    }

    fn preview(mut self, flag: bool) -> Self {
        self.dry_run |= flag;
        if self.dry_run {
            self.input["dryRun"] = json!(true);
        }
        self
    }

    fn exact(
        mut self,
        action: ExactAction,
        expected: Option<String>,
        provided: Option<String>,
    ) -> Self {
        let provided = provided.or_else(|| self.input[action.field()?].as_str().map(str::to_owned));
        self.confirmation = Some(Confirmation::Exact {
            action,
            expected,
            provided,
        });
        self
    }
}

fn admin_input(
    home: &Path,
    method: &str,
    request: Input,
    named: impl FnOnce() -> Payload,
) -> Prepared {
    let named_input = request.input.is_none();
    let input = request.input.map_or_else(named, Ok);
    let command = match method {
        "system.work" => "admin work status".into(),
        "admin.usage.show" | "admin.persona.usage.show" => "admin usage".into(),
        _ => method.strip_prefix("admin.provider.").map_or_else(
            || method.replace('.', " "),
            |action| format!("provider {action}"),
        ),
    };
    let command = command
        .strip_suffix(" list")
        .map_or(command.clone(), |prefix| format!("{prefix} ls"));
    Invocation::new(home, command, method, request.output, input).map(|mut inv| {
        if named_input {
            inv.unresolved_scope = ["scopeId", "logOf"]
                .into_iter()
                .find(|field| inv.input.get(*field).is_some());
        }
        inv
    })
}

fn confirmed_input(
    home: &Path,
    method: &str,
    confirm: InputConfirm,
    prompt: &str,
    named: impl FnOnce() -> Payload,
) -> Prepared {
    admin_input(home, method, confirm.request, named).map(|inv| inv.ordinary(prompt, confirm.yes))
}

pub(crate) fn status(home: &Path, args: Status) -> Prepared {
    let (command, method) = if args.diagnose {
        ("status --diagnose", "system.diagnose")
    } else {
        ("status", "system.status")
    };
    let mut inv = Invocation::new(home, command, method, args.output, Ok(scoped(args.scope)))?;
    inv.explicit_home = args.home.is_some();
    inv.unresolved_scope = inv.input.get("scopeId").map(|_| "scopeId");
    Ok(inv)
}

pub(crate) fn config(home: &Path, action: ConfigCommand) -> Prepared {
    match action {
        ConfigCommand::List(output) => Invocation::new(
            home,
            "config ls",
            "admin.config.list",
            output,
            Ok(json!({})),
        ),
        ConfigCommand::Get { key, output } => Invocation::new(
            home,
            "config get",
            "admin.config.get",
            output,
            Ok(json!({"key":key})),
        ),
        ConfigCommand::Set { key, value, change } => config_change(
            home,
            "config set",
            "admin.config.init",
            crate::cli_config::config_patch(key, &value).map(|patch| json!({"configPatch":patch})),
            change,
            "Apply configuration changes?",
        ),
        ConfigCommand::Reset(change) => config_change(
            home,
            "config reset",
            "admin.config.reset",
            Ok(json!({"dryRun":change.dry_run})),
            change,
            "Reset configuration?",
        ),
    }
}

fn config_change(
    home: &Path,
    command: &str,
    method: &str,
    input: Payload,
    change: Change,
    prompt: &str,
) -> Prepared {
    Invocation::new(
        home,
        command,
        method,
        Output {
            json: change.confirm.json,
        },
        input,
    )
    .map(|inv| {
        inv.preview(change.dry_run)
            .ordinary(prompt, change.confirm.yes)
    })
}

const CLAUDE_PROMPT: &str = "Apply Claude Code integration changes? Hooks apply immediately, including to running sessions. MCP applies in a new session or after reconnecting with /mcp.";
const INTEGRATION_PROMPT: &str =
    "Apply integration changes and trust the installed Memnive Hooks (if included)?";
const GEMINI_PROMPT: &str = "Apply Gemini CLI integration changes?";

fn integration_id(home: &Path, agent: Agent, command: &str, json: bool) -> ControlFlow<u8, Value> {
    let records = match memnive::host_setup::integrations(home) {
        Ok(records) => records,
        Err(error) => {
            return ControlFlow::Break(crate::cli_setup::finish(
                command,
                crate::cli_args::Confirm { yes: false, json },
                Err(error.into()),
            ));
        }
    };
    let name = agent.name();
    if let Some(record) = records.iter().find(|record| record["adapterId"] == name) {
        return ControlFlow::Continue(record["integrationId"].clone());
    }
    let install = format!("memnive install --agent {name}");
    let issue = json!({
        "severity":"error", "category":"NOT_FOUND", "code":"NOT_FOUND",
        "message":format!("No integration is registered for {name}. Run {install}."),
        "details":{"integrationReason":"INTEGRATION_NOT_FOUND"},
        "remediationCommand":install
    });
    super::output(
        command,
        &uuid::Uuid::now_v7().to_string(),
        &Value::Null,
        &[issue],
        json,
        "error",
    );
    ControlFlow::Break(2)
}

pub(crate) fn connect(home: &Path, action: Connect) -> ControlFlow<u8, Prepared> {
    ControlFlow::Continue(match action {
        Connect::PrintConfig { .. } => unreachable!("handled before home resolution"),
        Connect::List { page, output } => Invocation::new(
            home,
            "connect ls",
            "admin.integration.list",
            output,
            Ok(page_input(page)),
        ),
        Connect::Test {
            agent,
            output,
        } => Invocation::new(
            home,
            "connect test",
            "admin.integration.test",
            output,
            Ok(json!({"integrationId":integration_id(home, agent, "connect test", output.json)?})),
        ),
        Connect::Update(args) => {
            let (action, component) = match (args.add_component, args.remove_component) {
                (Some(component), None) => ("add", component),
                (None, Some(component)) => ("remove", component),
                _ => unreachable!("clap requires exactly one component action"),
            };
            let id = integration_id(home, args.agent, "connect update", args.change.confirm.json)?;
            let input = json!({"integrationId":id,"component":enum_json(&component),"action":action});
            Invocation::new(
                home,
                "connect update",
                "admin.integration.update",
                Output {
                    json: args.change.confirm.json,
                },
                Ok(input),
            )
            .map(|inv| {
                inv.preview(args.change.dry_run).ordinary(
                    match args.agent {
                        Agent::Gemini => GEMINI_PROMPT,
                        Agent::ClaudeCode if action == "add" && !args.change.dry_run => {
                            CLAUDE_PROMPT
                        }
                        Agent::ClaudeCode => "Apply Claude Code integration changes?",
                        Agent::Agy => "Apply Antigravity CLI integration changes?",
                        Agent::Codex => INTEGRATION_PROMPT,
                    },
                    args.change.confirm.yes,
                )
            })
        }
        Connect::Remove {
            agent,
            change,
        } => Invocation::new(
            home,
            "connect remove",
            "admin.integration.remove",
            Output {
                json: change.confirm.json,
            },
            Ok(json!({"integrationId":integration_id(home, agent, "connect remove", change.confirm.json)?,"dryRun":change.dry_run})),
        )
        .map(|inv| inv.ordinary("Apply integration remove changes?", change.confirm.yes)),
    })
}

pub(crate) fn worker(home: &Path, action: Worker) -> Prepared {
    match action {
        Worker::ClearCache(request) => Invocation::new(
            home,
            "worker clear-cache",
            "admin.search.cache.clear",
            request.output,
            Ok(request.input.unwrap_or_else(|| json!({}))),
        ),
        Worker::Status(output) => Invocation::new(
            home,
            "worker status",
            "admin.worker.status",
            output,
            Ok(json!({})),
        ),
        Worker::Start(confirm) => Invocation::new(
            home,
            "worker start",
            "admin.worker.start",
            Output { json: confirm.json },
            Ok(json!({})),
        )
        .map(|inv| inv.ordinary("Start worker?", confirm.yes)),
        Worker::Stop(stop) => worker_stop(home, stop.restart, stop.force, false),
        Worker::Restart(restart) => worker_stop(home, restart, false, true),
        Worker::Logs(args) => {
            let mut input = page_input(args.page);
            optional(&mut input, "since", args.since);
            optional(&mut input, "level", args.level);
            Invocation::new(
                home,
                "worker logs",
                "admin.worker.logs",
                args.output,
                Ok(input),
            )
            .map(|mut inv| {
                inv.follow_logs = args.follow;
                inv
            })
        }
    }
}

fn worker_stop(home: &Path, args: WorkerRestart, force: bool, restart: bool) -> Prepared {
    let mut input = json!({});
    optional(
        &mut input,
        "timeoutMilliseconds",
        args.timeout
            .map(|value| u64::try_from(value.as_millis()).expect("bounded worker timeout")),
    );
    if force {
        input["force"] = json!(true);
    }
    let (command, prompt) = if restart {
        ("worker restart", "Restart worker?")
    } else {
        ("worker stop", "Stop worker?")
    };
    Invocation::new(
        home,
        command,
        "admin.worker.stop",
        Output {
            json: args.confirm.json,
        },
        Ok(input),
    )
    .map(|mut inv| {
        inv.restart_worker = restart;
        inv.ordinary(prompt, args.confirm.yes)
    })
}

fn knowledge_change(
    home: &Path,
    method: &str,
    mut input: Value,
    change: Change,
    prompt: &str,
) -> Prepared {
    let request = Input {
        input: None,
        output: Output {
            json: change.confirm.json,
        },
    };
    // Both paths start with a Worker preview. Only a dry run ends there.
    input["mode"] = json!("preview");
    let mut inv = admin_input(home, method, request, || Ok(input))?;
    inv.dry_run = change.dry_run;
    inv.confirmation = (!inv.dry_run).then(|| Confirmation::Ordinary {
        prompt: prompt.into(),
        yes: change.confirm.yes,
    });
    Ok(inv)
}

fn knowledge(home: &Path, action: Knowledge) -> Prepared {
    match action {
        Knowledge::Outdated { scope, request } => {
            admin_input(home, "admin.knowledge.outdated", request, || {
                Ok(scoped(scope))
            })
        }
        Knowledge::Sessions { scope, list } => {
            admin_input(home, "admin.knowledge.sessions", list.request, || {
                let mut input = page_input(list.page);
                input["scopeId"] = json!(required(scope)?);
                Ok(input)
            })
        }
        Knowledge::Rebuild {
            scope,
            all,
            session,
            change,
        } => {
            let sessions = if all {
                json!({"all":true})
            } else {
                json!({"ids":session})
            };
            knowledge_change(
                home,
                "admin.knowledge.rebuild",
                json!({"scopeId":scope,"sessions":sessions}),
                change,
                "Remove existing knowledge for these sessions and queue regeneration?",
            )
        }
        Knowledge::Rejudge { scope, change } => knowledge_change(
            home,
            "admin.knowledge.rejudge",
            json!({"scopeId":scope}),
            change,
            "Queue Entity comparisons again for this Scope?",
        ),
        Knowledge::Delete {
            scope,
            confirm,
            request,
        } => admin_input(home, "admin.knowledge.delete", request, || {
            Ok(json!({"scopeId":required(scope)?}))
        })
        .map(|inv| inv.exact(ExactAction::DeleteKnowledge, None, confirm)),
    }
}

pub(crate) fn admin(home: &Path, action: Admin) -> Prepared {
    match action {
        Admin::Scope(action) => scope(home, action),
        Admin::Backup(action) => backup(home, action),
        Admin::Data(action) => data(home, action),
        Admin::Knowledge(action) => knowledge(home, action),
        Admin::Work(Work::Status { scope, request }) => {
            admin_input(home, "system.work", request, || Ok(scoped(scope)))
        }
        Admin::Work(Work::Retry {
            kind,
            scope,
            stage,
            target_id,
            selected,
            confirm,
        }) => {
            let prompt = if confirm
                .request
                .input
                .as_ref()
                .map_or(matches!(kind, Some(WorkKind::Vector)), |input| {
                    input["kind"] == "vector"
                }) {
                "Clear Vector failures for this target across all Scopes?"
            } else {
                "Clear generation failures for this Scope and stage?"
            };
            confirmed_input(home, "admin.work.retry", confirm, prompt, || {
                Ok(match (kind, scope, stage, target_id, selected) {
                    (Some(WorkKind::Llm), Some(scope), Some(stage), None, false) => {
                        json!({"kind":"llm","scopeId":scope,"stage":enum_json(&stage)})
                    }
                    (Some(WorkKind::Vector), None, None, None, true) => {
                        json!({"kind":"vector","confirmAllScopes":true})
                    }
                    (Some(WorkKind::Vector), None, None, Some(id), false) => {
                        json!({"kind":"vector","targetId":id,"confirmAllScopes":true})
                    }
                    _ => {
                        return Err(
                            "Choose --kind llm with --scope and --stage, or --kind vector with --target-id or --selected.",
                        );
                    }
                })
            })
        }
        Admin::Usage {
            scope,
            persona,
            from,
            to,
            request,
        } => {
            let is_persona = request
                .input
                .as_ref()
                .map_or(persona.is_some(), |input| input.get("personaId").is_some());
            if is_persona {
                admin_input(home, "admin.persona.usage.show", request, || {
                    target_period("personaId", persona, from, to)
                })
            } else {
                admin_input(home, "admin.usage.show", request, || {
                    target_period("scopeId", scope, from, to)
                })
            }
        }
    }
}

pub(crate) async fn history(home: &Path, action: History) -> ControlFlow<u8, Prepared> {
    ControlFlow::Continue(match action {
        History::Scan { filters, request } => {
            let output = request.output;
            let input = crate::cli_history::prepare_scan(home, &filters, request)?;
            Invocation::new(
                home,
                "history scan",
                "admin.history.scan",
                output,
                Ok(input),
            )
        }
        History::Import(args) => {
            let (mode, input) = crate::cli_history::prepare_import(home, args).await?;
            Invocation::new(
                home,
                "history import",
                "admin.history.import",
                Output { json: mode.json },
                Ok(input),
            )
            .map(|inv| inv.ordinary("Import the selected history?", mode.yes))
        }
    })
}

fn scope(home: &Path, action: Scope) -> Prepared {
    match action {
        Scope::Create {
            name,
            log_of,
            aliases,
            confirm,
        } => {
            let inv = confirmed_input(
                home,
                "admin.scope.create",
                confirm,
                "Create this Scope?",
                || {
                    if log_of.is_some() {
                        return Ok(json!({"logOf":required(log_of)?}));
                    }
                    let mut input = json!({"name":required(name)?});
                    scope_aliases_and_paths(&mut input, aliases)?;
                    Ok(input)
                },
            )?;
            if inv.input.get("logOf").is_some()
                && inv.input.as_object().is_some_and(|input| input.len() > 1)
            {
                return Err(inv.usage("Pass only logOf to create a log Scope."));
            }
            Ok(inv)
        }
        Scope::List(args) => admin_input(home, "admin.scope.list", args.request, || {
            Ok(page_input(args.page))
        }),
        Scope::Show { scope, request } => admin_input(home, "admin.scope.show", request, || {
            Ok(json!({"scopeId":required(scope)?}))
        }),
        Scope::Update {
            scope,
            name,
            aliases,
            allow_capture,
            allow_generation,
            allow_embedding,
            confirm,
        } => {
            let inv = admin_input(home, "admin.scope.update", confirm.request, || {
                let mut input = json!({"scopeId":required(scope)?});
                optional(&mut input, "name", name.filter(|name| !name.is_empty()));

                scope_aliases_and_paths(&mut input, aliases)?;
                optional(&mut input, "allowCapture", allow_capture);
                optional(&mut input, "allowGeneration", allow_generation);
                optional(&mut input, "allowEmbedding", allow_embedding);
                Ok(input)
            })?;
            let prompt = if inv.input.get("allowGeneration").is_some()
                || inv.input.get("allowEmbedding").is_some()
            {
                "Change permissions to send this Scope's records to the selected providers? Revoking permission cannot recall content already sent."
            } else {
                "Apply Scope changes?"
            };
            Ok(inv.ordinary(prompt, confirm.yes))
        }
        Scope::Delete {
            scope,
            confirm,
            dry_run,
            request,
        } => {
            let mut inv = admin_input(home, "admin.scope.delete", request, || {
                Ok(json!({"scopeId":required(scope)?}))
            })?;
            inv.dry_run |= dry_run;
            if inv.dry_run {
                inv.method = "admin.scope.delete.preview".into();
                let fields = inv.input.as_object_mut().expect("object input");
                fields.remove("confirmedName");
                fields.remove("expectedConfigRevision");
                fields.remove("expectedLogScopeId");
                Ok(inv)
            } else {
                Ok(inv.exact(ExactAction::DeleteScope, None, confirm))
            }
        }
    }
}

pub(crate) async fn provider(home: &Path, action: Provider) -> ControlFlow<u8, Prepared> {
    ControlFlow::Continue(match action {
        Provider::Update(args) => {
            return ControlFlow::Break(crate::cli_provider::update(home, *args).await);
        }
        Provider::Add(args) => {
            return ControlFlow::Break(crate::cli_provider::add(home, *args).await);
        }
        Provider::List(args) => admin_input(home, "admin.provider.list", args.request, || {
            Ok(page_input(args.page))
        }),
        Provider::Select {
            generation,
            vector,
            change,
        } => provider_select(home, generation, vector, change),
        Provider::Test {
            provider_id,
            request,
        } => provider_test(home, provider_id, request),
        Provider::Remove {
            provider_id,
            confirm,
        } => confirmed_input(
            home,
            "admin.provider.remove",
            confirm,
            "Apply provider remove changes?",
            || Ok(json!({"providerId":required(provider_id)?})),
        ),
    })
}

fn provider_select(
    home: &Path,
    generation: Option<String>,
    vector: Option<String>,
    change: InputChange,
) -> Prepared {
    let explicit = change.confirm.request.input.is_some();
    let mut inv = admin_input(
        home,
        "admin.provider.select",
        change.confirm.request,
        || {
            let selection = |value: String| {
                if value == "none" {
                    Value::Null
                } else {
                    json!(value)
                }
            };
            let mut input = json!({});
            optional(
                &mut input,
                "generation",
                generation.filter(|s| !s.is_empty()).map(selection),
            );
            optional(
                &mut input,
                "vector",
                vector.filter(|s| !s.is_empty()).map(selection),
            );
            if input == json!({}) {
                return Err("Specify --generation or --vector (use none to clear a selection).");
            }
            Ok(input)
        },
    )?;
    inv.prepare_selection = !explicit;
    inv.dry_run |= change.dry_run;
    if explicit && inv.dry_run && inv.input["mode"] != "preview" {
        return Err(inv.usage("Use a preview request with --dry-run."));
    }
    let mut prompt = String::from(
        "Apply provider selection? Changing the Vector target removes its previous Vectors.",
    );
    if inv.input["generation"].is_string() {
        prompt.push(' ');
        prompt.push_str(crate::cli_provider::LEARNING_NOTICE);
    }
    if inv.input["vector"].is_string() {
        prompt.push(' ');
        prompt.push_str(crate::cli_provider::EMBEDDING_NOTICE);
    }
    Ok(inv.ordinary(&prompt, change.confirm.yes))
}

pub(crate) fn provider_test(home: &Path, provider_id: Option<String>, request: Input) -> Prepared {
    admin_input(home, "admin.provider.test", request, || {
        Ok(json!({"providerId":required(provider_id)?}))
    })
}

fn backup(home: &Path, action: Backup) -> Prepared {
    match action {
        Backup::Create { confirm } => confirmed_input(
            home,
            "admin.backup.create",
            confirm,
            "Create a backup that may contain private conversation originals?",
            || Ok(json!({"kind":"manual"})),
        ),
        Backup::List(args) => admin_input(home, "admin.backup.list", args.request, || {
            Ok(page_input(args.page))
        }),
        Backup::Show { backup_id, request } => {
            admin_input(home, "admin.backup.show", request, || {
                Ok(json!({"backupId":required(backup_id)?}))
            })
        }
        Backup::Delete { backup_id, confirm } => confirmed_input(
            home,
            "admin.backup.delete",
            confirm,
            "Apply backup delete changes?",
            || Ok(json!({"backupId":required(backup_id)?})),
        ),
        Backup::Restore {
            backup_id,
            confirm,
            abandon,
            discard_personas,
            change,
        } => {
            let mut inv =
                admin_input(home, "admin.backup.restore", change.confirm.request, || {
                    if abandon {
                        Ok(json!({"abandon":true}))
                    } else {
                        Ok(json!({"backupId":required(backup_id)?}))
                    }
                })?
                .preview(change.dry_run);
            if discard_personas {
                if inv.input.get("abandon").is_some() {
                    return Err(inv.usage("--discard-personas cannot be used with --abandon."));
                }
                inv.method = "admin.persona.discard".into();
            }
            if inv.input["abandon"] == true {
                Ok(inv.ordinary("Abandon the interrupted restore?", change.confirm.yes))
            } else if change.confirm.yes {
                Err(inv.usage("--yes is for abandoning an interrupted restore. Use --confirm to confirm a Backup ID."))
            } else if inv.dry_run {
                Ok(inv)
            } else {
                let expected = inv.input["backupId"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| inv.usage(INVALID))?
                    .to_owned();
                let action = if discard_personas {
                    ExactAction::DiscardPersonas
                } else {
                    ExactAction::RestoreBackup
                };
                Ok(inv.exact(action, Some(expected), confirm))
            }
        }
    }
}

fn data(home: &Path, action: Data) -> Prepared {
    match action {
        Data::Export {
            scope,
            output,
            request,
        } => admin_input(home, "admin.data.export", request, || {
            Ok(
                json!({"scopeId":required(scope)?,"destination":absolute_path(&output.ok_or(INVALID)?)?}),
            )
        }),
        Data::Import {
            file,
            mapping,
            change,
        } => {
            let inv = admin_input(home, "admin.data.import", change.confirm.request, || {
                let mappings = match mapping.filter(|path| !path.as_os_str().is_empty()) {
                    Some(path) => serde_json::from_slice(
                        &std::fs::read(path).map_err(|_| "Cannot read Scope mapping file.")?,
                    ).map_err(|_| "Scope mapping file must map source Scope IDs to destination Scope IDs.")?,
                    None => json!({}),
                };
                Ok(json!({"source":absolute_path(&file.ok_or(INVALID)?)?,"scopeMappings":mappings}))
            })?;
            Ok(inv
                .preview(change.dry_run)
                .ordinary("Import data?", change.confirm.yes))
        }
        Data::Purge {
            scope,
            from,
            to,
            confirm,
            dry_run,
            request,
        } => {
            let mut inv = admin_input(home, "admin.data.purge", request, || {
                target_period("scopeId", scope, from, to)
            })?
            .preview(dry_run);
            if inv.dry_run {
                if inv.input.get("confirmedScopeId").is_none() {
                    inv.input["confirmedScopeId"] = inv.input["scopeId"].clone();
                }
                Ok(inv)
            } else {
                let id = inv.input["scopeId"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| inv.usage(INVALID))?;
                let expected = (confirm.is_none() && inv.input["confirmedScopeId"].is_string())
                    .then(|| id.to_owned());
                Ok(inv.exact(ExactAction::PurgeData, expected, confirm))
            }
        }
    }
}

pub(crate) fn history_scan(filters: &HistoryFilters) -> Payload {
    let mut input = json!({"version":3});
    if !filters.sources.is_empty() {
        input["sources"] = json!(filters.sources);
    }
    if let Some(directory) = &filters.directory {
        input["directory"] = json!(absolute_path(directory)?);
    }
    for (source, root) in [
        ("codex", &filters.codex_root),
        ("claude-code", &filters.claude_code_root),
        ("agy", &filters.agy_root),
    ] {
        if let Some(root) = root {
            input["roots"][source] = json!(absolute_path(root)?);
        }
    }
    Ok(input)
}

fn absolute_path(path: &Path) -> Result<String, &'static str> {
    if path.as_os_str().is_empty() {
        return Err("Path must not be empty.");
    }
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|_| "Invalid path.")?
            .join(path)
    };
    path.into_os_string()
        .into_string()
        .map_err(|_| "Invalid path.")
}

pub(crate) fn history_mappings(text: &str) -> Payload {
    struct Mappings;
    impl<'de> serde::de::Visitor<'de> for Mappings {
        type Value = Value;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("scope mappings")
        }

        fn visit_map<A: serde::de::MapAccess<'de>>(self, mut access: A) -> Result<Value, A::Error> {
            let mut values = Map::new();
            while let Some((key, value)) = access.next_entry::<String, Option<String>>()? {
                let value = value.map_or(Value::Null, Value::String);
                if values.get(&key).is_some_and(|previous| *previous != value) {
                    return Err(serde::de::Error::custom("Conflicting history destinations"));
                }
                values.insert(key, value);
            }
            Ok(Value::Object(values))
        }
    }
    use serde::de::Deserializer;
    let mut parser = serde_json::Deserializer::from_str(text);
    let value = parser
        .deserialize_map(Mappings)
        .map_err(|_| "History mappings must be an object of Scope IDs or null.")?;
    parser.end().map_err(|_| "Invalid history mapping.")?;
    Ok(value)
}

fn required(input: Option<String>) -> Result<String, &'static str> {
    input.filter(|s| !s.is_empty()).ok_or(INVALID)
}

fn scoped(scope: Option<String>) -> Value {
    let mut input = json!({});
    optional(&mut input, "scopeId", scope.filter(|id| !id.is_empty()));
    input
}

fn target_period(
    field: &str,
    target: Option<String>,
    from: Option<String>,
    to: Option<String>,
) -> Payload {
    let mut input = json!({(field):required(target)?});
    if from.is_some() || to.is_some() {
        let mut period = json!({});
        optional(&mut period, "from", from);
        optional(&mut period, "to", to);
        input["period"] = period;
    }
    Ok(input)
}

fn page_input(page: Page) -> Value {
    let mut input = json!({});
    optional(&mut input, "limit", page.limit);
    optional(&mut input, "cursor", page.cursor);
    input
}

fn optional(input: &mut Value, field: &str, value: Option<impl Into<Value>>) {
    if let Some(value) = value {
        input[field] = value.into();
    }
}

fn scope_aliases_and_paths(
    input: &mut Value,
    args: crate::cli_args::admin::Aliases,
) -> Result<(), &'static str> {
    for (field, value, error) in [
        ("aliases", args.aliases, "Aliases must be a JSON array."),
        ("paths", args.paths, "Paths must be a JSON array."),
    ] {
        if let Some(value) = value {
            input[field] = serde_json::from_str(&value).map_err(|_| error)?;
        }
    }
    Ok(())
}

fn enum_json(value: &impl ValueEnum) -> Value {
    json!(value.to_possible_value().expect("visible value").get_name())
}
