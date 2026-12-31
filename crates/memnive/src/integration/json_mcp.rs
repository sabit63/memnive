use super::{Change, Error, Result, adapters, agent::Agent, mcp_config};
use crate::platform::persona::PersonaSelection;
use jsonc_parser::cst::{CstInputValue, CstNode, CstObject, CstObjectProp, CstRootNode};
use serde_json::json;
use std::collections::BTreeMap;

const SERVERS: &str = "mcpServers";

pub(super) const GEMINI: Config = Config {
    agent: Agent::Gemini,
    locator: "user:.gemini/settings.json",
    args: mcp_config::GEMINI_ARGS,
    invalid_reason: "GEMINI_SETTINGS_INVALID",
};

pub(super) const AGY: Config = Config {
    agent: Agent::Agy,
    locator: "user:.gemini/config/mcp_config.json",
    args: mcp_config::AGY_ARGS,
    invalid_reason: "AGY_SETTINGS_INVALID",
};

pub(super) struct Config {
    agent: Agent,
    pub(super) locator: &'static str,
    pub(super) args: [&'static str; 3],
    invalid_reason: &'static str,
}

fn comments(nodes: &[CstNode]) -> usize {
    nodes
        .iter()
        .map(|node| usize::from(node.is_comment()) + comments(&node.children()))
        .sum()
}

pub(super) fn for_locator(locator: &str) -> Option<&'static Config> {
    [&GEMINI, &AGY]
        .into_iter()
        .find(|config| config.locator == locator)
}

impl Config {
    pub(super) fn invalid_reason(&self) -> &'static str {
        self.invalid_reason
    }

    fn invalid(&self, cause: impl std::fmt::Display) -> Error {
        Error::with(
            self.invalid_reason,
            format!(
                "{} MCP configuration could not be edited safely.",
                self.agent.label()
            ),
            json!({"locator":self.locator,"cause":cause.to_string()}),
        )
    }

    fn document(&self, text: &str) -> Result<(CstRootNode, CstObject)> {
        super::json_settings::document(text, self.agent == Agent::Gemini)
            .map_err(|error| self.invalid(error))
    }

    fn servers(&self, object: &CstObject) -> Result<Option<(CstObjectProp, CstObject)>> {
        object
            .get(SERVERS)
            .map(|property| {
                let servers = property
                    .object_value()
                    .ok_or_else(|| self.invalid("mcpServers must be a JSON object."))?;
                Ok((property, servers))
            })
            .transpose()
    }

    fn entry(&self, selection: &PersonaSelection) -> CstInputValue {
        let args = self
            .args
            .into_iter()
            .chain(mcp_config::persona_args(selection))
            .map(CstInputValue::from)
            .collect();
        CstInputValue::Object(vec![
            ("command".into(), mcp_config::COMMAND.into()),
            ("args".into(), CstInputValue::Array(args)),
        ])
    }

    pub(super) fn extract(&self, text: &str) -> Result<Option<String>> {
        let (_root, object) = self.document(text)?;
        let Some((_, servers)) = self.servers(&object)? else {
            return Ok(None);
        };
        let Some(entry) = servers.get(mcp_config::NAME) else {
            return Ok(None);
        };
        let value = entry
            .to_serde_value()
            .ok_or_else(|| self.invalid("Invalid Memnive MCP entry."))?;
        String::from_utf8(crate::canonical::canonical_bytes(&value))
            .map(Some)
            .map_err(|error| self.invalid(error))
    }

    /// Removes the entry, and `mcpServers` too once it holds no other server,
    /// unless removing it would also remove a comment.
    pub(super) fn remove(&self, text: &str) -> Result<String> {
        let (root, object) = self.document(text)?;
        let Some((property, servers)) = self.servers(&object)? else {
            return Ok(text.into());
        };
        let Some(entry) = servers.get(mcp_config::NAME) else {
            return Ok(text.into());
        };
        let mut preserved = String::new();
        super::json_settings::remove_item(entry.into(), &mut preserved);
        let kept = format!("{preserved}{root}");
        if !servers.properties().is_empty() {
            return Ok(kept);
        }
        let comments = comments(&root.children());
        property.remove();
        Ok(if self::comments(&root.children()) == comments {
            format!("{preserved}{root}")
        } else {
            kept
        })
    }

    /// Writes the entry, replacing one with the same name where it stands.
    pub(super) fn write(
        &self,
        text: Option<&str>,
        selection: &PersonaSelection,
    ) -> Result<(String, String)> {
        let (root, object) = self.document(text.unwrap_or("{}\n"))?;
        let servers = match self.servers(&object)? {
            Some((_, servers)) => servers,
            None => object
                .object_value_or_create(SERVERS)
                .ok_or_else(|| self.invalid("Could not create mcpServers."))?,
        };
        let mut preserved = String::new();
        match servers.get(mcp_config::NAME) {
            Some(entry) => {
                if let Some(value) = entry.value() {
                    super::json_settings::preserve_comments(&value, &mut preserved);
                }
                entry.set_value(self.entry(selection));
            }
            None => {
                servers.append(mcp_config::NAME, self.entry(selection));
            }
        }
        let next = format!("{preserved}{root}");
        let owned = self
            .extract(&next)?
            .ok_or_else(|| self.invalid("Could not read back the added entry."))?;
        Ok((next, owned))
    }

    pub(super) fn plan(
        &self,
        components: &[String],
        existing: &BTreeMap<String, Option<String>>,
        selection: &PersonaSelection,
    ) -> Result<Vec<Change>> {
        ["mcp", "instructions"]
            .into_iter()
            .filter(|name| components.iter().any(|component| component == name))
            .map(|component| {
                let locator = self.agent.locator(component);
                let current = existing.get(locator).and_then(Option::as_deref);
                let (next, managed) = if component == "mcp" {
                    self.write(current, selection)?
                } else {
                    adapters::replace_instructions(current)
                };
                Ok(Change {
                    component: component.into(),
                    locator: locator.into(),
                    action: if current.is_some() {
                        "update"
                    } else {
                        "create"
                    }
                    .into(),
                    expected: current.map(str::to_owned),
                    replacement: Some(next),
                    managed,
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::{AGY, GEMINI};

    #[test]
    fn removal_restores_a_file_without_other_servers() {
        for original in [
            "{}\n",
            "{\n  \"theme\": \"dark\"\n}\n",
            "{\n  // Keep this comment\n  \"theme\": \"dark\"\n}\n",
        ] {
            let (installed, _) = GEMINI.write(Some(original), &Default::default()).unwrap();
            assert_eq!(GEMINI.remove(&installed).unwrap(), original);
        }
        let removed = GEMINI
            .remove(r#"{"mcpServers":{"other":{}, /* keep */ "memnive":{}}}"#)
            .unwrap();
        assert_eq!(removed.matches("/* keep */").count(), 1);
        assert_eq!(
            GEMINI
                .document(&removed)
                .unwrap()
                .1
                .to_serde_value()
                .unwrap(),
            serde_json::json!({"mcpServers":{"other":{}}})
        );
        for (commented, comment) in [
            (
                "{\n  \"mcpServers\": {\n    // \"old\": {\"command\":\"old\"}\n  }\n}\n",
                "// \"old\"",
            ),
            (
                "{\n  \"mcpServers\": /* configured by the team */ {}\n}\n",
                "/* configured by the team */",
            ),
            (
                "{\n  // MCP servers\n  \"mcpServers\": {}\n}\n",
                "// MCP servers",
            ),
            (
                "{\n  \"mcpServers\": {} // trailing note\n}\n",
                "// trailing note",
            ),
        ] {
            let (installed, _) = GEMINI.write(Some(commented), &Default::default()).unwrap();
            let removed = GEMINI.remove(&installed).unwrap();
            assert!(removed.contains(comment), "{removed}");
            assert_eq!(GEMINI.extract(&removed).unwrap(), None);
        }
        let (installed, _) = AGY.write(None, &Default::default()).unwrap();
        assert_eq!(AGY.remove(&installed).unwrap(), "{}\n");
    }

    #[test]
    fn gemini_preserves_comments_inside_replaced_and_removed_entries() {
        let text = r#"{"mcpServers":{"memnive": /* note */ {
            // command
            "command":"old", "args":[/* argument */ "old"]
        }}}"#;
        let (updated, owned) = GEMINI.write(Some(text), &Default::default()).unwrap();
        assert_eq!(GEMINI.extract(&updated).unwrap(), Some(owned));
        let removed = GEMINI.remove(text).unwrap();
        assert_eq!(GEMINI.extract(&removed).unwrap(), None);
        for edited in [updated, removed] {
            for comment in ["/* note */", "// command", "/* argument */"] {
                assert_eq!(edited.matches(comment).count(), 1, "{edited}");
            }
        }
    }

    #[test]
    fn removal_keeps_other_servers() {
        let original = "{\n  \"mcpServers\": {\n    \"other\": {\"command\":\"other\"}\n  }\n}\n";
        let (installed, _) = AGY.write(Some(original), &Default::default()).unwrap();
        assert_eq!(AGY.remove(&installed).unwrap(), original);
    }

    #[test]
    fn an_existing_entry_is_replaced_in_place() {
        let stale = "{\n  \"mcpServers\": {\n    \"memnive\": {\"command\":\"memnive\",\"args\":[\"serve\"]},\n    \"other\": {\"command\":\"other\"}\n  },\n  \"theme\": \"dark\"\n}\n";
        let (next, managed) = GEMINI.write(Some(stale), &Default::default()).unwrap();
        assert_eq!(GEMINI.extract(&next).unwrap().unwrap(), managed);
        let memnive = next.find("\"memnive\"").unwrap();
        assert!(memnive < next.find("\"other\"").unwrap());
        assert!(next.find("\"other\"").unwrap() < next.find("\"theme\"").unwrap());
    }
}
