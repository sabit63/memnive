//! Private bounded worker log with the existing content/occurrence cursors.
#[cfg(feature = "cli")]
mod follow;
#[cfg(feature = "cli")]
pub use follow::read_worker_log_follow_page;

use crate::platform;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Read, Write},
    path::Path,
    sync::Mutex,
};

const ROTATE_BYTES: u64 = 1 << 20;
const CODE_UNITS: usize = 128;
const MESSAGE_UNITS: usize = 512;
// All writers belong to the lease-holding Worker. Serialize rotation with appends.
static APPEND_LOCK: Mutex<()> = Mutex::new(());

fn truncate_utf16(text: &str, limit: usize) -> &str {
    let mut units = 0;
    for (offset, ch) in text.char_indices() {
        units += ch.len_utf16();
        if units > limit {
            return &text[..offset];
        }
    }
    text
}

fn valid(value: &Value) -> Option<Value> {
    let created = value["createdAt"].as_str()?;
    chrono::DateTime::parse_from_rfc3339(created).ok()?;
    let level = value["level"].as_str()?;
    if !matches!(level, "info" | "warning" | "error") {
        return None;
    }
    let code = value["code"].as_str()?;
    let message = value["message"].as_str()?;
    if !(1..=CODE_UNITS).contains(&code.encode_utf16().count())
        || !(1..=MESSAGE_UNITS).contains(&message.encode_utf16().count())
    {
        return None;
    }
    let mut entry = json!({"createdAt":created,"level":level,"code":code,"message":message});
    let work = &value["work"];
    if let Some(scope) = work["scopeId"]
        .as_str()
        .and_then(|scope| scope.parse::<memnive_core::ScopeId>().ok())
    {
        let work = match work["kind"].as_str() {
            Some("llm") => memnive_core::Stage::ALL.into_iter()
                .find(|stage| work["stage"] == stage.as_str())
                .map(|stage| json!({"kind":"llm","scopeId":scope.to_string(),"stage":stage.as_str()})),
            Some("vector") => work["subject"].as_str()
                .filter(|subject| matches!(*subject, "memory" | "claim" | "entityName" | "entityDescription"))
                .map(|subject| json!({"kind":"vector","scopeId":scope.to_string(),"subject":subject})),
            _ => None,
        };
        // An entry for a Scope must stay with that Scope. Without readable work
        // it would pass the Scope check as a Worker-wide entry.
        entry["work"] = work?;
    }
    Some(entry)
}

pub(crate) fn append(
    directory: &Path,
    level: &str,
    code: &str,
    message: &str,
    work: Option<&Value>,
) -> io::Result<()> {
    platform::ensure_private_directory(directory)?;
    let path = directory.join("worker.v1.jsonl");
    let entry = valid(&json!({
        "createdAt": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        "level": level, "code": truncate_utf16(code, CODE_UNITS),
        "message": truncate_utf16(message, MESSAGE_UNITS), "work": work,
    }))
    .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Invalid worker log"))?;
    let mut bytes = serde_json::to_vec(&entry)?;
    bytes.push(b'\n');
    let _guard = APPEND_LOCK.lock().expect("Worker log append lock");
    let mut file = platform::append_private_file(&path)?;
    if file.metadata()?.len() >= ROTATE_BYTES {
        drop(file);
        fs::rename(&path, directory.join("worker.v1.jsonl.previous"))?;
        file = platform::append_private_file(&path)?;
    }
    file.write_all(&bytes)?;
    file.sync_all()
}
pub fn read(directory: &Path, input: &Value) -> io::Result<Value> {
    read_scoped(directory, input, |_| true)
}

pub(crate) fn invalid_cursor(error: &io::Error) -> Option<crate::error::DispatchError> {
    (error.kind() == io::ErrorKind::InvalidInput).then(|| {
        let mut error = crate::error::DispatchError::new(
            "INVALID_ARGUMENT",
            -32602,
            "Invalid Worker log cursor or time",
        );
        error.reason = Some("INVALID_CURSOR");
        error
    })
}

/// Render an offline cursor error with the same response as the Worker.
#[cfg(feature = "cli")]
pub fn invalid_cursor_response(error: io::Error, request: &str) -> io::Result<Value> {
    let error = invalid_cursor(&error).ok_or(error)?;
    let id = json!(request);
    Ok(memnive_protocol::error::RpcError::from(error).response(&id, Some(&id)))
}

pub(crate) fn read_scoped(
    directory: &Path,
    input: &Value,
    allowed: impl Fn(memnive_core::ScopeId) -> bool,
) -> io::Result<Value> {
    let mut text = String::new();
    for name in ["worker.v1.jsonl.previous", "worker.v1.jsonl"] {
        match platform::read_private_file(&directory.join(name)) {
            Ok(mut file) => {
                let mut bytes = Vec::new();
                file.read_to_end(&mut bytes)?;
                if !text.is_empty() && !text.ends_with('\n') {
                    text.push('\n');
                }
                text.push_str(&String::from_utf8_lossy(&bytes));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e),
        }
    }
    let mut entries = Vec::new();
    let mut occurrences = std::collections::HashMap::<String, u64>::new();
    for line in text.split('\n').filter(|s| !s.is_empty()) {
        let Some(entry) = serde_json::from_str(line).ok().and_then(|v| valid(&v)) else {
            continue;
        };
        if entry["work"]["scopeId"]
            .as_str()
            .and_then(|scope| scope.parse().ok())
            .is_some_and(|scope| !allowed(scope))
        {
            continue;
        }
        let encoded = entry.to_string();
        let occurrence = occurrences.entry(encoded.clone()).or_default();
        *occurrence += 1;
        let hash = URL_SAFE_NO_PAD.encode(Sha256::digest(encoded.as_bytes()));
        let cursor = URL_SAFE_NO_PAD
            .encode(json!({"schemaVersion":1,"hash":hash,"occurrence":occurrence}).to_string());
        entries.push((entry, cursor));
    }
    let offset = if let Some(cursor) = input["cursor"].as_str() {
        entries
            .iter()
            .position(|(_, c)| c == cursor)
            .map(|i| i + 1)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Worker log cursor is invalid or expired",
                )
            })?
    } else {
        0
    };
    let since = input["since"]
        .as_str()
        .map(chrono::DateTime::parse_from_rfc3339)
        .transpose()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "Invalid log time"))?;
    let filtered = entries
        .into_iter()
        .skip(offset)
        .filter(|(entry, _)| {
            input["level"]
                .as_str()
                .is_none_or(|level| entry["level"] == level)
                && input["work"]
                    .as_str()
                    .is_none_or(|work| entry["work"]["kind"] == work)
                && input["stage"]
                    .as_str()
                    .is_none_or(|stage| entry["work"]["stage"] == stage)
                && input["subject"]
                    .as_str()
                    .is_none_or(|subject| entry["work"]["subject"] == subject)
                && since.is_none_or(|since| {
                    chrono::DateTime::parse_from_rfc3339(entry["createdAt"].as_str().unwrap())
                        .unwrap()
                        >= since
                })
        })
        .collect::<Vec<_>>();
    let limit = memnive_protocol::contract::optional_integer::<usize>(&input["limit"])
        .map_err(|message| io::Error::new(io::ErrorKind::InvalidInput, message))?
        .unwrap_or(50);
    let start = if input.get("cursor").is_none() {
        filtered.len().saturating_sub(limit)
    } else {
        0
    };
    let selected = filtered.iter().skip(start).take(limit).collect::<Vec<_>>();
    let mut value = json!({"items":selected.iter().map(|(e,_)|e.clone()).collect::<Vec<_>>()});
    if let Some((_, cursor)) = selected.last() {
        value["nextCursor"] = json!(cursor);
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn omitted_limit_reads_the_latest_fifty_entries() {
        let home = tempfile::tempdir().unwrap();
        let logs = home.path().join("logs");
        for index in 0..51 {
            append(&logs, "info", &index.to_string(), "entry", None).unwrap();
        }
        let page = read(&logs, &json!({})).unwrap();
        let items = page["items"].as_array().unwrap();
        assert_eq!(items.len(), 50);
        assert_eq!(items[0]["code"], "1");
        assert_eq!(items[49]["code"], "50");
    }

    #[test]
    fn appends_to_existing_file_truncates_unicode_and_rotates_at_one_mib() {
        let home = tempfile::tempdir().unwrap();
        let logs = home.path().join("logs");
        let path = logs.join("worker.v1.jsonl");
        let previous = logs.join("worker.v1.jsonl.previous");
        append(&logs, "info", "START", "started", None).unwrap();
        let mut opened = platform::read_private_file(&path).unwrap();
        let code = "🙂".repeat(65);
        let message = format!("{}🙂", "a".repeat(511));
        append(&logs, "warning", &code, &message, None).unwrap();
        let mut text = String::new();
        opened.read_to_string(&mut text).unwrap();
        assert_eq!(text.lines().count(), 2);
        let entry: Value = serde_json::from_str(text.lines().last().unwrap()).unwrap();
        assert_eq!(entry["code"], "🙂".repeat(64));
        assert_eq!(entry["message"], "a".repeat(511));
        drop(opened);
        fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(ROTATE_BYTES)
            .unwrap();
        append(&logs, "info", "ROTATED", "new log", None).unwrap();
        assert_eq!(fs::metadata(previous).unwrap().len(), ROTATE_BYTES);
        let page = read(&logs, &json!({"limit":1})).unwrap();
        assert_eq!(page["items"][0]["code"], "ROTATED");
    }

    #[test]
    fn concurrent_appends_keep_every_line() {
        let home = tempfile::tempdir().unwrap();
        let logs = home.path().join("logs");
        std::thread::scope(|scope| {
            for index in 0..8 {
                let logs = &logs;
                scope.spawn(move || {
                    append(logs, "info", &index.to_string(), "concurrent", None).unwrap();
                });
            }
        });
        let page = read(&logs, &json!({})).unwrap();
        assert_eq!(page["items"].as_array().unwrap().len(), 8);
    }

    #[test]
    fn work_filter_composes_with_scope_level_and_cursor() {
        let home = tempfile::tempdir().unwrap();
        let logs = home.path().join("logs");
        let directory = logs.as_path();
        let scope = uuid::Uuid::new_v4()
            .to_string()
            .parse::<memnive_core::ScopeId>()
            .unwrap();
        let other_scope = uuid::Uuid::new_v4()
            .to_string()
            .parse::<memnive_core::ScopeId>()
            .unwrap();
        let llm = json!({"kind":"llm","scopeId":scope.to_string(),"stage":"entity"});
        let other = json!({"kind":"llm","scopeId":other_scope.to_string(),"stage":"entity"});
        let vector = json!({"kind":"vector","scopeId":scope.to_string(),"subject":"memory"});

        for (code, level, work) in [
            ("START", "info", None),
            ("PLAN", "info", Some(&llm)),
            ("INDEX", "info", Some(&vector)),
            ("OTHER", "info", Some(&other)),
        ] {
            append(directory, level, code, "Synthetic message", work).unwrap();
        }
        let scope_allowed = |candidate| candidate == scope;
        let page = read_scoped(
            directory,
            &json!({"work":"llm","level":"info"}),
            scope_allowed,
        )
        .unwrap();
        assert_eq!(page["items"].as_array().unwrap().len(), 1);
        assert_eq!(page["items"][0]["code"], "PLAN");
        append(directory, "warning", "RETRY", "Synthetic retry", Some(&llm)).unwrap();
        let next = read_scoped(
            directory,
            &json!({"work":"llm","cursor":page["nextCursor"]}),
            scope_allowed,
        )
        .unwrap();
        assert_eq!(next["items"].as_array().unwrap().len(), 1);
        assert_eq!(next["items"][0]["code"], "RETRY");
        let vector = read_scoped(directory, &json!({"work":"vector"}), scope_allowed).unwrap();
        assert_eq!(vector["items"].as_array().unwrap().len(), 1);
        assert_eq!(vector["items"][0]["code"], "INDEX");
        let unfiltered = read_scoped(directory, &json!({}), scope_allowed).unwrap();
        assert_eq!(unfiltered["items"].as_array().unwrap().len(), 4);
        assert_eq!(unfiltered["items"][0]["code"], "START");
    }

    #[test]
    fn stage_and_subject_filters_exclude_unassociated_work_logs() {
        let home = tempfile::tempdir().unwrap();
        let directory = home.path().join("logs");
        let scope = uuid::Uuid::new_v4()
            .to_string()
            .parse::<memnive_core::ScopeId>()
            .unwrap();
        let plan = json!({"kind":"llm","scopeId":scope.to_string(),"stage":"plan"});
        let entity = json!({"kind":"llm","scopeId":scope.to_string(),"stage":"entity"});
        let memory = json!({"kind":"vector","scopeId":scope.to_string(),"subject":"memory"});
        let claim = json!({"kind":"vector","scopeId":scope.to_string(),"subject":"claim"});

        for (code, work) in [
            ("UNASSOCIATED", None),
            ("PLAN", Some(&plan)),
            ("ENTITY", Some(&entity)),
            ("MEMORY", Some(&memory)),
            ("CLAIM", Some(&claim)),
        ] {
            append(&directory, "warning", code, "Synthetic warning", work).unwrap();
        }
        let allowed = |_| true;
        let stage =
            read_scoped(&directory, &json!({"work":"llm","stage":"entity"}), allowed).unwrap();
        assert_eq!(stage["items"].as_array().unwrap().len(), 1);
        assert_eq!(stage["items"][0]["code"], "ENTITY");

        let subject = read_scoped(
            &directory,
            &json!({"work":"vector","subject":"memory"}),
            allowed,
        )
        .unwrap();
        assert_eq!(subject["items"].as_array().unwrap().len(), 1);
        assert_eq!(subject["items"][0]["code"], "MEMORY");
    }

    #[test]
    fn scoped_entries_with_unreadable_work_are_not_shown_to_any_scope() {
        let home = tempfile::tempdir().unwrap();
        let directory = home.path().join("logs");
        append(&directory, "info", "START", "Synthetic message", None).unwrap();
        let scope = uuid::Uuid::new_v4().to_string();
        let unreadable = json!({"createdAt":"2000-01-01T00:00:00.000Z","level":"warning",
            "code":"UNKNOWN_STAGE","message":"Synthetic message",
            "work":{"kind":"llm","scopeId":scope,"stage":"unknown"}});
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(directory.join("worker.v1.jsonl"))
            .unwrap();
        writeln!(file, "{unreadable}").unwrap();
        for allowed in [false, true] {
            let page = read_scoped(&directory, &json!({}), |_| allowed).unwrap();
            let codes: Vec<_> = page["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|item| item["code"].clone())
                .collect();
            assert_eq!(codes, [json!("START")], "allowed: {allowed}");
        }
        let error = append(
            &directory,
            "warning",
            "UNKNOWN_STAGE",
            "Synthetic message",
            Some(&unreadable["work"]),
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }
}
