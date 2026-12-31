//! One command, one live Worker connection and one validated JSON response.
use super::{
    cli_args::{PersonaArgs, ScopeArgs, Tool, ToolContext},
    cli_mcp,
};
use memnive::mcp::{ConnectionOptions, McpServer, WorkerRejection};
use memnive_protocol::{
    access::{MemoryAccess, PersonaSelection},
    contract,
};
use serde_json::{Value, json};
use std::{collections::HashMap, ffi::OsString, io, path::Path};

fn failure(code: &str, message: &str, retryable: bool) -> Value {
    json!({"ok":false,"error":{"code":code,"message":message,"retryable":retryable}})
}

fn invalid(message: impl AsRef<str>) -> Value {
    failure("INVALID_ARGUMENT", message.as_ref(), false)
}

fn unavailable() -> Value {
    failure(
        "WORKER_UNAVAILABLE",
        "The memory worker is unavailable.",
        true,
    )
}

fn connection_error(error: &io::Error) -> Value {
    if let Some(rejection) = error
        .get_ref()
        .and_then(|e| e.downcast_ref::<WorkerRejection>())
    {
        return rejection.cui_error();
    }
    if let Some(denied) = super::cli_setup::Error::worker_access_denied(error) {
        return failure("FAILED_PRECONDITION", &denied.message, false);
    }
    unavailable()
}

fn grants(
    scopes: ScopeArgs,
    selection: &PersonaArgs,
    environment: &HashMap<String, OsString>,
) -> Result<(Option<MemoryAccess>, PersonaSelection), String> {
    let explicit = cli_mcp::explicit_access(scopes, environment)?;
    let persona =
        match selection.resolve(environment.get("MEMNIVE_PERSONA").map(OsString::as_os_str))? {
            PersonaSelection::Inherit if explicit.is_some() => PersonaSelection::Disabled,
            selection => selection,
        };
    Ok((explicit, persona))
}

async fn connect(home: &Path, context: ToolContext) -> Result<McpServer, Value> {
    if let Some(source) = &context.source {
        memnive::capture::validate_tool_source(source).map_err(invalid)?;
    }
    let (explicit, persona) =
        grants(context.scopes, &context.selection, &cli_mcp::environment()).map_err(invalid)?;
    let directory = context
        .dir
        .map_or_else(std::env::current_dir, std::path::absolute)
        .and_then(|dir| {
            dir.to_str().ok_or(io::ErrorKind::InvalidInput)?;
            memnive::host_setup::directory(&dir)
        })
        .map_err(|_| invalid("Invalid working directory."))?;
    if !memnive::host_setup::initialized(home).map_err(|_| {
        failure(
            "FAILED_PRECONDITION",
            "Could not verify Memnive initialization.",
            false,
        )
    })? {
        return Err(failure(
            "FAILED_PRECONDITION",
            &memnive::host_setup::NotInitialized.to_string(),
            false,
        ));
    }
    let access = match explicit {
        Some(access) => access,
        None => {
            memnive::directory_settings::read_for_tools(home, &directory)
                .await
                .map_err(|error| {
                    failure(
                        "FAILED_PRECONDITION",
                        memnive::directory_settings::tool_error_message(&error),
                        false,
                    )
                })?
                .access
        }
    };
    let options = ConnectionOptions {
        conversations: None,
        persona,
        has_hooks: false,
        project_path: directory,
        connection: "directory".into(),
        session: None,
        access,
        admin: false,
    };
    super::cli_worker::connect_for_tools(home, options, context.source.as_deref())
        .await
        .map_err(|error| connection_error(&error))
}

async fn execute(home: &Path, tool: Tool) -> Result<Value, Value> {
    match tool {
        Tool::List(context) => Ok(connect(home, context).await?.cui_list().await),
        Tool::Call {
            tool_name,
            json,
            context,
        } => {
            let bytes = if let Some(text) = json {
                text.into_bytes()
            } else {
                cli_mcp::read_input_bytes().await.map_err(|error| {
                    if error.kind() == io::ErrorKind::InvalidInput {
                        failure("PAYLOAD_TOO_LARGE", "Input exceeds 8 MiB.", false)
                    } else {
                        invalid("Could not read JSON from stdin.")
                    }
                })?
            };
            let input =
                serde_json::from_slice(&bytes).map_err(|_| invalid("Invalid JSON input."))?;
            Ok(connect(home, context)
                .await?
                .cui_call(&tool_name, input)
                .await)
        }
    }
}

fn finish(list: bool, mut output: Value) -> u8 {
    let schema = if list {
        contract::cui_tools_list()
    } else {
        contract::cui_tool_call()
    };
    if !schema.is_valid(&output) {
        output = failure("INTERNAL", "Invalid tool output.", false);
    }
    let status = u8::from(output["ok"] != true);
    let result = super::terminal_write(io::stdout().lock(), format_args!("{output}\n"));
    super::finish_stdout_with_status(result, status);
    status
}

pub(super) fn home_failure(tool: &Tool) -> u8 {
    finish(
        matches!(tool, Tool::List(_)),
        failure("FAILED_PRECONDITION", "Home directory unavailable.", false),
    )
}

pub(super) fn argument_failure(command: &str, error: &clap::Error) -> u8 {
    use clap::error::{ContextKind, ErrorKind};

    // Keep clap's summary and argument name without echoing a JSON payload,
    // arbitrary positional values, terminal escapes or the multiline usage.
    let summary = error
        .kind()
        .as_str()
        .unwrap_or("Invalid command arguments.");
    let argument = error.get(ContextKind::InvalidArg).map(ToString::to_string);
    let message = match argument {
        Some(arg)
            if arg.len() <= 128
                && (error.kind() != ErrorKind::UnknownArgument || arg.starts_with('-'))
                && arg
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_ <>".contains(&b)) =>
        {
            format!("{summary} ({arg})")
        }
        _ => summary.to_owned(),
    };
    finish(command == "tool list", invalid(message))
}

pub(super) async fn run(home: &Path, tool: Tool) -> u8 {
    let list = matches!(tool, Tool::List(_));
    finish(
        list,
        execute(home, tool)
            .await
            .unwrap_or_else(std::convert::identity),
    )
}

#[test]
fn persona_context_is_a_valid_tool_name_before_live_grant_checks() {
    use super::cli_args::{Cli, Command};
    use clap::Parser;

    let cli = Cli::try_parse_from(["memnive", "tool", "call", "memory_persona_context"]).unwrap();
    let Command::Tool(Tool::Call { tool_name, .. }) = cli.command else {
        unreachable!()
    };
    assert_eq!(tool_name, "memory_persona_context");
}

#[test]
fn explicit_scopes_require_explicit_persona_selection() {
    use super::cli_args::{Cli, Command};
    use clap::Parser;

    let resolve = |args: &[&str], vars: &[(&str, &str)]| {
        let cli = Cli::try_parse_from(["memnive", "tool", "list"].iter().chain(args)).unwrap();
        let Command::Tool(Tool::List(context)) = cli.command else {
            unreachable!()
        };
        let env = vars.iter().map(|&(k, v)| (k.into(), v.into())).collect();
        grants(context.scopes, &context.selection, &env).unwrap().1
    };
    let work = &["--read-scopes", "work"];
    let env = &[("MEMNIVE_READ_SCOPES", "work")];
    let mira = PersonaSelection::Explicit("mira".into());
    assert_eq!(resolve(&[], &[]), PersonaSelection::Inherit);
    assert_eq!(resolve(work, &[]), PersonaSelection::Disabled);
    assert_eq!(resolve(&[], env), PersonaSelection::Disabled);
    assert_eq!(
        resolve(&[], &[("MEMNIVE_CAPTURE_SCOPE", "")]),
        PersonaSelection::Disabled
    );
    assert_eq!(resolve(work, &[("MEMNIVE_PERSONA", "mira")]), mira);
    assert_eq!(resolve(&["--persona", "mira"], env), mira);
}
