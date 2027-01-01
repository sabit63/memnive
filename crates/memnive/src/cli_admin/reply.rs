//! Validate Worker responses and translate them into CLI data, issues and exit status.
use memnive_protocol::contract;
use serde_json::{Value, json};
use std::{fmt::Write, io};

pub(super) type AdminReply = (Value, Vec<Value>, u8);

pub(super) fn checked_reply(method: &str, reply: &Value) -> io::Result<AdminReply> {
    interpret_reply(method, reply).ok_or_else(|| io::Error::other("Invalid Worker response"))
}

pub(crate) fn interpret_reply(method: &str, reply: &Value) -> Option<AdminReply> {
    if reply.get("error").is_some() {
        if !contract::error_response().is_valid(reply) {
            return None;
        }
        return failure(method, &reply["error"], ErrorSource::Rpc);
    }
    let result = &reply["result"];
    if !contract::core_result().is_valid(result) {
        return None;
    }
    if result["ok"] != true {
        return failure(method, &result["error"], ErrorSource::Core);
    }
    let value = &result["value"];
    if !contract::operation_output(method, value) {
        return None;
    }
    if method == "admin.provider.test" && value["status"] == "failed" {
        let mut value = value.clone();
        value["diagnostic"] = provider_diagnostic(&value["diagnostic"]);
        let diagnostic = &value["diagnostic"];
        let issue = json!({"severity":"error","code":"FAILED_PRECONDITION","category":"FAILED_PRECONDITION","message":format!("{} {}", diagnostic["message"].as_str()?, diagnostic["remediation"].as_str()?),"remediationCommand":"memnive help provider"});
        return Some((value, vec![issue], 1));
    }

    Some((value.clone(), vec![], 0))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ErrorSource {
    Rpc,
    Core,
}

fn failure(method: &str, error: &Value, source: ErrorSource) -> Option<AdminReply> {
    let unknown_method = source == ErrorSource::Rpc && error["code"] == -32601;
    let error = match source {
        ErrorSource::Rpc => &error["data"],
        ErrorSource::Core => error,
    };
    let code = error["code"].as_str()?;
    let reason = error["reason"].as_str().unwrap_or(code);
    let import = (method == "admin.data.import" && code == "INVALID_ARGUMENT")
        .then(|| import_message(reason))
        .flatten();
    let mut message = if method == "admin.backup.create"
        && code == "INVALID_ARGUMENT"
        && error["values"]["kind"] == "IncompletePersona"
        && let Some(id) = error["values"]["personaId"]
            .as_str()
            .filter(|id| memnive::platform::persona::valid_id(id))
    {
        format!(
            "Persona '{id}' is incomplete. Resume creation or run memnive persona recover --discard-incomplete --persona {id}."
        )
    } else if method == "admin.backup.restore" && error["values"]["kind"] == "PersonasPresent" {
        "Cannot restore a legacy database backup while personas are present. To archive all personas first, use memnive admin backup restore <ID> --discard-personas.".to_owned()
    } else if method == "admin.persona.discard"
        && error["values"]["kind"] == "DatabaseBackupRequired"
    {
        "Use --discard-personas only with legacy database backups. Restore a local bundle without this option.".to_owned()
    } else if method == "admin.backup.restore"
        && code == "CONFLICT"
        && (error["reason"].is_null() || reason == "CONFIRMATION_REQUIRED")
    {
        "Review the backup and current settings again with memnive admin backup restore <ID> --dry-run.".to_owned()
    } else if method == "admin.persona.discard"
        && let Some(path) = error["values"]["archivePath"].as_str()
    {
        format!("Restore failed. Personas have already been archived at {path}.")
    } else if method.starts_with("admin.persona.") && code == "SCOPE_DENIED" {
        "Personas are available only in local mode.".to_owned()
    } else if method == "admin.scope.delete"
        && code == "CONFLICT"
        && reason == "CONFIRMATION_REQUIRED"
    {
        "Review the Scope and its paired log again with memnive admin scope delete <SCOPE> --dry-run.".to_owned()
    } else if method == "admin.history.import" && code == "CONFLICT" {
        "Data or configuration changed. Run history scan again and review the mappings.".to_owned()
    } else if let Some(message) = import {
        message.to_owned()
    } else if method == "admin.persona.select" && code == "CONFLICT" {
        "Configuration changed. Review the persona selection again.".to_owned()
    } else if method == "admin.persona.direction.update" && code == "CONFLICT" {
        if reason == "PERSONA_BUSY" {
            "Wait for persona learning to finish, then read the direction again."
        } else {
            "The persona or state version changed. Run memnive persona direction show and retry with the current version."
        }.to_owned()
    } else if method == "admin.persona.direction.update" && code == "INVALID_ARGUMENT" {
        if error["values"]["kind"] == "SeedContextTooLong" {
            "Learning direction exceeds the remaining Hook context budget. Shorten the direction."
        } else {
            "Check the direction text and expected state version."
        }
        .to_owned()
    } else if method == "admin.persona.belief.delete" && code == "CONFLICT" {
        if reason == "PERSONA_BUSY" {
            "Wait for persona learning to finish, then preview deletion again."
        } else {
            "The persona or its beliefs changed. Preview deletion again with --dry-run."
        }
        .to_owned()
    } else if method == "admin.persona.belief.delete" && unknown_method {
        "The running Worker does not support belief deletion. Update or restart the Worker."
            .to_owned()
    } else if method == "admin.persona.belief.delete" && code == "NOT_FOUND" {
        "Persona or belief not found. Check the IDs with memnive persona belief list <ID>."
            .to_owned()
    } else if method == "admin.persona.belief.delete"
        && code == "INVALID_ARGUMENT"
        && error["values"]["kind"] == "SeedBelief"
    {
        "Only learned beliefs can be deleted. Seed beliefs are protected.".to_owned()
    } else if method == "admin.persona.delete" && code == "NOT_FOUND" {
        "No persona, settings or pending turns found for this ID.".to_owned()
    } else if method == "admin.persona.delete" && code == "CONFLICT" {
        match error["values"]["kind"].as_str() {
            Some("PersonaBusy") => "Wait for persona learning or forgetting to finish, then retry deletion.",
            Some("ArchivalPending") => "Run memnive persona recover to finish the pending archive.",
            _ => "The persona changed or its private scopes could not be verified. Review with memnive persona delete <ID> --dry-run.",
        }.to_owned()
    } else if method == "admin.persona.learning" && code == "CONFLICT" {
        "Configuration changed. Review the learning settings again.".to_owned()
    } else if method == "admin.persona.export" && code == "PAYLOAD_TOO_LARGE" {
        "The template exceeds the 8 MiB Worker response limit, including JSON escaping.".to_owned()
    } else if method == "admin.persona.export" && code == "CONFLICT" {
        "Persona archival is pending. Finish recovery before exporting.".to_owned()
    } else if matches!(method, "admin.persona.create" | "admin.persona.fork") && code == "CONFLICT"
    {
        let values = &error["values"];
        match (values["kind"].as_str(), values["personaId"].as_str()) {
            (Some("ExistingEmbeddingPermission"), Some(id)) => format!(
                "Embedding is still enabled for {id}. Run memnive persona embedding off {id} before creating a new persona."
            ),
            (Some("ExistingWorkBoundary"), Some(id)) => format!(
                "A work boundary setting remains for {id}. Run memnive persona work-boundary off {id} before creating a new persona."
            ),
            (Some("ExistingLearningPermission"), Some(id)) => format!(
                "Learning is still enabled for {id}. Run memnive persona learning off {id} before creating a new persona."
            ),
            (Some("ExistingPersonaSelection"), Some(id)) => format!(
                "{id} is still selected as the global persona. Run memnive persona off before creating a new persona."
            ),
            (Some("ExistingPersonaDirectorySelection"), Some(id)) => format!(
                "{id} is still selected for a directory. Find it with memnive persona list and run memnive persona use --inherit --directory <PATH> before creating a new persona."
            ),
            (Some("PendingPersonaTurns"), Some(id)) => format!(
                "Conversations are still pending for {id}. Use a different ID or review cleanup with memnive persona delete {id} --dry-run."
            ),
            _ if method == "admin.persona.fork" && reason == "PERSONA_BUSY" => "Wait for source learning to finish and preview the fork again.".to_owned(),
            _ if method == "admin.persona.fork" => "Check the source, destination and pending recovery. Review the fork again with --dry-run.".to_owned(),
            _ => "The seed, backgrounds or icon differ. Use the original files to resume or choose a new persona ID.".to_owned(),
        }
    } else if matches!(method, "admin.persona.create" | "admin.persona.fork")
        && code == "INVALID_ARGUMENT"
        && matches!(
            error["values"]["kind"].as_str(),
            Some("InvalidBackground" | "BackgroundPartner")
        )
    {
        let position = error["values"]["index"].as_u64().map_or_else(
            || "backgrounds JSON".to_owned(),
            |i| format!("background[{i}]"),
        );
        if error["values"]["kind"] == "BackgroundPartner" {
            format!("Invalid {position}. Omit partner_id or set it to memnive-user.")
        } else {
            format!("Invalid {position}. Check the backgrounds file.")
        }
    } else if method == "admin.persona.work-boundary" && code == "CONFLICT" {
        "Configuration changed. Review the work boundary setting again.".to_owned()
    } else if method == "admin.persona.work-boundary"
        && code == "INVALID_ARGUMENT"
        && error["values"]["kind"] == "SeedContextTooLong"
    {
        "The seed leaves too little space for the technical work boundary. Shorten or clear the learning direction, or use a shorter seed."
            .to_owned()
    } else if method == "admin.persona.embedding" && code == "CONFLICT" {
        "Configuration changed. Review the embedding settings again.".to_owned()
    } else if matches!(
        method,
        "admin.persona.create" | "admin.persona.fork" | "admin.persona.select"
    ) && code == "INVALID_ARGUMENT"
        && error["values"]["kind"] == "ReservedSeedName"
    {
        "This seed name is reserved by Memnive. Choose a different seed name.".to_owned()
    } else if matches!(method, "admin.persona.create" | "admin.persona.fork")
        && code == "INVALID_ARGUMENT"
        && error["values"]["kind"] == "SeedContextTooLong"
    {
        "The fixed persona context is too long. Shorten the seed.".to_owned()
    } else if method == "admin.persona.fork" && code == "INVALID_ARGUMENT" {
        "Check the seed, selectors, scope approvals and import limits. Notes must fit 1,024 UTF-16 units each and the expanded import must fit 8 MiB.".to_owned()
    } else if matches!(method, "admin.persona.create" | "admin.persona.icon.update")
        && code == "INVALID_ARGUMENT"
        && error["values"]["kind"] == "InvalidIcon"
    {
        "Use a still PNG, JPEG or WebP up to 3 MiB, 4096 pixels per side and 8,000,000 pixels total.".to_owned()
    } else if method == "admin.persona.create" && code == "INVALID_ARGUMENT" {
        "Invalid persona ID or seed. Check the ID and seed JSON.".to_owned()
    } else if matches!(
        method,
        "admin.persona.select"
            | "admin.persona.direction.show"
            | "admin.persona.direction.update"
            | "admin.persona.icon.update"
            | "admin.persona.learning"
            | "admin.persona.export"
            | "admin.persona.inspect"
            | "admin.persona.state"
            | "admin.persona.embedding"
            | "admin.persona.work-boundary"
    ) && code == "NOT_FOUND"
    {
        "Persona not found. Run memnive persona create first.".to_owned()
    } else if matches!(
        method,
        "admin.persona.select"
            | "admin.persona.learning"
            | "admin.persona.export"
            | "admin.persona.inspect"
            | "admin.persona.state"
            | "admin.persona.embedding"
            | "admin.persona.work-boundary"
    ) && code == "INVALID_ARGUMENT"
    {
        "Invalid persona ID or seed. Check the persona ID and seed name.".to_owned()
    } else if source == ErrorSource::Rpc {
        safe_rpc_message(code, reason, &error["values"])
    } else {
        error["message"].as_str()?.to_owned()
    };
    if method == "admin.persona.recover"
        && let Some(count) = error["values"]["discardedCount"]
            .as_u64()
            .filter(|n| *n > 0)
    {
        let units = if count == 1 { "turn was" } else { "turns were" };
        let _ = write!(
            message,
            " {count} {units} already discarded. Run memnive persona recover --dry-run to review the remaining turns."
        );
    }
    let mut issue = json!({"severity":"error","code":reason,"category":code,"message":message});
    if import.is_some() {
        let values = &error[match source {
            ErrorSource::Rpc => "values",
            ErrorSource::Core => "details",
        }];
        if reason != "JSONL_FILE_UNREADABLE"
            && let Some(line) = values["line"].as_u64().filter(|line| *line > 0)
            && let Some(pointer) = values["pointer"]
                .as_str()
                .filter(|p| safe_import_pointer(p))
        {
            issue["details"] = json!({"line":line,"pointer":pointer});
        }
    } else if source == ErrorSource::Core
        && let Some(details) = error.get("details")
    {
        issue["details"] = details.clone();
    }
    let mut data = Value::Null;
    if matches!(method, "admin.history.import" | "admin.data.import")
        && let Some(rows) = error["values"]["confirmedRows"].as_u64()
        && let Some(saved) = error["values"]["confirmedSaved"].as_u64()
        && saved <= rows
    {
        issue["message"] = json!(format!(
            "{message} Confirmed {rows} rows processed, {saved} saved."
        ));
        data = json!({"confirmedRows":rows,"confirmedSaved":saved});
    }
    let status = if error["retryable"] == true {
        75
    } else if code == "INTERNAL" {
        70
    } else {
        2
    };
    Some((data, vec![issue], status))
}

fn import_message(reason: &str) -> Option<&'static str> {
    Some(match reason {
        "JSONL_HEADER_INVALID" => "Invalid JSONL header.",
        "JSONL_FOOTER_MISMATCH" => "Invalid JSONL footer or SHA-256 mismatch.",
        "JSONL_MEMORY_ROW_INVALID" => "Invalid JSONL row.",
        "JSONL_SCOPE_MAPPING_MISSING" => "No Scope mapping was provided for this Memory row.",
        "JSONL_LINE_INVALID" => "The JSONL line exceeds 8 MiB or is missing its newline.",
        "JSONL_MALFORMED" => "The JSONL line is not valid JSON.",
        "JSONL_FILE_UNREADABLE" => "Could not read the JSONL file.",
        _ => return None,
    })
}

fn safe_import_pointer(pointer: &str) -> bool {
    matches!(
        pointer,
        "" | "/kind"
            | "/format"
            | "/version"
            | "/recordCount"
            | "/sha256"
            | "/scopeId"
            | "/body"
            | "/conversationId"
            | "/attributes"
            | "/environmentId"
            | "/name"
            | "/os"
            | "/osVersion"
            | "/attributes/environmentId"
            | "/attributes/inputId"
            | "/attributes/savedAt"
            | "/attributes/occurredAt"
            | "/attributes/savedTimeZone"
            | "/attributes/sourceTag"
            | "/attributes/speaker"
    )
}

fn provider_diagnostic(diagnostic: &Value) -> Value {
    let code = diagnostic["code"].as_str().unwrap_or("UNKNOWN");
    let (message, remediation) = match code {
        "CREDENTIAL_MISSING" => (
            "The configured credential reference is unavailable.",
            "Set the referenced environment variable and run memnive provider test <provider-id>.",
        ),
        "AUTHENTICATION_FAILED" => (
            "The provider rejected authentication or access.",
            "Check the credential reference, key validity, and access permissions.",
        ),
        "CONNECTION_FAILED" => (
            "The provider request could not reach a usable endpoint.",
            "Check the endpoint, service availability, and network connection.",
        ),
        "TIMEOUT" => (
            "The provider diagnostic timed out.",
            "Check service availability and model readiness, then review --timeout-seconds.",
        ),
        "MODEL_UNAVAILABLE" => (
            "The model or provider configuration is not ready for execution.",
            "Check the model ID with memnive provider ls, then run memnive provider test <provider-id>.",
        ),
        "INVALID_RESPONSE" => (
            "The provider returned an invalid response.",
            "Check the supported API and response format; AI providers must return the required structured output.",
        ),
        "DIMENSION_MISMATCH" => (
            "The Vector dimensions do not match the verified model contract.",
            "Check the selected Vector model and its declared dimensions; verify the model contract before retrying.",
        ),
        "HTTP_ERROR" => (
            "The provider returned an unsuccessful HTTP response.",
            "Check the endpoint, model ID, service status and request compatibility. The response alone does not establish the cause.",
        ),
        _ => (
            "The diagnostic failed for an undetermined reason.",
            "Check memnive provider ls and memnive status --diagnose, then retry the explicit provider test.",
        ),
    };
    json!({"code":code,"message":message,"remediation":remediation})
}

pub(super) fn safe_rpc_message(code: &str, reason: &str, values: &Value) -> String {
    use memnive::process_environment::InvalidEnvironment;
    if reason == InvalidEnvironment::REASON
        && let Some(error) = values["variableName"]
            .as_str()
            .and_then(InvalidEnvironment::for_variable)
    {
        return error.to_string();
    }
    if code == "STORAGE_UNAVAILABLE" {
        if reason == "RESTORE_PENDING" {
            return "The bundle restore may already have completed. Restart the Worker and check whether the restore completed. Do not repeat the restore unless it was rolled back.".into();
        }
        match values["kind"].as_str() {
            Some("RelayWriteUnknown") => return "The upstream connection failed during the write. The outcome is unknown. Check before retrying.".into(),
            Some("RelayRejected") => {
                return "Worker authentication failed. Register the device again.".into();
            }
            Some("RelayIncompatible") => {
                return "Incompatible Workers. Run memnive status --diagnose to check versions."
                    .into();
            }
            Some("UpstreamUnavailable") => return "The upstream Worker is unavailable.".into(),
            _ => {}
        }
    }
    if reason == "DATABASE_NOT_INITIALIZED" {
        return "Memnive has not been initialized.".to_owned();
    }
    if reason == "SCOPE_ROLE_MISMATCH"
        && let Some(log) = values.get("logScope")
    {
        return match log.as_str() {
            Some(log) => format!("Change automatic capture on the paired log Scope '{log}'."),
            None => "This Scope has no paired log Scope.".to_owned(),
        };
    }
    match code {
        "INVALID_ARGUMENT" => "Invalid command arguments.",
        "INTEGRITY_ERROR" => "Local Memnive state failed validation.",
        "NOT_FOUND" => "The requested item was not found.",
        "SCOPE_DENIED" => "The requested scope is not available.",
        "FAILED_PRECONDITION" => "The command prerequisites are not satisfied.",
        _ => "The command could not be completed.",
    }
    .to_owned()
}

#[test]
fn belief_deletion_distinguishes_worker_and_input_errors() {
    for (code, rpc, expected) in [
        ("NOT_FOUND", -32601, "does not support belief deletion"),
        ("NOT_FOUND", -32002, "Persona or belief not found"),
        ("INVALID_ARGUMENT", -32602, "Invalid command arguments"),
    ] {
        let reply =
            memnive_protocol::error::RpcError::new(code, rpc, "test").response(&json!(1), None);
        let (_, issues, _) = interpret_reply("admin.persona.belief.delete", &reply).unwrap();
        assert!(
            issues[0]["message"].as_str().unwrap().contains(expected),
            "{issues:?}"
        );
    }
}

#[test]
fn persona_fork_preserves_creation_diagnostics() {
    for (code, kind, expected) in [
        ("CONFLICT", "ExistingWorkBoundary", "work boundary setting"),
        (
            "CONFLICT",
            "PendingPersonaTurns",
            "Conversations are still pending",
        ),
        (
            "INVALID_ARGUMENT",
            "SeedContextTooLong",
            "fixed persona context",
        ),
        (
            "INVALID_ARGUMENT",
            "ReservedSeedName",
            "reserved by Memnive",
        ),
    ] {
        let error = json!({"data":{"code":code,"values":{"kind":kind,"personaId":"copy"}}});
        let message =
            |method| failure(method, &error, ErrorSource::Rpc).unwrap().1[0]["message"].clone();
        let actual = message("admin.persona.fork");
        assert_eq!(actual, message("admin.persona.create"));
        assert!(actual.as_str().unwrap().contains(expected), "{actual}");
    }
}
