use super::{Host, valid_input};
use serde_json::{Map, Value, json};

enum RequiredValue {
    NonEmptyString,
    NullableString,
    EventName,
}

impl RequiredValue {
    fn replacements(&self) -> [(Value, bool); 5] {
        let (null, empty_string, other_json) = match self {
            Self::NonEmptyString | Self::EventName => (false, false, false),
            Self::NullableString => (true, true, false),
        };
        [
            (Value::Null, null),
            (json!(""), empty_string),
            (json!(0), other_json),
            (json!({}), other_json),
            (json!([]), other_json),
        ]
    }
}

fn codex_input_cases(mut check: impl FnMut(&str, Value, bool)) {
    use RequiredValue::{EventName, NonEmptyString, NullableString};

    type Field = (&'static str, Value, RequiredValue);
    let events: [(&str, &[Field]); 3] = [
        (
            "UserPromptSubmit",
            &[
                ("prompt", json!("synthetic 😀"), NonEmptyString),
                ("turn_id", json!("turn"), NonEmptyString),
            ],
        ),
        (
            "Stop",
            &[
                ("last_assistant_message", json!("answer"), NullableString),
                ("turn_id", json!("turn"), NonEmptyString),
            ],
        ),
        (
            "PostToolUse",
            &[
                ("turn_id", json!("turn"), NonEmptyString),
                ("tool_name", json!("synthetic"), NonEmptyString),
            ],
        ),
    ];

    for (event, fields) in events {
        let common_fields = [
            ("cwd", json!("/synthetic/project"), NonEmptyString),
            ("session_id", json!("synthetic"), NonEmptyString),
            ("transcript_path", Value::Null, NullableString),
            ("hook_event_name", json!(event), EventName),
        ];
        let required = common_fields.iter().chain(fields);
        let base = Value::Object(
            required
                .clone()
                .map(|(field, value, _)| ((*field).into(), value.clone()))
                .collect::<Map<_, _>>(),
        );

        check(event, base.clone(), true);
        let mut unknown_field = base.clone();
        unknown_field["unknown"] = json!(true);
        check(event, unknown_field, true);

        for (field, _, rule) in required {
            let mut missing = base.clone();
            missing.as_object_mut().unwrap().remove(*field);
            check(event, missing, false);
            for (value, valid) in rule.replacements() {
                let mut input = base.clone();
                input[*field] = value;
                check(event, input, valid);
            }
        }

        if event == "PostToolUse" {
            let mut input = base.clone();
            input["tool_name"] = json!("🙂".repeat(250));
            check(event, input.clone(), true);
            input["tool_name"] = json!("🙂".repeat(251));
            check(event, input, false);
        }

        for (value, valid) in [
            (json!(""), true),
            (json!("synthetic"), true),
            (Value::Null, false),
            (json!(1), false),
        ] {
            let mut input = base.clone();
            input["agent_id"] = value;
            check(event, input, valid);
        }
        for field in [
            "agent_type",
            "model",
            "permission_mode",
            "tool_use_id",
            "tool_input",
            "tool_response",
        ] {
            let mut input = base.clone();
            input[field] = json!({"future":"metadata"});
            check(event, input, true);
        }
    }
}

#[test]
fn codex_input_contract() {
    codex_input_cases(|event, input, valid| {
        assert_eq!(valid_input(Host::Codex, &input), valid, "{event}: {input}");
    });
}

#[test]
fn non_capture_codex_events_are_rejected() {
    for (event, fields) in [
        ("SessionStart", json!({"source":"startup"})),
        ("PreCompact", json!({"turn_id":"turn","trigger":"manual"})),
        ("PostCompact", json!({"turn_id":"turn","trigger":"auto"})),
        ("SessionEnd", json!({"reason":"other"})),
        ("PostToolUseFailure", json!({"tool_name":"Read"})),
    ] {
        let mut input = json!({
            "cwd":"/synthetic/project","session_id":"session",
            "transcript_path":null,"hook_event_name":event,
        });
        input
            .as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        assert!(!valid_input(Host::Codex, &input), "{input}");
    }
}

#[test]
fn codex_forgets_before_tool_use_and_accepts_legacy_post_events() {
    use super::{CaptureKind, FORGET_TOOL, PSY_FORGET, PSY_SEARCH, WRITE_TOOL, capture_event};
    for event in ["PreToolUse", "PostToolUse"] {
        let mut input = json!({"hook_event_name":event, "cwd":"/project", "session_id":"session",
            "turn_id":"turn", "transcript_path":null});
        for tool in [FORGET_TOOL, PSY_SEARCH, PSY_FORGET] {
            input["tool_name"] = json!(tool);
            let captured = capture_event(Host::Codex, &input).unwrap().unwrap();
            assert_eq!(captured.turn, "turn");
            assert!(matches!(captured.kind, CaptureKind::Forget(_)));
        }
        input["tool_name"] = json!(WRITE_TOOL);
        let write = capture_event(Host::Codex, &input).unwrap().map(|e| e.kind);
        if event == "PreToolUse" {
            assert!(write.is_none());
        } else {
            assert!(matches!(write, Some(CaptureKind::Write)));
        }
    }
}
