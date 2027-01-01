mod fork;
mod template;

use super::{Error, Result, confirm, finish, worker};
use crate::{
    cli_args::{
        Belief, Change, Confirm, Direction, Embedding, Icon, Learning, Persona, PersonaArgs,
        WorkBoundary,
    },
    cli_ui,
};
use memnive::{
    host_setup,
    platform::{
        PlatformPaths,
        persona::{self, PersonaSelection},
    },
};
use memnive_protocol::frame::{MAX_JSON_PAYLOAD_BYTES, encode_frame};
use serde_json::{Value, json};
use std::{io::Read, path::Path};

const CREATE: &str = "admin.persona.create";
const INSPECT: &str = "admin.persona.inspect";

fn inspection_directory(path: &Path) -> Result<String> {
    if path.as_os_str().is_empty() {
        return Err(Error::usage("Directory path must not be empty."));
    }
    std::env::current_dir()?
        .join(path)
        .into_os_string()
        .into_string()
        .map_err(|_| Error::usage("Directory path must be UTF-8."))
}

#[test]
fn inspection_directory_rejects_empty_paths() {
    assert!(inspection_directory(Path::new("")).is_err());
    assert!(Path::new(&inspection_directory(Path::new(".")).unwrap()).is_absolute());
}

fn local_result(
    method: &str,
    result: std::result::Result<Value, memnive_protocol::error::RpcError>,
) -> Result<Value> {
    match result {
        Ok(value) => Ok(value),
        Err(error) => worker::request_result(method, &error.response(&json!(1), None)),
    }
}

fn too_large() -> Error {
    Error::usage("The input files must fit in one 8 MiB Worker request, including JSON escaping.")
}

fn read_json(path: &Path, kind: &str) -> Result<String> {
    let mut bytes = Vec::new();
    let unreadable = || Error::usage(format!("Cannot read the {kind} file as UTF-8."));
    std::fs::File::open(path)
        .and_then(|file| {
            file.take(MAX_JSON_PAYLOAD_BYTES as u64 + 1)
                .read_to_end(&mut bytes)
        })
        .map_err(|_| unreadable())?;
    if bytes.len() > MAX_JSON_PAYLOAD_BYTES {
        return Err(too_large());
    }
    String::from_utf8(bytes).map_err(|_| unreadable())
}

fn read_icon(path: &Path) -> Result<String> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| {
            file.take(persona::MAX_ICON_BYTES as u64 + 1)
                .read_to_end(&mut bytes)
        })
        .map_err(|_| Error::usage("Cannot read the persona icon file."))?;
    if bytes.is_empty() || bytes.len() > persona::MAX_ICON_BYTES {
        return Err(Error::usage(
            "Choose a nonempty PNG, JPEG or WebP file up to 3 MiB.",
        ));
    }
    Ok(STANDARD.encode(bytes))
}

pub(super) async fn run(home: &Path, action: Persona) -> u8 {
    let read = |json| Change {
        dry_run: false,
        confirm: Confirm { json, yes: false },
    };
    let (command, change) = match &action {
        Persona::Icon(Icon::Set { change, .. }) => ("persona icon set", *change),
        Persona::Icon(Icon::Clear(args)) => ("persona icon clear", args.change),
        Persona::Direction(action) => match action {
            Direction::Show(target) => ("persona direction show", read(target.output.json)),
            Direction::Set { change, .. } => {
                ("persona direction set", read(change.target.output.json))
            }
            Direction::Clear(change) => {
                ("persona direction clear", read(change.target.output.json))
            }
            Direction::Reset(change) => {
                ("persona direction reset", read(change.target.output.json))
            }
        },
        Persona::Inspect { output, .. } => ("persona inspect", read(output.json)),
        Persona::Context { output, .. } => ("persona context", read(output.json)),
        Persona::List(output) => ("persona list", read(output.json)),
        Persona::Status(output) => ("persona status", read(output.json)),
        Persona::Embedding(action) => match action {
            Embedding::On(args) => ("persona embedding on", args.change),
            Embedding::Off(args) => ("persona embedding off", args.change),
            Embedding::Status { output, .. } => ("persona embedding status", read(output.json)),
        },
        Persona::WorkBoundary(action) => match action {
            WorkBoundary::On(args) => ("persona work-boundary on", args.change),
            WorkBoundary::Off(args) => ("persona work-boundary off", args.change),
            WorkBoundary::Status { output, .. } => {
                ("persona work-boundary status", read(output.json))
            }
        },
        Persona::Learning(learning) => match learning {
            Learning::On(args) => ("persona learning on", args.change),
            Learning::Off(args) => ("persona learning off", args.change),
            Learning::Retry(args) => ("persona learning retry", args.change),
            Learning::Status { output, .. } => ("persona learning status", read(output.json)),
        },
        Persona::Belief(Belief::List { output, .. }) => ("persona belief list", read(output.json)),
        Persona::Belief(Belief::Delete { change, .. }) => ("persona belief delete", *change),
        Persona::Delete { change, .. } => ("persona delete", *change),
        Persona::Recover { change, .. } => ("persona recover", *change),
        Persona::Export { change, .. } => ("persona export", *change),
        Persona::Fork(args) => ("persona fork", args.change),
        Persona::ForkSource { output, .. } => ("persona fork-source", read(output.json)),
        Persona::Create { change, .. } => ("persona create", *change),
        Persona::Use { change, .. } => ("persona use", *change),
        Persona::Unset { change, .. } => ("persona unset", *change),
        Persona::Off { change, .. } => ("persona off", *change),
    };
    let result = match cli_ui::start(command, change.confirm) {
        Ok(()) => apply(home, action, change).await,
        Err(error) => Err(error),
    };
    // Only the text, so that it can be saved or piped as it is.
    if command == "persona context"
        && !change.confirm.json
        && let Ok(data) = &result
    {
        use std::io::Write;
        let text = data["text"].as_str().expect("persona context text");
        // Notes already end with a line break.
        let end = if text.ends_with('\n') { "" } else { "\n" };
        return u8::from(write!(std::io::stdout(), "{text}{end}").is_err());
    }
    finish(command, change.confirm, result)
}

pub(super) async fn request(home: &Path, method: &'static str, input: Value) -> Result<Value> {
    with_worker(home, async |embedded| match embedded {
        Some(mut client) => worker::embedded_request(&mut client, method, input).await,
        None => worker::request(home, method, input, None).await,
    })
    .await
}

// Keep the short-lived Worker alive for the entire operation. If another
// Worker owns the database, the caller uses IPC instead.
async fn with_worker(
    home: &Path,
    run: impl AsyncFnOnce(Option<memnive::WorkerConnection>) -> Result<Value>,
) -> Result<Value> {
    crate::cli_worker::require_initialized(home)?;
    match memnive::Worker::start_initialized(home, None).await {
        Ok(worker) => {
            let result = match worker::embedded_admin(&worker).await {
                Ok(client) => run(Some(client)).await,
                Err(error) => Err(error),
            };
            let shutdown = worker.shutdown().await;
            let value = result?;
            shutdown?;
            Ok(value)
        }
        Err(memnive::RuntimeError::Io(error))
            if matches!(
                error.kind(),
                std::io::ErrorKind::AlreadyExists | std::io::ErrorKind::WouldBlock
            ) =>
        {
            run(None).await
        }
        Err(error) => Err(error.into()),
    }
}

fn explicit_integrations(home: &Path) -> Result<Vec<Value>> {
    let mut explicit: Vec<_> = host_setup::integrations(home)?
        .into_iter()
        .filter(|record| record["personaSelection"]["mode"] == "explicit")
        .map(|record| {
            json!({
                "integrationId":record["integrationId"],
                "adapterId":record["adapterId"],
                "personaId":record["personaSelection"]["personaId"]
            })
        })
        .collect();
    explicit.sort_unstable_by(|a, b| {
        a["integrationId"]
            .as_str()
            .cmp(&b["integrationId"].as_str())
    });
    Ok(explicit)
}

fn integration_hints(data: &mut Value, explicit: &[Value]) {
    if explicit.is_empty() {
        return;
    }
    let commands: std::collections::BTreeSet<_> = explicit
        .iter()
        .map(|record| {
            let adapter = record["adapterId"].as_str().expect("validated adapter");
            format!("memnive install --agent {adapter} --inherit-persona")
        })
        .collect();
    data["clearIntegrationOverrides"] = json!(commands);
}

fn status_hints(data: &mut Value, status: &persona::Status, explicit: &[Value]) {
    match status.source {
        persona::Source::Connection => {
            data["clearEnvironmentOverride"] = json!(if cfg!(windows) {
                "Remove-Item Env:MEMNIVE_PERSONA"
            } else {
                "unset MEMNIVE_PERSONA"
            });
        }
        persona::Source::Directory => {
            let path = status.directory.as_deref().expect("directory source");
            data["clearDirectoryOverride"] = json!(format!(
                "memnive persona unset --directory {}",
                cli_ui::shell_quote(path)
            ));
        }
        persona::Source::Home if status.effective().is_some() => {
            data["clearHomeDefault"] = json!("memnive persona off");
        }
        persona::Source::Home => {}
    }
    integration_hints(data, explicit);
}

async fn directory_selection(
    home: &Path,
    directory: &Path,
    selection: PersonaSelection,
    change: Change,
) -> Result<Value> {
    // The Worker turns the path into the key that is stored and matched.
    let directory = std::env::current_dir()?.join(directory);
    let directory = directory
        .to_str()
        .ok_or_else(|| Error::usage("Directory path must be UTF-8."))?;
    let method = "admin.persona.select";
    let mut input = json!({"directory":directory,"dryRun":true});
    match &selection {
        PersonaSelection::Explicit(id) => input["personaId"] = json!(id),
        PersonaSelection::Disabled => input["personaId"] = Value::Null,
        PersonaSelection::Inherit => {}
    }
    let mut data = request(home, method, input.clone()).await?;
    if !change.dry_run {
        let prompt = match selection {
            PersonaSelection::Inherit => {
                "Remove this directory's selection and inherit the parent or default persona setting?"
            }
            PersonaSelection::Disabled => {
                "Turn off the directory persona for this directory and below?"
            }
            PersonaSelection::Explicit(_) => "Set the persona selection for this directory?",
        };
        if !confirm(change.confirm, prompt, false)? {
            return Ok(json!({"outcome":"cancelled"}));
        }
        input["dryRun"] = json!(false);
        input["expectedConfigRevision"] = data["configRevision"].take();
        data = request(home, method, input).await?;
    }
    data["outcome"] = json!(if change.dry_run { "planned" } else { "applied" });
    if selection == PersonaSelection::Inherit {
        // Removed, as opposed to a null ID, which turns the persona off there.
        data.as_object_mut().expect("selection").remove("personaId");
        data["inherit"] = json!(true);
    } else if selection == PersonaSelection::Disabled && !change.confirm.json {
        // An unreadable integration inventory must not prevent turning a persona off.
        match explicit_integrations(home) {
            Ok(explicit) if !explicit.is_empty() => {
                data["warning"] = json!(
                    "Explicit integration personas override this directory's Off setting. Clear them and reconnect the agents."
                );
                integration_hints(&mut data, &explicit);
            }
            Ok(_) => {}
            Err(_) => {
                data["warning"] = json!(
                    "Could not check for integration overrides. Run memnive persona status to check the registered integrations."
                );
            }
        }
    }
    Ok(data)
}

async fn belief(home: &Path, action: Belief, change: Change) -> Result<Value> {
    const DELETE: &str = "admin.persona.belief.delete";
    let id = match &action {
        Belief::List { persona, .. } | Belief::Delete { persona, .. } => persona,
    };
    if !persona::valid_id(id) {
        return Err(Error::usage("Invalid persona ID."));
    }
    let Belief::Delete { belief_id, .. } = action else {
        let mut state = request(home, "admin.persona.state", json!({"personaId":id})).await?;
        return Ok(json!({"personaId":id,"beliefs":state["beliefs"].take()}));
    };
    // Preview and apply share one connection across the confirmation prompt.
    with_worker(home, async |embedded| {
        if let Some(mut client) = embedded {
            delete_belief(id, belief_id, change, async |input| {
                worker::embedded_request(&mut client, DELETE, input).await
            })
            .await
        } else {
            let mut client = crate::cli_worker::connect_admin(home).await?;
            delete_belief(id, belief_id, change, async |input| {
                worker::request_on(&mut client, DELETE, input, None).await
            })
            .await
        }
    })
    .await
}

async fn delete_belief(
    id: &str,
    belief_id: i64,
    change: Change,
    mut send: impl AsyncFnMut(Value) -> Result<Value>,
) -> Result<Value> {
    let mut input = json!({"personaId":id,"beliefId":belief_id,"dryRun":true});
    let mut plan = send(input.clone()).await?;
    if plan["replacements"].as_u64().is_some_and(|count| count > 0) {
        plan["warning"] = json!(
            "Removing replacements may let older, previously replaced beliefs take effect again."
        );
    }
    if change.dry_run {
        plan["outcome"] = json!("planned");
        return Ok(plan);
    }
    if change.confirm.interactive() {
        cli_ui::note("Belief deletion preview", &plan)?;
    }
    let prompt = format!("Delete belief {belief_id} and all listed dependents from {id}?");
    if !confirm(change.confirm, &prompt, false)? {
        return Ok(json!({"outcome":"cancelled"}));
    }
    input["dryRun"] = json!(false);
    input["expectedStateVersion"] = plan["stateVersion"].take();
    input["expectedPersonaGeneration"] = plan["personaGeneration"].take();
    let mut result = send(input).await?;
    result["outcome"] = json!("applied");
    Ok(result)
}

fn active_id(paths: &PlatformPaths, persona: Option<String>) -> Result<String> {
    if let Some(id) = persona {
        if !persona::valid_id(&id) {
            return Err(Error::usage("Invalid persona ID."));
        }
        return Ok(id);
    }
    let selection = PersonaArgs::default().selection().map_err(Error::usage)?;
    let status = persona::resolve_with_selection(paths, &std::env::current_dir()?, &selection)?;
    status
        .effective()
        .map(str::to_owned)
        .ok_or_else(|| Error::state("No persona is in use here. Check memnive persona status."))
}

async fn direction(home: &Path, paths: &PlatformPaths, action: Direction) -> Result<Value> {
    let (target, update) = match action {
        Direction::Show(target) => (target, None),
        Direction::Clear(change) => (change.target, Some(("clear", change.version, None))),
        Direction::Reset(change) => (change.target, Some(("reset", change.version, None))),
        Direction::Set { text, file, change } => {
            let statement = if let Some(path) = file {
                let mut text = String::new();
                // At most four UTF-8 bytes per scalar, plus one to detect overflow.
                const READ_LIMIT: u64 = 4 * 2000 + 1;
                std::fs::File::open(path)
                    .and_then(|file| file.take(READ_LIMIT).read_to_string(&mut text))
                    .map_err(|_| Error::usage("Cannot read the direction file as UTF-8. Use at most 2,000 characters."))?;
                text
            } else {
                text.expect("clap requires TEXT or --file")
            };
            psynive_core::Psynive::validate_learning_direction(&statement).map_err(|_| {
                Error::usage("Use 1 to 2,000 characters with nonblank text and no NUL.")
            })?;
            (
                change.target,
                Some(("set", change.version, Some(statement))),
            )
        }
    };
    let id = active_id(paths, target.persona)?;
    with_worker(home, async |mut embedded| {
        let mut send = async |method: &'static str, input| match &mut embedded {
            Some(client) => worker::embedded_request(client, method, input).await,
            None => worker::request(home, method, input, None).await,
        };
        let current = send("admin.persona.direction.show",json!({"personaId":id})).await?;
        let Some((action, version, statement)) = update else { return Ok(current) };
        let mut input = json!({"personaId":id, "action":action,
            "expectedStateVersion":version.map_or_else(|| current["stateVersion"].clone(),Value::from),
            "expectedPersonaGeneration":current["personaGeneration"]});
        if let Some(statement) = statement {
            input["statement"] = statement.into();
        }
        send("admin.persona.direction.update", input).await
    }).await
}

async fn apply(home: &Path, action: Persona, change: Change) -> Result<Value> {
    let paths = PlatformPaths::for_home(home)?;
    let terminal_action = matches!(
        action,
        Persona::Status(_)
            | Persona::List(_)
            | Persona::Unset { .. }
            | Persona::Use {
                directory: Some(_),
                ..
            }
            | Persona::Off {
                directory: Some(_),
                ..
            }
    );
    let remote = persona::remote(&paths)?;
    if remote && !terminal_action {
        let message = "This persona operation is available only in local mode.";
        return Err(Error {
            message: message.into(),
            status: 2,
            issues: vec![
                json!({"severity":"error","category":"SCOPE_DENIED","code":"SCOPE_DENIED","message":message}),
            ],
            data: Box::new(Value::Null),
        });
    }
    let outcome = if change.dry_run { "planned" } else { "applied" };
    let id = match action {
        Persona::Status(_) => {
            let directory = std::env::current_dir()?;
            let selection = PersonaArgs::default().selection().map_err(Error::usage)?;
            let status = persona::resolve_with_selection(&paths, &directory, &selection)?;
            let explicit = explicit_integrations(home)?;
            let mut data = json!({
                "selected":status.selected, "effective":status.effective(), "reason":status.reason,
                "directoryEnabled":status.directory_enabled(), "explicitIntegrations":explicit,
                "source":status.source, "personaDirectory":status.directory
            });
            if !change.confirm.json {
                status_hints(&mut data, &status, &explicit);
            }
            if status.reason == persona::Reason::Remote {
                data["serverConversation"] = json!(
                    memnive::capture::Store::for_home(home)?.server_conversation(&directory)?
                );
            }
            return Ok(data);
        }
        Persona::Direction(action) => return direction(home, &paths, action).await,
        Persona::Belief(action) => return belief(home, action, change).await,
        Persona::Delete { persona: id, .. } => {
            const METHOD: &str = "admin.persona.delete";
            if !persona::valid_id(&id) {
                return Err(Error::usage("Invalid persona ID."));
            }
            let mut plan =
                local_result(METHOD, memnive::Worker::preview_persona_delete(&paths, &id))?;
            if !change.dry_run {
                // Starting an idle Worker can deliver completed pairs. Review the
                // resulting queue before asking for confirmation, never after it.
                if plan["pendingTurns"] != 0 && (change.confirm.yes || change.confirm.interactive())
                {
                    plan = request(home, METHOD, json!({"personaId":id,"dryRun":true})).await?;
                }
                if change.confirm.interactive() {
                    cli_ui::note("Deletion preview", &plan)?;
                }
                let prompt = format!(
                    "Delete persona {id}? Archive any remaining files and permanently remove its private memory scopes, pending turns and settings?"
                );
                if !confirm(change.confirm, &prompt, false)? {
                    return Ok(json!({"outcome":"cancelled"}));
                }
                if !host_setup::initialized(home)? {
                    host_setup::bootstrap(home)?;
                }
                plan = request(
                    home,
                    METHOD,
                    json!({
                        "personaId":id, "dryRun":false,
                        "expectedConfigRevision":plan["configRevision"],
                        "expectedDeleteDigest":plan["deleteDigest"],
                    }),
                )
                .await?;
            }
            plan["outcome"] = json!(outcome);
            return Ok(plan);
        }
        Persona::Recover {
            discard_remote_save,
            discard_undeliverable,
            discard_incomplete,
            persona,
            ..
        } => {
            return recover(
                home,
                change,
                discard_remote_save,
                discard_undeliverable,
                discard_incomplete,
                persona.as_deref(),
            )
            .await;
        }
        Persona::List(_) => {
            if !remote && !host_setup::initialized(home)? && !paths.has_personas() {
                return Ok(json!({
                    "personas":[],
                    "personaDirectories":persona::directory_selections(&paths)?
                }));
            }
            let mut inventory = request(home, "admin.persona.inventory", json!({})).await?;
            let mut value = json!({"personas":inventory["personas"].take()});
            if !change.confirm.json {
                for entry in value["personas"]
                    .as_array_mut()
                    .expect("validated inventory")
                {
                    entry.as_object_mut().unwrap().remove("icon");
                }
            }
            value["personaDirectories"] = inventory["personaDirectories"].take();
            if remote {
                value["personaId"] = inventory["personaId"].take();
            }
            return Ok(value);
        }
        Persona::Embedding(action) => {
            let (action, id) = match action {
                Embedding::On(args) => ("on", args.persona),
                Embedding::Off(args) => ("off", args.persona),
                Embedding::Status { persona, .. } => ("status", persona),
            };
            return permission(
                action,
                id,
                change,
                async |input: Value| {
                    let method = "admin.persona.embedding";
                    if action == "on" && input["dryRun"] == false {
                        worker::request(home, method, input, None).await
                    } else {
                        request(home, method, input).await
                    }
                },
                |id, data| embedding_prompt(action, id, data),
            )
            .await;
        }
        Persona::WorkBoundary(action) => {
            let (action, id) = match action {
                WorkBoundary::On(args) => ("on", args.persona),
                WorkBoundary::Off(args) => ("off", args.persona),
                WorkBoundary::Status { persona, .. } => ("status", persona),
            };
            return permission(
                action,
                id,
                change,
                async |input| request(home, "admin.persona.work-boundary", input).await,
                |id, _| if action == "on" {
                    format!("In technical work, ask {id} to shape wording only and keep judgments evidence-based?")
                } else {
                    format!("Stop adding the technical work instruction for {id}? Start a new conversation to clear earlier instructions.")
                },
            ).await;
        }
        Persona::Learning(action) => {
            // A new permission or retry can outlive this CLI.
            return learning(action, change, async |input| {
                worker::request(home, "admin.persona.learning", input, None).await
            })
            .await;
        }
        Persona::Inspect {
            persona,
            query,
            hook,
            follow_up,
            prior_query,
            directory,
            ..
        } => {
            let mut input = json!({"personaId":persona});
            if hook || follow_up || !prior_query.is_empty() || directory.is_some() {
                input["mode"] = json!("hook");
            }
            if follow_up {
                input["followUp"] = json!(true);
            }
            if prior_query.len() > 20 {
                return Err(Error::usage("At most 20 prior queries are allowed."));
            }
            if !prior_query.is_empty() {
                input["priorQueries"] = json!(prior_query);
            }
            if let Some(path) = directory {
                input["directory"] = Value::String(inspection_directory(&path)?);
            }
            if let Some(query) = query {
                input["query"] = Value::String(query);
            }
            let mut report = request(home, INSPECT, input).await?;
            // The CLI reports the breakdown only, including in JSON mode.
            let fields = report.as_object_mut().expect("validated inspection");
            fields.remove("text");
            fields.remove("personaText");
            return Ok(report);
        }
        Persona::Context { persona, .. } => {
            let id = active_id(&paths, persona)?;
            let report = request(home, INSPECT, json!({"personaId":id})).await?;
            // The Hook supplies nothing when the whole context does not fit.
            let text = report["personaText"].as_str().ok_or_else(|| {
                Error::state("The persona context is too long, so the Hook supplies none.")
            })?;
            return Ok(json!({"personaId":id,"text":text}));
        }
        Persona::Export {
            persona, output, ..
        } => {
            return template::export(home, &persona, &output, change).await;
        }
        Persona::Fork(args) => return fork::run(home, *args).await,
        Persona::ForkSource {
            persona,
            kind,
            cursor,
            ..
        } => {
            let mut input = json!({"personaId":persona});
            if let Some(cursor) = cursor {
                input["cursor"] = cursor.into();
            }
            let method = if kind == "conversations" {
                "admin.persona.conversations"
            } else {
                input["kind"] = json!(if kind == "notes" {
                    "notes"
                } else {
                    "background"
                });
                "admin.persona.memories"
            };
            return request(home, method, input).await;
        }
        Persona::Icon(action) => {
            let (id, icon, verb) = match action {
                Icon::Set { persona, file, .. } => (persona, Some(read_icon(&file)?), "Set"),
                Icon::Clear(args) => (args.persona, None, "Clear"),
            };
            if !change.dry_run
                && !confirm(change.confirm, &format!("{verb} the icon for {id}?"), false)?
            {
                return Ok(json!({"outcome":"cancelled"}));
            }
            let input = json!({"personaId":id, "icon":icon, "dryRun":change.dry_run});
            let mut data = request(home, "admin.persona.icon.update", input).await?;
            if !change.confirm.json {
                data["hasIcon"] = json!(data["icon"].is_string());
                data.as_object_mut().unwrap().remove("icon");
            }
            data["outcome"] = json!(outcome);
            return Ok(data);
        }
        Persona::Create {
            persona,
            seed,
            backgrounds,
            from_template,
            icon,
            ..
        } => {
            let mut input = if let Some(path) = from_template {
                template::create_input(&persona, &path)?
            } else {
                let seed = seed.expect("clap requires --seed without --from-template");
                let mut input = json!({"personaId":persona, "seedJson": read_json(&seed, "seed")?, "dryRun": false});
                if let Some(path) = backgrounds {
                    input["backgroundsJson"] = Value::String(read_json(&path, "backgrounds")?);
                }
                input
            };
            if let Some(path) = icon {
                input["icon"] = Value::String(read_icon(&path)?);
            }
            // Size the actual create request even for previews. JSON false is one byte longer than true.
            let id = uuid::Uuid::nil();
            let envelope =
                json!({"jsonrpc":"2.0","id":id,"requestId":id,"method":CREATE,"params":input});
            encode_frame(&envelope).map_err(|_| too_large())?;
            drop(envelope);
            let mut data = local_result(CREATE, memnive::Worker::preview_persona(&paths, &input))?;
            if !change.dry_run && data["creationState"] != "alreadyComplete" {
                if change.confirm.interactive() {
                    cli_ui::note("Persona preview", &data)?;
                }
                let prompt = match data["creationState"].as_str() {
                    Some("resume") => "Resume creating this persona with the supplied files?",
                    Some("new") => "Create this persona from the supplied files?",
                    _ => "Create or resume this persona from the supplied files?",
                };
                if !confirm(change.confirm, prompt, false)? {
                    return Ok(json!({"outcome":"cancelled"}));
                }
                if !host_setup::initialized(home)? {
                    host_setup::bootstrap(home)?;
                }
                data = request(home, CREATE, input).await?;
            }
            data["outcome"] = if data["creationState"] == "alreadyComplete" {
                json!("unchanged")
            } else {
                json!(outcome)
            };
            return Ok(data);
        }
        Persona::Use {
            persona,
            directory: Some(directory),
            ..
        } => {
            // Clap requires either a persona ID or --inherit.
            let selection = persona.map_or(PersonaSelection::Inherit, PersonaSelection::Explicit);
            return directory_selection(home, &directory, selection, change).await;
        }
        Persona::Unset { directory, .. } => {
            return directory_selection(home, &directory, PersonaSelection::Inherit, change).await;
        }
        Persona::Off {
            directory: Some(directory),
            ..
        } => {
            return directory_selection(home, &directory, PersonaSelection::Disabled, change).await;
        }
        Persona::Use { persona, .. } => persona,
        Persona::Off { .. } => None,
    };
    let method = "admin.persona.select";
    let mut input = json!({"personaId":id,"dryRun":true});
    let mut data = request(home, method, input.clone()).await?;
    if !change.dry_run {
        let prompt = if id.is_some() {
            "Use this persona across all directories where memory is not stopped? They will share its conversation history and notes."
        } else {
            "Clear the home default? Directory and connection overrides will still apply."
        };
        if !confirm(change.confirm, prompt, false)? {
            return Ok(json!({"outcome":"cancelled"}));
        }
        input["dryRun"] = json!(false);
        input["expectedConfigRevision"] = data["configRevision"].take();
        data = request(home, method, input).await?;
    }
    data["outcome"] = json!(outcome);
    Ok(data)
}

async fn recover(
    home: &Path,
    change: Change,
    remote: bool,
    turns: bool,
    incomplete: bool,
    id: Option<&str>,
) -> Result<Value> {
    const METHOD: &str = "admin.persona.recover";
    let mut input = json!({"dryRun":true});
    if let Some(id) = id {
        input["personaId"] = json!(id);
    }
    let mut plan = request(home, METHOD, input.clone()).await?;
    if change.dry_run {
        return Ok(plan);
    }
    let count = plan["totalUndeliverableTurns"]
        .as_u64()
        .ok_or_else(|| Error::state("Missing recovery preview."))?;
    let targets: Vec<_> = plan["incompletePersonas"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| entry["personaId"].as_str())
        .collect();
    let has_target = if incomplete {
        !targets.is_empty()
    } else if remote {
        plan["remoteSavePending"]["present"] == true
    } else {
        turns && count > 0
    };
    if !has_target {
        plan["outcome"] = json!("unchanged");
        return Ok(plan);
    }
    input["dryRun"] = json!(false);
    let prompt = if incomplete {
        input["discardIncompletePersonas"] = json!(true);
        input["expectedIncompletePersonasDigest"] = plan["incompletePersonasDigest"].clone();
        let count = targets.len();
        let noun = if count == 1 { "persona" } else { "personas" };
        let names = targets.join(", ");
        format!(
            "Archive {count} incomplete {noun} ({names}) under discarded-personas/incomplete/ and permanently delete their private memory scopes?"
        )
    } else if remote {
        input["discardRemoteSave"] = json!(true);
        input["expectedRemoteSaveDigest"] = plan["remoteSavePending"]["digest"].clone();
        let state = if plan["remoteSavePending"]["damaged"] == true {
            "damaged "
        } else {
            ""
        };
        format!(
            "Quarantine 1 {state}pending remote save? The file keeps the message body for 24 hours before automatic cleanup. A later forget may no longer reach the saved conversation."
        )
    } else {
        input["discardUndeliverableTurns"] = json!(true);
        input["expectedUndeliverableDigest"] = plan["undeliverableDigest"].clone();
        let target = id.unwrap_or("all affected personas");
        let noun = if count == 1 { "turn" } else { "turns" };
        format!("Permanently discard {count} undeliverable {noun} for {target}?")
    };
    if change.confirm.interactive() {
        cli_ui::note("Recovery preview", &plan)?;
    }
    if !confirm(change.confirm, &prompt, false)? {
        return Ok(json!({"outcome":"cancelled"}));
    }
    let mut result = request(home, METHOD, input).await?;
    result["outcome"] = json!("applied");
    Ok(result)
}

fn embedding_prompt(action: &str, id: &str, data: &Value) -> String {
    if action == "off" {
        return format!("Stop sending backgrounds and queries for {id} to the Vector provider?");
    }
    let destination = match (data["endpoint"].as_str(), data["model"].as_str()) {
        (Some(url), Some(model)) => format!("{url} (model {model})"),
        _ => "the Vector provider and model you select later (none selected)".into(),
    };
    let count = &data["backgroundCount"];
    let entries = if count == 1 { "entry" } else { "entries" };
    format!(
        "Send the text of {count} background {entries} for {id} and every message (including inspection queries) to {destination} for embedding? Model calls incur charges."
    )
}

async fn learning(
    action: Learning,
    change: Change,
    send: impl AsyncFnMut(Value) -> Result<Value>,
) -> Result<Value> {
    let (action, id) = match action {
        Learning::On(args) => ("on", args.persona),
        Learning::Off(args) => ("off", args.persona),
        Learning::Retry(args) => ("retry", args.persona),
        Learning::Status { persona, .. } => ("status", persona),
    };
    let prompt = |id: &str, data: &Value| match action {
        "on" => {
            let model = data["model"]
                .as_str()
                .unwrap_or("the generation model you select later (none selected)");
            format!(
                "Send conversations and thoughts from all directories for {id} to {model} for learning? When set, the effective learning direction (learning_direction) is also sent during ordinary consolidation. Model calls incur charges."
            )
        }
        "off" => format!(
            "Stop learning for {id} in all directories? Old conversation text waiting for learning will be deleted."
        ),
        _ => format!("Clear learning failures and retry reflection and consolidation for {id}?"),
    };
    permission(action, id, change, send, prompt).await
}

async fn permission(
    action: &str,
    id: String,
    change: Change,
    mut send: impl AsyncFnMut(Value) -> Result<Value>,
    confirmation: impl FnOnce(&str, &Value) -> String,
) -> Result<Value> {
    let mut input = json!({"personaId":id, "action":action, "dryRun":action != "status"});
    let mut data = send(input.clone()).await?;
    if action == "status" {
        return Ok(data);
    }
    let prompt = confirmation(&id, &data);
    if change.dry_run {
        data["outcome"] = json!("planned");
        data["action"] = json!(action);
        data["confirmation"] = json!(prompt);
        return Ok(data);
    }
    if !confirm(change.confirm, &prompt, false)? {
        return Ok(json!({"outcome":"cancelled"}));
    }
    input["dryRun"] = json!(false);
    input["expectedConfigRevision"] = data["configRevision"].take();
    let mut data = send(input).await?;
    data["outcome"] = json!("applied");
    Ok(data)
}

#[test]
fn persona_embedding_confirmation_names_the_destination_model_and_materials() {
    let prompt = embedding_prompt(
        "on",
        "sky",
        &json!({
            "endpoint":"https://example.test/v1", "model":"unit5", "backgroundCount":2
        }),
    );
    for part in [
        "sky",
        "https://example.test/v1",
        "unit5",
        "text of 2 background entries",
        "every message",
        "inspection queries",
    ] {
        assert!(prompt.contains(part));
    }
}

#[tokio::test]
async fn learning_confirmation_shows_the_model_and_binds_the_reviewed_revision() {
    use crate::cli_args::PersonaChange;
    let mut change = Change {
        dry_run: true,
        confirm: Confirm {
            yes: false,
            json: true,
        },
    };
    let args = |change| PersonaChange {
        persona: "mira".into(),
        change,
    };
    let preview = async |input: Value| {
        assert_eq!(input["dryRun"], true);
        Ok(json!({"configRevision":7,"model":"gpt-6-luna","enabled":false}))
    };
    let on = learning(Learning::On(args(change)), change, preview)
        .await
        .unwrap();
    let prompt = on["confirmation"].as_str().unwrap();
    for text in [
        "conversations",
        "thoughts",
        "gpt-6-luna",
        "effective learning direction",
        "learning_direction",
        "ordinary consolidation",
        "charges",
    ] {
        assert!(prompt.contains(text));
    }
    let off = learning(Learning::Off(args(change)), change, preview)
        .await
        .unwrap();
    assert!(off["confirmation"].as_str().unwrap().contains("deleted"));
    change.dry_run = false;
    assert!(
        learning(Learning::On(args(change)), change, preview)
            .await
            .is_err()
    );
    change.confirm.yes = true;
    let mut requests = vec![];
    learning(Learning::On(args(change)), change, async |input| {
        requests.push(input);
        Ok(json!({"configRevision":7}))
    })
    .await
    .unwrap();
    assert_eq!(
        requests,
        [
            json!({"action":"on","personaId":"mira","dryRun":true}),
            json!({"action":"on","personaId":"mira","dryRun":false,"expectedConfigRevision":7})
        ]
    );
}

#[tokio::test]
async fn direction_rollback_checks_receipts_and_seeds_independently() {
    use crate::cli_update::require_standalone;
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    host_setup::bootstrap(home).unwrap();
    for id in ["plain", "directed"] {
        let mut seed = json!({"name":id,"profile":"Local","beliefs":[]});
        if id == "directed" {
            seed["learning_direction"] = json!("Learn slowly.");
        }
        request(
            home,
            CREATE,
            json!({"personaId":id,"seedJson":seed.to_string(),"dryRun":false}),
        )
        .await
        .unwrap();
        let path = home.join(format!(".memnive/personas/{id}/creation.v1.json"));
        let bytes = std::fs::read(&path).unwrap();
        let blocked = require_standalone(home, Some("0.2.4")).unwrap_err();
        assert_eq!(blocked.status, 78);
        assert!(blocked.message.contains("instanceId"));
        require_standalone(home, Some("0.2.5")).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), bytes);

        // Simulate a legacy receipt with no instance ID.
        let mut receipt: Value = serde_json::from_slice(&bytes).unwrap();
        receipt
            .as_object_mut()
            .unwrap()
            .remove("instanceId")
            .unwrap();
        std::fs::write(&path, receipt.to_string()).unwrap();
        let rollback = require_standalone(home, Some("0.2.4"));
        if id == "plain" {
            rollback.unwrap();
        } else {
            assert!(rollback.unwrap_err().message.contains("learning_direction"));
        }
    }
}

#[tokio::test]
async fn incomplete_persona_backup_guidance_survives_cli_error_translation() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    host_setup::bootstrap(home).unwrap();
    let seed = json!({"name":"mira","profile":"Local","beliefs":[]});
    request(
        home,
        CREATE,
        json!({"personaId":"mira","seedJson":seed.to_string(),"dryRun":false}),
    )
    .await
    .unwrap();
    let path = home.join(".memnive/personas/mira/creation.v1.json");
    let mut receipt: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    receipt["complete"] = json!(false);
    std::fs::write(&path, receipt.to_string()).unwrap();
    let err = request(
        home,
        "admin.backup.create",
        json!({"kind":"manual","format":"local-bundle"}),
    )
    .await
    .unwrap_err();
    assert_eq!(err.issues[0]["code"], "INVALID_ARGUMENT");
    assert!(
        err.message
            .contains("memnive persona recover --discard-incomplete --persona mira"),
        "{err:?}"
    );
}
