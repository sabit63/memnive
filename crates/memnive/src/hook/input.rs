use super::{Delegation, FORGET_TOOL, Host, PSY_FORGET, PSY_SEARCH, WRITE_TOOL, codex_delegation};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rejection {
    NotObject,
    UnsupportedEvent,
    MissingProjectDirectory,
    MissingPromptId,
    InvalidEvent,
    GeminiForgetTurnMissing,
    GeminiForgetMapInvalid,
    GeminiForgetMapUnavailable,
}

pub(super) struct Input<'a> {
    pub directory: &'a str,
    pub session: &'a str,
    pub turn: std::borrow::Cow<'a, str>,
    pub direct: bool,
    pub body: Body<'a>,
}

pub(super) const MAX_MESSAGE_UNITS: usize = 10 * 1024 * 1024;

pub(super) enum Body<'a> {
    Prompt(&'a str),
    Stop(Option<&'a str>),
    Forget,
    Write,
}

pub(super) fn text(value: &Value, min: usize, max: usize) -> Result<&str, Rejection> {
    value
        .as_str()
        .filter(|s| (min..=max).contains(&s.encode_utf16().count()))
        .ok_or(Rejection::InvalidEvent)
}

// Editing growth guidance does not save a memory or reset the save nudge.
pub(super) fn direction_write(arguments: &Value) -> bool {
    matches!(
        arguments["action"].as_str(),
        Some("persona_direction_set" | "persona_direction_clear" | "persona_direction_reset")
    )
}

pub(super) fn no_tool_error(value: &Value) -> bool {
    match value.get("error") {
        None | Some(Value::Null) => true,
        Some(error) => error == "",
    }
}

pub(super) fn normalize<'a>(
    host: Host,
    input: &'a Value,
    directory: Option<&'a str>,
    turn_id: Option<&'a Value>,
) -> Result<Option<Input<'a>>, Rejection> {
    let object = input.as_object().ok_or(Rejection::NotObject)?;
    let event = input["hook_event_name"].as_str();
    // An incomplete event can still identify a subagent or a delegated session.
    // Exclude those conversations before reporting missing fields.
    match event {
        Some("UserPromptSubmit" | "Stop" | "PostToolUse") | None => {}
        Some("PreToolUse") if host == Host::Codex => {}
        Some("PostToolUseFailure") if host == Host::ClaudeCode => {}
        Some(_) => return Err(Rejection::UnsupportedEvent),
    }
    if let Some(id) = object.get("agent_id") {
        id.as_str().ok_or(Rejection::InvalidEvent)?;
        return Ok(None);
    }

    let direct = if host == Host::Codex {
        let path = object
            .get("transcript_path")
            .ok_or(Rejection::InvalidEvent)?;
        let path = transcript_path(path, event)?;
        match codex_delegation(path) {
            Delegation::Delegated => return Ok(None),
            Delegation::Direct => true,
            Delegation::Unknown => false,
        }
    } else {
        if let Some(path) = object.get("transcript_path") {
            transcript_path(path, event)?;
        }
        true
    };

    let event = event.ok_or(Rejection::InvalidEvent)?;
    let missing_directory = match host {
        Host::ClaudeCode => Rejection::MissingProjectDirectory,
        _ => Rejection::InvalidEvent,
    };
    let directory = directory.ok_or(missing_directory)?;
    if directory.is_empty() {
        return Err(Rejection::InvalidEvent);
    }
    let missing_turn = match host {
        Host::ClaudeCode => Rejection::MissingPromptId,
        _ => Rejection::InvalidEvent,
    };
    let turn = text(turn_id.ok_or(missing_turn)?, 1, 4096)?;
    let session = text(&input["session_id"], 1, 4096)?;
    let body = match event {
        "UserPromptSubmit" => Body::Prompt(text(&input["prompt"], 1, MAX_MESSAGE_UNITS)?),
        "Stop" => {
            let message = object
                .get("last_assistant_message")
                .ok_or(Rejection::InvalidEvent)?;
            Body::Stop(match message {
                Value::Null => None,
                other => Some(text(other, 0, MAX_MESSAGE_UNITS)?),
            })
        }
        _ => match text(&input["tool_name"], 1, 500)? {
            FORGET_TOOL | PSY_SEARCH | PSY_FORGET => Body::Forget,
            WRITE_TOOL if event == "PostToolUse" && !direction_write(&input["tool_input"]) => {
                Body::Write
            }
            _ => return Ok(None),
        },
    };
    Ok(Some(Input {
        directory,
        session,
        turn: turn.into(),
        direct,
        body,
    }))
}

fn transcript_path<'a>(
    value: &'a Value,
    event: Option<&str>,
) -> Result<Option<&'a str>, Rejection> {
    match value {
        Value::Null => Ok(None),
        value => text(
            value,
            0,
            if event == Some("Stop") {
                4096
            } else {
                usize::MAX
            },
        )
        .map(Some),
    }
}
