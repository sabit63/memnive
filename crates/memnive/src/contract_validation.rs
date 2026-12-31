#[cfg_attr(
    not(feature = "dashboard-http"),
    allow(
        dead_code,
        reason = "Some contracts are used only by optional Dashboard features"
    )
)]
pub(crate) mod dashboard {
    use jsonschema::Validator;
    use memnive_protocol::contract::compile;
    use serde_json::Value;
    use std::sync::OnceLock;

    struct Checks {
        schema: Value,
        full: OnceLock<Validator>,
        required: OnceLock<Validator>,
        operation: OnceLock<Validator>,
    }
    impl Checks {
        fn new(source: &str) -> Self {
            Self {
                schema: serde_json::from_str(source).expect("bundled Dashboard contract"),
                full: OnceLock::new(),
                required: OnceLock::new(),
                operation: OnceLock::new(),
            }
        }

        // Derive validation phases from the canonical schema's required list.
        fn required_schema(&self) -> Value {
            let mut schema = self.schema.clone();
            let names = self.schema["required"].as_array().expect("required fields");
            for (name, property) in schema["properties"].as_object_mut().expect("properties") {
                if !names.iter().any(|value| value == name) {
                    *property = serde_json::json!({});
                }
            }
            schema
        }
    }

    macro_rules! contracts {
        ($($name:ident => $slug:literal),+ $(,)?) => {
            #[derive(Clone, Copy)]
            pub(crate) enum Contract { $($name),+ }
            impl Contract {
                fn checks(self) -> &'static Checks {
                    match self {
                        $(Self::$name => {
                            static CHECKS: OnceLock<Checks> = OnceLock::new();
                            CHECKS.get_or_init(|| Checks::new(include_str!(concat!(
                                "../../../contracts/generated/dashboard/", $slug, ".schema.v1.json"
                            ))))
                        }),+
                    }
                }
            }
        };
    }
    contracts! {
        ReadRequest => "read-request",
        AdminRequest => "admin-request",
        SystemRequest => "system-request",
        StageId => "stage-id",
        Version => "version",
        RemoteRequest => "remote-request",
        RemoteState => "remote-state",
        Session => "session",
        Response => "response",
        AdminResponse => "admin-response",
        Error => "error",
        WorkerCode => "worker-code",
    }

    impl Contract {
        pub(crate) fn valid(self, value: &Value) -> bool {
            let checks = self.checks();
            checks
                .full
                .get_or_init(|| compile(checks.schema.clone()))
                .is_valid(value)
        }

        pub(crate) fn valid_remote_output(value: &Value) -> bool {
            static OUTPUT: OnceLock<Validator> = OnceLock::new();
            OUTPUT
                .get_or_init(|| {
                    let fields =
                        &Self::RemoteState.checks().schema["properties"]["job"]["properties"];
                    // Only these child fields become part of the public job.
                    compile(serde_json::json!({
                        "type": "object",
                        "properties": {
                            "progress": fields["progress"],
                            "plan": fields["plan"],
                            "rejected": fields["rejected"],
                            "failure": {"anyOf": [fields["failure"], {"const": "CANCELLED"}]}
                        }
                    }))
                })
                .is_valid(value)
        }

        pub(crate) fn valid_worker_reason(value: &Value) -> bool {
            static WORKER_REASON: OnceLock<Validator> = OnceLock::new();
            Self::valid_error_field(&WORKER_REASON, "workerReason", value)
        }

        pub(crate) fn valid_worker_values(value: &Value) -> bool {
            static WORKER_VALUES: OnceLock<Validator> = OnceLock::new();
            Self::valid_error_field(&WORKER_VALUES, "workerValues", value)
        }

        fn valid_error_field(validator: &OnceLock<Validator>, field: &str, value: &Value) -> bool {
            validator
                .get_or_init(|| {
                    let schema = Self::Error
                        .checks()
                        .schema
                        .pointer(&format!("/properties/error/properties/{field}"))
                        .expect("bundled Dashboard Worker error field schema");
                    compile(schema.clone())
                })
                .is_valid(value)
        }

        pub(crate) fn valid_required(self, value: &Value) -> bool {
            let checks = self.checks();
            checks
                .required
                .get_or_init(|| compile(checks.required_schema()))
                .is_valid(value)
        }

        pub(crate) fn valid_operation(self, operation: &str) -> bool {
            let checks = self.checks();
            checks
                .operation
                .get_or_init(|| compile(checks.schema["properties"]["operation"].clone()))
                .is_valid(&Value::from(operation))
        }
    }
    #[cfg(test)]
    mod tests {
        use super::*;
        use serde_json::json;

        #[test]
        fn dashboard_validation_phases_preserve_the_full_request_contract() {
            let contract = Contract::AdminRequest;
            let body = json!({"schemaVersion":1,"operation":"admin.scope.list","input":null});
            assert!(contract.valid_required(&body));
            assert!(contract.valid(&body));
            let mut deferred = body.clone();
            deferred["expectedConfigRevision"] = json!(-1);
            assert!(contract.valid_required(&deferred));
            assert!(!contract.valid(&deferred));
            let mut unknown = body.clone();
            unknown["extra"] = json!(true);
            assert!(!contract.valid_required(&unknown));
            assert!(!contract.valid(&unknown));
            for key in contract.checks().schema["required"].as_array().unwrap() {
                let mut missing = body.clone();
                missing
                    .as_object_mut()
                    .unwrap()
                    .remove(key.as_str().unwrap());
                assert!(!contract.valid_required(&missing), "{missing}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use memnive_core::{LIMIT_RANGE, Stage};
    use memnive_protocol::contract::operation_input;
    use serde_json::json;

    #[test]
    fn worker_contracts_match_core_find_limits_and_work_stages() {
        for limit in 0..=*LIMIT_RANGE.end() + 1 {
            assert_eq!(
                operation_input("memory.find", &json!({"words": "needle", "limit": limit})),
                LIMIT_RANGE.contains(&limit),
                "limit {limit}",
            );
        }
        for stage in Stage::ALL {
            assert!(operation_input(
                "admin.work.retry",
                &json!({
                    "kind": "llm",
                    "scopeId": "01234567-89ab-4def-8abc-0123456789ab",
                    "stage": stage.as_str(),
                }),
            ));
        }
    }
}
