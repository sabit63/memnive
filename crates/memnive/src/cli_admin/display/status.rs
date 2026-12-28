use super::{comma_list, entries, field, size, table, text};
use serde_json::Value;

fn storage(data: &Value) -> String {
    let storage = &data["storage"];
    let state = field(storage, "state");
    match storage["reason"].as_str() {
        Some(reason) => format!("{state} ({reason})"),
        None => state.into(),
    }
}

fn runtime(runtime: &Value) -> String {
    if runtime["state"] == "unavailable" {
        return format!("unavailable: {}", field(runtime, "reason"));
    }
    if runtime["recoveryRequired"] == true {
        return "recovery required; run memnive update --recover".into();
    }
    let receipt = &runtime["receipt"];
    if receipt.is_null() {
        return "not installed by the release installer".into();
    }
    let version = field(&receipt["current"], "version");
    match receipt["previous"]["version"].as_str() {
        Some(previous) => format!("{version} (update --rollback returns to {previous})"),
        None => version.into(),
    }
}

fn host_rows(data: &Value) -> impl Iterator<Item = (&'static str, String)> + '_ {
    [
        ("codex", "Codex:"),
        ("claude-code", "Claude Code:"),
        ("gemini", "Gemini CLI:"),
        ("agy", "Antigravity CLI:"),
    ]
    .into_iter()
    .filter_map(|(id, label)| {
        let host = data["hosts"].get(id).or_else(|| {
            if id == "claude-code" {
                data.get("claudeCode")
            } else {
                None
            }
        })?;
        let state = host["state"].as_str().unwrap_or_else(|| {
            let checks = entries(host, "checks");
            ["error", "warning"]
                .into_iter()
                .find(|state| checks.iter().any(|check| check["state"] == *state))
                .unwrap_or("ok")
        });
        let value = match host["message"].as_str() {
            Some(message) => format!("{state} - {message}"),
            None => state.into(),
        };
        Some((label, value))
    })
}

fn upstream(data: &Value) -> Option<String> {
    let peer = data.get("upstream")?;
    Some(format!(
        "{} (client {}, server {})",
        field(peer, "state"),
        field(peer, "clientVersion"),
        peer["serverVersion"].as_str().unwrap_or("unknown")
    ))
}

fn pending(ingestion: &Value) -> String {
    use std::fmt::Write as _;
    let mut line = format!(
        "{} pending ({})",
        ingestion["pendingCount"],
        size(ingestion["pendingBytes"].as_u64().unwrap_or_default())
    );
    if let Some(count) = ingestion["pendingForgetCount"].as_u64() {
        let _ = write!(line, ", {count} pending forget requests");
    }
    if let Some(counts) = ingestion["discarded"].as_object() {
        for (reason, count) in counts {
            let _ = write!(line, ", {count} discarded ({reason})");
        }
    }
    line
}

pub(super) fn summary(data: &Value) -> String {
    let providers = entries(data, "providerHealth")
        .iter()
        .map(|item| {
            format!(
                "{} {} ({})",
                field(item, "capability"),
                field(item, "providerId"),
                field(&item["observation"], "state")
            )
        })
        .collect::<Vec<_>>();
    let work = ["pending", "running", "blocked"]
        .into_iter()
        .filter(|key| data["work"][*key] == true)
        .collect::<Vec<_>>();
    let capabilities = &data["capabilities"];
    let ingestion = &data["ingestion"];
    // A stopped Worker cannot report storage, search or providers, so those rows are left out.
    let stopped = data["workerState"] == "stopped";
    let mut rows = if stopped {
        vec![("Worker:", "stopped (starts when needed)".to_owned())]
    } else {
        vec![
            ("Worker:", field(data, "workerState").to_owned()),
            ("Storage:", storage(data)),
            (
                "Search:",
                format!(
                    "FTS {}, Vector {}",
                    field(capabilities, "fts"),
                    field(capabilities, "vector")
                ),
            ),
            (
                "Providers:",
                if providers.is_empty() {
                    "none selected".into()
                } else {
                    providers.join(", ")
                },
            ),
        ]
    };
    rows.extend([
        (
            "Work:",
            if work.is_empty() {
                "idle".into()
            } else {
                work.join(", ")
            },
        ),
        ("Ingestion:", pending(ingestion)),
    ]);
    if let Some(count) = data["pendingScopeDeletions"].as_u64().filter(|n| *n > 0) {
        rows.push(("Scope deletions:", count.to_string()));
    }
    if let Some(value) = upstream(data) {
        if let Some(local) = data.get("local") {
            if data["upstream"]["state"] != "connected" {
                rows.clear();
            }
            rows.splice(
                0..0,
                [
                    ("Local Worker:", field(local, "workerState").to_owned()),
                    ("Local ingestion:", pending(&local["ingestion"])),
                    ("Upstream:", value),
                ],
            );
        } else {
            rows.push(("Upstream:", value));
        }
    }
    if let Some(remote) = data.get("remote") {
        rows.push(("Remote:", format!("registered, {}", field(remote, "mode"))));
    }
    if let Some(root) = data["runtime"]["preservedData"].as_str() {
        rows.push(("Data directory:", root.to_owned()));
    }
    rows.push(("Runtime:", runtime(&data["runtime"])));
    rows.extend(host_rows(data));
    let reasons = entries(data, "reasons");
    if !stopped && !reasons.is_empty() {
        rows.push(("Reasons:", comma_list(reasons)));
    }
    let width = rows
        .iter()
        .map(|(label, _)| label.len())
        .max()
        .unwrap_or_default();
    let mut lines = rows
        .into_iter()
        .map(|(label, value)| format!("{label:width$} {}", text(&value)))
        .collect::<Vec<_>>();
    if stopped && data.get("upstream").is_none() {
        lines.push("Run memnive status --diagnose to check storage.".into());
    }
    lines.join("\n")
}

pub(super) fn diagnose(data: &Value) -> String {
    let path = text(field(data, "pathDisplay"));
    let database = match data["sizeBytes"].as_u64() {
        Some(bytes) => format!("{path} ({})", size(bytes)),
        None => path,
    };
    let checks = table(
        ["CHECK", "STATE", "DETAIL"],
        entries(data, "checks").iter().map(|check| {
            [
                field(check, "id"),
                field(check, "state"),
                check["reason"]
                    .as_str()
                    .unwrap_or_else(|| field(check, "message")),
            ]
            .map(str::to_owned)
        }),
        None,
        None,
    );
    let mut lines = vec![
        format!("Database: {database}"),
        format!("Storage: {}", text(&storage(data))),
        checks,
    ];
    if let Some(value) = upstream(data) {
        if let Some(local) = data.get("local") {
            if data["upstream"]["state"] != "connected" {
                lines.clear();
            }
            lines.splice(
                0..0,
                [
                    format!("Local Worker: {}", field(local, "workerState")),
                    format!("Local ingestion: {}", pending(&local["ingestion"])),
                    format!("Upstream: {}", text(&value)),
                ],
            );
        } else {
            lines.push(format!("Upstream: {}", text(&value)));
        }
    }
    if let Some(remote) = data.get("remote") {
        lines.push(format!("Remote: registered, {}", field(remote, "mode")));
    }
    if data.get("upstream").is_none()
        && let Some(local) = data.get("local")
    {
        lines.push(format!("Local ingestion: {}", pending(&local["ingestion"])));
    }
    lines.extend(host_rows(data).map(|(label, value)| format!("{label} {}", text(&value))));
    lines.join("\n")
}
