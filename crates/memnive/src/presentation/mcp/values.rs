use crate::markdown::code;
pub(crate) use crate::presentation::export::{environment, memory_ref};
use serde_json::Value;
use std::fmt::Write as _;

pub(super) fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

pub(super) fn reference(kind: &str, id: &Value, known_at: &Value) -> String {
    if kind == "memory" {
        return memory_ref(id);
    }
    let time = crate::api::timestamp(known_at).expect("validated record time");
    format!("{}_{}_{time}", &kind[..1], text(id).replace('-', ""))
}

pub(super) fn ref_line(reference: &str) -> String {
    format!("Ref: {}\n", code(reference))
}

pub(super) fn kind(kind: &str) -> &'static str {
    match kind {
        "memory" => "Memory",
        "claim" => "Claim",
        "topic" => "Topic",
        "entity" => "Entity",
        _ => "Record",
    }
}

/// Only share values that are identical for every displayed Memory, including
/// context-only turns. Page headings are repeated on Markdown continuations.
#[derive(Default)]
pub(super) struct Shared {
    pub conversation: bool,
    saved: bool,
    environment: bool,
    observed_day: bool,
}

fn utc_parts(at: &Value) -> Option<(&str, &str)> {
    at.as_str()?.strip_suffix('Z')?.split_once('T')
}

impl Shared {
    pub fn write_header(&mut self, heading: &mut String, known_at: &Value, rows: &[&Value]) {
        let Some((first, rest)) = rows.split_first() else {
            return;
        };
        let common = |key: &str| {
            !rest.is_empty()
                && first.get(key).is_some()
                && rest.iter().all(|row| row[key] == first[key])
        };
        if let Some(saved) = first["savedAt"].as_str()
            && (common("savedAt") || rows.len() == 1 && first["savedAt"] == *known_at)
        {
            self.saved = true;
            let stamp = if saved == known_at {
                "same as Known at"
            } else {
                saved
            };
            writeln!(heading, "Saved: {stamp}").expect("String write");
        }
        if !rest.is_empty()
            && let Some((date, _)) = utc_parts(&first["occurredAt"])
            && rest
                .iter()
                .all(|row| utc_parts(&row["occurredAt"]).is_some_and(|(d, _)| d == date))
        {
            self.observed_day = true;
            writeln!(heading, "Observed date: {date} UTC").expect("String write");
        }
        if common("environment") {
            self.environment = true;
            environment(heading, first);
        }
    }

    pub fn attributes(&self, details: &mut String, value: &Value) {
        if !self.saved {
            writeln!(details, "Saved: {}", text(&value["savedAt"])).expect("String write");
        }
        if let Some(speaker) = value["speaker"].as_str() {
            writeln!(details, "Speaker: {}", code(speaker)).expect("String write");
        }
        if self.observed_day {
            let (_, time) = utc_parts(&value["occurredAt"]).expect("common UTC date");
            writeln!(
                details,
                "Observed: {}",
                time.strip_suffix(".000").unwrap_or(time)
            )
            .expect("String write");
        } else if let Some(at) = value["occurredAt"].as_str() {
            writeln!(details, "Observed: {at}").expect("String write");
        }
        if !self.environment {
            environment(details, value);
        }
    }
}

pub(super) fn span(start: &Value, end: &Value, total: &Value) -> String {
    let total = total
        .as_u64()
        .map_or_else(String::new, |n| format!(" of {n}"));
    format!("Characters: [{start}, {end}){total}\n")
}

pub(crate) fn excerpt(value: &Value) -> String {
    format!(
        "{}{}{}",
        if value["omittedBefore"] == true {
            "…\n"
        } else {
            ""
        },
        text(&value["text"]),
        if value["omittedAfter"] == true {
            "\n…"
        } else {
            ""
        }
    )
}

pub(super) fn excerpt_range(value: &Value) -> String {
    span(&value["start"], &value["end"], &value["total"])
}

pub(super) fn bound(value: &Value) -> String {
    if let Some(at) = value["resolvedAt"].as_str() {
        return at.to_owned();
    }
    match text(&value["kind"]) {
        "absolute" => code(text(&value["value"])),
        "relative" => format!("{} days relative to evidence", value["offsetDays"]),
        "unbounded" => "unbounded".into(),
        _ => "unknown".into(),
    }
}

pub(crate) fn diagnostics(output: &mut String, values: &Value) {
    for value in values.as_array().into_iter().flatten() {
        let diagnostic = match text(&value["code"]) {
            "KNOWLEDGE_EMPTY" => {
                let kinds: Vec<_> = value["values"]["kinds"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|kind| match kind.as_str()? {
                        "claim" => Some("Claims"),
                        "topic" => Some("Topics"),
                        "entity" => Some("Entities"),
                        _ => None,
                    })
                    .collect();
                let kinds = if kinds.is_empty() {
                    "knowledge of the selected kinds".into()
                } else {
                    kinds.join(" or ")
                };
                format!(
                    "The readable Scopes have no {kinds} yet. Memnive builds this knowledge later from Memories saved with `memory_write remember`."
                )
            }
            "SEMANTIC_UNAVAILABLE" => {
                "Semantic search is unavailable. Showing lexical results.".into()
            }
            "PERSONA_UNAVAILABLE" => "Persona memory is unavailable for this request.".into(),
            "STORAGE_UNAVAILABLE" => "Memory storage is unavailable.".into(),
            "PROJECT_AMBIGUOUS" => "The working directory matches multiple projects.".into(),
            "NOT_FOUND" if value["values"]["scope"].is_string() => {
                format!(
                    "Configured Scope {} was unavailable.",
                    code(text(&value["values"]["scope"]))
                )
            }
            "SCOPE_ROLE_MISMATCH" if value["values"]["writeScope"].is_string() => format!(
                "Configured Scope {} holds conversation logs and is not writable.",
                code(text(&value["values"]["writeScope"]))
            ),
            "SCOPE_ROLE_MISMATCH" if value["values"]["captureScope"].is_string() => format!(
                "Configured capture Scope {} holds knowledge and cannot receive conversation logs.",
                code(text(&value["values"]["captureScope"]))
            ),
            code => code.to_owned(),
        };
        writeln!(output, "Diagnostic: {diagnostic}\n").expect("String write");
    }
}
