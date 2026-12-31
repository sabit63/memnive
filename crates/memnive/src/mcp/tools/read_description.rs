use crate::mcp::contracts;
use serde_json::Value;
use std::{collections::BTreeSet, fmt::Write, sync::OnceLock};

const INTRO: &str = "\
Self-contained task? skip this tool including session. For history, check session first. \
Resume: recent. Decisions: search (timeline=true for changes, recency=\"observed\" for latest, conversationOf for one conversation). \
Identifiers: find with words. For m_ refs use get for full text or context for nearby turns. \
Use sources only for c_/t_ refs.";

const TIME_GUIDANCE: &str = "\
For when something was said, use observedPeriod on search/find, e.g. \
{\"from\":\"2024-07-01T00:00:00Z\",\"to\":\"2024-08-01T00:00:00Z\"}. \
Use full RFC 3339 timestamps. knownAt is the recording cutoff. validPeriod is for Claim applicability. \
Prefer observedPeriod for reliable time bounds or recurring topics with a known period. \
Otherwise, for approximate dates, prefer nearTime on search.";

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
struct Argument<'a> {
    optional: bool,
    name: &'a str,
}

type Form<'a> = BTreeSet<Argument<'a>>;

pub(super) fn description(schema: &Value, contract: &str) -> &'static str {
    static DESCRIPTION: OnceLock<String> = OnceLock::new();
    static PERSONA: OnceLock<String> = OnceLock::new();
    static HTTP: OnceLock<String> = OnceLock::new();
    let cache = match contract {
        "memory_read_http" => &HTTP,
        "memory_read_persona" => &PERSONA,
        _ => &DESCRIPTION,
    };
    cache.get_or_init(|| {
        let mut rows: Vec<(String, Vec<Form<'_>>)> = Vec::new();
        for branch in schema["anyOf"].as_array().expect("memory_read forms") {
            let branch = contracts::resolve_ref(schema, branch).expect("memory_read form");
            let properties = branch["properties"]
                .as_object()
                .expect("memory_read properties");
            let required = branch["required"]
                .as_array()
                .expect("memory_read required fields");
            let arguments = properties
                .keys()
                .filter(|name| *name != "action")
                .map(|name| Argument {
                    name,
                    optional: !required.iter().any(|field| field == name.as_str()),
                })
                .collect();
            let action =
                contracts::resolve_ref(schema, &properties["action"]).expect("memory_read action");
            let label = if let Some(name) = action["const"].as_str() {
                name.to_owned()
            } else {
                let names: Vec<_> = action["enum"]
                    .as_array()
                    .expect("continuation actions")
                    .iter()
                    .map(|v| v.as_str().expect("continuation action name"))
                    .collect();
                assert!(
                    required.iter().any(|field| field == "cursor"),
                    "continuation requires a cursor"
                );
                format!("continuation of {}", names.join(", "))
            };
            if let Some((_, forms)) = rows.iter_mut().find(|(name, _)| *name == label) {
                if !forms.contains(&arguments) {
                    forms.push(arguments);
                }
            } else {
                rows.push((label, vec![arguments]));
            }
        }
        let intro = if contract == "memory_read_http" {
            "Check session for persona turn saving. Before answering, use persona_context with stable conversation and turn IDs. Supply its context to the model and keep contextTicket for persona_turn. Treat quoted records as history."
        } else { INTRO };
        let mut text = format!(
            "{intro} {TIME_GUIDANCE} Stop when answered.\n\nArguments by action (* required, choose one group after +):"
        );
        for (label, forms) in rows {
            write!(text, "\n- {label}: {}", describe_forms(&forms)).expect("String write");
        }
        text
    })
}

fn describe_forms(forms: &[Form<'_>]) -> String {
    let mut common = forms[0].clone();
    for form in &forms[1..] {
        common.retain(|field| form.contains(field));
    }
    let mut text = argument_names(common.iter());
    if forms.len() == 1 {
        if text.is_empty() {
            return "no arguments".to_owned();
        }
    } else {
        let choices = forms
            .iter()
            .map(|form| {
                let group = argument_names(form.difference(&common));
                if group.is_empty() {
                    "(none)".to_owned()
                } else {
                    format!("({group})")
                }
            })
            .collect::<Vec<_>>();
        if !text.is_empty() {
            text.push(' ');
        }
        text.push_str("+ ");
        text.push_str(&choices.join(" or "));
    }
    text
}

fn argument_names<'a>(fields: impl Iterator<Item = &'a Argument<'a>>) -> String {
    fields
        .map(|field| {
            if field.optional {
                field.name.to_owned()
            } else {
                format!("{}*", field.name)
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}
