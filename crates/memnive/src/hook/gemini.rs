//! Gemini CLI supplies both sides of the turn on stdin.
use super::{
    CaptureEvent, Host, Rejection, from_input,
    input::{Body, Input, MAX_MESSAGE_UNITS, text},
};
use crate::capture::{Store, gemini::Phase};
use serde_json::Value;

pub(crate) const FORGET: &str = "mcp_memnive_memory_forget";
pub(crate) const PSY_SEARCH: &str = "mcp_psynive_forget_search";
pub(crate) const PSY_FORGET: &str = "mcp_psynive_forget";
pub(crate) const WRITE: &str = "mcp_memnive_memory_write";
// Gemini appends referenced file contents to both prompt events, so keep only the user's text.
const REFERENCED_FILES_MARKER: &str = "\n--- Content from referenced files ---";
// Gemini resubmits empty tool responses as prompts, so they must not start or end a turn.
const EMPTY_TOOL_RESPONSE_RETRY_PREFIX: &str =
    "[System: You successfully executed a tool but returned an empty response.";

pub fn normalize<'a>(
    store: &Store,
    value: &'a Value,
) -> Result<Option<CaptureEvent<'a>>, Rejection> {
    use Rejection::InvalidEvent;
    let event = value["hook_event_name"].as_str().ok_or(InvalidEvent)?;
    let session = text(&value["session_id"], 1, 4096)?;
    let directory = value["cwd"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or(InvalidEvent)?;
    let prompt = || {
        let prompt = text(&value["prompt"], 1, MAX_MESSAGE_UNITS)?;
        let prompt = prompt
            .split_once(REFERENCED_FILES_MARKER)
            .map_or(prompt, |(prompt, _)| prompt);
        Ok((!prompt.is_empty()).then_some(prompt))
    };
    let (phase, body) = match event {
        "BeforeAgent" => {
            let Some(prompt) = prompt()? else {
                return Ok(None);
            };
            if prompt.starts_with(EMPTY_TOOL_RESPONSE_RETRY_PREFIX) {
                return Ok(None);
            }
            (Phase::Begin(prompt), Body::Prompt(prompt))
        }
        "AfterAgent" => {
            let Some(prompt) = prompt()? else {
                return Ok(None);
            };
            if prompt.starts_with(EMPTY_TOOL_RESPONSE_RETRY_PREFIX) {
                return Ok(None);
            }
            let response = text(&value["prompt_response"], 0, MAX_MESSAGE_UNITS)?;
            (
                Phase::End(prompt),
                Body::Stop((response != "[no response text]").then_some(response)),
            )
        }
        // Mark before permission checks, including cancellations and failures.
        "BeforeTool" => match text(&value["tool_name"], 1, 500)? {
            FORGET | PSY_SEARCH | PSY_FORGET => (Phase::Tool, Body::Forget),
            _ => return Ok(None),
        },
        "AfterTool" => {
            let response = &value["tool_response"];
            if value["tool_name"] != WRITE
                || super::input::direction_write(&value["tool_input"])
                || !response.is_object()
                || !super::input::no_tool_error(response)
            {
                return Ok(None);
            }
            (Phase::Tool, Body::Write)
        }
        _ => return Err(Rejection::UnsupportedEvent),
    };
    let turn = match store.gemini_turn(session, directory, phase) {
        Ok(Some(turn)) => turn,
        _ if !matches!(body, Body::Forget) => return Ok(None),
        Ok(None) => return Err(Rejection::GeminiForgetTurnMissing),
        Err(e) if crate::capture::invalid_record(&e) => {
            return Err(Rejection::GeminiForgetMapInvalid);
        }
        Err(_) => return Err(Rejection::GeminiForgetMapUnavailable),
    };
    Ok(from_input(
        Host::Gemini,
        Input {
            directory,
            session,
            turn: turn.into(),
            direct: true,
            body,
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::{EMPTY_TOOL_RESPONSE_RETRY_PREFIX, normalize};
    use crate::{
        capture::{Content, Store},
        hook::CaptureKind,
        keys::MemoryKeyStore,
    };
    use serde_json::{Value, json};

    fn event(name: &str, prompt: &str) -> Value {
        json!({
            "hook_event_name": name,
            "session_id": "session",
            "cwd": "/project",
            "prompt": prompt,
            "prompt_response": "answer"
        })
    }

    fn store(home: &std::path::Path) -> Store {
        MemoryKeyStore::for_home(home)
            .unwrap()
            .ensure_base_keys()
            .unwrap();
        Store::for_home(home).unwrap()
    }

    #[test]
    fn after_tool_accepts_writes_only_without_an_error() {
        let home = tempfile::tempdir().unwrap();
        let store = store(home.path());
        normalize(&store, &event("BeforeAgent", "question"))
            .unwrap()
            .unwrap();
        let mut input = event("AfterTool", "");
        input["tool_name"] = json!(super::WRITE);
        for response in [json!({}), json!({"error":null}), json!({"error":""})] {
            input["tool_response"] = response;
            assert!(matches!(
                normalize(&store, &input).unwrap().unwrap().kind,
                CaptureKind::Write
            ));
        }
        input["tool_input"] = json!({"action":"persona_direction_set"});
        assert!(normalize(&store, &input).unwrap().is_none());
        input["tool_input"] = json!({"action":"remember"});
        for response in [
            json!({"error":"failed"}),
            json!({"error":{"message":"failed"}}),
            Value::Null,
        ] {
            input["tool_response"] = response;
            assert!(normalize(&store, &input).unwrap().is_none());
        }
    }

    #[test]
    fn referenced_file_content_is_removed_from_both_prompt_events() {
        let home = tempfile::tempdir().unwrap();
        let store = store(home.path());
        let prompt = "question\n--- Content from referenced files ---\nfile contents";

        let before_event = event("BeforeAgent", prompt);
        let before = normalize(&store, &before_event).unwrap().unwrap();
        assert!(matches!(
            before.kind,
            CaptureKind::Prompt(crate::capture::Record {
                body: Content::User { content },
                ..
            }) if content == "question"
        ));

        let after_event = event("AfterAgent", prompt);
        let after = normalize(&store, &after_event).unwrap().unwrap();
        assert_eq!(after.turn, before.turn);
    }

    #[test]
    fn empty_tool_response_retries_do_not_replace_or_end_the_active_turn() {
        let home = tempfile::tempdir().unwrap();
        let store = store(home.path());
        let original_prompt = "original question";
        let retry_prompt = format!("{EMPTY_TOOL_RESPONSE_RETRY_PREFIX} retry details");

        let before_event = event("BeforeAgent", original_prompt);
        let before = normalize(&store, &before_event).unwrap().unwrap();
        let original_turn = before.turn.to_string();
        assert!(
            normalize(&store, &event("BeforeAgent", &retry_prompt))
                .unwrap()
                .is_none()
        );
        assert!(
            normalize(&store, &event("AfterAgent", &retry_prompt))
                .unwrap()
                .is_none()
        );

        let after_event = event("AfterAgent", original_prompt);
        let after = normalize(&store, &after_event).unwrap().unwrap();
        assert_eq!(after.turn, original_turn);
    }
}
