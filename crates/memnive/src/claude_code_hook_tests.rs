use super::*;
use crate::{
    capture::Content,
    hook::{CaptureKind, FORGET_TOOL},
};

fn event(name: &str) -> Value {
    let mut input = json!({"cwd":"/ignored/sub","session_id":"session","hook_event_name":name,
        "prompt_id":"turn","scratchpad_dir":"/scratch","effort":"high","duration_ms":12,
        "mcp_server":{},"background_tasks":[],"session_crons":[],"model":42,"permission_mode":false,"unknown_host_metadata":{}});
    let extra = match name {
        "UserPromptSubmit" => json!({"prompt":"remember this"}),
        "Stop" => json!({"last_assistant_message":"assistant answer","stop_hook_active":false}),
        "PostToolUse" | "PostToolUseFailure" => {
            json!({"tool_name":"Read","tool_use_id":0,"tool_input":"discard","tool_response":"discard"})
        }
        _ => json!({}),
    };
    input
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    input
}

#[test]
fn normalization_projects_every_supported_field_and_discards_host_metadata() {
    for name in [
        "UserPromptSubmit",
        "Stop",
        "PostToolUse",
        "PostToolUseFailure",
    ] {
        let mut input = event(name);
        input["agent_type"] = json!("reviewer");
        input["transcript_path"] = json!("/transcript.jsonl");
        input["tool_name"] = json!(FORGET_TOOL);
        let event = normalize(&input, Some("/project")).unwrap().unwrap();
        assert_eq!(
            (event.directory, event.session, event.turn.as_ref()),
            ("/project", "session", "turn")
        );
        assert_eq!(event.direct_host, Some(Host::ClaudeCode));
        match event.kind {
            CaptureKind::Prompt(record) => {
                assert_eq!(name, "UserPromptSubmit");
                assert!(
                    matches!(record.body, Content::User { content } if content == "remember this")
                );
            }
            CaptureKind::Stop(Some(record)) => {
                assert_eq!(name, "Stop");
                assert!(
                    matches!(record.body, Content::Assistant { content } if content == "assistant answer")
                );
            }
            CaptureKind::Forget(record) => {
                assert!(matches!(name, "PostToolUse" | "PostToolUseFailure"));
                assert!(matches!(record.body, Content::ForgetTurn));
            }
            _ => panic!("unexpected capture event for {name}"),
        }
        assert_eq!(
            normalize(&input, None).err(),
            Some(Rejection::MissingProjectDirectory)
        );
    }
}

#[test]
fn missing_prompt_ids_unknown_events_and_invalid_known_fields_are_rejected() {
    for name in [
        "UserPromptSubmit",
        "Stop",
        "PostToolUse",
        "PostToolUseFailure",
    ] {
        let mut input = event(name);
        input.as_object_mut().unwrap().remove("prompt_id");
        assert_eq!(
            normalize(&input, Some("/project")).err(),
            Some(Rejection::MissingPromptId)
        );
        for value in [json!(null), json!(1), json!(""), json!("x".repeat(4097))] {
            input["prompt_id"] = value;
            assert!(normalize(&input, Some("/project")).err() == Some(Rejection::InvalidEvent));
        }
    }
    for name in ["SessionEnd", "PreCompact", "PostCompact", "unknown"] {
        assert!(
            normalize(&event(name), Some("/project")).err() == Some(Rejection::UnsupportedEvent)
        );
    }
    let mut startup = event("SessionStart");
    startup.as_object_mut().unwrap().remove("prompt_id");
    startup["source"] = json!("fork");
    assert_eq!(
        normalize(&startup, Some("/project")).err(),
        Some(Rejection::UnsupportedEvent)
    );
    assert!(normalize(&Value::Null, Some("/project")).err() == Some(Rejection::NotObject));
    for (name, field, invalid) in [
        ("UserPromptSubmit", "prompt", json!(null)),
        ("UserPromptSubmit", "session_id", json!(false)),
        ("PostToolUse", "tool_name", json!("🙂".repeat(251))),
        ("PostToolUseFailure", "tool_name", json!("🙂".repeat(251))),
        ("Stop", "transcript_path", json!("x".repeat(4097))),
        ("Stop", "last_assistant_message", json!(1)),
    ] {
        let mut input = event(name);
        input[field] = invalid;
        assert!(
            normalize(&input, Some("/project")).err() == Some(Rejection::InvalidEvent),
            "{name}: {field}"
        );
    }
    assert!(normalize(&event("UserPromptSubmit"), Some("")).err() == Some(Rejection::InvalidEvent));
    for (name, fields) in [
        (
            "UserPromptSubmit",
            vec!["session_id", "prompt", "hook_event_name"],
        ),
        ("Stop", vec!["last_assistant_message"]),
    ] {
        for field in fields {
            let mut input = event(name);
            input.as_object_mut().unwrap().remove(field);
            assert_eq!(
                normalize(&input, Some("/project")).err(),
                Some(Rejection::InvalidEvent),
                "{name}: {field}"
            );
        }
    }
    let mut missing = event("UserPromptSubmit");
    missing.as_object_mut().unwrap().remove("prompt_id");
    assert_eq!(
        normalize(&missing, None).err(),
        Some(Rejection::MissingProjectDirectory)
    );
}

#[test]
fn normalization_excludes_subagents_and_rejects_malformed_agent_ids() {
    for name in [
        "UserPromptSubmit",
        "Stop",
        "PostToolUse",
        "PostToolUseFailure",
    ] {
        let mut input = event(name);
        for id in [Value::Null, json!(12)] {
            input["agent_id"] = id;
            assert_eq!(
                normalize(&input, Some("/project")).err(),
                Some(Rejection::InvalidEvent)
            );
        }
        input["agent_id"] = json!("agent");
        input.as_object_mut().unwrap().remove("prompt_id");
        assert!(normalize(&input, Some("/project")).unwrap().is_none());
    }
}

#[test]
fn normalization_enforces_utf16_limits_and_nullable_assistant_text() {
    let mut input = event("UserPromptSubmit");
    input["session_id"] = json!("🙂".repeat(2048));
    input["prompt_id"] = json!("🙂".repeat(2048));
    assert!(normalize(&input, Some("/project")).is_ok());
    input["session_id"] = json!("🙂".repeat(2049));
    assert!(normalize(&input, Some("/project")).err() == Some(Rejection::InvalidEvent));
    input = event("Stop");
    input["last_assistant_message"] = Value::Null;
    assert!(normalize(&input, Some("/project")).is_ok());
    input["last_assistant_message"] = json!("x".repeat(10 * 1024 * 1024));
    assert!(normalize(&input, Some("/project")).is_ok());
    input["last_assistant_message"] = json!("x".repeat(10 * 1024 * 1024 + 1));
    assert!(normalize(&input, Some("/project")).err() == Some(Rejection::InvalidEvent));
}
