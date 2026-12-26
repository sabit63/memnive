//! Gemini shares its JSONC settings file with the MCP registration.
use super::{Change, Error, Result, adapters, json_mcp::GEMINI, json_settings};
use crate::hook::gemini::{FORGET, PSY_FORGET, PSY_SEARCH, WRITE};
use crate::platform::persona::PersonaSelection;
use jsonc_parser::cst::{CstObject, CstRootNode};
use serde_json::{Map, Value, json};

fn command(id: &str) -> String {
    format!("memnive __hook --host gemini --connection {id}")
}

fn definitions(id: &str, selection: &PersonaSelection) -> Map<String, Value> {
    let command = super::mcp_config::hook_command(command(id), selection);
    let mut groups = Map::new();
    for (event, matcher) in [
        ("BeforeAgent", "*".into()),
        ("AfterAgent", "*".into()),
        (
            "BeforeTool",
            format!("^(?:{FORGET}|{PSY_SEARCH}|{PSY_FORGET})$"),
        ),
        ("AfterTool", format!("^{WRITE}$")),
    ] {
        let hook = json!({
            "name":"memnive", "type":"command",
            "command":command, "timeout":15000
        });
        groups.insert(event.into(), json!([{"matcher":matcher, "hooks":[hook]}]));
    }
    groups
}

fn document(text: &str) -> Result<(CstRootNode, CstObject)> {
    json_settings::document(text, true).map_err(|cause| {
        Error::with(
            GEMINI.invalid_reason(),
            "Gemini CLI settings could not be edited safely.",
            json!({"locator":GEMINI.locator,"cause":cause}),
        )
    })
}

pub(super) fn disabled(text: &str) -> Result<bool> {
    let (_root, object) = document(text)?;
    json_settings::unique_property(&object, "hooksConfig")?;
    let config = object
        .get("hooksConfig")
        .and_then(|prop| prop.to_serde_value())
        .unwrap_or_default();
    Ok(config["enabled"] == false
        || config["disabled"]
            .as_array()
            .is_some_and(|names| names.iter().any(|name| name == super::mcp_config::NAME)))
}

fn owned(group: &Value, command: &str) -> bool {
    group["hooks"].as_array().is_some_and(|hooks| {
        hooks.iter().any(|hook| {
            hook["command"]
                .as_str()
                .is_some_and(|s| super::mcp_config::hook_base(s) == command)
        })
    })
}

pub(super) fn extract(text: &str, id: &str) -> Result<Option<String>> {
    let (_root, object) = document(text)?;
    json_settings::unique_property(&object, "hooks")?;
    let Some(prop) = object.get("hooks") else {
        return Ok(None);
    };
    let hooks = prop
        .object_value()
        .ok_or_else(|| Error::io("Invalid hooks object"))?;
    for event in hooks.properties() {
        json_settings::unique_property(
            &hooks,
            &event
                .decoded_name()
                .ok_or_else(|| Error::io("Invalid Hook event"))?,
        )?;
    }
    let command = command(id);
    adapters::settings_hooks_extract(
        &object
            .to_serde_value()
            .ok_or_else(|| Error::io("Invalid Gemini settings"))?,
        |g| owned(g, &command),
    )
}

pub(super) fn plan(
    id: &str,
    current: Option<&str>,
    refresh: bool,
    selection: &PersonaSelection,
) -> Result<Change> {
    let (root, object) = document(current.unwrap_or("{}\n"))?;
    let command = command(id);
    let replace = |_: &str, group: &Value| {
        if refresh && owned(group, &command) {
            return Ok(true);
        }
        let hooks = group["hooks"]
            .as_array()
            .ok_or_else(|| Error::io("Invalid Hook group"))?;
        if hooks.iter().any(|h| {
            h["command"]
                .as_str()
                .is_some_and(|s| adapters::MEMNIVE_HOOK.is_match(s))
        }) {
            return Err(Error::with(
                "GEMINI_HOOK_ALREADY_CONFIGURED",
                "Gemini CLI already has unmanaged Memnive hooks.",
                json!({"locator":GEMINI.locator,"remediation":"Remove the hooks that run memnive __hook from the named settings.json, then retry."}),
            ));
        }
        Ok(false)
    };
    json_settings::edit_hook_groups(&object, replace, definitions(id, selection))?;
    let next = root.to_string();
    Ok(Change {
        component: "hook".into(),
        locator: GEMINI.locator.into(),
        action: if current.is_some() {
            "update"
        } else {
            "create"
        }
        .into(),
        expected: current.map(str::to_owned),
        managed: extract(&next, id)?.ok_or_else(|| Error::io("Missing Gemini CLI hooks"))?,
        replacement: Some(next),
    })
}

pub(super) fn remove(text: &str, id: &str) -> Result<String> {
    let (root, object) = document(text)?;
    let command = command(id);
    json_settings::edit_hook_groups(&object, |_, group| Ok(owned(group, &command)), Map::new())?;
    Ok(root.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gemini_hooks_preserve_comments_in_empty_containers_and_reject_conflicts() {
        for text in [
            "{\n  \"hooks\": {\n    // keep\n  }\n}",
            "{\n  \"hooks\": {\n    \"BeforeAgent\": [\n      // keep\n    ]\n  }\n}",
            "{\n  \"hooks\": {} // keep\n}",
        ] {
            let next = plan("id", Some(text), false, &PersonaSelection::Inherit)
                .unwrap()
                .replacement
                .unwrap();
            assert!(next.contains("// keep"), "{next}");
            let removed = remove(&next, "id").unwrap();
            assert!(removed.contains("// keep"), "{removed}");
            assert_eq!(extract(&removed, "id").unwrap(), None);
        }
        let existing = plan("other", None, false, &PersonaSelection::Inherit)
            .unwrap()
            .replacement
            .unwrap();
        assert_eq!(
            plan("id", Some(&existing), false, &PersonaSelection::Inherit)
                .unwrap_err()
                .reason,
            "GEMINI_HOOK_ALREADY_CONFIGURED"
        );
        for invalid in [
            r#"{"hooks":false}"#,
            r#"{"hooks":{},"hooks":{}}"#,
            r#"{"hooks":{"AfterTool":false}}"#,
        ] {
            assert!(plan("id", Some(invalid), false, &PersonaSelection::Inherit).is_err());
        }
    }
}
