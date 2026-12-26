//! Counts and permissions from one history scan.
use super::{Error, Result};
use chrono::{DateTime, NaiveDate};
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Scan {
    config_revision: u64,
    scopes: Vec<Permission>,
    pub rows: Vec<Row>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Permission {
    scope_id: String,
    generation: bool,
    embedding: bool,
}

#[derive(Deserialize)]
pub(super) struct Row {
    pub directory: String,
    pub suggestion: Suggestion,
    pub groups: Vec<Group>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Suggestion {
    pub scope_id: Option<String>,
    pub reason: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Group {
    pub key: String,
    pub source: String,
    pub sessions: u64,
    #[serde(deserialize_with = "utc_date")]
    first_at: NaiveDate,
    #[serde(deserialize_with = "utc_date")]
    last_at: NaiveDate,
}

fn utc_date<'de, D: Deserializer<'de>>(source: D) -> std::result::Result<NaiveDate, D::Error> {
    DateTime::parse_from_rfc3339(&String::deserialize(source)?)
        .map(|timestamp| timestamp.naive_utc().date())
        .map_err(serde::de::Error::custom)
}

impl Scan {
    pub fn groups(&self) -> impl Iterator<Item = &Group> {
        self.rows.iter().flat_map(|row| &row.groups)
    }

    pub fn provider_warning(&self, id: &str, name: &str) -> Result<Option<String>> {
        let scope = self
            .scopes
            .iter()
            .find(|s| s.scope_id == id)
            .ok_or_else(super::scope_changed)?;
        let purpose = match (scope.generation, scope.embedding) {
            (true, true) => "generation and embedding",
            (true, false) => "generation",
            (false, true) => "embedding",
            (false, false) => return Ok(None),
        };
        Ok(Some(format!(
            "{name} sends imported memories to the selected provider for {purpose}."
        )))
    }

    pub fn mapped_import(&self, mut request: Value, mappings: Value) -> Result<Value> {
        request["mappings"] = mappings;
        request["expectedConfigRevision"] = json!(self.config_revision);
        if !memnive_protocol::contract::operation_input("admin.history.import", &request) {
            return Err(Error::usage(
                "History mappings must map group keys to Scope IDs or null.",
            ));
        }
        let keys: HashSet<_> = self.groups().map(|g| &g.key).collect();
        if request["mappings"]
            .as_object()
            .expect("validated mappings")
            .keys()
            .any(|key| !keys.contains(key))
        {
            return Err(Error::usage(
                "A history group changed. Run history scan and review the mappings.",
            ));
        }
        Ok(request)
    }
}

pub(crate) fn agent_name(source: &str) -> &str {
    match source {
        "codex" => "Codex",
        "claude-code" => "Claude Code",
        "agy" => "Antigravity CLI",
        other => other,
    }
}

pub(super) fn agent_summary<'a>(groups: impl IntoIterator<Item = &'a Group>) -> String {
    let mut counts = BTreeMap::new();
    let mut first = NaiveDate::MAX;
    let mut last = NaiveDate::MIN;
    for group in groups {
        *counts.entry(agent_name(&group.source)).or_insert(0) += group.sessions;
        first = first.min(group.first_at);
        last = last.max(group.last_at);
    }
    let counts = counts
        .into_iter()
        .map(|(agent, n)| format!("{agent} {}", counted(n, "session")))
        .collect::<Vec<_>>()
        .join(", ");
    format!("{counts} · {first} – {last} UTC")
}

pub(super) fn counted(count: u64, noun: &str) -> String {
    let plural = if count == 1 { "" } else { "s" };
    format!("{count} {noun}{plural}")
}
