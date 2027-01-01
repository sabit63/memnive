//! MCP launch definitions shared by managed and manual Agent setup.

use crate::platform::persona::{PersonaSelection, valid_id};
use serde::Deserialize;
use serde_json::{Value, json};

pub(crate) fn selection(value: &Value) -> super::Result<PersonaSelection> {
    let Some(value) = value.get("personaSelection") else {
        return Ok(PersonaSelection::Inherit);
    };
    match PersonaSelection::deserialize(value) {
        Ok(PersonaSelection::Explicit(id)) if valid_id(&id) => Ok(PersonaSelection::Explicit(id)),
        Ok(selection @ (PersonaSelection::Disabled | PersonaSelection::Inherit)) => Ok(selection),
        _ => Err(super::Error::new(
            "INVALID_ARGUMENT",
            "Invalid persona selection",
        )),
    }
}

pub(super) fn persona_args(selection: &PersonaSelection) -> Vec<&str> {
    match selection {
        PersonaSelection::Inherit => vec![],
        PersonaSelection::Explicit(id) => vec!["--persona", id],
        PersonaSelection::Disabled => vec!["--no-persona"],
    }
}

pub(super) fn hook_command(mut base: String, selection: &PersonaSelection) -> String {
    for arg in persona_args(selection) {
        base.push(' ');
        base.push_str(arg);
    }
    base
}

// Accept only the exact suffix emitted by hook_command. Ownership hashes
// still cover the entire command, including the persona.
pub(super) fn hook_base(command: &str) -> &str {
    if let Some(base) = command.strip_suffix(" --no-persona") {
        return base;
    }
    if let Some((base, id)) = command.rsplit_once(" --persona ")
        && valid_id(id)
    {
        return base;
    }
    command
}

pub(crate) const NAME: &str = "memnive";
pub(super) const COMMAND: &str = "memnive";
pub const MCP_HOST: &str = "MEMNIVE_MCP_HOST";
pub(super) const SERVE: &str = "serve";
const STDIO: &str = "stdio";
pub(super) const CLAUDE_ARGS: [&str; 3] = [SERVE, "--host", "claude-code"];
pub(super) const GEMINI_ARGS: [&str; 3] = [SERVE, "--host", "gemini"];
pub(super) const AGY_ARGS: [&str; 3] = [SERVE, "--host", "agy"];

/// The Codex user MCP table, without ownership comments.
#[cfg(any(feature = "cli", test))]
pub fn codex() -> String {
    codex_with_selection(&PersonaSelection::Inherit)
}

pub(super) fn codex_with_selection(selection: &PersonaSelection) -> String {
    let persona = match selection {
        PersonaSelection::Inherit => String::new(),
        PersonaSelection::Disabled => ", MEMNIVE_PERSONA = \"\"".into(),
        PersonaSelection::Explicit(id) => format!(", MEMNIVE_PERSONA = \"{id}\""),
    };
    format!(
        "[mcp_servers.{NAME}]\ncommand = \"{COMMAND}\"\nargs = [\"{SERVE}\"]\nenv = {{ {MCP_HOST} = \"codex\"{persona} }}"
    )
}

/// The user MCP entry registered with Claude Code.
#[cfg(any(feature = "cli", test))]
pub fn claude_entry() -> Value {
    claude_with_selection(&PersonaSelection::Inherit)
}

pub(super) fn claude_with_selection(selection: &PersonaSelection) -> Value {
    let mut args = CLAUDE_ARGS.to_vec();
    args.extend(persona_args(selection));
    json!({"type":STDIO,"command":COMMAND,"args":args})
}

/// The Gemini CLI stdio entry using Memnive's directory permissions.
#[cfg(feature = "cli")]
pub fn gemini_entry() -> Value {
    directory_entry(&GEMINI_ARGS)
}

/// The Antigravity CLI stdio entry using Memnive's directory permissions.
#[cfg(feature = "cli")]
pub fn agy_entry() -> Value {
    directory_entry(&AGY_ARGS)
}

#[cfg(feature = "cli")]
fn directory_entry(args: &[&str]) -> Value {
    json!({"command":COMMAND,"args":args})
}

/// Command line equivalent of the Claude Code user MCP entry.
#[cfg(feature = "cli")]
pub fn claude_add_command() -> String {
    let args = CLAUDE_ARGS.join(" ");
    format!("claude mcp add --scope user --transport {STDIO} {NAME} -- {COMMAND} {args}")
}

/// A stdio entry for MCP clients that pass access through the environment.
#[cfg(feature = "cli")]
pub fn generic_entry(environment: &Value) -> Value {
    json!({"command":COMMAND,"args":[SERVE],"env":environment})
}

/// Wrap a server entry in an MCP client configuration document.
#[cfg(feature = "cli")]
pub fn servers(entry: &Value) -> Value {
    json!({"mcpServers": {NAME: entry}})
}
