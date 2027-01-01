//! Dashboard admin envelope and Scope checks shared with the Worker.
use crate::{
    contract_validation::dashboard::Contract,
    dashboard_staging::Store,
    error::{DispatchError, DispatchResult},
};
use memnive_protocol::methods::{self, permission};
use serde_json::{Value, json};

/// Operation discovery for the Dashboard envelope; all grants live in IPC.
pub(crate) fn is_admin_operation(operation: &str) -> bool {
    operation.starts_with("admin.")
        && ["scoped", "system-read", "global-admin"]
            .iter()
            .any(|kind| permission(operation, kind, "dashboard").allowed)
}
fn invalid() -> DispatchError {
    DispatchError::new(
        "INVALID_ARGUMENT",
        -32602,
        "Invalid Dashboard operation input",
    )
}
fn denied() -> DispatchError {
    DispatchError::new("SCOPE_DENIED", -32001, "Method is not authorized")
}
pub(crate) fn validate_envelope(input: &Value) -> DispatchResult<()> {
    if Contract::AdminRequest.valid(input) {
        Ok(())
    } else {
        Err(invalid())
    }
}
pub(crate) fn execute(
    input: &Value,
    hello: &Value,
    stages: &Store,
    config_revision: impl FnOnce() -> DispatchResult<u64>,
    dispatch: impl FnOnce(&str, &Value) -> DispatchResult,
) -> DispatchResult {
    let mut download = None;
    let result = (|| {
        let (operation, mut record) = prepare(input, hello, config_revision)?;
        if operation == "admin.data.export" {
            let (id, path) = stages.reserve().map_err(|_| DispatchError::internal())?;
            download = Some(id);
            record["destination"] = json!(path);
        }
        let result = dispatch(operation, &record)?;
        let mut value = json!({"schemaVersion":1,"operation":operation,"result":result});
        if let Some(id) = &download {
            value["transfer"] = stages.download(id).map_err(|_| invalid())?;
        }
        if !Contract::AdminResponse.valid(&value) {
            return Err(DispatchError::internal());
        }
        Ok(value)
    })();
    if result.is_err()
        && let Some(id) = &download
    {
        let _ = stages.remove(id);
    }
    result
}

pub(crate) fn prepare<'a>(
    input: &'a Value,
    hello: &Value,
    config_revision: impl FnOnce() -> DispatchResult<u64>,
) -> DispatchResult<(&'a str, Value)> {
    validate_envelope(input)?;
    let record = input["input"].clone();
    let kind = hello["connectionKind"].as_str().ok_or_else(denied)?;
    let operation = input["operation"]
        .as_str()
        .filter(|op| is_admin_operation(op))
        .ok_or_else(invalid)?;
    if !record.is_object() {
        return Err(invalid());
    }
    if !permission(operation, kind, "dashboard").allowed {
        return Err(denied());
    }
    if matches!(operation, "admin.history.scan" | "admin.history.import")
        && record.get("roots").is_some()
    {
        return Err(invalid());
    }
    match kind {
        "system-read" if input.get("scopeId").is_some() => return Err(invalid()),
        "global-admin" if input.get("scopeId").is_some() => return Err(denied()),
        "scoped" => {
            let scope = &hello["scopeId"];
            if scope.is_null()
                || input.get("scopeId").is_some_and(|value| value != scope)
                || ["scopeId", "confirmedScopeId"]
                    .iter()
                    .any(|key| record.get(*key).is_some_and(|value| value != scope))
            {
                return Err(denied());
            }
        }
        _ => {}
    }
    if methods::persona_toggle(operation)
        && !matches!(record["action"].as_str(), Some("on" | "off"))
    {
        return Err(denied());
    }
    if methods::dashboard_revision_required(operation, &record) {
        let current = config_revision()?;
        #[expect(
            clippy::cast_precision_loss,
            reason = "configuration revisions stay within the contract's safe-integer range"
        )]
        let current = current as f64;
        if input["expectedConfigRevision"].as_f64() != Some(current) {
            return Err(DispatchError::new(
                "CONFLICT",
                -32003,
                "Dashboard configuration revision is required or stale",
            ));
        }
    }
    match operation {
        "admin.data.export"
            if input["transfer"]["kind"] == "export" && record.get("destination").is_none() => {}
        "admin.data.export" => return Err(invalid()),
        _ if input.get("transfer").is_some() => return Err(invalid()),
        _ => {}
    }

    if matches!(operation, "admin.provider.add" | "admin.provider.update")
        && record.get("endpoint").is_some_and(|value| {
            value.as_str().is_none_or(|s| {
                url::Url::parse(s).map_or(true, |url| {
                    !matches!(url.scheme(), "http" | "https")
                        || !url.username().is_empty()
                        || url.password().is_some()
                        || url.query().is_some()
                        || url.fragment().is_some()
                })
            })
        })
    {
        return Err(invalid());
    }
    if operation != "admin.data.export"
        && !memnive_protocol::contract::operation_input(operation, &record)
    {
        return Err(invalid());
    }
    Ok((operation, record))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dashboard_envelope_accepts_existing_forms_and_rejects_invalid_arguments() {
        let scope = "01900000-0000-4000-8abc-000000000001";
        let stage = "01234567-89ab-4def-8abc-0123456789ab";
        let base = json!({"schemaVersion":1,"operation":"admin.scope.list","input":{}});
        for fields in [
            json!({}),
            json!({"schemaVersion":1.0}),
            json!({"scopeId":scope}),
            json!({"expectedConfigRevision":0}),
            json!({"expectedConfigRevision":9_007_199_254_740_991_u64}),
            json!({"expectedConfigRevision":1.0}),
            json!({"transfer":{"kind":"export"}}),
        ] {
            let mut input = base.clone();
            input
                .as_object_mut()
                .unwrap()
                .extend(fields.as_object().unwrap().clone());
            assert!(validate_envelope(&input).is_ok(), "{input}");
        }
        let mut invalid_inputs = vec![Value::Null, json!([])];
        for key in ["schemaVersion", "operation", "input"] {
            let mut input = base.clone();
            input.as_object_mut().unwrap().remove(key);
            invalid_inputs.push(input);
        }
        for fields in [
            json!({"extra":true}),
            json!({"schemaVersion":2}),
            json!({"scopeId":"01900000-0000-7000-8abc-000000000001"}),
            json!({"scopeId":scope.to_uppercase()}),
            json!({"scopeId":format!("{scope}\n")}),
            json!({"scopeId":null}),
            json!({"expectedConfigRevision":-1}),
            json!({"expectedConfigRevision":0.5}),
            json!({"expectedConfigRevision":9_007_199_254_740_992_u64}),
            json!({"transfer":{"kind":"export","stageId":stage}}),
        ] {
            let mut input = base.clone();
            input
                .as_object_mut()
                .unwrap()
                .extend(fields.as_object().unwrap().clone());
            invalid_inputs.push(input);
        }
        for input in invalid_inputs {
            let error = validate_envelope(&input).unwrap_err();
            assert_eq!(error.code, "INVALID_ARGUMENT", "{input}");
            assert_eq!(error.rpc_code, -32602, "{input}");
        }
    }

    #[test]
    fn dashboard_history_requires_global_admin_and_import_revision_and_rejects_roots() {
        let home = tempfile::tempdir().unwrap();
        let stages = Store {
            root: home.path().join("stages"),
        };
        for operation in ["admin.history.scan", "admin.history.import"] {
            let mut record = json!({"version":3,"sources":["codex"],"directory":home.path()});
            let mut envelope = json!({"schemaVersion":1,"operation":operation});
            if operation == "admin.history.import" {
                record["mappings"] = json!({});
                record["expectedConfigRevision"] = json!(3);
                envelope["expectedConfigRevision"] = json!(3);
            }
            envelope["input"] = record.clone();
            let run = |request: &Value, kind| {
                execute(
                    request,
                    &json!({"connectionKind":kind}),
                    &stages,
                    || Ok(3),
                    |op, input| {
                        assert_eq!(op, operation);
                        assert_eq!(*input, record);
                        Ok(json!({}))
                    },
                )
            };
            assert!(run(&envelope, "global-admin").is_ok());
            for kind in ["scoped", "system-read"] {
                assert_eq!(run(&envelope, kind).unwrap_err().code, "SCOPE_DENIED");
            }
            if operation == "admin.history.import" {
                envelope["expectedConfigRevision"] = json!(2);
                assert_eq!(run(&envelope, "global-admin").unwrap_err().code, "CONFLICT");
            }
            envelope["input"]["roots"] = json!({});
            assert_eq!(
                run(&envelope, "global-admin").unwrap_err().code,
                "INVALID_ARGUMENT"
            );
        }
    }

    #[test]
    fn dashboard_devices_and_persona_icons_require_global_admin_and_check_write_revisions() {
        let inputs: Value =
            serde_json::from_str(include_str!("worker/operation_inputs.json")).unwrap();
        for operation in [
            "admin.remote.code",
            "admin.remote.devices",
            "admin.remote.revoke",
            "admin.persona.icon.update",
        ] {
            let mut request =
                json!({"schemaVersion":1,"operation":operation,"input":inputs[operation]});
            let check = |body: &Value, kind| {
                prepare(body, &json!({"connectionKind":kind}), || Ok(3)).map(|_| ())
            };
            for kind in ["scoped", "system-read"] {
                assert_eq!(check(&request, kind).unwrap_err().code, "SCOPE_DENIED");
            }
            for client in ["mcp", "hook"] {
                assert!(!permission(operation, "global-admin", client).allowed);
            }
            if operation != "admin.remote.devices" {
                assert_eq!(
                    check(&request, "global-admin").unwrap_err().code,
                    "CONFLICT"
                );
                request["expectedConfigRevision"] = json!(3);
            }
            check(&request, "global-admin").unwrap();
        }
    }

    #[test]
    fn direction_update_requires_dashboard_revision_but_show_does_not() {
        let admin = json!({"connectionKind":"global-admin"});
        let mut request = json!({"schemaVersion":1,"operation":"admin.persona.direction.show","input":{"personaId":"sky"}});
        prepare(&request, &admin, || panic!("read needs no revision")).unwrap();
        request["operation"] = json!("admin.persona.direction.update");
        request["input"] = json!({"personaId":"sky","action":"clear","expectedStateVersion":1,"expectedPersonaGeneration":uuid::Uuid::new_v4()});
        assert_eq!(
            prepare(&request, &admin, || Ok(3)).unwrap_err().code,
            "CONFLICT"
        );
        request["expectedConfigRevision"] = json!(3);
        prepare(&request, &admin, || Ok(3)).unwrap();
    }

    #[test]
    fn persona_delete_requires_global_admin_and_a_reviewed_execution() {
        let admin = json!({"connectionKind":"global-admin"});
        let mut request = json!({
            "schemaVersion":1, "operation":"admin.persona.delete",
            "input":{"personaId":"mira","dryRun":true}
        });
        let (_, preview) =
            prepare(&request, &admin, || panic!("preview needs no revision")).unwrap();
        assert_eq!(preview, request["input"]);
        for kind in ["scoped", "system-read"] {
            let hello = json!({"connectionKind":kind});
            assert_eq!(
                prepare(&request, &hello, || Ok(3)).unwrap_err().code,
                "SCOPE_DENIED"
            );
        }

        request["input"] = json!({
            "personaId":"mira","dryRun":false,
            "expectedConfigRevision":3,"expectedDeleteDigest":"a".repeat(64)
        });
        let check = |body: &Value| prepare(body, &admin, || Ok(3)).map(|(_, record)| record);
        assert_eq!(check(&request).unwrap_err().code, "CONFLICT");
        request["expectedConfigRevision"] = json!(2);
        assert_eq!(check(&request).unwrap_err().code, "CONFLICT");
        request["expectedConfigRevision"] = json!(3);
        assert_eq!(check(&request).unwrap(), request["input"]);
        for key in ["expectedConfigRevision", "expectedDeleteDigest"] {
            let mut incomplete = request.clone();
            incomplete["input"].as_object_mut().unwrap().remove(key);
            assert_eq!(check(&incomplete).unwrap_err().code, "INVALID_ARGUMENT");
        }
    }

    #[test]
    fn dashboard_writes_have_valid_grants_and_contracts() {
        let inputs: Value =
            serde_json::from_str(include_str!("worker/operation_inputs.json")).unwrap();
        assert!(validate_envelope(&inputs["dashboard.admin.execute.v1"]).is_ok());
        for &(operation, ..) in methods::PERMISSIONS {
            if methods::dashboard_revision_required(operation, &Value::Null) {
                assert!(is_admin_operation(operation), "{operation}");
                assert!(inputs.get(operation).is_some(), "{operation}");
            }
        }
    }
}
