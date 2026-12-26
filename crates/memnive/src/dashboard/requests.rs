//! Pure envelope validation shared by the HTTP and Desktop entrances.
use crate::contract_validation::dashboard::Contract;
use serde_json::{Value, json};

/// Maximum concurrent Dashboard operations in either transport.
pub const REQUEST_LIMIT: usize = 32;

/// Maximum size of a JSON request body across Dashboard transports.
pub const BODY_LIMIT: usize = 12 * 1024 * 1024;

/// A Dashboard endpoint shared by the HTTP and native transports, before its body is checked.
#[derive(Debug, Clone, Copy)]
pub enum Endpoint<'a> {
    Session,
    Heartbeat,
    Remote,
    System,
    Admin,
    Read,
    RemoveStage(&'a str),
}

/// An accepted request, carrying the values its envelope validation extracted.
#[derive(Debug)]
pub enum Route<'a> {
    Session,
    Heartbeat,
    Remote(&'a Value),
    System {
        operation: &'a str,
        input: &'a Value,
    },
    Admin(&'a str),
    Read {
        operation: &'a str,
        input: &'a Value,
        scope: Option<&'a str>,
    },
    RemoveStage(&'a str),
}

impl<'a> Endpoint<'a> {
    /// Recognize the method and path before accepting a request body.
    pub fn parse(method: &str, path: &'a str) -> Option<Self> {
        Some(match (method, path) {
            ("GET", "/api/session") => Self::Session,
            ("POST", "/api/heartbeat") => Self::Heartbeat,
            ("POST", "/api/dashboard/remote") => Self::Remote,
            ("POST", "/api/dashboard/system") => Self::System,
            ("POST", "/api/dashboard/admin") => Self::Admin,
            ("POST", "/api/dashboard/read") => Self::Read,
            ("DELETE", _) => Self::RemoveStage(path.strip_prefix("/api/dashboard/stage/")?),
            _ => return None,
        })
    }

    /// Validate the envelope. Operation-specific arguments are checked by the Worker.
    pub fn validate(self, body: &'a Value) -> Option<Route<'a>> {
        match self {
            Self::Session => body.is_null().then_some(Route::Session),
            Self::Heartbeat => version_request(body).then_some(Route::Heartbeat),
            Self::Remote => Contract::RemoteRequest
                .valid(body)
                .then_some(Route::Remote(body)),
            Self::System => {
                system_request(body).map(|(operation, input)| Route::System { operation, input })
            }
            Self::Admin => admin_request(body).map(Route::Admin),
            Self::Read => read_request(body).map(|(operation, input, scope)| Route::Read {
                operation,
                input,
                scope,
            }),
            Self::RemoveStage(id) => version_request(body).then_some(Route::RemoveStage(id)),
        }
    }
}

/// Versioned response to a Dashboard session request.
pub fn session(
    csrf_token: &str,
    worker: Option<&super::SystemConnection>,
) -> Result<Value, super::Failure> {
    let destination = match worker {
        Some(worker) => worker.destination()?,
        None => crate::encoding::sha256_hex([]),
    };
    Ok(json!({
        "destination": destination,
        "schemaVersion": 1,
        "csrfToken": csrf_token,
        "applicationVersion": env!("CARGO_PKG_VERSION"),
    }))
}

/// Return the operation, untouched input and optional scope. The Worker
/// validates the operation input.
pub fn read_request(body: &Value) -> Option<(&str, &Value, Option<&str>)> {
    if !Contract::ReadRequest.valid(body) {
        return None;
    }
    Some((
        body["operation"].as_str().expect("validated operation"),
        &body["input"],
        body.get("scopeId").and_then(Value::as_str),
    ))
}

/// Return the operation and untouched input. The Worker validates the input.
pub fn system_request(body: &Value) -> Option<(&str, &Value)> {
    if !Contract::SystemRequest.valid(body) {
        return None;
    }
    Some((
        body["operation"].as_str().expect("validated operation"),
        &body["input"],
    ))
}

/// Validate required fields and operation discovery; optional fields are
/// validated by the Worker.
pub fn admin_request(body: &Value) -> Option<&str> {
    if !Contract::AdminRequest.valid_required(body) {
        return None;
    }
    body["operation"]
        .as_str()
        .filter(|operation| crate::dashboard_protocol::is_admin_operation(operation))
}

/// Validate a heartbeat or stage deletion envelope.
pub fn version_request(body: &Value) -> bool {
    Contract::Version.valid(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn envelope_cases(base: Value, required: &[&str]) -> Vec<(Value, bool)> {
        let mut cases = vec![(Value::Null, false), (json!([]), false), (json!({}), false)];
        for (version, accepted) in [
            (json!(1), true),
            (json!(1.0), true),
            (json!(2), false),
            (json!("1"), false),
        ] {
            let mut body = base.clone();
            body["schemaVersion"] = version;
            cases.push((body, accepted));
        }
        for key in required {
            let mut body = base.clone();
            body.as_object_mut().unwrap().remove(*key);
            cases.push((body, false));
        }
        let mut extra = base;
        extra["extra"] = json!(true);
        cases.push((extra, false));
        cases
    }

    #[test]
    fn dashboard_read_request_checks_envelopes() {
        let base = json!({"schemaVersion":1,"operation":"memory.search","input":{}});
        let mut cases = envelope_cases(base.clone(), &["schemaVersion", "operation", "input"]);
        for operation in [
            json!("memory.remember"),
            json!("memory.unknown"),
            json!(null),
            json!(1),
        ] {
            let mut body = base.clone();
            body["operation"] = operation;
            cases.push((body, false));
        }
        for scope in [
            json!(null),
            json!("scope"),
            json!("01900000-0000-7000-8abc-000000000001"),
            json!("01900000-0000-4000-8ABC-000000000001"),
            json!("01900000-0000-4000-cabc-000000000001"),
            json!("01900000-0000-4000-8abc-000000000001\n"),
        ] {
            let mut body = base.clone();
            body["scopeId"] = scope;
            cases.push((body, false));
        }
        for input in [Value::Null, json!([1]), json!("opaque")] {
            let body = json!({
                "schemaVersion":1, "operation":"memory.get",
                "scopeId":"01900000-0000-4000-8abc-000000000001", "input":input
            });
            cases.push((body, true));
        }
        for (body, accepted) in cases {
            let expected = accepted.then(|| {
                (
                    body["operation"].as_str().unwrap(),
                    &body["input"],
                    body["scopeId"].as_str(),
                )
            });
            assert_eq!(read_request(&body), expected, "{body}");
        }
    }

    #[test]
    fn dashboard_system_request_preserves_opaque_inputs() {
        let base = json!({"schemaVersion":1,"operation":"system.status","input":{}});
        let mut cases = envelope_cases(base.clone(), &["schemaVersion", "operation", "input"]);
        for operation in [
            json!("system.unknown"),
            json!("admin.scope.list"),
            json!(null),
            json!(1),
        ] {
            let mut body = base.clone();
            body["operation"] = operation;
            cases.push((body, false));
        }
        for input in [Value::Null, json!([]), json!("opaque"), json!({})] {
            cases.push((
                json!({"schemaVersion":1,"operation":"system.status","input":input}),
                true,
            ));
        }
        for (body, accepted) in cases {
            assert_eq!(system_request(&body).is_some(), accepted, "{body}");
            if let Some((operation, input)) = system_request(&body) {
                assert_eq!(operation, body["operation"]);
                assert_eq!(input, &body["input"]);
            }
        }
    }

    #[test]
    fn dashboard_admin_request_checks_operations_and_defers_optional_fields() {
        let base = json!({"schemaVersion":1,"operation":"admin.scope.list","input":{}});
        let mut cases = envelope_cases(base.clone(), &["schemaVersion", "operation", "input"]);
        for operation in [
            json!("admin.unknown"),
            json!("system.status"),
            json!("memory.search"),
            json!(""),
            json!(null),
            json!(1),
        ] {
            let mut body = base.clone();
            body["operation"] = operation;
            cases.push((body, false));
        }
        for fields in [
            json!({"input":null}),
            json!({"input":[1]}),
            json!({"input":"opaque"}),
            json!({"scopeId":null,"expectedConfigRevision":-1,"transfer":false}),
        ] {
            let mut body = base.clone();
            body.as_object_mut()
                .unwrap()
                .extend(fields.as_object().unwrap().clone());
            cases.push((body, true));
        }
        for (body, accepted) in cases {
            assert_eq!(
                admin_request(&body),
                accepted.then_some("admin.scope.list"),
                "{body}"
            );
        }
    }

    #[test]
    fn dashboard_version_request_checks_envelopes() {
        for (body, accepted) in envelope_cases(json!({"schemaVersion":1}), &["schemaVersion"]) {
            assert_eq!(version_request(&body), accepted, "{body}");
        }
    }
}
