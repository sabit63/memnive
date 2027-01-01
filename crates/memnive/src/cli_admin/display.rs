use super::{format_data, text};
use chrono::{DateTime, Local};
use serde_json::Value;
use unicode_width::UnicodeWidthStr;

mod status;

fn field<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

fn entries<'a>(data: &'a Value, key: &str) -> &'a [Value] {
    data[key].as_array().map_or(&[], Vec::as_slice)
}

fn comma_list(values: &[Value]) -> String {
    values
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(", ")
}

fn size(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut amount = bytes as f64;
    let mut unit = "B";
    for next in ["KB", "MB", "GB"] {
        if amount < 1024.0 {
            break;
        }
        amount /= 1024.0;
        unit = next;
    }
    format!("{amount:.1} {unit}")
}

fn created_at(timestamp: &str) -> String {
    match DateTime::parse_from_rfc3339(timestamp) {
        Ok(time) => time
            .with_timezone(&Local)
            .format("%Y-%m-%d %H:%M")
            .to_string(),
        Err(_) => timestamp.into(),
    }
}

pub(super) fn table<const N: usize>(
    headers: [&str; N],
    rows: impl IntoIterator<Item = [String; N]>,
    empty: Option<&str>,
    cursor: Option<&str>,
) -> String {
    let mut lines = vec![headers.map(str::to_ascii_uppercase)];
    let mut widths = headers.map(UnicodeWidthStr::width);
    for row in rows {
        let row = row.map(|cell| text(&cell));
        for (width, cell) in widths.iter_mut().zip(&row) {
            *width = (*width).max(cell.width());
        }
        lines.push(row);
    }
    let mut output = if let Some(message) = empty.filter(|_| lines.len() == 1) {
        message.to_owned()
    } else {
        lines
            .iter()
            .map(|row| {
                let mut line = String::new();
                for (index, cell) in row.iter().enumerate() {
                    line.push_str(cell);
                    if index + 1 < N {
                        line.extend(std::iter::repeat_n(' ', widths[index] - cell.width() + 2));
                    }
                }
                line.truncate(line.trim_end_matches(' ').len());
                line
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    if let Some(cursor) = cursor {
        output.push_str("\nMore results: run the same command with --cursor ");
        output.push_str(&text(cursor));
    }
    output
}

pub(super) fn command_data(command: &str, data: &Value) -> String {
    let items = entries(data, "items");
    let cursor = data["nextCursor"].as_str();
    match command {
        command
            if command.starts_with("persona learning ")
                && data["reason"] == "FORGETTING_INVALID" =>
        {
            format!(
                "{}\nLearning is blocked. Before resuming learning, inspect capture/persona/forgetting for invalid or unexpected files, including hidden files such as .DS_Store.",
                format_data(data, "")
            )
        }
        "remote code" => format!(
            "{} (expires {})",
            field(data, "code"),
            field(data, "expiresAt")
        ),
        "remote devices" => table(
            ["ID", "DEVICE", "REGISTERED"],
            entries(data, "items").iter().map(|d| {
                [
                    field(d, "registrationId").into(),
                    field(d, "name").into(),
                    created_at(field(d, "registeredAt")),
                ]
            }),
            Some("No registered devices."),
            None,
        ),
        "remote revoke" => format!("Revoked {}.", field(data, "registrationId")),
        "remote serve" => format!("Worker mode: {}", field(data, "mode")),
        "remote leave" => format!(
            "Worker mode: {}\nDiscarded: {} captures and {} forget requests",
            field(data, "mode"),
            data["discardedCaptures"],
            data["discardedForgets"]
        ),
        "remote join" | "remote online" | "remote offline" => format!(
            "Worker mode: {}\nPending: {} captures and {} forget requests",
            field(data, "mode"),
            data["pendingCaptures"],
            data["pendingForgets"]
        ),
        "admin knowledge outdated" => table(
            ["SCOPE", "OUTDATED SESSIONS", "ENTITIES"],
            items.iter().map(|item| {
                let count = &item["conversations"];
                let suffix = if count["more"] == true { "+" } else { "" };
                [
                    field(item, "scopeId").into(),
                    format!("{}{suffix}", count["count"]),
                    item["entities"].to_string(),
                ]
            }),
            Some("No outdated sessions or Entities to compare."),
            None,
        ),
        "admin knowledge sessions" => {
            let mut output = table(
                ["SESSION", "FIRST", "MEMORIES", "EXTRACTION", "OUTDATED"],
                items.iter().map(|item| {
                    let extraction = &item["extraction"];
                    let state = field(extraction, "state");
                    let status = extraction["stage"]
                        .as_str()
                        .map_or_else(|| state.into(), |stage| format!("{state} ({stage})"));
                    [
                        field(item, "id").into(),
                        created_at(field(item, "firstAt")),
                        item["memories"].to_string(),
                        status,
                        item["outdated"].to_string(),
                    ]
                }),
                Some("No sessions."),
                cursor,
            );
            if let Some(code) = data["rebuildBlocked"]["code"].as_str() {
                output.push_str("\nRebuild blocked: ");
                output.push_str(&text(code));
            }
            output
        }
        "admin work status" => {
            let mut output = table(
                ["SCOPE", "KIND", "STAGE", "PENDING", "STATE"],
                items.iter().map(|item| {
                    let kind = field(item, "kind");
                    let pending = &item["pending"];
                    let suffix = if pending["more"] == true { "+" } else { "" };
                    let state = if item["blocked"]["code"] == memnive::SCOPE_PERMISSION_REQUIRED {
                        "off".into()
                    } else if let Some(code) = item["blocked"]["code"].as_str() {
                        format!("blocked ({code})")
                    } else if item["running"] == true {
                        "running".into()
                    } else {
                        "idle".into()
                    };
                    [
                        item["scopeName"]
                            .as_str()
                            .unwrap_or_else(|| field(item, "scopeId"))
                            .into(),
                        kind.into(),
                        field(item, if kind == "llm" { "stage" } else { "subject" }).into(),
                        format!("{}{suffix}", pending["count"]),
                        state,
                    ]
                }),
                Some("No work items."),
                None,
            );
            let targets: std::collections::BTreeSet<_> = items
                .iter()
                .filter_map(|item| item["targetId"].as_str())
                .collect();
            for target in targets {
                output.push_str("\nVector target ID: ");
                output.push_str(&text(target));
            }
            output
        }
        "history scan" => history_scan(data),
        "admin scope ls" => table(
            ["NAME", "LOG OF", "CAPTURE", "GENERATION", "EMBEDDING", "ID"],
            items.iter().map(|item| {
                let permission = |key: &str| if item[key] == true { "yes" } else { "no" };
                [
                    field(item, "name"),
                    item["logOfName"].as_str().unwrap_or(""),
                    if item.get("logOf").is_some() {
                        permission("allowCapture")
                    } else {
                        ""
                    },
                    permission("allowGeneration"),
                    permission("allowEmbedding"),
                    field(item, "scopeId"),
                ]
                .map(str::to_owned)
            }),
            Some("No Scopes."),
            cursor,
        ),
        // Only install --refresh reports a list; a plain install reports an object.
        "install" if data.as_array().is_some_and(Vec::is_empty) => "No Agent integrations.".into(),
        "connect ls" => table(
            ["AGENT", "STATE", "COMPONENTS"],
            items.iter().map(|item| {
                [
                    field(item, "adapterId").into(),
                    field(item, "state").into(),
                    comma_list(entries(item, "components")),
                ]
            }),
            Some("No Agent integrations. Run memnive install --agent <agent>."),
            cursor,
        ),
        "provider ls" => table(
            [
                "ID", "KIND", "MODEL", "SELECTED", "KEY", "HEALTH", "ENDPOINT",
            ],
            items.iter().map(|item| {
                let id = field(item, "providerId");
                let selected = ["generation", "vector"]
                    .into_iter()
                    .find(|capability| data["selection"][*capability].as_str() == Some(id))
                    .unwrap_or_default();
                let (kind, model) = match field(item, "kind") {
                    "generation" => ("Generation", "model"),
                    _ => ("HTTP Embedding", "modelId"),
                };
                [
                    id,
                    kind,
                    field(item, model),
                    selected,
                    field(item, "credentialState"),
                    field(&item["observation"], "state"),
                    field(item, "endpoint"),
                ]
                .map(str::to_owned)
            }),
            Some("No providers. Run memnive provider add."),
            cursor,
        ),
        "admin backup restore" | "admin backup restore preview" => restore(data),
        "admin backup ls" => table(
            [
                "ID", "CREATED", "KIND", "FORMAT", "PERSONAS", "VERSION", "SIZE", "STATE",
            ],
            items.iter().map(|item| {
                [
                    item["backupId"].as_str().unwrap_or("-").into(),
                    item["createdAt"]
                        .as_str()
                        .map_or_else(|| "-".into(), created_at),
                    item["kind"].as_str().unwrap_or("-").into(),
                    match item["format"].as_str() {
                        Some("database") if item["includesScopePermissions"] == true => {
                            "Database + Scope permissions"
                        }
                        Some("database") => "Database only",
                        other => other.unwrap_or("-"),
                    }
                    .into(),
                    item["personaCount"]
                        .as_u64()
                        .map_or_else(|| "-".into(), |n| n.to_string()),
                    item["applicationVersion"].as_str().unwrap_or("-").into(),
                    item["bytes"].as_u64().map_or_else(|| "-".into(), size),
                    item["status"].as_str().unwrap_or("ok").into(),
                ]
            }),
            Some("No backups."),
            cursor,
        ),
        "config" | "config ls" => table(
            ["KEY", "VALUE"],
            entries(data, "values").iter().map(|item| {
                let value = match &item["value"] {
                    Value::Null => "-".into(),
                    Value::String(s) => s.clone(),
                    other => format_data(other, ""),
                };
                [field(item, "key").into(), value]
            }),
            None,
            cursor,
        ),
        "status" if data.get("workerState").is_some() => status::summary(data),
        "status --diagnose" if data["checks"].is_array() => status::diagnose(data),
        _ => format_data(data, ""),
    }
}

fn restore(data: &Value) -> String {
    let mut details = data.clone();
    let Some(notices) = details
        .as_object_mut()
        .and_then(|fields| fields.remove("notices"))
    else {
        return format_data(data, "");
    };
    let mut lines = vec![format_data(&details, "")];
    if data["status"] == "planned" && data["backup"]["format"] == "database" {
        let changes = &data["scopePermissionReplacement"];
        if changes.is_object() {
            lines.push(
                "Restore replaces the database and overwrites all current Scope permissions."
                    .into(),
            );
            lines.push(format!(
                "Scope permissions: {} added, {} changed, {} removed.",
                changes["added"], changes["changed"], changes["removed"]
            ));
        } else {
            lines.push("Restore replaces the database only.".into());
        }
    }
    if data["status"] == "planned" && data["backup"]["format"] == "local-bundle" {
        lines.push(
            "Restore replaces the database, all local personas, queued conversations and Scope permissions."
                .into(),
        );
        let generation = data["generationModel"].as_str().map_or_else(
            || "the generation model you select later. No generation model is selected yet".into(),
            |model| format!("the currently selected generation model {}", text(model)),
        );
        let provider = &data["vectorProvider"];
        let vector = if provider.is_null() {
            "the Vector provider you select later. No Vector provider is selected yet".into()
        } else {
            format!(
                "the currently selected Vector provider {} at {} (model {})",
                text(field(provider, "providerId")),
                text(field(provider, "endpoint")),
                text(field(provider, "model"))
            )
        };
        let learning = entries(data, "restoredLearning");
        if !learning.is_empty() {
            lines.push(format!(
                "Learning for {} will send conversations and thoughts to {generation}.",
                text(&comma_list(learning))
            ));
        }
        let embedding = entries(data, "restoredEmbedding");
        if !embedding.is_empty() {
            lines.push(format!("Embedding for {} will send background texts and every message (including inspection queries) to {vector}.", text(&comma_list(embedding))));
        }
        let boundaries = entries(data, "restoredWorkBoundary");
        if !boundaries.is_empty() {
            lines.push(format!(
                "The technical work boundary will be enabled for {}.",
                text(&comma_list(boundaries))
            ));
        }
        let scopes = entries(data, "restoredScopeGeneration");
        if !scopes.is_empty() {
            lines.push(format!(
                "Restoring Scope permissions for {} enables generation. Memories and related knowledge will be sent to {generation}.",
                text(&comma_list(scopes))
            ));
        }
        let scopes = entries(data, "restoredScopeEmbedding");
        if !scopes.is_empty() {
            lines.push(format!(
                "Restoring Scope permissions for {} enables embedding. Memories, related knowledge and search queries will be sent to {vector}.",
                text(&comma_list(scopes))
            ));
        }
    }
    for notice in notices.as_array().into_iter().flatten() {
        lines.push(match field(notice, "code") {
            "FORGOTTEN_MEMORIES_RETURN" => "Memories forgotten since the backup will return.".into(),
            "PERSONA_LEARNING_RESTORED" | "PERSONA_EMBEDDING_RESTORED" => continue,
            "BUNDLE_CLEANUP_PENDING" => "The bundle was restored. Cleanup is pending. Restart the Worker to finish cleanup. Do not repeat the restore.".into(),
            "RESTORE_CLEANUP_PENDING" => "The database was restored. Cleanup is pending. Restart the Worker to finish cleanup. Do not repeat the restore.".into(),
            "PERSONA_SCOPE_CLEANUP_FAILED" => "Warning: Some private persona Scopes could not be removed from the restored database.".into(),
            "DAMAGED_DATABASE_PRESERVED" => format!("The damaged database was preserved at {}.", text(field(&notice["values"], "path"))),
            "INCOMPLETE_PERSONAS_PRESERVED" => format!("The incomplete persona archive was preserved at {}.", text(field(&notice["values"], "path"))),
            "DAMAGED_PERSONAS_PRESERVED" => format!("The previous database and persona files were preserved at {}.", text(field(&notice["values"], "path"))),
            _ => format_data(notice, ""),
        });
    }
    lines.join("\n")
}

fn history_scan(data: &Value) -> String {
    let rows = entries(data, "rows");
    let sources = table(
        ["SOURCE", "FOUND", "ISSUES"],
        entries(data, "sources").iter().map(|source| {
            let issues = source["issues"]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(reason, count)| format!("{reason}: {count}"))
                .collect::<Vec<_>>();
            [
                crate::cli_history::agent_name(field(source, "source")).into(),
                if source["found"] == true { "yes" } else { "no" }.into(),
                if issues.is_empty() {
                    "-".into()
                } else {
                    issues.join(", ")
                },
            ]
        }),
        None,
        None,
    );
    if rows.is_empty() {
        return format!("{sources}\n\nNo importable history found.");
    }
    let directories = table(
        ["DIRECTORY", "SESSIONS", "REASON"],
        rows.iter().map(|row| {
            [
                field(row, "directory").into(),
                crate::cli_history::scan_session_summary(&row["groups"]),
                field(&row["suggestion"], "reason").into(),
            ]
        }),
        None,
        None,
    );
    format!(
        "{sources}\n\n{directories}\n\nRun memnive history scan --json for group keys and suggested Scope IDs."
    )
}
