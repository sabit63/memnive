use hmac::{Hmac, KeyInit, Mac};
use memnive::redaction::redact_text;
use memnive_protocol::access::MemoryAccess;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fmt::Write;

#[test]
fn canonical_payloads_match_typescript() {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../test/fixtures/rust-migration/canonical.json"
    ))
    .unwrap();
    for case in fixture["cases"].as_array().unwrap() {
        let input: Value = serde_json::from_str(case["input"].as_str().unwrap()).unwrap();
        let bytes = memnive::canonical::canonical_bytes(&input);
        assert_eq!(
            String::from_utf8(bytes.clone()).unwrap(),
            case["canonical"].as_str().unwrap(),
            "{}",
            case["input"]
        );
        let mut hash = String::new();
        for byte in Sha256::digest(bytes) {
            write!(hash, "{byte:02x}").expect("writing into a String cannot fail");
        }
        assert_eq!(hash, case["sha256"].as_str().unwrap());
    }
}

#[test]
fn matches_typescript_access_and_redaction_fixtures() {
    let fixtures: Value = serde_json::from_str(include_str!(
        "../../../test/fixtures/rust-migration/core.json"
    ))
    .unwrap();
    for case in fixtures["access"].as_array().unwrap() {
        let parsed = MemoryAccess::parse(case["input"].clone());
        let valid = parsed
            .as_ref()
            .is_ok_and(|access| access.validate().is_ok());
        assert_eq!(
            valid,
            case["invalid"] != true,
            "access input: {}",
            case["input"]
        );
        if valid {
            assert_eq!(
                serde_json::to_value(parsed.unwrap()).unwrap(),
                case["output"]
            );
        }
    }
    for case in fixtures["redaction"].as_array().unwrap() {
        let hmac = |bytes: &[u8]| {
            let mut mac = Hmac::<Sha256>::new_from_slice(b"rust-migration-fixture-only").unwrap();
            mac.update(bytes);
            let mut digest: [u8; 32] = mac.finalize().into_bytes().into();
            if case["collision"] == true {
                digest[..16].fill(0);
            }
            digest
        };
        let value = case["value"].as_str().unwrap();
        assert_eq!(
            serde_json::to_value(redact_text(value, hmac)).unwrap(),
            case["output"],
            "redaction input: {value}"
        );
    }
}
