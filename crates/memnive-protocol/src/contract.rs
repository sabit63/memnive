//! Bundled Zod JSON Schemas shared by Worker replay and MCP validation.
use jsonschema::{Keyword, ValidationError, Validator};
use serde_json::Value;
use std::sync::OnceLock;

/// Decode JSON Schema integers, including decimal and exponent notation.
/// Missing object fields indexed through Value and explicit null both mean absent.
pub fn optional_integer<T: TryFrom<i64>>(value: &Value) -> Result<Option<T>, &'static str> {
    if value.is_null() {
        return Ok(None);
    }
    let number = value
        .as_f64()
        .filter(|n| n.fract() == 0.0 && n.abs() <= 9_007_199_254_740_991.0)
        .ok_or("Expected a safe integer")?;
    T::try_from(number as i64)
        .map(Some)
        .map_err(|_| "Integer out of range")
}

struct OperationChecks {
    input: Validator,
    output: Validator,
}

impl OperationChecks {
    fn new(source: &str) -> Self {
        let mut schema: Value = serde_json::from_str(source).expect("bundled Worker contract");
        Self {
            input: compile(schema["inputSchema"].take()),
            output: compile(schema["outputSchema"].take()),
        }
    }
}

pub(crate) const HELLO_CONTRACT: &str =
    include_str!("../../../contracts/generated/ipc/system-hello.contract.v1.json");
pub const TOPIC_REBUILD_CONTRACT: &str =
    include_str!("../../../contracts/generated/topic/rebuild.contract.v1.json");

fn operation_schema(method: &str) -> Option<(&'static str, &'static OnceLock<OperationChecks>)> {
    // Each match arm owns its lazy pair of validators. Only used schemas are compiled.
    macro_rules! checks {
        ($path:literal) => {
            checks!(source include_str!(concat!(
                "../../../contracts/generated/", $path, ".contract.v1.json"
            )))
        };
        (source $source:expr) => {{
            static CHECKS: OnceLock<OperationChecks> = OnceLock::new();
            ($source, &CHECKS)
        }};
    }
    Some(match method {
        "admin.backup.create" => checks!("admin-backup/create"),
        "admin.backup.delete" => checks!("admin-backup/delete"),
        "admin.backup.list" => checks!("admin-backup/list"),
        "admin.backup.restore" => checks!("admin-backup/restore"),
        "admin.backup.show" => checks!("admin-backup/show"),
        "admin.config.get" => checks!("admin-config/get"),
        "admin.config.init" => checks!("admin-config/init"),
        "admin.config.list" => checks!("admin-config/list"),
        "admin.config.reset" => checks!("admin-config/reset"),
        "admin.data.export" => checks!("admin-data/export"),
        "admin.data.import" => checks!("admin-data/import"),
        "admin.data.purge" => checks!("admin-data/purge"),
        "admin.database.status" => checks!("admin-database/status"),
        "admin.history.import" => checks!("admin-history/import"),
        "admin.history.scan" => checks!("admin-history/scan"),
        "admin.integration.add" => checks!("admin-integration/add"),
        "admin.integration.list" => checks!("admin-integration/list"),
        "admin.integration.remove" => checks!("admin-integration/remove"),
        "admin.integration.test" => checks!("admin-integration/test"),
        "admin.integration.update" => checks!("admin-integration/update"),
        "admin.knowledge.delete" => checks!("admin-knowledge/delete"),
        "admin.knowledge.outdated" => checks!("admin-knowledge/outdated"),
        "admin.knowledge.rebuild" => checks!("admin-knowledge/rebuild"),
        "admin.knowledge.rejudge" => checks!("admin-knowledge/rejudge"),
        "admin.knowledge.sessions" => checks!("admin-knowledge/sessions"),
        "admin.persona.belief.delete" => checks!("admin-persona/belief-delete"),
        "admin.persona.conversations" => checks!("admin-persona/conversations"),
        "admin.persona.create" => checks!("admin-persona/create"),
        "admin.persona.delete" => checks!("admin-persona/delete"),
        "admin.persona.direction.show" => checks!("admin-persona/direction-show"),
        "admin.persona.direction.update" => checks!("admin-persona/direction-update"),
        "admin.persona.discard" => checks!("admin-persona/discard"),
        "admin.persona.embedding" => checks!("admin-persona/embedding"),
        "admin.persona.evidence" => checks!("admin-persona/evidence"),
        "admin.persona.export" => checks!("admin-persona/export"),
        "admin.persona.fork" => checks!("admin-persona/fork"),
        "admin.persona.history" => checks!("admin-persona/history"),
        "admin.persona.icon.update" => checks!("admin-persona/icon-update"),
        "admin.persona.inspect" => checks!("admin-persona/inspect"),
        "admin.persona.inventory" => checks!("admin-persona/inventory"),
        "admin.persona.learning" => checks!("admin-persona/learning"),
        "admin.persona.memories" => checks!("admin-persona/memories"),
        "admin.persona.memory" => checks!("admin-persona/memory"),
        "admin.persona.recover" => checks!("admin-persona/recover"),
        "admin.persona.seed" => checks!("admin-persona/seed"),
        "admin.persona.select" => checks!("admin-persona/select"),
        "admin.persona.state" => checks!("admin-persona/state"),
        "admin.persona.usage.intervals" => checks!("admin-persona/usage-intervals"),
        "admin.persona.usage.show" => checks!("admin-persona/usage-show"),
        "admin.persona.work-boundary" => checks!("admin-persona/work-boundary"),
        "admin.provider.add" => checks!("admin-provider/add"),
        "admin.provider.credential.check" => checks!("admin-provider/credential-check"),
        "admin.provider.credentials" => checks!("admin-provider/credentials"),
        "admin.provider.list" => checks!("admin-provider/list"),
        "admin.provider.remove" => checks!("admin-provider/remove"),
        "admin.provider.select" => checks!("admin-provider/select"),
        "admin.provider.test" => checks!("admin-provider/test"),
        "admin.provider.update" => checks!("admin-provider/update"),
        "admin.remote.code" => checks!("admin-remote/code"),
        "admin.remote.devices" => checks!("admin-remote/devices"),
        "admin.remote.revoke" => checks!("admin-remote/revoke"),
        "admin.scope.create" => checks!("admin-scope/create"),
        "admin.scope.delete" => checks!("admin-scope/delete"),
        "admin.scope.delete.preview" => checks!("admin-scope/delete-preview"),
        "admin.scope.list" => checks!("admin-scope/list"),
        "admin.scope.show" => checks!("admin-scope/show"),
        "admin.scope.update" => checks!("admin-scope/update"),
        "admin.search.cache.clear" => checks!("admin-search/cache-clear"),
        "admin.usage.intervals" => checks!("admin-usage/intervals"),
        "admin.usage.show" => checks!("admin-usage/show"),
        "admin.work.retry" => checks!("admin-work/retry"),
        "admin.worker.logs" => checks!("admin-worker/logs"),
        "admin.worker.start" => checks!("admin-worker/start"),
        "admin.worker.status" => checks!("admin-worker/status"),
        "admin.worker.stop" => checks!("admin-worker/stop"),
        "memory.capture" => checks!("memory/capture"),
        "memory.context" => checks!("memory/context"),
        "memory.conversations" => checks!("memory/conversations"),
        "memory.export" => checks!("memory/export"),
        "memory.find" => checks!("memory/find"),
        "memory.forget" => checks!("memory/forget"),
        "memory.get" => checks!("memory/get"),
        "memory.recent" => checks!("memory/recent"),
        "memory.related" => checks!("memory/related"),
        "memory.remember" => checks!("memory/remember"),
        "memory.remembered" => checks!("memory/remembered"),
        "memory.search" => checks!("memory/search"),
        "memory.sources" => checks!("memory/sources"),
        "profile.history" => checks!("profile/history"),
        "profile.list" => checks!("profile/list"),
        "persona.context" => checks!("persona/context"),
        "persona.direction.show" => checks!("persona/direction-show"),
        "persona.direction.update" => checks!("persona/direction-update"),
        "persona.http-context" => checks!("persona/http-context"),
        "persona.http-turn" => checks!("persona/http-turn"),
        "session.get" => checks!("session/get"),
        "system.diagnose" => checks!("system/diagnose"),
        "system.hello" => checks!(source HELLO_CONTRACT),
        "system.status" => checks!("system/status"),
        "system.work" => checks!("system/work"),
        "topic.list" => checks!("topic/list"),
        "topic.rebuild" => checks!(source TOPIC_REBUILD_CONTRACT),
        _ => return None,
    })
}

fn operation_checks(method: &str) -> Option<&'static OperationChecks> {
    let (source, checks) = operation_schema(method)?;
    Some(checks.get_or_init(|| OperationChecks::new(source)))
}

pub(crate) fn wire_schema(method: &str) -> Value {
    let (source, _) = operation_schema(method).expect("registered Worker operation");
    let schema: Value = serde_json::from_str(source).expect("bundled Worker contract");
    serde_json::json!([method, schema["inputSchema"], schema["outputSchema"]])
}

pub fn operation_input(method: &str, value: &Value) -> bool {
    operation_checks(method).is_some_and(|checks| checks.input.is_valid(value))
}

pub fn operation_output(method: &str, value: &Value) -> bool {
    operation_checks(method).is_some_and(|checks| checks.output.is_valid(value))
}

pub(crate) const CORE_RESULT: &str =
    include_str!("../../../contracts/generated/common/core-result.schema.v1.json");
pub(crate) const ERROR_RESPONSE: &str =
    include_str!("../../../contracts/generated/ipc/error-response.schema.v1.json");

/// Worker result envelope shared by the CLI and MCP adapters.
pub fn core_result() -> &'static Validator {
    static RESULT: OnceLock<Validator> = OnceLock::new();
    RESULT.get_or_init(|| bundled_schema(CORE_RESULT))
}

/// Error carried by a failed Worker result.
pub fn core_error() -> &'static Validator {
    static ERROR: OnceLock<Validator> = OnceLock::new();
    ERROR.get_or_init(|| {
        bundled_schema(include_str!(
            "../../../contracts/generated/common/core-error.schema.v1.json"
        ))
    })
}

/// JSON-RPC errors are separate from errors inside a Worker result.
pub fn error_response() -> &'static Validator {
    static ERROR: OnceLock<Validator> = OnceLock::new();
    ERROR.get_or_init(|| bundled_schema(ERROR_RESPONSE))
}

pub fn cui_tools_list() -> &'static Validator {
    static LIST: OnceLock<Validator> = OnceLock::new();
    LIST.get_or_init(|| {
        bundled_schema(include_str!(
            "../../../contracts/generated/cui/tools-list.schema.v1.json"
        ))
    })
}

pub fn cui_tool_call() -> &'static Validator {
    static CALL: OnceLock<Validator> = OnceLock::new();
    CALL.get_or_init(|| {
        bundled_schema(include_str!(
            "../../../contracts/generated/cui/tool-call.schema.v1.json"
        ))
    })
}

fn bundled_schema(source: &str) -> Validator {
    compile(serde_json::from_str(source).expect("bundled response schema"))
}

pub fn compile(schema: Value) -> Validator {
    try_compile(schema).expect("bundled contract must compile")
}

fn try_compile(mut schema: Value) -> Result<Validator, &'static str> {
    normalize(&mut schema);
    jsonschema::options()
        // Match Zod string.length; JSON Schema normally counts Unicode scalars.
        .with_keyword("minLength", |_, value, _| {
            Ok(Box::new(Utf16Length {
                bound: value.as_u64().expect("minimum") as usize,
                minimum: true,
            }))
        })
        .with_keyword("maxLength", |_, value, _| {
            Ok(Box::new(Utf16Length {
                bound: value.as_u64().expect("maximum") as usize,
                minimum: false,
            }))
        })
        // The exported Zod pattern is the authority for accepted date spelling.
        .should_validate_formats(false)
        .build(&schema)
        .map_err(|_| "Invalid response schema")
}
pub fn normalize(schema: &mut Value) {
    match schema {
        Value::Object(object) => {
            // serde_json already rejects lone surrogates. Rust regex cannot
            // compile this JS surrogate range; valid scalar strings all pass it.
            if object.get("pattern").and_then(Value::as_str) == Some(r"^[^\uD800-\uDFFF]*$") {
                object.remove("pattern");
            }
            for child in object.values_mut() {
                normalize(child);
            }
        }
        Value::Array(children) => {
            for child in children {
                normalize(child);
            }
        }
        _ => {}
    }
}
struct Utf16Length {
    bound: usize,
    minimum: bool,
}
impl<'i> Keyword<'i> for Utf16Length {
    fn is_valid(&self, instance: &'i Value) -> bool {
        instance.as_str().is_none_or(|s| {
            let length = s.encode_utf16().count();
            if self.minimum {
                length >= self.bound
            } else {
                length <= self.bound
            }
        })
    }
    fn validate(&self, instance: &'i Value) -> Result<(), ValidationError<'i>> {
        if self.is_valid(instance) {
            Ok(())
        } else {
            Err(ValidationError::custom("Invalid UTF-16 string length"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::operation_checks;
    use crate::methods::PERMISSIONS;

    #[test]
    fn schema_integer_notation_and_limits() {
        use super::optional_integer;
        use serde_json::{Value, json};
        for text in ["1", "1.0", "1e0", "10e-1"] {
            let v: Value = serde_json::from_str(text).unwrap();
            assert_eq!(optional_integer::<u64>(&v), Ok(Some(1)));
        }
        assert_eq!(optional_integer::<usize>(&json!({})["limit"]), Ok(None));
        assert_eq!(optional_integer::<u64>(&Value::Null), Ok(None));
        for n in [-9_007_199_254_740_991_i64, 9_007_199_254_740_991] {
            assert_eq!(optional_integer::<i64>(&json!(n as f64)), Ok(Some(n)));
        }
        for v in [
            json!(1.2),
            json!("1"),
            json!(9_007_199_254_740_992_i64),
            json!(-9_007_199_254_740_992_i64),
        ] {
            assert!(optional_integer::<i64>(&v).is_err());
        }
        assert!(optional_integer::<u64>(&json!(-1)).is_err());
        assert!(optional_integer::<u32>(&json!(4_294_967_296_u64)).is_err());
    }

    #[test]
    fn backup_formats_and_restore_cleanup_notices() {
        use serde_json::json;
        let create = "admin.backup.create";
        assert!(super::operation_input(create, &json!({"kind":"manual"})));
        assert!(super::operation_input(
            create,
            &json!({"kind":"manual","format":"local-bundle"})
        ));
        assert!(!super::operation_input(
            create,
            &json!({"kind":"pre-restore","format":"local-bundle"})
        ));
        let id = "01900000-0000-7000-8000-000000000002";
        let mut input = json!({"backupId":id,"confirmedBackupId":id,"expectedConfigRevision":0});
        assert!(!super::operation_input("admin.backup.restore", &input));
        input["confirmedManifestDigest"] = json!("f".repeat(64));
        assert!(super::operation_input("admin.backup.restore", &input));
        assert!(!super::operation_input("admin.persona.discard", &input));
        let select = "admin.persona.select";
        for (valid, input) in [
            (true, json!({"personaId":null,"dryRun":true})),
            (true, json!({"directory":"/work","dryRun":true})),
            (
                true,
                json!({"personaId":null,"directory":"/work","dryRun":true}),
            ),
            (false, json!({"dryRun":true})),
            (false, json!({"directory":"","dryRun":true})),
        ] {
            assert_eq!(super::operation_input(select, &input), valid, "{input}");
        }
        let mut restored = json!({
            "status":"restored", "preRestoreBackupId":id,
            "backup":{"backupId":id,"applicationVersion":"1","kind":"manual","bytes":42,
                "createdAt":"2026-01-01T00:00:00Z","format":"database",
                "mayContainOriginals":true,"personaCount":0,"includesScopePermissions":false},
            "notices":[{"code":"PERSONA_SCOPE_CLEANUP_FAILED","values":{}}]
        });
        assert!(super::operation_output("admin.backup.restore", &restored));
        restored["archivePath"] = json!("/archive");
        assert!(super::operation_output("admin.persona.discard", &restored));
    }

    #[test]
    fn generated_worker_contracts_match_registered_operations_in_both_directions() {
        use crate::methods::{Route, route};
        use std::{collections::BTreeSet, fs, path::Path};

        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../contracts/generated");
        let mut registered: BTreeSet<_> = PERMISSIONS
            .iter()
            .map(|&(method, ..)| method)
            .filter(|method| route(method) != Some(Route::Envelope))
            .collect();
        registered.insert("system.hello");
        for directory in fs::read_dir(root).unwrap() {
            let directory = directory.unwrap().path();
            if !directory.is_dir() || directory.ends_with("mcp") {
                continue;
            }
            for file in fs::read_dir(&directory).unwrap() {
                let path = file.unwrap().path();
                let name = path.file_name().unwrap().to_str().unwrap();
                if !name.ends_with(".contract.v1.json") {
                    continue;
                }
                // Slugs use hyphens both literally (work-boundary) and for dots (usage.show).
                let contents = fs::read_to_string(path).unwrap();
                let schema: serde_json::Value = serde_json::from_str(&contents).unwrap();
                let method = schema["operationId"].as_str().unwrap();
                assert!(registered.remove(method), "unexpected contract {method}");
                let (source, _) = super::operation_schema(method).unwrap();
                assert!(source == contents, "wrong schema for {method}");
            }
        }
        assert!(registered.is_empty(), "missing contracts {registered:?}");
    }

    #[test]
    fn each_granted_operation_has_a_contract_except_the_dashboard_envelope() {
        for &(method, ..) in PERMISSIONS {
            assert_eq!(
                operation_checks(method).is_some(),
                method != "dashboard.admin.execute.v1",
                "{method}"
            );
        }
        assert!(operation_checks("system.hello").is_some());
        assert!(operation_checks("unknown").is_none());
    }
}
