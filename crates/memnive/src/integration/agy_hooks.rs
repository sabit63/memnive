//! Antigravity owns a top-level group for each Hook provider.
use super::{Change, Error, Result, adapters, json_settings, mcp_config::NAME};
use crate::hook::{
    CALL_MCP_TOOL,
    gemini::{FORGET, PSY_FORGET, PSY_SEARCH, WRITE},
};
use crate::platform::persona::PersonaSelection;
use serde_json::{Value, json};

pub(super) const LOCATOR: &str = "user:.gemini/config/hooks.json";

fn definition(id: &str, selection: &PersonaSelection) -> Value {
    let command = json!({"type":"command","command":super::mcp_config::hook_command(format!("memnive __hook --host agy --connection {id}"), selection),"timeout":15});
    json!({
        "PreInvocation":[command],
        "Stop":[command],
        "PreToolUse":[{"matcher":format!("^(?:{CALL_MCP_TOOL}|{FORGET}|{PSY_SEARCH}|{PSY_FORGET})$"),"hooks":[command]}],
        "PostToolUse":[{"matcher":format!("^(?:{CALL_MCP_TOOL}|{FORGET}|{WRITE}|{PSY_SEARCH}|{PSY_FORGET})$"),"hooks":[command]}]
    })
}

fn canonical(mut value: Value) -> String {
    if let Some(group) = value.as_object_mut()
        && group.get("enabled").is_some_and(Value::is_boolean)
    {
        group.remove("enabled");
    }
    String::from_utf8(crate::canonical::canonical_bytes(&value)).expect("canonical JSON is UTF-8")
}

fn document(text: &str) -> Result<(jsonc_parser::cst::CstRootNode, jsonc_parser::cst::CstObject)> {
    json_settings::document(text, false).map_err(|cause| {
        Error::with(
            "AGY_SETTINGS_INVALID",
            "Antigravity CLI Hook configuration must be valid JSON.",
            json!({"locator":LOCATOR,"cause":cause}),
        )
    })
}

pub(super) fn disabled(text: &str) -> Result<bool> {
    let (_root, object) = document(text)?;
    Ok(object
        .get(NAME)
        .and_then(|prop| prop.to_serde_value())
        .is_some_and(|group| group["enabled"] == false))
}

pub(super) fn extract(text: &str) -> Result<Option<String>> {
    let (_root, object) = document(text)?;
    object
        .get(NAME)
        .map(|prop| {
            prop.to_serde_value()
                .map(canonical)
                .ok_or_else(|| Error::io("Invalid Memnive Hook group"))
        })
        .transpose()
}

// A provider can contain both direct commands and matcher groups.
fn user_hooks(mut provider: Value, id: &str) -> Value {
    let Some(events) = provider.as_object_mut() else {
        return json!({});
    };
    events.retain(|_, entries| {
        let Some(entries) = entries.as_array_mut() else {
            return false;
        };
        entries.retain_mut(|entry| {
            if let Some(hooks) = entry.get_mut("hooks").and_then(Value::as_array_mut) {
                hooks.retain(|hook| !adapters::ours(hook, id));
                !hooks.is_empty()
            } else {
                entry.get("command").is_some() && !adapters::ours(entry, id)
            }
        });
        !entries.is_empty()
    });
    provider
}

pub(super) fn plan(
    id: &str,
    current: Option<&str>,
    selection: &PersonaSelection,
) -> Result<Change> {
    let (root, object) = document(current.unwrap_or("{}\n"))?;
    let mut value = definition(id, selection);
    let property = object.get(NAME);
    let present = property
        .as_ref()
        .and_then(jsonc_parser::cst::CstObjectProp::to_serde_value)
        .unwrap_or_default();
    if adapters::other_connection(&present.to_string(), id).is_some() {
        return Err(Error::with(
            "AGY_HOOK_ALREADY_CONFIGURED",
            "Antigravity CLI already has the Hook group of another Memnive connection.",
            json!({"locator":LOCATOR,"remediation":"Remove the memnive group from the named hooks.json, then retry."}),
        ));
    }
    for (event, hooks) in user_hooks(present.clone(), id).as_object().unwrap() {
        if let Some(groups) = value[event].as_array_mut() {
            groups.extend_from_slice(hooks.as_array().unwrap());
        } else {
            value[event] = hooks.clone();
        }
    }
    // Keep the user's capture switch outside the receipt so diagnostics still report it.
    if let Some(enabled) = present.get("enabled") {
        value["enabled"] = enabled.clone();
    }
    let managed = canonical(value.clone());
    if present != value {
        if let Some(prop) = property {
            prop.set_value(json_settings::input(value));
        } else {
            object.append(NAME, json_settings::input(value));
        }
    }
    Ok(Change {
        component: "hook".into(),
        locator: LOCATOR.into(),
        action: if current.is_some() {
            "update"
        } else {
            "create"
        }
        .into(),
        expected: current.map(str::to_owned),
        replacement: Some(root.to_string()),
        managed,
    })
}

pub(super) fn remove(text: &str, id: &str) -> Result<String> {
    let (root, object) = document(text)?;
    if let Some(prop) = object.get(NAME) {
        let mut provider = prop.to_serde_value().unwrap_or_default();
        let enabled = provider.as_object_mut().and_then(|v| v.remove("enabled"));
        let mut kept = user_hooks(provider, id);
        if kept == json!({}) {
            prop.remove();
        } else {
            if let Some(enabled) = enabled {
                kept["enabled"] = enabled;
            }
            prop.set_value(json_settings::input(kept));
        }
    }
    Ok(root.to_string())
}

#[test]
fn only_boolean_switches_are_outside_the_receipt() {
    assert_eq!(canonical(json!({"enabled":false})), canonical(json!({})));
    assert_ne!(canonical(json!({"enabled":"false"})), canonical(json!({})));
}
