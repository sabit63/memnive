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
    conflict_reason: "GEMINI_MCP_ALREADY_CONFIGURED",
};

pub(super) const AGY: Config = Config {
    agent: Agent::Agy,
    locator: "user:.gemini/config/mcp_config.json",
    args: mcp_config::AGY_ARGS,
    invalid_reason: "AGY_SETTINGS_INVALID",
    conflict_reason: "AGY_MCP_ALREADY_CONFIGURED",
};

pub(super) struct Config {
    agent: Agent,
    pub(super) locator: &'static str,
    pub(super) args: [&'static str; 3],
    invalid_reason: &'static str,
    conflict_reason: &'static str,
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

    fn property(&self, object: &CstObject, name: &str) -> Result<Option<CstObjectProp>> {
        let mut matches = object
            .properties()
            .into_iter()
            .filter(|property| property.decoded_name().as_deref() == Some(name));
        let first = matches.next();
        if matches.next().is_some() {
            return Err(self.invalid(format!("Duplicate JSON key: {name}")));
        }
        Ok(first)
    }

    fn servers(&self, object: &CstObject) -> Result<Option<(CstObjectProp, CstObject)>> {
        self.property(object, SERVERS)?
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
        let Some(entry) = self.property(&servers, mcp_config::NAME)? else {
            return Ok(None);
        };
        if let Some(object) = entry.object_value() {
            for name in ["command", "args"] {
                self.property(&object, name)?;
            }
        }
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
        let Some(entry) = self.property(&servers, mcp_config::NAME)? else {
            return Ok(text.into());
        };
        entry.remove();
        let kept = root.to_string();
        if !servers.properties().is_empty() {
            return Ok(kept);
        }
        let comments = comments(&root.children());
        property.remove();
        Ok(if self::comments(&root.children()) == comments {
            root.to_string()
        } else {
            kept
        })
    }

    /// Replaces the entry's value where it stands.
    fn replace(&self, text: &str, selection: &PersonaSelection) -> Result<String> {
        let (root, object) = self.document(text)?;
        let entry = match self.servers(&object)? {
            Some((_, servers)) => self.property(&servers, mcp_config::NAME)?,
            None => None,
        }
        .ok_or_else(|| self.invalid("The Memnive MCP entry is missing."))?;
        entry.set_value(self.entry(selection));
        Ok(root.to_string())
    }

    fn add(&self, text: Option<&str>, selection: &PersonaSelection) -> Result<(String, String)> {
        let (root, object) = self.document(text.unwrap_or("{}\n"))?;
        let servers = match self.servers(&object)? {
            Some((_, servers)) => servers,
            None => object
                .object_value_or_create(SERVERS)
                .ok_or_else(|| self.invalid("Could not create mcpServers."))?,
        };
        if self.property(&servers, mcp_config::NAME)?.is_some() {
            return Err(Error::with(
                self.conflict_reason,
                format!(
                    "{} already has an unmanaged MCP server named memnive.",
                    self.agent.label()
                ),
                json!({"locator":self.locator}),
            ));
        }
        servers.append(mcp_config::NAME, self.entry(selection));
        let next = root.to_string();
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
                    self.add(current, selection)?
                } else {
                    let retained =
                        adapters::previous(current, component, locator).map_err(|error| {
                            Error::with(
                                "INTEGRATION_APPLY_FAILED",
                                "GEMINI.md contains incomplete or ambiguous Memnive markers.",
                                error.details,
                            )
                        })?;
                    let style = current.unwrap_or_default();
                    let managed = adapters::block_newlines(style, &adapters::instructions());
                    (
                        adapters::append(
                            retained.as_deref(),
                            &managed,
                            super::toml::newline(style),
                        ),
                        managed,
                    )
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

    pub(super) fn refresh(
        &self,
        component: &str,
        text: &str,
        installed: &str,
        selection: &PersonaSelection,
    ) -> Result<Option<Change>> {
        let managed = if component == "mcp" {
            let mut args = self.args.to_vec();
            args.extend(mcp_config::persona_args(selection));
            String::from_utf8(crate::canonical::canonical_bytes(
                &mcp_config::directory_entry(&args),
            ))
            .map_err(|error| self.invalid(error))?
        } else {
            adapters::block_newlines(text, &adapters::instructions())
        };
        if installed == managed {
            return Ok(None);
        }
        let next = if component == "mcp" {
            self.replace(text, selection)?
        } else {
            text.replacen(installed, &managed, 1)
        };
        Ok(Some(Change {
            component: component.into(),
            locator: self.agent.locator(component).into(),
            action: "update".into(),
            expected: Some(text.into()),
            replacement: Some(next),
            managed,
        }))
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
            let (installed, _) = GEMINI.add(Some(original), &Default::default()).unwrap();
            assert_eq!(GEMINI.remove(&installed).unwrap(), original);
        }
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
            let (installed, _) = GEMINI.add(Some(commented), &Default::default()).unwrap();
            let removed = GEMINI.remove(&installed).unwrap();
            assert!(removed.contains(comment), "{removed}");
            assert_eq!(GEMINI.extract(&removed).unwrap(), None);
        }
        let (installed, _) = AGY.add(None, &Default::default()).unwrap();
        assert_eq!(AGY.remove(&installed).unwrap(), "{}\n");
    }

    #[test]
    fn removal_keeps_other_servers() {
        let original = "{\n  \"mcpServers\": {\n    \"other\": {\"command\":\"other\"}\n  }\n}\n";
        let (installed, _) = AGY.add(Some(original), &Default::default()).unwrap();
        assert_eq!(AGY.remove(&installed).unwrap(), original);
    }

    #[test]
    fn refresh_replaces_the_entry_in_place() {
        let stale = "{\n  \"mcpServers\": {\n    \"memnive\": {\"command\":\"memnive\",\"args\":[\"serve\"]},\n    \"other\": {\"command\":\"other\"}\n  },\n  \"theme\": \"dark\"\n}\n";
        let installed = GEMINI.extract(stale).unwrap().unwrap();
        let change = GEMINI
            .refresh("mcp", stale, &installed, &Default::default())
            .unwrap()
            .unwrap();
        let next = change.replacement.unwrap();
        assert_eq!(GEMINI.extract(&next).unwrap().unwrap(), change.managed);
        let memnive = next.find("\"memnive\"").unwrap();
        assert!(memnive < next.find("\"other\"").unwrap());
        assert!(next.find("\"other\"").unwrap() < next.find("\"theme\"").unwrap());
    }
}
