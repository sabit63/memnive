//! Validation for personal maintenance operations.
use crate::error::{DispatchError, DispatchResult};
use memnive_protocol::contract::{TOPIC_REBUILD_CONTRACT, operation_input};
use serde_json::{Map, Value};
use std::sync::LazyLock;

pub(crate) fn handles(operation: &str) -> bool {
    memnive_protocol::methods::maintenance(operation)
}

pub(crate) fn input(operation: &str, value: &Value) -> DispatchResult<Value> {
    handles(operation)
        .then(|| maintenance_input(operation, value))
        .flatten()
        .ok_or_else(|| {
            DispatchError::new(
                "INVALID_ARGUMENT",
                -32602,
                "Invalid personal memory parameters",
            )
        })
}

fn maintenance_input(operation: &str, value: &Value) -> Option<Value> {
    static DEFAULTS: LazyLock<Map<String, Value>> = LazyLock::new(|| {
        let source: Value =
            serde_json::from_str(TOPIC_REBUILD_CONTRACT).expect("bundled Worker contract");
        source["inputSchema"]["properties"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(name, schema)| {
                schema
                    .get("default")
                    .map(|value| (name.clone(), value.clone()))
            })
            .collect()
    });
    let mut input = value.clone();
    let object = input.as_object_mut()?;
    for (name, default) in DEFAULTS.iter() {
        if !object.contains_key(name) {
            object.insert(name.clone(), default.clone());
        }
    }
    operation_input(operation, &input).then_some(input)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn rebuild_validates_topic_and_scope_ids() {
        let id = "01900000-0000-4000-8000-000000000001";
        let value = json!({"id": id, "scope": id});
        assert_eq!(input("topic.rebuild", &value).unwrap(), value);
        for value in [
            json!({}),
            json!({"id": id, "scope": "unknown"}),
            json!({"id": id, "force": true}),
        ] {
            assert_eq!(
                input("topic.rebuild", &value).unwrap_err().code,
                "INVALID_ARGUMENT"
            );
        }
        assert!(!handles("topic.process"));
    }
}
