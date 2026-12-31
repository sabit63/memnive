//! Worker read and write input validation.
use crate::error::{DispatchError, DispatchResult};
use memnive_protocol::{contract, methods::uses_memory_command_or_session_validation};
use serde_json::Value;

pub(crate) fn validate_command_or_session(operation: &str, input: &Value) -> DispatchResult<()> {
    if !uses_memory_command_or_session_validation(operation)
        || !contract::operation_input(operation, input)
        || (matches!(operation, "memory.capture" | "persona.http-turn")
            && input["sourceTag"]
                .as_str()
                .is_some_and(|source| crate::capture::validate_tool_source(source).is_err()))
        || (operation == "memory.remember"
            && input["speaker"]
                .as_str()
                .is_some_and(crate::redaction::contains_secret))
        || !valid_timestamp(input.get("occurredAt"))
        || !valid_timestamp(input["confirmation"].get("issuedAt"))
        || input["targets"].as_array().is_some_and(|targets| {
            targets
                .iter()
                .any(|target| !valid_timestamp(target["ref"].get("knownAt")))
        })
    {
        return Err(invalid());
    }
    Ok(())
}

pub(crate) fn validate(operation: &str, input: &Value) -> DispatchResult<()> {
    if !contract::operation_input(operation, input) {
        return Err(invalid());
    }
    let conditions = &input["conditions"];
    let validity = &conditions["validity"];
    if !valid_timestamp(input.get("knownAt"))
        || !valid_timestamp(input["entity"]["ref"].get("knownAt"))
        || !valid_timestamp(input["target"]["ref"].get("knownAt"))
        || !valid_timestamp(conditions["relatedTo"]["ref"].get("knownAt"))
        || !super::valid_period(&input["period"])
        || !super::valid_period(&conditions["occurredPeriod"])
        || !super::valid_period(&validity["range"])
        || validity
            .get("at")
            .is_some_and(|at| !valid_timestamp(Some(at)))
    {
        return Err(invalid());
    }
    if operation == "memory.get"
        && input.get("cursor").is_some()
        && input["target"].get("ref").unwrap_or(&input["target"])["kind"] != "memory"
    {
        return Err(invalid());
    }
    Ok(())
}

fn valid_timestamp(value: Option<&Value>) -> bool {
    value.is_none_or(|value| super::utc_timestamp(value).is_some())
}

pub(crate) const INVALID_MEMORY_PARAMETERS: &str = "Invalid Worker memory parameters";

fn invalid() -> DispatchError {
    DispatchError::new("INVALID_ARGUMENT", -32602, INVALID_MEMORY_PARAMETERS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const ID: &str = "01900000-0000-4000-8000-000000000001";

    #[test]
    fn capture_and_persona_turn_validate_custom_sources_only() {
        let hex = "a".repeat(64);
        let inputs = [
            (
                "memory.capture",
                json!({"session":hex,"event":hex,"speaker":"user","body":"hello"}),
            ),
            (
                "persona.http-turn",
                json!({"session":hex,"turn":hex,"fingerprint":hex,"prompt":"hello","reply":"world"}),
            ),
        ];
        for (method, mut input) in inputs {
            assert!(validate_command_or_session(method, &input).is_ok());
            let max_source = format!("{}abcd", "tool-name-".repeat(6));
            assert_eq!(max_source.len(), 64);
            for source in ["0", "cli", "a-b.c_2", max_source.as_str()] {
                input["sourceTag"] = json!(source);
                assert!(
                    validate_command_or_session(method, &input).is_ok(),
                    "{method} {source}"
                );
            }
            for source in [
                "",
                "-tool",
                "_tool",
                ".tool",
                "a b",
                "a/b",
                "Tool",
                "あ",
                "a\n",
                &"a".repeat(65),
                "codex",
                "claude-code",
                "agy",
                "gemini",
                "mcp-http",
            ] {
                assert!(
                    crate::capture::validate_tool_source(source).is_err(),
                    "{source}"
                );
                input["sourceTag"] = json!(source);
                assert!(
                    !contract::operation_input(method, &input),
                    "{method} {source}"
                );
                assert_eq!(
                    validate_command_or_session(method, &input)
                        .unwrap_err()
                        .code,
                    "INVALID_ARGUMENT",
                    "{method} {source}"
                );
            }
        }
        assert!(
            validate_command_or_session(
                "memory.remember",
                &json!({"body":"hello","sourceTag":"codex"})
            )
            .is_ok()
        );
    }

    #[test]
    fn reads_check_core_input_semantics() {
        let future = "2099-01-01T00:00:00Z";
        assert!(validate("memory.search", &json!({"query":"x","knownAt":future})).is_ok());
        assert!(validate("memory.find", &json!({"period":{}})).is_ok());
        assert!(validate("memory.find", &json!({"sourceTag":"diary"})).is_ok());
        assert!(validate("memory.find", &json!({"cursor":"find:{}"})).is_err());
        let negative = "1969-12-31T23:59:59Z";
        for (method, input) in [
            ("memory.find", json!({"period":{"from":negative}})),
            (
                "memory.find",
                json!({"period":{"to":"1970-01-01T00:00:00+01:00"}}),
            ),
            ("profile.list", json!({"knownAt":negative})),
            ("profile.history", json!({"knownAt":negative})),
            (
                "profile.history",
                json!({"entity":{"ref":{"kind":"entity","id":ID,"knownAt":negative}}}),
            ),
            (
                "memory.search",
                json!({"query":"x","conditions":{"occurredPeriod":{"from":"2000-01-01T00:00:00Z","to":"2000-01-01T09:00:00+09:00"}}}),
            ),
            (
                "memory.find",
                json!({"period":{"from":future,"to":"2000-01-01T00:00:00Z"}}),
            ),
            (
                "memory.search",
                json!({"query":"x","knownAt":"1969-12-31T23:59:59Z"}),
            ),
            (
                "memory.get",
                json!({"target":{"kind":"topic","id":ID},"cursor":"next"}),
            ),
        ] {
            assert_eq!(
                validate(method, &input).unwrap_err().code,
                "INVALID_ARGUMENT",
                "{method}: {input}"
            );
        }
    }

    #[test]
    fn writes_check_dates_and_text() {
        for input in [
            json!({"body":"input","occurredAt":"1969-12-31T23:59:59Z"}),
            json!({"body":"input","occurredAt":"9999-12-31T23:59:59-01:00"}),
            json!({"body":"x\u{0}y"}),
        ] {
            assert_eq!(
                validate_command_or_session("memory.remember", &input)
                    .unwrap_err()
                    .code,
                "INVALID_ARGUMENT",
                "{input}"
            );
        }
        assert!(
            validate_command_or_session("memory.remember", &json!({"body":"input","scope":ID}))
                .is_ok()
        );
        assert!(
            validate_command_or_session(
                "memory.forget",
                &json!({"mode":"preview","targets":[{"kind":"memory","id":ID}]})
            )
            .is_ok()
        );
    }
}
