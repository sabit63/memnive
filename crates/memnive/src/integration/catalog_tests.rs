use super::*;
use base64::Engine;
use serde_json::json;
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

#[test]
fn missing_inventory_is_empty_without_creating_files() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("missing/integrations.v1.json");
    assert!(read(&path).unwrap().is_empty());
    assert!(!path.exists());
}

#[test]
fn inventory_validation_and_read_only_files() {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../../test/fixtures/rust-migration/integration-catalog.json"
    ))
    .unwrap();
    for case in fixture["cases"].as_array().unwrap() {
        let temporary = tempfile::tempdir().unwrap();
        let directory = temporary.path().join("private");
        let kind = case["kind"].as_str().unwrap_or("file");
        if kind != "missing-parent" {
            fs::create_dir(&directory).unwrap();
            #[cfg(windows)]
            crate::test_private::protect(&directory);
            #[cfg(unix)]
            fs::set_permissions(
                &directory,
                fs::Permissions::from_mode(case["parentMode"].as_u64().unwrap_or(0o700) as u32),
            )
            .unwrap();
        }
        let real_path = directory.join("integrations.v1.json");
        let bytes = if let Some(text) = case["bytesBase64"].as_str() {
            base64::engine::general_purpose::STANDARD
                .decode(text)
                .unwrap()
        } else {
            case["text"].as_str().unwrap().as_bytes().to_vec()
        };
        #[cfg(unix)]
        let mut path = real_path.clone();
        #[cfg(not(unix))]
        let path = real_path.clone();
        if !["missing", "missing-parent"].contains(&kind) {
            if kind == "directory" {
                fs::create_dir(&path).unwrap();
            } else {
                fs::write(&path, &bytes).unwrap();
                #[cfg(windows)]
                crate::test_private::protect(&path);
                #[cfg(unix)]
                fs::set_permissions(
                    &path,
                    fs::Permissions::from_mode(case["fileMode"].as_u64().unwrap_or(0o600) as u32),
                )
                .unwrap();
                #[cfg(unix)]
                if kind == "symlink-file" {
                    path = directory.join("alias.json");
                    std::os::unix::fs::symlink(&real_path, &path).unwrap();
                }
                #[cfg(unix)]
                if kind == "symlink-parent" {
                    let link = temporary.path().join("alias");
                    std::os::unix::fs::symlink(&directory, &link).unwrap();
                    path = link.join("integrations.v1.json");
                }
            }
        }
        // Windows ACLs are exercised by platform tests. These cases use Unix
        // file modes and symlinks.
        #[cfg(not(unix))]
        if matches!(kind, "symlink-file" | "symlink-parent")
            || case.get("fileMode").is_some()
            || case.get("parentMode").is_some() && kind != "missing"
        {
            continue;
        }
        let before = fs::read_dir(temporary.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect::<BTreeSet<_>>();
        let outcome = match read(&path) {
            Ok(records) => {
                let mut ids = records
                    .iter()
                    .map(|r| r["integrationId"].as_str().unwrap())
                    .collect::<Vec<_>>();
                ids.sort_unstable();
                json!({"ok":true,"ids":ids})
            }
            Err(error) => {
                assert!(
                    error.message.contains(&*path.to_string_lossy()),
                    "{error:?}"
                );
                assert_eq!(error.rpc_code, -32603);
                let cause = match case["name"].as_str().unwrap() {
                    "Wrong file mode" | "Wrong parent mode" => "permission denied",
                    "Invalid JSON" => "invalid JSON at line",
                    "Malformed UTF-8 in metadata rejected" => "UTF-8",
                    "Invalid document {}" | "Duplicate identity rejected" => "schema validation",
                    _ => "",
                };
                assert!(error.message.contains(cause), "{error:?}");
                json!({"ok":false,"code":error.code})
            }
        };
        assert_eq!(outcome, case["outcome"], "{}", case["name"]);
        assert_eq!(
            fs::read_dir(temporary.path())
                .unwrap()
                .map(|e| e.unwrap().file_name())
                .collect::<BTreeSet<_>>(),
            before,
            "no publication: {}",
            case["name"]
        );
        if !["missing", "missing-parent", "directory"].contains(&kind) {
            assert_eq!(
                fs::read(&real_path).unwrap(),
                bytes,
                "no mutation: {}",
                case["name"]
            );
            #[cfg(unix)]
            assert_eq!(
                fs::metadata(&real_path).unwrap().permissions().mode() & 0o777,
                case["fileMode"].as_u64().unwrap_or(0o600) as u32
            );
        }
        if kind != "missing-parent" {
            #[cfg(unix)]
            assert_eq!(
                fs::symlink_metadata(&directory)
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                case["parentMode"].as_u64().unwrap_or(0o700) as u32
            );
        }
    }
}

fn user_record() -> Value {
    let config = std::env::temp_dir().join("config.toml");
    let ownership = |digest: &str| {
        json!({
            "locator": "user:.codex/config.toml",
            "path": config,
            "fileExisted": false,
            "managedContentSha256": digest.repeat(64)
        })
    };
    json!({
        "integrationId": "01900000-0000-7000-8000-000000000001",
        "adapterId": "codex", "adapterVersion": "1.3.0", "adapterApiVersion": 1,
        "host": "codex", "hostVersion": "0.154.0", "target": "user",
        "createdAt": "2026-11-13T00:00:00Z", "components": ["mcp", "hook"],
        "managed": {"mcp": ownership("a"), "hook": ownership("b")}
    })
}

#[test]
fn skills_inventory_constrains_paths_and_hashes() {
    let agent = Agent::ClaudeCode;
    let mut record = user_record();
    record["adapterId"] = json!(agent.name());
    record["host"] = json!(agent.host());
    record["components"] = json!(["mcp", "skills"]);
    record["managed"] = json!({
        "mcp": {"locator":agent.locator("mcp"),"path":std::env::temp_dir().join("config.json"),"managedContentSha256":"a".repeat(64)},
        "skills":{"locator":agent.locator("skills"),"path":std::env::temp_dir().join("skills"),"files":{
            "memnive-example-skill/SKILL.md":"a".repeat(64),
            "memnive-example-skill/agents/openai.yaml":"b".repeat(64)
        }},
    });
    assert!(valid_record(&record));
    for path in [
        "../x/SKILL.md",
        "other/SKILL.md",
        "memnive-x/../SKILL.md",
        "memnive-X/SKILL.md",
        "memnive-x-/SKILL.md",
        "memnive-foo/file.txt",
        "memnive-x/agents/other.yaml",
        "memnive-x/SKILL.md\n",
    ] {
        let mut invalid = record.clone();
        invalid["managed"]["skills"]["files"][path] = json!("c".repeat(64));
        assert!(!valid_record(&invalid), "{path:?}");
    }
    for files in [json!({}), json!({"memnive-x/SKILL.md":"a"}), json!([])] {
        let mut invalid = record.clone();
        invalid["managed"]["skills"]["files"] = files;
        assert!(!valid_record(&invalid));
    }
    let mut invalid = record.clone();
    invalid["managed"]["skills"]["locator"] = json!("user:.claude");
    assert!(!valid_record(&invalid));
    for agent in [Agent::ClaudeCode, Agent::Codex, Agent::Agy] {
        let mut record = record.clone();
        record["adapterId"] = json!(agent.name());
        record["host"] = json!(agent.host());
        record["managed"]["mcp"]["locator"] = json!(agent.locator("mcp"));
        if agent != Agent::ClaudeCode {
            record["managed"]["mcp"]["fileExisted"] = json!(false);
        }
        record["managed"]["skills"]["locator"] = json!(agent.locator("skills"));
        assert!(valid_record(&record), "{agent:?}");
        record["managed"]["skills"]["path"] = json!("relative");
        assert!(!valid_record(&record), "{agent:?}");
        record["managed"]["skills"]
            .as_object_mut()
            .unwrap()
            .remove("path");
        assert!(!valid_record(&record), "{agent:?}");
    }
}

#[test]
fn only_codex_hooks_accept_trusted_hashes() {
    for agent in Agent::ALL {
        let mut record = user_record();
        record["adapterId"] = json!(agent.name());
        record["host"] = json!(agent.host());
        for component in ["mcp", "hook"] {
            record["managed"][component]["locator"] = json!(agent.locator(component));
        }
        if agent == Agent::ClaudeCode {
            record["managed"]["mcp"]
                .as_object_mut()
                .unwrap()
                .remove("fileExisted");
        }
        assert!(valid_record(&record), "{agent:?}");
        record["managed"]["hook"]["trustedHashes"] = json!([format!("sha256:{}", "a".repeat(64))]);
        assert_eq!(valid_record(&record), agent == Agent::Codex, "{agent:?}");
    }
}

#[test]
fn trusted_hashes_are_optional_unique_lowercase_sha256_values_only_on_hook() {
    let mut record = user_record();
    assert!(valid_record(&record));
    let hash = format!("sha256:{}", "a".repeat(64));
    for hashes in [
        json!([]),
        json!([hash, hash]),
        json!(["sha256:abc"]),
        json!([format!("sha256:{}", "A".repeat(64))]),
        json!(["a".repeat(64)]),
        json!([1]),
        Value::Null,
    ] {
        record["managed"]["hook"]["trustedHashes"] = hashes.clone();
        assert!(!valid_record(&record), "{hashes}");
    }
    record["managed"]["hook"]["trustedHashes"] =
        json!([hash, format!("sha256:{}", "b".repeat(64))]);
    assert!(valid_record(&record));
    record["managed"]["mcp"]["trustedHashes"] = json!([hash]);
    assert!(!valid_record(&record));
}
