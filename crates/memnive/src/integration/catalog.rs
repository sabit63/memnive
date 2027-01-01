//! Read the existing Integration inventory without accessing its managed files.
use crate::error::{DispatchError, DispatchResult};
use crate::platform::{read_private_file, validate_private_directory};
use serde_json::Value;
use std::{collections::BTreeSet, io::Read, path::Path};

use super::{agent::Agent, skills};

pub(crate) fn read(path: &Path) -> DispatchResult<Vec<Value>> {
    snapshot(path).map(|(records, _)| records)
}

/// Keep exactly the bytes we parsed, including whitespace and absence.
pub(crate) fn snapshot(path: &Path) -> DispatchResult<(Vec<Value>, Option<Vec<u8>>)> {
    let failure = |cause: String| DispatchError {
        message: format!("Integration inventory '{}': {cause}", path.display()).into(),
        ..DispatchError::internal()
    };
    let schema_error = || failure("schema validation failed".into());
    if path.as_os_str().is_empty() {
        return Err(failure("empty path".into()));
    }
    let mut file = match read_private_file(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((Vec::new(), None)),
        Err(e) => {
            return Err(failure(format!(
                "cannot open private file ({}): {e}",
                e.kind()
            )));
        }
    };
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    validate_private_directory(parent).map_err(|e| {
        failure(format!(
            "invalid parent directory '{}' ({}): {e}",
            parent.display(),
            e.kind()
        ))
    })?;
    let mut text = String::new();
    file.read_to_string(&mut text)
        .map_err(|e| failure(format!("cannot read UTF-8 data: {e}")))?;
    let value: Value = serde_json::from_str(&text).map_err(|e| {
        failure(format!(
            "invalid JSON at line {}, column {}",
            e.line(),
            e.column()
        ))
    })?;
    if !keys(&value, &["schemaVersion", "records"]) || value["schemaVersion"].as_f64() != Some(1.0)
    {
        return Err(schema_error());
    }
    let records = value["records"].as_array().ok_or_else(schema_error)?;
    let mut identities = BTreeSet::new();
    for record in records {
        if !valid_record(record) || !identities.insert(record["integrationId"].as_str().unwrap()) {
            return Err(schema_error());
        }
    }
    Ok((records.clone(), Some(text.into_bytes())))
}

fn keys(value: &Value, allowed: &[&str]) -> bool {
    value
        .as_object()
        .is_some_and(|object| object.keys().all(|key| allowed.contains(&key.as_str())))
}
fn nonempty(value: &Value) -> bool {
    value.as_str().is_some_and(|s| !s.is_empty())
}
fn content_hash(value: &Value) -> bool {
    value.as_str().is_some_and(|s| {
        s.len() == 64
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}
fn uuid(value: &Value) -> bool {
    let Some(text) = value.as_str() else {
        return false;
    };
    let bytes = text.as_bytes();
    bytes.len() == 36
        && bytes.iter().enumerate().all(|(i, b)| {
            if [8, 13, 18, 23].contains(&i) {
                *b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
        && (b'1'..=b'8').contains(&bytes[14])
        && b"89abAB".contains(&bytes[19])
}
pub(crate) fn valid_record(value: &Value) -> bool {
    if !keys(
        value,
        &[
            "adapterApiVersion",
            "adapterId",
            "adapterVersion",
            "components",
            "createdAt",
            "host",
            "hostVersion",
            "integrationId",
            "managed",
            "personaSelection",
            "target",
        ],
    ) || super::mcp_config::selection(value).is_err()
        || !uuid(&value["integrationId"])
        || !nonempty(&value["adapterId"])
        || !nonempty(&value["adapterVersion"])
        || value["adapterApiVersion"].as_f64() != Some(1.0)
        || !matches!(
            value["host"].as_str(),
            Some("codex" | "claude_code" | "gemini" | "agy")
        )
        || !nonempty(&value["hostVersion"])
        || value["target"].as_str() != Some("user")
        || !value["createdAt"]
            .as_str()
            .is_some_and(|text| chrono::DateTime::parse_from_rfc3339(text).is_ok())
    {
        return false;
    }
    let Some(components) = value["components"].as_array() else {
        return false;
    };
    let adapter = value["adapterId"].as_str().unwrap_or_default();
    let agent = Agent::by_name(adapter);
    let json_target = agent.filter(|agent| agent.json_mcp().is_some());
    if json_target.map(Agent::host)
        != value["host"]
            .as_str()
            .filter(|host| matches!(*host, "gemini" | "agy"))
    {
        return false;
    }
    let mut names = BTreeSet::new();
    for component in components {
        let Some(name) = component.as_str() else {
            return false;
        };
        if !agent.is_some_and(|agent| agent.supports(name)) || !names.insert(name) {
            return false;
        }
    }
    if names.is_empty()
        || (json_target.is_some() || names.contains("permissions") || names.contains("skills"))
            && !names.contains("mcp")
        || !keys(
            &value["managed"],
            &names.iter().copied().collect::<Vec<_>>(),
        )
    {
        return false;
    }
    names.into_iter().all(|name| {
        let ownership = &value["managed"][name];
        if name == "skills" {
            let Some(agent) = agent else { return false };
            return keys(ownership, &["locator", "files", "path"])
                && ownership["locator"] == agent.locator("skills")
                && ownership["path"]
                    .as_str()
                    .is_some_and(|path| Path::new(path).is_absolute())
                && ownership["files"].as_object().is_some_and(|files| {
                    !files.is_empty()
                        && files.iter().all(|(path, hash)| {
                            skills::valid_relative_path(path) && content_hash(hash)
                        })
                });
        }
        let absolute = |value: &Value| value.as_str().is_some_and(|p| Path::new(p).is_absolute());
        let target = agent.expect("validated component");
        let valid_locator = ownership["locator"] == target.locator(name)
            || (target == Agent::Codex
                && name == "hook"
                && ownership["locator"] == "user:.codex/hooks.json");
        if !valid_locator || !absolute(&ownership["path"]) {
            return false;
        }
        if target == Agent::ClaudeCode && name == "mcp" {
            return keys(ownership, &["locator", "path", "managedContentSha256"])
                && content_hash(&ownership["managedContentSha256"]);
        }
        if !ownership["fileExisted"].is_boolean() {
            return false;
        }
        if name == "permissions" {
            return keys(
                ownership,
                &[
                    "locator",
                    "path",
                    "managedContentSha256",
                    "createdContainer",
                    "fileExisted",
                ],
            ) && match ownership.get("managedContentSha256") {
                Some(digest) => {
                    content_hash(digest)
                        && ownership.get("createdContainer").is_none_or(|container| {
                            matches!(container.as_str(), Some("permissions" | "allow"))
                        })
                }
                None => ownership.get("createdContainer").is_none(),
            };
        }
        keys(
            ownership,
            if target == Agent::Codex && name == "hook" {
                &[
                    "locator",
                    "path",
                    "fileExisted",
                    "managedContentSha256",
                    "trustedHashes",
                ]
            } else {
                &["locator", "path", "fileExisted", "managedContentSha256"]
            },
        ) && ownership.get("trustedHashes").is_none_or(|value| {
            value.as_array().is_some_and(|hashes| {
                let mut unique = BTreeSet::new();
                !hashes.is_empty()
                    && hashes.iter().all(|hash| {
                        hash.as_str().is_some_and(|hash| {
                            hash.strip_prefix("sha256:").is_some_and(|s| {
                                s.len() == 64
                                    && s.bytes()
                                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                            }) && unique.insert(hash)
                        })
                    })
            })
        }) && content_hash(&ownership["managedContentSha256"])
    })
}

#[cfg(test)]
#[path = "catalog_tests.rs"]
mod tests;
