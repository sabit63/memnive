use crate::api;
use jsonschema::Validator;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, OnceLock};

#[cfg(test)]
mod tests;

type ToolSchema = (&'static str, Value, Validator, Validator, Value);
static SCHEMAS: LazyLock<Vec<ToolSchema>> = LazyLock::new(|| {
    [
        (
            "memory_read",
            include_str!("../../../../contracts/generated/mcp/memory-read.contract.v1.json"),
        ),
        (
            "memory_write",
            include_str!("../../../../contracts/generated/mcp/memory-write.contract.v1.json"),
        ),
        (
            "memory_read_persona",
            include_str!(
                "../../../../contracts/generated/mcp/memory-read-persona.contract.v1.json"
            ),
        ),
        (
            "memory_write_persona",
            include_str!(
                "../../../../contracts/generated/mcp/memory-write-persona.contract.v1.json"
            ),
        ),
        (
            "memory_read_http",
            include_str!("../../../../contracts/generated/mcp/memory-read-http.contract.v1.json"),
        ),
        (
            "memory_persona_context",
            include_str!(
                "../../../../contracts/generated/mcp/memory-persona-context.contract.v1.json"
            ),
        ),
        (
            "memory_write_capture",
            include_str!(
                "../../../../contracts/generated/mcp/memory-write-capture.contract.v1.json"
            ),
        ),
        (
            "memory_write_http",
            include_str!("../../../../contracts/generated/mcp/memory-write-http.contract.v1.json"),
        ),
        (
            "memory_forget",
            include_str!("../../../../contracts/generated/mcp/memory-forget.contract.v1.json"),
        ),
        (
            "memory_admin",
            include_str!("../../../../contracts/generated/mcp/memory-admin.contract.v1.json"),
        ),
    ]
    .into_iter()
    .map(|(name, source)| {
        let source: Value = serde_json::from_str(source).expect("bundled MCP contract");
        let prepare = |field: &str| {
            let mut schema = source[field].clone();
            schema["type"] = json!("object");
            memnive_protocol::contract::normalize(&mut schema);
            let validator = memnive_protocol::contract::compile(schema.clone());
            (schema, validator)
        };
        let (schema, validator) = prepare("inputSchema");
        let (output_schema, output) = prepare("outputSchema");
        (name, schema, validator, output, output_schema)
    })
    .collect()
});
#[cfg(any(feature = "mcp", test))]
pub(crate) fn output_schema(name: &str) -> Option<Value> {
    SCHEMAS.iter().find(|s| s.0 == name).map(|s| s.4.clone())
}
#[cfg(any(feature = "mcp", test))]
pub(crate) fn valid_output(name: &str, value: &Value) -> bool {
    SCHEMAS.iter().any(|s| s.0 == name && s.3.is_valid(value))
}

#[cfg(any(feature = "mcp", test))]
pub(crate) fn schema(name: &str) -> Option<Value> {
    SCHEMAS.iter().find(|s| s.0 == name).map(|s| s.1.clone())
}
pub(super) fn argument_error(name: &str, input: &Value) -> String {
    let (Some(tool), Some(arguments)) = (DIAGNOSTICS.get(name), input.as_object()) else {
        return generic_argument_error();
    };
    if name != "memory_persona_context" && !arguments.contains_key("action") {
        return "Choose an action from the tool's input schema.".to_owned();
    }
    let mut candidates: Vec<_> = tool
        .branches
        .get_or_init(|| diagnostic_branches(tool.schema))
        .iter()
        .filter(|branch| {
            branch.discriminators.iter().all(|(name, choices)| {
                arguments
                    .get(*name)
                    .is_none_or(|value| choices.contains(value))
            })
        })
        .collect();
    let continuation = arguments.contains_key("cursor")
        && candidates
            .iter()
            .any(|branch| branch.required.contains(&"cursor"));
    candidates.retain(|branch| branch.required.contains(&"cursor") == continuation);
    let Some(first) = candidates.first() else {
        return generic_argument_error();
    };

    if let Some(budget) = arguments.get("charBudget")
        && first
            .properties
            .get("charBudget")
            .is_some_and(|v| !v.is_valid(budget))
    {
        let maximum = if name == "memory_admin" {
            256000
        } else {
            32000
        };
        return format!("charBudget must be an integer from 1000 to {maximum}.");
    }
    if continuation {
        if !first.properties["cursor"].is_valid(&input["cursor"]) {
            return "Invalid cursor format. Pass the cursor from the previous response unchanged."
                .to_owned();
        }
        return "Use only action, cursor and optional charBudget for a continuation.".to_owned();
    }
    let name = if matches!(name, "memory_read_http" | "memory_read_persona") {
        "memory_read"
    } else {
        name
    };
    if name == "memory_read" {
        match input["action"].as_str() {
            Some("search") if input.get("query").is_none() => {
                return "A new search requires query with 1 to 2000 characters.".to_owned();
            }
            Some("search")
                if input.get("validAt").is_some() && input.get("validPeriod").is_some() =>
            {
                return "Use either validAt or validPeriod.".to_owned();
            }
            Some("find")
                if input.get("words").is_none() && input.get("observedPeriod").is_none() =>
            {
                return "Find requires words or observedPeriod. For an identifier, pass it as a string in words and omit query.".to_owned();
            }
            Some("recent") if input.get("limit").is_some() && input.get("query").is_none() => {
                return "Recent requires query when limit is supplied. To resume without a filter, omit limit and use conversations for the count.".to_owned();
            }
            _ => {}
        }
    }

    let mut details: Vec<_> = arguments
        .iter()
        .filter_map(|(name, value)| field_error(name, value, &candidates))
        .take(3)
        .collect();
    let missing = first.required.iter().copied().filter(|name| {
        !arguments.contains_key(*name)
            && candidates
                .iter()
                .all(|branch| branch.required.contains(name))
    });
    details.extend(argument_names("missing arguments", missing));
    let unexpected = arguments.keys().map(String::as_str).filter(|name| {
        !candidates
            .iter()
            .any(|branch| branch.properties.contains_key(name))
    });
    details.extend(argument_names("unexpected arguments", unexpected));

    if details.is_empty() {
        let Some((field, reason)) = api::invalid_time(input) else {
            return generic_argument_error();
        };
        details.push(format!("{field}: {reason}"));
    }
    let rejected = |field: &str| {
        arguments.get(field).is_some_and(|value| {
            first
                .properties
                .get(field)
                .is_some_and(|schema| !schema.is_valid(value))
        })
    };
    let guidance = match (name, input["action"].as_str()) {
        ("memory_read", Some("session")) => {
            "Session accepts only the action field. Remove all other arguments."
        }
        ("memory_read", Some("recent")) if rejected("conversations") => {
            "Omit conversations or supply an integer count. Put filter text in query."
        }
        ("memory_read", Some("sources")) if rejected("ref") => {
            "Sources accepts only Claim or Topic refs. For a Memory, use get for the full text or context for nearby turns."
        }
        ("memory_read", Some("find")) if rejected("kinds") => {
            "Use [\"memory\"] for utterances or omit this filter to search all record types."
        }
        _ => "Check these arguments against the tool's input schema.",
    };
    format!("{}. {guidance}", details.join("; "))
}

struct DiagnosticBranch<'a> {
    properties: HashMap<&'a str, Arc<Validator>>,
    discriminators: Vec<(&'a str, &'a [Value])>,
    required: Vec<&'a str>,
}

struct ToolDiagnostics {
    schema: &'static Value,
    branches: OnceLock<Vec<DiagnosticBranch<'static>>>,
}

static DIAGNOSTICS: LazyLock<HashMap<&str, ToolDiagnostics>> = LazyLock::new(|| {
    SCHEMAS
        .iter()
        .map(|(name, schema, ..)| {
            (
                *name,
                ToolDiagnostics {
                    schema,
                    branches: OnceLock::new(),
                },
            )
        })
        .collect()
});

fn diagnostic_branches(schema: &Value) -> Vec<DiagnosticBranch<'_>> {
    let branches = schema
        .get("anyOf")
        .or_else(|| schema.get("oneOf"))
        .map_or_else(
            || std::slice::from_ref(schema),
            |union| {
                union
                    .as_array()
                    .expect("bundled MCP schema branches")
                    .as_slice()
            },
        );
    // References in property schemas resolve against this tool's own definitions.
    let mut validators = HashMap::new();
    branches
        .iter()
        .map(|branch| {
            let branch = resolve_ref(schema, branch).expect("bundled MCP schema branch");
            let mut properties = HashMap::new();
            let mut discriminators = Vec::new();
            for (name, property) in branch["properties"]
                .as_object()
                .expect("bundled MCP properties")
            {
                let validator = validators.entry(property).or_insert_with(|| {
                    Arc::new(memnive_protocol::contract::compile(json!({
                        "$defs": schema["$defs"],
                        "allOf": [property],
                    })))
                });
                properties.insert(name.as_str(), Arc::clone(validator));
                if let Some(choices) = discriminator_values(name, property, schema) {
                    discriminators.push((name.as_str(), choices));
                }
            }
            let required = branch["required"]
                .as_array()
                .expect("bundled MCP required arguments")
                .iter()
                .map(|name| name.as_str().expect("bundled MCP argument name"))
                .collect();
            DiagnosticBranch {
                properties,
                discriminators,
                required,
            }
        })
        .collect()
}

fn discriminator_values<'a>(
    name: &str,
    property: &'a Value,
    schema: &'a Value,
) -> Option<&'a [Value]> {
    let resolved = resolve_ref(schema, property)?;
    if let Some(value) = resolved.get("const") {
        return Some(std::slice::from_ref(value));
    }
    if name == "action" {
        return resolved["enum"].as_array().map(Vec::as_slice);
    }
    None
}

pub(super) fn resolve_ref<'a>(schema: &'a Value, mut node: &'a Value) -> Option<&'a Value> {
    while let Some(reference) = node["$ref"].as_str() {
        node = schema.pointer(reference.strip_prefix('#')?)?;
    }
    Some(node)
}

fn field_error(name: &str, value: &Value, candidates: &[&DiagnosticBranch<'_>]) -> Option<String> {
    let mut validators = candidates
        .iter()
        .filter_map(|branch| branch.properties.get(name));
    let first = validators.next()?;
    if let Some(error) = time_error(name, value) {
        return Some(error);
    }
    let first_error = first.validate(value).err()?;
    if validators.any(|validator| validator.validate(value).is_ok()) {
        return None;
    }
    Some(format!(
        "{name}{}: {}",
        first_error.instance_path(),
        first_error.masked()
    ))
}

fn time_error(name: &str, value: &Value) -> Option<String> {
    let check = |at: &Value| {
        if api::utc_timestamp(at).is_some() {
            None
        } else if api::timestamp(at).is_some_and(|ms| ms < 0) {
            Some("time must be at or after the Unix epoch")
        } else {
            Some("value must be an RFC 3339 time within UTC years 1970–9999")
        }
    };
    match name {
        "observedAt" | "knownAt" | "knownSince" | "nearTime" | "validAt" => {
            check(value).map(|reason| format!("{name}: {reason}"))
        }
        "observedPeriod" | "validPeriod" | "occurredPeriod" if !api::valid_period(value) => {
            for end in ["from", "to"] {
                if let Some(reason) = value.get(end).and_then(check) {
                    return Some(format!("{name}.{end}: {reason}"));
                }
            }
            Some(format!("{name}: from must be earlier than to"))
        }
        "confirmation" => value
            .get("issuedAt")
            .and_then(check)
            .map(|reason| format!("confirmation.issuedAt: {reason}")),
        "targets" => value
            .as_array()?
            .iter()
            .enumerate()
            .find_map(|(index, target)| {
                let reason = check(target.pointer("/ref/knownAt")?)?;
                Some(format!("targets[{index}].ref.knownAt: {reason}"))
            }),
        _ => None,
    }
}

fn argument_names<'a>(label: &str, mut names: impl Iterator<Item = &'a str>) -> Option<String> {
    let mut shown: Vec<_> = names.by_ref().take(5).map(display_argument_name).collect();
    if shown.is_empty() {
        return None;
    }
    let remaining = names.count();
    if remaining > 0 {
        shown.push(format!("and {remaining} more"));
    }
    Some(format!("{label}: {}", shown.join(", ")))
}

fn display_argument_name(name: &str) -> String {
    let mut remaining = 64;
    let mut shown = String::new();
    let mut chars = name.chars().map(char::escape_debug).peekable();
    while let Some(escaped) = chars.next() {
        if escaped.len() > remaining || (escaped.len() == remaining && chars.peek().is_some()) {
            shown.push('…');
            break;
        }
        remaining -= escaped.len();
        shown.extend(escaped);
    }
    shown
}

fn generic_argument_error() -> String {
    "Check action, refs, time ranges and other arguments against the tool's input schema."
        .to_owned()
}

pub(super) fn valid_times(input: &Value) -> bool {
    input.as_object().is_some_and(|arguments| {
        arguments
            .iter()
            .all(|(name, value)| time_error(name, value).is_none())
    })
}

pub(crate) fn valid(name: &str, input: &Value) -> bool {
    SCHEMAS.iter().any(|s| s.0 == name && s.2.is_valid(input)) && valid_times(input)
}
