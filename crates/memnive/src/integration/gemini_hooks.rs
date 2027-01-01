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
    if object
        .get("hooks")
        .is_some_and(|prop| prop.object_value().is_none())
    {
        return Err(Error::io("Invalid hooks object"));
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
    selection: &PersonaSelection,
) -> Result<Change> {
    let (root, object) = document(current.unwrap_or("{}\n"))?;
    let replace = |hook: &Value| {
        if adapters::ours(hook, id) {
            return Ok(true);
        }
        if adapters::is_memnive_hook(hook) {
            return Err(Error::with(
                "GEMINI_HOOK_ALREADY_CONFIGURED",
                "Gemini CLI already has unmanaged Memnive hooks.",
                json!({"locator":GEMINI.locator,"remediation":"Remove the hooks that run memnive __hook from the named settings.json, then retry."}),
            ));
        }
        Ok(false)
    };
    let preserved = json_settings::edit_hook_groups(&object, replace, definitions(id, selection))?;
    let next = format!("{preserved}{root}");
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
    let preserved =
        json_settings::edit_hook_groups(&object, |hook| Ok(adapters::ours(hook, id)), Map::new())?;
    Ok(format!("{preserved}{root}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gemini_keeps_comments_before_a_comma_after_empty_hook_containers() {
        let group = r#"[{"hooks":[{"command":"memnive __hook --host gemini --connection id"}]}]"#;
        for text in [
            format!("{{\"hooks\":{{\"BeforeAgent\":{group}\n// keep\n,\"Other\":[]}}}}"),
            format!("{{\"hooks\":{{\"BeforeAgent\":{group}}}\n// keep\n,\"theme\":\"dark\"}}"),
        ] {
            let removed = remove(&text, "id").unwrap();
            assert_eq!(removed.matches("// keep").count(), 1, "{removed}");
            assert_eq!(extract(&removed, "id").unwrap(), None);
        }
    }

    #[test]
    fn gemini_preserves_comments_inside_owned_groups_and_shared_hooks() {
        let text = r#"{"hooks":{"BeforeAgent":[
            { /* group */ "hooks":[{"command":"memnive __hook --host gemini --connection id"}]},
            {"hooks":[{"command":"other"}, {
                // command
                "command":"memnive __hook --host gemini --connection id"
            }]}
        ]}}"#;
        let updated = plan("id", Some(text), &PersonaSelection::Inherit)
            .unwrap()
            .replacement
            .unwrap();
        assert!(extract(&updated, "id").unwrap().is_some());
        let removed = remove(text, "id").unwrap();
        assert_eq!(extract(&removed, "id").unwrap(), None);
        for edited in [updated, removed] {
            assert!(edited.contains("other"));
            for comment in ["/* group */", "// command"] {
                assert_eq!(edited.matches(comment).count(), 1, "{edited}");
            }
        }
    }

    #[test]
    fn gemini_keeps_inline_comments_before_owned_groups_and_commands() {
        let text = r#"{"hooks":{"BeforeAgent":[/* group */ {"hooks":[{"command":"memnive __hook --host gemini --connection id"}]}, {"hooks":[{"command":"other"}, /* command */ {"command":"memnive __hook --host gemini --connection id"}]}]}}"#;
        let removed = remove(text, "id").unwrap();
        assert_eq!(removed.matches("/* group */").count(), 1);
        assert_eq!(removed.matches("/* command */").count(), 1);
        assert!(removed.contains("other"));
        assert!(!removed.contains("__hook"));
        assert_eq!(extract(&removed, "id").unwrap(), None);
    }

    #[test]
    fn gemini_hooks_preserve_comments_in_empty_containers_and_reject_conflicts() {
        for text in [
            "{\n  \"hooks\": {\n    // keep\n  }\n}",
            "{\n  \"hooks\": {\n    \"BeforeAgent\": [\n      // keep\n    ]\n  }\n}",
            "{\n  \"hooks\": {} // keep\n}",
        ] {
            let next = plan("id", Some(text), &PersonaSelection::Inherit)
                .unwrap()
                .replacement
                .unwrap();
            assert!(next.contains("// keep"), "{next}");
            let removed = remove(&next, "id").unwrap();
            assert!(removed.contains("// keep"), "{removed}");
            assert_eq!(extract(&removed, "id").unwrap(), None);
        }
        let existing = plan("other", None, &PersonaSelection::Inherit)
            .unwrap()
            .replacement
            .unwrap();
        assert_eq!(
            plan("id", Some(&existing), &PersonaSelection::Inherit)
                .unwrap_err()
                .reason,
            "GEMINI_HOOK_ALREADY_CONFIGURED"
        );
        for invalid in [
            r#"{"hooks":false}"#,
            r#"{"hooks":{},"hooks":{}}"#,
            r#"{"hooks":{"AfterTool":false}}"#,
        ] {
            assert!(plan("id", Some(invalid), &PersonaSelection::Inherit).is_err());
        }
    }
}
