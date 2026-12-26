use crate::{platform, worker_logs};
use serde_json::{Value, json};
use std::{
    io::{self, Read},
    path::Path,
};

/// Read a CLI follow page, preserving the selected filters when rotation expires its cursor.
pub fn read_worker_log_follow_page(
    directory: &Path,
    input: &mut Value,
    first: bool,
) -> io::Result<Value> {
    let page = worker_logs::read(directory, input);
    if first
        || !page
            .as_ref()
            .is_err_and(|error| error.kind() == io::ErrorKind::InvalidInput)
    {
        return page;
    }
    // Only an accepted cursor can expire between polls. Keep the recovered
    // position even when this page has no entries matching the filters.
    let previous_path = directory.join("worker.v1.jsonl.previous");
    let before = read_previous(&previous_path)?;
    let mut resumed = input.clone();
    resumed["cursor"] = worker_log_rotation_cursor(directory, &before)?;
    let page = worker_logs::read(directory, &resumed);
    // Rotation may have replaced .previous between the independent reads.
    // Keep the original cursor and retry at the next poll in that case.
    if before != read_previous(&previous_path)? {
        return Ok(json!({"items":[]}));
    }
    let page = page?;
    *input = resumed;
    Ok(page)
}

fn read_previous(path: &Path) -> io::Result<Vec<u8>> {
    let mut file = match platform::read_private_file(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// Find the last rotated entry in the validated log. Only the shared reader
/// knows the cursor of a row occurring more than once across both files.
fn worker_log_rotation_cursor(directory: &Path, previous: &[u8]) -> io::Result<Value> {
    // The local reader starts at the first retained entry for a null position.
    // Omitting the cursor would return only the tail of a full file.
    if previous.is_empty() {
        return Ok(Value::Null);
    }
    let page = worker_logs::read(directory, &json!({"limit":u32::MAX}))?;
    let entries = page["items"].as_array().expect("local Worker log page");
    let mut count = 0;
    for line in String::from_utf8_lossy(previous).lines() {
        let Some(expected) = entries.get(count) else {
            break;
        };
        if let Ok(raw) = serde_json::from_str::<Value>(line)
            && matches_log_entry(&raw, expected)
        {
            count += 1;
        }
    }
    if count == 0 {
        return Ok(Value::Null);
    }
    let prefix = worker_logs::read(directory, &json!({"cursor":null,"limit":count}))?;
    Ok(prefix["nextCursor"].clone())
}

fn matches_log_entry(raw: &Value, entry: &Value) -> bool {
    if ["createdAt", "level", "message", "code"]
        .iter()
        .any(|key| raw[*key] != entry[*key])
    {
        return false;
    }
    let work = &raw["work"];
    let scope = work["scopeId"]
        .as_str()
        .and_then(|id| id.parse::<memnive_core::ScopeId>().ok());
    match (scope, entry["work"].as_object()) {
        (Some(scope), Some(fields)) => fields.iter().all(|(key, value)| {
            if key == "scopeId" {
                value == &scope.to_string()
            } else {
                value == &work[key]
            }
        }),
        (None, None) => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(code: &str, level: &str) -> Value {
        json!({"createdAt":"2026-01-01T00:00:00Z","level":level,"message":"message","code":code})
    }

    fn write_rows(path: &Path, rows: &[Value]) {
        let mut bytes = Vec::new();
        for entry in rows {
            serde_json::to_writer(&mut bytes, entry).unwrap();
            bytes.push(b'\n');
        }
        platform::config::write_secure(path, &bytes).unwrap();
    }

    #[test]
    fn follow_recovers_at_the_new_file_head_after_a_filtered_cursor_rotates_out() {
        let home = tempfile::tempdir().unwrap();
        let directory = home.path().join("logs");
        platform::ensure_private_directory(&directory).unwrap();
        let current = directory.join("worker.v1.jsonl");
        let previous = directory.join("worker.v1.jsonl.previous");
        write_rows(&current, &[row("old", "warning")]);
        let mut input = json!({"level":"warning","limit":1});
        let page = read_worker_log_follow_page(&directory, &mut input, true).unwrap();
        input["cursor"] = page["nextCursor"].clone();
        std::fs::rename(&current, &previous).unwrap();

        let repeated = row("repeated", "warning");
        let mut extra = repeated.clone();
        extra["ignored"] = json!("not part of the public row");
        write_rows(
            &current,
            &[
                row("previous-only", "warning"),
                extra,
                repeated.clone(),
                json!({"level":"invalid"}),
            ],
        );
        std::fs::rename(&current, &previous).unwrap();
        write_rows(
            &current,
            &[row("info", "info"), repeated, row("second", "warning")],
        );

        for expected in ["repeated", "second"] {
            let page = read_worker_log_follow_page(&directory, &mut input, false).unwrap();
            assert_eq!(page["items"], json!([row(expected, "warning")]));
            input["cursor"] = page["nextCursor"].clone();
        }
        let end = read_worker_log_follow_page(&directory, &mut input, false).unwrap();
        assert_eq!(end, json!({"items":[]}));
    }

    #[test]
    fn follow_reports_an_invalid_initial_cursor() {
        let directory = tempfile::tempdir().unwrap();
        let mut input = json!({"cursor":"invalid"});
        assert_eq!(
            read_worker_log_follow_page(directory.path(), &mut input, true)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
    }

    #[test]
    fn follow_with_no_matching_rows_keeps_the_recovered_position() {
        let home = tempfile::tempdir().unwrap();
        let directory = home.path().join("logs");
        platform::ensure_private_directory(&directory).unwrap();
        write_rows(
            &directory.join("worker.v1.jsonl.previous"),
            &[row("old", "warning")],
        );
        let current = directory.join("worker.v1.jsonl");
        write_rows(&current, &[row("new", "info")]);
        let mut input = json!({"level":"warning","limit":1,"cursor":"expired"});
        assert_eq!(
            read_worker_log_follow_page(&directory, &mut input, false).unwrap(),
            json!({"items":[]})
        );
        write_rows(
            &current,
            &[
                row("new", "info"),
                row("first", "warning"),
                row("last", "warning"),
            ],
        );
        assert_eq!(
            read_worker_log_follow_page(&directory, &mut input, false).unwrap()["items"],
            json!([row("first", "warning")])
        );
    }
}
