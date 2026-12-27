//! Ownership of the single Claude Code allow rule that Memnive can install.

use super::{
    Error, Result,
    adapters::{Change, hash},
    json_settings,
};
use serde_json::{Value, json};

pub(super) const SETTINGS: &str = "user:.claude/settings.json";
pub(super) const READ_RULE: &str = "mcp__memnive__memory_read";

fn parse(text: &str) -> Result<Value> {
    let settings: Value = serde_json::from_str(text).map_err(Error::io)?;
    validate(&settings)?;
    Ok(settings)
}

fn validate(settings: &Value) -> Result<()> {
    if !settings.is_object()
        || settings.get("permissions").is_some_and(|p| !p.is_object())
        || settings["permissions"]
            .get("allow")
            .is_some_and(|a| !a.is_array())
    {
        return Err(Error::with(
            "INTEGRATION_APPLY_FAILED",
            "Claude Code permissions must be an object and permissions.allow must be an array when present.",
            json!({"locator":SETTINGS,"remediation":"Correct the settings.json permissions structure, then retry."}),
        ));
    }
    Ok(())
}

fn allow(settings: &Value) -> &[Value] {
    settings["permissions"]["allow"]
        .as_array()
        .map_or(&[], Vec::as_slice)
}

fn allow_nodes(
    text: &str,
) -> Result<(
    jsonc_parser::cst::CstRootNode,
    jsonc_parser::cst::CstObject,
    jsonc_parser::cst::CstArray,
)> {
    let (root, object) = json_settings::settings(text)?;
    let permissions = object
        .object_value_or_create("permissions")
        .ok_or_else(|| Error::io("Invalid Claude permissions"))?;
    let allow = permissions
        .array_value_or_create("allow")
        .ok_or_else(|| Error::io("Invalid Claude permissions.allow"))?;
    Ok((root, permissions, allow))
}

pub(super) fn add(text: &str) -> Result<Option<String>> {
    let settings = parse(text)?;
    let (root, _, array) = allow_nodes(text)?;
    if allow(&settings).iter().any(|entry| entry == READ_RULE) {
        return Ok(None);
    }
    array.append(READ_RULE.into());
    Ok(Some(root.to_string()))
}

/// A receipt without a hash records an opted-in component using a user's rule.
pub(super) fn ownership(change: Option<&Change>) -> Result<Value> {
    let mut ownership = json!({"locator":SETTINGS});
    if let Some(change) = change {
        ownership["managedContentSha256"] = json!(hash(&change.managed));
        let previous = parse(change.expected.as_deref().unwrap_or("{}"))?;
        if previous.get("permissions").is_none() {
            ownership["createdContainer"] = json!("permissions");
        } else if previous["permissions"].get("allow").is_none() {
            ownership["createdContainer"] = json!("allow");
        }
    }
    Ok(ownership)
}

/// Locate the recorded rule even if its name changed between versions.
pub(super) fn owned(settings: &Value, digest: &str) -> Result<Option<String>> {
    validate(settings)?;
    let mut matches = allow(settings)
        .iter()
        .filter_map(Value::as_str)
        .filter(|entry| hash(entry) == digest);
    let rule = matches.next();
    if matches.next().is_some() {
        return Err(Error::io("Duplicate Claude Code allow rule"));
    }
    Ok(rule.map(str::to_owned))
}

pub(super) fn remove(text: &str, installed: &str, ownership: &Value) -> Result<String> {
    let index = rule_index(&parse(text)?, installed)?;
    let (root, permissions, allow) = allow_nodes(text)?;
    allow.elements().remove(index).remove();
    let created = ownership["createdContainer"].as_str();
    if allow.elements().is_empty() && matches!(created, Some("allow" | "permissions")) {
        permissions
            .get("allow")
            .expect("edited allow property")
            .remove();
        if permissions.properties().is_empty() && created == Some("permissions") {
            root.object_value()
                .unwrap()
                .get("permissions")
                .unwrap()
                .remove();
        }
    }
    Ok(root.to_string())
}

/// Leave exactly one recorded rule, under its current name.
pub(super) fn refresh(text: Option<&str>, digest: &str) -> Result<Option<Change>> {
    let source = text.unwrap_or("{}");
    let settings = parse(source)?;
    let (root, _, array) = allow_nodes(source)?;
    let recorded: Vec<_> = allow(&settings)
        .iter()
        .enumerate()
        .filter(|(_, entry)| entry.as_str().is_some_and(|entry| hash(entry) == digest))
        .map(|(index, _)| index)
        .collect();
    if digest == hash(READ_RULE) && recorded.len() == 1 {
        return Ok(None);
    }
    // A current rule unrelated to the receipt remains the user's on removal.
    let external = digest != hash(READ_RULE) && allow(&settings).iter().any(|e| e == READ_RULE);
    let at = recorded.first().copied().unwrap_or(allow(&settings).len());
    for index in recorded.into_iter().rev() {
        array.elements().remove(index).remove();
    }
    if !external {
        array.insert(at, READ_RULE.into());
    }
    Ok(Some(Change {
        component: "permissions".into(),
        locator: SETTINGS.into(),
        action: if text.is_some() { "update" } else { "create" }.into(),
        expected: text.map(str::to_owned),
        replacement: Some(root.to_string()),
        managed: if external { "" } else { READ_RULE }.into(),
    }))
}

fn rule_index(settings: &Value, installed: &str) -> Result<usize> {
    allow(settings)
        .iter()
        .position(|entry| entry == installed)
        .ok_or_else(|| Error::io("Recorded Claude Code allow rule is missing"))
}
