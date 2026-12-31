use super::{BeliefScope, DispatchResult, PARTNER_ID, conflict, invalid};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;

const MAX_ITEMS: usize = 10_000;

#[derive(Serialize)]
pub(super) struct Item {
    pub input_id: Option<String>,
    pub saved_at: Option<i64>,
    pub occurred_at: Option<i64>,
    pub text: String,
    pub partner_id: Option<String>,
}

impl Item {
    pub fn scope(&self) -> BeliefScope {
        self.partner_id
            .clone()
            .map_or(BeliefScope::Global, BeliefScope::Partner)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Text {
    text: String,
    #[serde(default, alias = "occurredAt")]
    occurred_at: Option<String>,
}

impl Text {
    fn into_item(self, partner_id: Option<String>) -> DispatchResult<Item> {
        let occurred_at = self
            .occurred_at
            .as_deref()
            .map(chrono::DateTime::parse_from_rfc3339)
            .transpose()
            .map_err(|_| invalid("Invalid additional timestamp"))?
            .map(|t| t.timestamp_millis());
        if occurred_at.is_some_and(|at| at < 0)
            || self.text.is_empty()
            || self.text.contains('\0')
            || self.text.chars().count() > 1_048_576
        {
            return Err(invalid("Invalid additional text or timestamp"));
        }
        Ok(Item {
            input_id: None,
            saved_at: None,
            occurred_at,
            text: self.text,
            partner_id,
        })
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Note {
    Document(Text),
    Plain(String),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Background {
    text: String,
    #[serde(default, alias = "occurredAt")]
    occurred_at: Option<String>,
    // Preserve the distinction between omission and an explicit null.
    #[serde(default, deserialize_with = "present")]
    partner_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "scope")]
    scope: Option<String>,
}

fn present<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Option<String>>, D::Error> {
    Option::deserialize(d).map(Some)
}

fn scope<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    String::deserialize(d).map(Some)
}

pub(super) fn additions(input: &Value) -> DispatchResult<(Vec<Item>, Vec<Item>)> {
    let notes: Vec<Note> =
        serde_json::from_str(input["additionalNotesJson"].as_str().unwrap_or("[]"))
            .map_err(|_| invalid("Invalid additional notes JSON"))?;
    let backgrounds: Vec<Background> =
        serde_json::from_str(input["additionalBackgroundsJson"].as_str().unwrap_or("[]"))
            .map_err(|_| invalid("Invalid additional backgrounds JSON"))?;
    check_counts(notes.len(), backgrounds.len())?;
    let notes = notes
        .into_iter()
        .map(|note| {
            let doc = match note {
                Note::Plain(text) => Text {
                    text,
                    occurred_at: None,
                },
                Note::Document(doc) => doc,
            };
            doc.into_item(Some(PARTNER_ID.into()))
        })
        .collect::<DispatchResult<_>>()?;
    let backgrounds = backgrounds
        .into_iter()
        .map(|doc| {
            let partner = match (doc.scope.as_deref(), doc.partner_id) {
                (Some("global"), None) | (None | Some("global"), Some(None)) => {
                    if input["allowGlobalAdditionalBackgrounds"] != true {
                        return Err(invalid(
                            "Global additional backgrounds require explicit approval",
                        ));
                    }
                    None
                }
                (None | Some("partner"), None) => Some(PARTNER_ID.into()),
                (None | Some("partner"), Some(Some(id))) if id == PARTNER_ID => Some(id),
                _ => return Err(invalid("Invalid or conflicting background scope")),
            };
            Text {
                text: doc.text,
                occurred_at: doc.occurred_at,
            }
            .into_item(partner)
        })
        .collect::<DispatchResult<_>>()?;
    Ok((notes, backgrounds))
}

pub(super) fn check_counts(notes: usize, backgrounds: usize) -> DispatchResult<()> {
    if notes > MAX_ITEMS || backgrounds > MAX_ITEMS {
        return Err(invalid(
            "A fork can contain at most 10,000 notes and 10,000 backgrounds",
        ));
    }
    Ok(())
}

// Filter in export order. A vanished ID must never turn into a smaller import.
pub(super) fn select(items: &mut Vec<Item>, selector: &Value, apply: bool) -> DispatchResult<()> {
    match selector.as_str() {
        Some("all") => return Ok(()),
        Some("none") => {
            items.clear();
            return Ok(());
        }
        _ => {}
    }
    let ids = selector
        .as_array()
        .ok_or_else(|| invalid("Invalid fork selector"))?;
    let mut remaining: HashSet<_> = ids.iter().filter_map(Value::as_str).collect();
    if remaining.len() != ids.len() {
        return Err(invalid("Duplicate or invalid input ID"));
    }
    items.retain(|item| {
        item.input_id
            .as_deref()
            .is_some_and(|id| remaining.remove(id))
    });
    if !remaining.is_empty() {
        return Err(if apply {
            conflict("Selected source material changed")
        } else {
            invalid("Unknown source input ID")
        });
    }
    Ok(())
}
