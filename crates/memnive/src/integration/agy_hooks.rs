//! Antigravity owns a top-level group for each Hook provider.
use super::{Change, Error, Result, json_settings, mcp_config::NAME};
use crate::platform::persona::PersonaSelection;
use serde_json::{Value, json};

pub(super) const LOCATOR: &str = "user:.gemini/config/hooks.json";

fn definition(id: &str, selection: &PersonaSelection) -> Value {
    let command = json!({"type":"command","command":super::mcp_config::hook_command(format!("memnive __hook --host agy --connection {id}"), selection),"timeout":15});
    json!({
        "PreInvocation":[command],
        "Stop":[command],
        "PreToolUse":[{"matcher":"^(?:call_mcp_tool|mcp_memnive_memory_forget|mcp_psynive_forget_search|mcp_psynive_forget)$","hooks":[command]}],
        "PostToolUse":[{"matcher":"^(?:call_mcp_tool|mcp_memnive_memory_forget|mcp_memnive_memory_write|mcp_psynive_forget_search|mcp_psynive_forget)$","hooks":[command]}]
    })
}

fn canonical(value: &Value) -> String {
    String::from_utf8(crate::canonical::canonical_bytes(value)).expect("canonical JSON is UTF-8")
}

fn document(text: &str) -> Result<(jsonc_parser::cst::CstRootNode, jsonc_parser::cst::CstObject)> {
    // The CST token stream can retain comments even with allow_comments disabled.
    serde_json::from_str::<Value>(text).map_err(|cause| {
        Error::with(
            "AGY_SETTINGS_INVALID",
            "Antigravity CLI Hook configuration must be valid JSON.",
            json!({"locator":LOCATOR,"cause":cause.to_string()}),
        )
    })?;
    let (root, object) = json_settings::settings(text)?;
    json_settings::unique_property(&object, NAME)?;
    Ok((root, object))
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
                .as_ref()
                .map(canonical)
                .ok_or_else(|| Error::io("Invalid Memnive Hook group"))
        })
        .transpose()
}

pub(super) fn plan(
    id: &str,
    current: Option<&str>,
    refresh: bool,
    selection: &PersonaSelection,
) -> Result<Change> {
    let (root, object) = document(current.unwrap_or("{}\n"))?;
    let value = definition(id, selection);
    let managed = canonical(&value);
    match object.get(NAME) {
        Some(prop) if prop.to_serde_value().as_ref() == Some(&value) => {}
        Some(prop) if refresh => prop.set_value(json_settings::input(value)),
        Some(_) => {
            return Err(Error::with(
                "AGY_HOOK_ALREADY_CONFIGURED",
                "Antigravity CLI already has an unmanaged Memnive Hook group.",
                json!({"locator":LOCATOR,"remediation":"Remove the memnive group from the named hooks.json, then retry."}),
            ));
        }
        None => {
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

pub(super) fn remove(text: &str) -> Result<String> {
    let (root, object) = document(text)?;
    if let Some(prop) = object.get(NAME) {
        prop.remove();
    }
    Ok(root.to_string())
}
