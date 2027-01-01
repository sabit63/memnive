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

fn host_rows(data: &Value) -> impl Iterator<Item = (&'static str, String, &Value)> + '_ {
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
                .find(|state| {
                    checks.iter().any(|check| {
                        check["state"] == *state
                            && !check["id"]
                                .as_str()
                                .is_some_and(|id| id.ends_with(".directory"))
                    })
                })
                .unwrap_or("ok")
        });
        let value = match host["message"].as_str() {
            Some(message) => format!("{state} - {message}"),
            None => state.into(),
        };
        Some((label, value, &host["directory"]))
    })
}

fn origin(source: &Value) -> String {
    let parts = [
        "file",
        "argument",
        "environment",
        "integrationId",
        "env",
        "env_vars",
        "derivedFrom",
        "permission",
    ]
    .into_iter()
    .filter_map(|key| {
        let value = source[key].as_str()?;
        Some(match key {
            "env" | "env_vars" => format!("{key}.{value}"),
            "derivedFrom" => format!("from {value}"),
            _ => value.to_owned(),
        })
    })
    .collect::<Vec<_>>();
    if parts.is_empty() {
        String::new()
    } else {
        format!(" ({})", parts.join(", "))
    }
}

fn directory_lines(grant: &Value) -> Vec<String> {
    let mut lines = vec![];
    if let Some(message) = grant["message"].as_str() {
        lines.push(format!("Directory: {message}"));
    } else {
        let location = match grant["path"].as_str() {
            Some(path) if grant["inherited"] == true => format!("inherited from {path}"),
            Some(path) => path.to_owned(),
            None => "not initialized (run memnive init)".into(),
        };
        let source = grant["source"]
            .as_str()
            .map_or(String::new(), |file| format!(" ({file})"));
        let off = if grant["initialized"] == true && grant["enabled"] == false {
            " [off]"
        } else {
            ""
        };
        lines.push(format!("Directory: {location}{off}{source}"));
    }
    if grant["access"].is_object() {
        lines.push("Work permissions for this directory:".into());
        if let Some(message) = grant["scopeMessage"].as_str() {
            lines.push(format!("  {message}"));
        }
        let access = &grant["access"];
        for (label, key) in [
            ("Read", "readScopes"),
            ("Write", "writeScopes"),
            ("Default write", "writeScope"),
            ("Capture", "captureScope"),
        ] {
            let value = match &access[key] {
                Value::Array(scopes) if !scopes.is_empty() => comma_list(scopes),
                Value::String(name) => name.clone(),
                _ => "none".to_owned(),
            };
            let state = if key == "captureScope" {
                let enabled = if grant["captureEnabled"] == true {
                    "on"
                } else {
                    "off"
                };
                format!(
                    " [{enabled}]{}{}",
                    origin(&grant["sources"]["captureEnabled"]),
                    grant["captureReason"]
                        .as_str()
                        .map_or_default(|reason| format!(" ({reason})"))
                )
            } else {
                String::new()
            };
            lines.push(format!(
                "  {label}: {value}{state}{}",
                origin(&grant["sources"][key])
            ));
        }
    }
    for diagnostic in entries(grant, "diagnostics") {
        let values = &diagnostic["values"];
        let message = match diagnostic["code"].as_str() {
            Some("NOT_FOUND") => format!(
                "Configured Scope '{}' was unavailable.",
                field(values, "scope")
            ),
            Some("SCOPE_ROLE_MISMATCH") if values["writeScope"].is_string() => format!(
                "Configured Scope '{}' holds conversation logs and is not writable.",
                field(values, "writeScope")
            ),
            Some("SCOPE_ROLE_MISMATCH") => format!(
                "Configured capture Scope '{}' holds knowledge and cannot receive conversation logs.",
                field(values, "captureScope")
            ),
            _ => field(diagnostic, "code").to_owned(),
        };
        lines.push(format!("  {message}"));
    }
    let persona = &grant["persona"];
    if let Some(reason) = persona["reason"].as_str() {
        let id = persona["selected"].as_str().unwrap_or("none");
        let source = field(persona, "source");
        let path = persona["personaDirectory"]
            .as_str()
            .map_or(String::new(), |path| format!(" {path}"));
        let boundary = if persona["directoryEnabled"] == false {
            ", directory off"
        } else {
            ""
        };
        lines.push(format!(
            "Persona: {id} [{reason}{boundary}, {source}{path}]{}",
            origin(&persona["origin"])
        ));
    }
    if let Some(message) = persona["message"].as_str() {
        if persona["reason"].is_string() {
            lines.push(format!("  {message}"));
        } else {
            lines.push(format!("Persona: unavailable ({message})"));
        }
    }
    lines
}

fn work_lines(data: &Value, lines: &mut Vec<String>) {
    let work = &data["work"];
    if work["detailsUnavailable"] == true {
        lines.push("Work details unavailable. Run memnive admin work status to retry.".into());
    }
    for (key, label) in [
        ("noPermission", "No permission"),
        ("blockedItems", "Blocked"),
    ] {
        for item in entries(work, key) {
            let what = item["operation"]
                .as_str()
                .unwrap_or_else(|| field(item, "kind"));
            let scope = field(item, "scopeName");
            let code = field(item, "code");
            let fix = item["remediationCommand"]
                .as_str()
                .map_or(String::new(), |command| format!(" — {command}"));
            lines.push(text(&format!("{label}: {scope} {what} ({code}){fix}")));
        }
    }
    for item in entries(data, "remediations") {
        lines.push(text(&format!(
            "{}: {}",
            field(item, "code"),
            field(item, "remediationCommand")
        )));
    }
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

    let reasons = entries(data, "reasons");

    let width = rows
        .iter()
        .map(|(label, _)| label.len())
        .chain(host_rows(data).map(|(label, _, _)| label.len()))
        .max()
        .unwrap_or_default();
    let mut lines = rows
        .into_iter()
        .map(|(label, value)| format!("{label:width$} {}", text(&value)))
        .collect::<Vec<_>>();
    for (label, value, grant) in host_rows(data) {
        lines.push(format!("{label:width$} {}", text(&value)));
        if grant["persona"].is_object() {
            lines.extend(
                directory_lines(grant)
                    .into_iter()
                    .map(|line| format!("  {}", text(&line))),
            );
        }
    }
    if !stopped && !reasons.is_empty() {
        lines.push(format!(
            "{:width$} {}",
            "Reasons:",
            text(&comma_list(reasons))
        ));
    }
    work_lines(data, &mut lines);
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
    lines.extend(host_rows(data).map(|(label, value, _)| format!("{label} {}", text(&value))));
    lines.join("\n")
}
