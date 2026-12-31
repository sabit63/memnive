use super::{CaptureEvent, CaptureKind, Content, Host, Record, Rejection};
use crate::history::{
    HistoryParser, MAX_CONVERSATION_BYTES,
    agy_projection::{Body, Event},
};
use crate::integration::mcp_config::NAME;
use memnive_protocol::contract::optional_integer;
use serde_json::Value;
use std::{fs::OpenOptions, io::Read, path::Path};

enum Action {
    Prompt,
    Stop,
    Forget,
}

pub(super) fn normalize(input: &Value) -> Result<Option<CaptureEvent<'_>>, Rejection> {
    use Rejection::InvalidEvent;
    let field = |name: &str| {
        input[name]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or(InvalidEvent)
    };
    let session = field("conversationId")?;
    let root = input["rootConversationId"].as_str().ok_or(InvalidEvent)?;
    if session != root {
        return Ok(None);
    }
    let directory = field("cwd")?;
    let action = match field("hookEventName")? {
        "PreInvocation" => {
            if optional_integer::<u64>(&input["invocationNum"])
                .map_err(|_| InvalidEvent)?
                .ok_or(InvalidEvent)?
                != 0
            {
                return Ok(None);
            }
            Action::Prompt
        }
        "Stop" => Action::Stop,
        event @ ("PreToolUse" | "PostToolUse") => {
            let call = &input["toolCall"];
            match (
                call["name"].as_str(),
                call["args"]["ServerName"].as_str(),
                call["args"]["ToolName"].as_str(),
            ) {
                (
                    Some(
                        "mcp_memnive_memory_forget"
                        | "mcp_psynive_forget_search"
                        | "mcp_psynive_forget",
                    ),
                    _,
                    _,
                )
                | (Some("call_mcp_tool"), Some("psynive"), Some("forget_search" | "forget"))
                | (Some("call_mcp_tool"), Some(NAME), Some("memory_forget")) => Action::Forget,
                (Some("mcp_memnive_memory_write"), _, _)
                | (Some("call_mcp_tool"), Some(NAME), Some("memory_write"))
                    if event == "PostToolUse" && super::input::no_tool_error(input) =>
                {
                    let args = &call["args"];
                    if super::input::direction_write(args)
                        || super::input::direction_write(&args["Arguments"])
                    {
                        return Ok(None);
                    }
                    field("transcriptPath")?;
                    return Ok(Some(CaptureEvent {
                        direct_host: Some(Host::Agy),
                        directory,
                        session,
                        turn: "".into(),
                        kind: CaptureKind::Write,
                    }));
                }
                _ => return Ok(None),
            }
        }
        _ => return Err(Rejection::UnsupportedEvent),
    };
    let path = Path::new(field("transcriptPath")?).with_file_name("transcript_full.jsonl");
    let live_steps = match action {
        Action::Prompt => optional_integer(&input["initialNumSteps"]).map_err(|_| InvalidEvent)?,
        Action::Stop | Action::Forget => None,
    };
    let (turn, prompt, answer, forget) = last_turn(&path, live_steps)?;
    let record = |body| Record {
        source: Host::Agy.source().into(),
        directory: directory.into(),
        session: session.into(),
        turn: turn.clone(),
        body,
    };
    let kind = match action {
        // A background task can resume a turn and repeat these events after the
        // forget mark is gone; the transcript still shows the forget call.
        Action::Prompt if forget => return Ok(None),
        Action::Stop if forget => CaptureKind::Stop(None),
        Action::Prompt => {
            let Body::Text(content) = prompt else {
                return Err(InvalidEvent);
            };
            CaptureKind::Prompt(record(Content::User { content }))
        }
        Action::Stop => {
            if matches!(prompt, Body::TooLarge) {
                return Err(InvalidEvent);
            }
            CaptureKind::Stop(match answer {
                Some(Body::Text(content)) => Some(record(Content::Assistant { content })),
                Some(Body::TooLarge) => return Err(InvalidEvent),
                None => None,
            })
        }
        Action::Forget => CaptureKind::Forget(record(Content::ForgetTurn)),
    };
    Ok(Some(CaptureEvent {
        direct_host: Some(Host::Agy),
        directory,
        session,
        turn: turn.into(),
        kind,
    }))
}

fn last_turn(
    path: &Path,
    live_steps: Option<u64>,
) -> Result<(String, Body, Option<Body>, bool), Rejection> {
    use Rejection::InvalidEvent;
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options.open(path).map_err(|_| InvalidEvent)?;
    let metadata = file.metadata().map_err(|_| InvalidEvent)?;
    if !metadata.is_file() || metadata.len() > MAX_CONVERSATION_BYTES {
        return Err(InvalidEvent);
    }
    let mut bytes = Vec::new();
    file.take(MAX_CONVERSATION_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| InvalidEvent)?;
    if bytes.len() as u64 > MAX_CONVERSATION_BYTES {
        return Err(InvalidEvent);
    }

    let parser = HistoryParser::new().map_err(|_| InvalidEvent)?;
    let mut parser = parser.session();
    let mut steps = parser
        .agy_steps(&bytes, &|| Ok(()))
        .map_err(|_| InvalidEvent)?;
    if let Some(live) = live_steps {
        // A background task can resume a rewound conversation before any new row
        // shows the rewind, so drop the abandoned steps by the reported count.
        drop(steps.split_off(&live));
    }
    let mut answer = None;
    let mut forget = false;
    for row in steps.into_values().rev() {
        forget |= row.step.forget;
        match row.step.event {
            Event::User(prompt) => {
                return Ok((row.turn.ok_or(InvalidEvent)?, prompt, answer, forget));
            }
            Event::Response(body) if answer.is_none() => answer = Some(body),
            _ => {}
        }
    }
    Err(InvalidEvent)
}

#[cfg(test)]
#[path = "agy_tests.rs"]
mod tests;
