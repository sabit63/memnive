use serde::{Deserialize, Serialize};
use std::collections::HashSet;

/// Persona requested by the host for one scoped connection.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(
    tag = "mode",
    content = "personaId",
    rename_all = "camelCase",
    deny_unknown_fields
)]
pub enum PersonaSelection {
    /// Follow the current home setting, including when the field is omitted.
    #[default]
    Inherit,
    /// Suppress persona access for this connection.
    Disabled,
    /// Use only this persona, even if it later becomes unavailable.
    Explicit(String),
}

/// Host-supplied permissions. Tool arguments must never expand this grant.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MemoryAccess {
    /// Scopes whose memories may be read.
    pub read_scopes: Vec<String>,
    /// Scopes whose memories may be written; each must also be readable.
    pub write_scopes: Vec<String>,
    /// Default write destination, required whenever any scope is writable.
    #[serde(
        default,
        deserialize_with = "optional_string",
        skip_serializing_if = "Option::is_none"
    )]
    pub write_scope: Option<String>,
    /// Readable log destination for conversation capture and forgetting.
    #[serde(
        default,
        deserialize_with = "optional_string",
        skip_serializing_if = "Option::is_none"
    )]
    pub capture_scope: Option<String>,
}

pub fn optional_string<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    String::deserialize(deserializer).map(Some)
}

impl MemoryAccess {
    /// Parse the launch setting. This Rust helper maps top-level `null` to empty
    /// work grants. Inside an object, omit unused destinations. Explicit `null`
    /// is invalid for `writeScope` and `captureScope`.
    ///
    /// # Errors
    /// Returns the deserialization error for malformed settings, or
    /// `INVALID_ARGUMENT` if the permissions fail validation.
    pub fn parse(value: serde_json::Value) -> Result<Self, String> {
        let access: Self = if value.is_null() {
            Self::default()
        } else {
            serde_json::from_value(value).map_err(|error| error.to_string())?
        };
        access.validate().map_err(str::to_owned)?;
        Ok(access)
    }

    /// Checks scope limits and read/write grant consistency.
    /// Matches `validScopeGrants` and `MemoryAccessSchema` in the TypeScript contract.
    ///
    /// # Errors
    /// Returns `INVALID_ARGUMENT` if scope limits, names, or grants are inconsistent.
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.has_invalid_scope_shape() {
            return Err("INVALID_ARGUMENT");
        }
        if self.has_inconsistent_scope_grants() {
            return Err("INVALID_ARGUMENT");
        }
        Ok(())
    }

    fn has_invalid_scope_shape(&self) -> bool {
        let valid_name = |name: &str| (1..=64).contains(&name.chars().count());
        self.read_scopes.len() > 32
            || self.write_scopes.len() > 32
            || !self
                .read_scopes
                .iter()
                .chain(&self.write_scopes)
                .all(|name| valid_name(name))
            || self
                .write_scope
                .as_deref()
                .is_some_and(|name| !valid_name(name))
    }

    fn has_inconsistent_scope_grants(&self) -> bool {
        let reads: HashSet<_> = self.read_scopes.iter().collect();
        let writes: HashSet<_> = self.write_scopes.iter().collect();
        self.read_scopes
            .iter()
            .any(|name| name.trim_matches(js_whitespace) != name || name.contains(','))
            || reads.len() != self.read_scopes.len()
            || writes.len() != self.write_scopes.len()
            || !writes.is_subset(&reads)
            || self
                .write_scope
                .as_ref()
                .is_some_and(|name| !writes.contains(name))
            || (!writes.is_empty() && self.write_scope.is_none())
            || self
                .capture_scope
                .as_ref()
                .is_some_and(|name| !reads.contains(name) || writes.contains(name))
    }
}

/// Recognizes ECMAScript whitespace for matching host-side scope validation.
pub fn js_whitespace(value: char) -> bool {
    matches!(value, '\u{0009}'..='\u{000d}' | '\u{0020}' | '\u{00a0}' | '\u{1680}'
        | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}'
        | '\u{205f}' | '\u{3000}' | '\u{feff}')
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn capture_grants_require_a_separate_readable_destination() {
        let grant = json!({"readScopes":["log"],"writeScopes":[],"captureScope":"log"});
        assert!(MemoryAccess::parse(grant.clone()).is_ok());
        for name in [
            json!(null),
            json!(""),
            json!("unreadable"),
            json!("🙂".repeat(33)),
        ] {
            let mut invalid = grant.clone();
            invalid["captureScope"] = name;
            assert!(MemoryAccess::parse(invalid).is_err());
        }
        let mut invalid = grant;
        invalid["writeScopes"] = json!(["log"]);
        invalid["writeScope"] = json!("log");
        assert!(MemoryAccess::parse(invalid).is_err());
    }
}
