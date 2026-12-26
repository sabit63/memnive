use super::{RedactionRange, redact_text};
use std::path::Path;

const HIGH_ENTROPY: &str = "high_entropy";
const HEX: &[u8] = b"0123456789abcdef";

fn assert_preserved(value: &str) {
    let result = redact_text(value, |_| [0; 32]);
    assert_eq!(result.value, value, "unexpected redaction in {value:?}");
    assert!(result.ranges.is_empty(), "{value:?}");
    assert!(result.counts.is_empty(), "{value:?}");
}

#[test]
fn redaction_preserves_source_paths() {
    fn check_paths(directory: &Path, crate_root: &Path) -> usize {
        let mut files = 0;
        for entry in directory.read_dir().expect("read the source directory") {
            let entry = entry.expect("read a source directory entry");
            let path = entry.path();
            if entry
                .file_type()
                .expect("read the source entry type")
                .is_dir()
            {
                files += check_paths(&path, crate_root);
            } else {
                let relative = path
                    .strip_prefix(crate_root)
                    .expect("path below crate root");
                assert_preserved(path.to_str().expect("UTF-8 source path"));
                let relative = relative.to_str().expect("UTF-8 relative source path");
                assert_preserved(relative);
                assert_preserved(&format!("crates/memnive/{relative}"));
                files += 1;
            }
        }
        files
    }

    let crate_root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let files = check_paths(&crate_root.join("src"), crate_root);
    assert!(files > 0, "the source path test must check files");
    println!("Preserved {} source paths across {files} files", files * 3);
}

#[test]
fn redaction_preserves_paths_and_identifiers_in_text() {
    let examples = [
        "edit /Users/dev/git/memnive/crates/memnive/src/worker/dispatcher/capture_queue.rs now",
        "see test/fixtures/rust-migration/personal-hook-inputs.json",
        "fn capture_drains_without_waiting_and_checks_for_stop_between_deliveries",
        "test platform::unix::a_live_owner_recorded_in_the_inherited_environment_keeps_its_lock ... ok",
        "DashboardTransferResultWithRevisionV1",
        "https://docs.rs/tokio/latest/tokio/runtime/struct.Builder.html#method.new_current_thread",
        "https://example.com/api/v1/organizations/acme-corp/projects/website-redesign/issues",
        "capture_queue_recovers_after_cancelled_delivery",
        "parse_stored_history_with_original_source_metadata",
        "match_sorted_candidates_within_requested_scope",
        "format_utf16_offsets_after_unicode_prefix",
        "validate-stored-history-with-source-metadata",
        "repair-interrupted-directory-settings-update",
        "export-query-results-for-revision-review",
        "DirectorySettingsUpdateWithRevision",
        "parseJSONLRecordsWithSourceMetadata",
        "resolveOffsetsAcrossUnicodeBoundaries",
        "MemorySearchCursorForRequestedScope",
        "CalculateHMACFingerprintForStoredMemory",
    ];
    for text in examples {
        assert_preserved(text);
    }
    println!("Preserved {} fixed examples", examples.len());
}

#[test]
fn redaction_preserves_memnive_references_and_uuids() {
    let examples = [
        "m_01900000000040008000000000000001",
        "c_abcdef012345432189abcdef01234567_1234",
        "t_abcdef012345432189abcdef01234567",
        "e_abcdef012345432189abcdef01234567_1234",
        "directory-0123456789abcdef0123456789abcdef01234567",
        "01900000-0000-7000-8000-000000000001",
        "/directory-0123456789abcdef0123456789abcdef01234567",
        "directory-0123456789abcdef0123456789abcdef01234567/",
        "ref=m_01900000000040008000000000000001",
        "/01900000-0000-7000-8000-000000000001",
    ];
    for text in examples {
        assert_preserved(text);
    }
    let mut random = TestRandom(0x1c7b_88ef_392d_45a9);
    for _ in 0..200 {
        let uuid = format!(
            "{}-{}-4{}-{}{}-{}",
            random.sample(HEX, 8),
            random.sample(HEX, 4),
            random.sample(HEX, 3),
            random.sample(b"89ab", 1),
            random.sample(HEX, 3),
            random.sample(HEX, 12),
        );
        assert_preserved(&uuid);
    }
    println!(
        "Preserved {} fixed identifiers and 200 UUIDv4s",
        examples.len()
    );
}

#[test]
fn redaction_requires_directory_identifier_boundaries() {
    let name = "directory-0123456789abcdef0123456789abcdef01234567";
    for (prefix, suffix) in [
        ("x", ""),
        ("_", ""),
        ("-", ""),
        ("", "9"),
        ("", "_"),
        ("", "-"),
    ] {
        let text = format!("{prefix}{name}{suffix}");
        assert_masked(&text, "", &text, "", HIGH_ENTROPY);
    }
}

#[test]
fn redaction_masks_only_secret_path_components() {
    let mut random = TestRandom(0x603a_c739_2b37_ed2f);
    let secret = random.sample(
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_",
        43,
    );
    let hash = "025d360cc51634cd4d67cc2ca1ed3bedac4f6af9";
    for (prefix, secret) in [
        ("/api/keys/", secret.as_str()),
        ("https://example.com/commit/", hash),
        ("https://github.com/sabit63/memnive-core/commit/", hash),
        ("/home/dev/builds/1234567/", hash),
    ] {
        let text = format!("{prefix}{secret}");
        assert_masked(&text, prefix, secret, "", HIGH_ENTROPY);
    }
}

#[test]
fn redaction_preserves_paths_with_long_numeric_components() {
    for path in [
        "/home/dev/builds/123456/project/crates/memnive/src/keys.rs",
        "/home/dev/builds/1234567/project/crates/memnive/src/keys.rs",
        "/home/dev/backups/2026-12-12/project/notes/meeting.md",
        "/home/dev/backups/20261212/project/notes/meeting.md",
        "https://github.com/example/project/actions/runs/12345678901/job/23456789012",
    ] {
        assert_preserved(path);
    }
}

#[test]
fn redaction_preserves_numeric_path_components_up_to_twenty_digits() {
    assert_preserved("/home/dev/builds/98237498234982734982/project/notes");
    let longer = "/home/dev/builds/982374982349827349823/project/notes";
    assert_masked(
        longer,
        "/home/dev/builds/",
        "982374982349827349823",
        "/project/notes",
        HIGH_ENTROPY,
    );
}

#[test]
fn redaction_masks_long_numbers_joined_to_words() {
    let text = "session-key-for-project-98237498234982734982";
    assert_masked(text, "", text, "", HIGH_ENTROPY);
}

#[test]
fn redaction_masks_paths_with_a_short_secret_after_a_numeric_id() {
    let mut random = TestRandom(0x8c71_22ab_92ed_4b63);
    for id in ["1234567", "1234567890", "1234567890123456789"] {
        let secret = random.sample(
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789",
            24,
        );
        let path = format!("/api/webhooks/{id}/{secret}");
        assert_masked(
            &path,
            &format!("/api/webhooks/{id}/"),
            &secret,
            "",
            HIGH_ENTROPY,
        );
    }
}

#[test]
fn redaction_preserves_paths_with_package_names_migrations_and_dates() {
    for path in [
        "/Users/dev/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/fancy-regex-0.19.2/src/lib.rs",
        "git/hindsight/hindsight_api/alembic/versions/2071c7518f88_add_memory_links_bank_id_index.py",
        "db/migrate/20261212153000_create_users_table.rb",
        "/home/dev/backups/backup20261212/project/notes/meeting.md",
        "https://developer.apple.com/documentation/uikit/uifontdescriptortraitkey",
    ] {
        assert_preserved(path);
    }
}

#[test]
fn redaction_masks_only_the_short_key_between_an_id_and_a_dotted_method() {
    let key = "kmdjpyuz7bxrahne";
    let suffix = "/crm.deal.add";
    for id in ["1", "1234", "1234567"] {
        let prefix = format!("https://example.bitrix24.com/rest/{id}/");
        let text = format!("{prefix}{key}{suffix}");
        assert_masked(&text, &prefix, key, suffix, HIGH_ENTROPY);
    }
}

#[test]
fn redaction_masks_only_the_random_value_of_a_named_setting() {
    let mut random = TestRandom(0x3b92_113c_7fae_319b);
    let value = random.sample(
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789",
        20,
    );
    assert_masked(
        &format!("MY_SETTING={value}"),
        "MY_SETTING=",
        &value,
        "",
        HIGH_ENTROPY,
    );
}

#[test]
fn redaction_keeps_padding_with_the_secret_before_a_period() {
    let secret = "kmdjpyuz7bxrahne==";
    let text = format!("MY_SETTING={secret}.");
    assert_masked(&text, "MY_SETTING=", secret, ".", HIGH_ENTROPY);
}

#[test]
fn redaction_counts_nonword_segments_together_in_named_values() {
    let prefix = "CONFIG=public.";
    let secret = "kmdj7yuz-name-7bxrahne";
    let text = format!("{prefix}{secret}.txt");
    assert_masked(&text, prefix, secret, ".txt", HIGH_ENTROPY);
}

#[test]
fn redaction_masks_a_long_named_value_whose_parts_look_like_words() {
    let value = "Q7m2Zj9pXa-VaeKfnuqwy_ZROvqnitmx";
    assert_masked(&format!("sid={value}"), "sid=", value, "", HIGH_ENTROPY);
}

#[test]
fn redaction_masks_a_base64_key_whose_slashes_resemble_a_path() {
    let key = "Q7m2Zj9pXa/VaeKfnuqwy/ZROvqnitmx";
    assert_masked(key, "", key, "", HIGH_ENTROPY);
    assert_masked(&format!("sid={key}"), "sid=", key, "", HIGH_ENTROPY);
}

#[test]
fn redaction_masks_prefixed_hex_keys() {
    for prefix in ["SK", "shpat_", "key-"] {
        for hex in [
            "0123456789abcdef0123456789abcdef",
            "AB12AB12AB12AB12AB12AB12AB12AB12",
            "ab12AB12ab12AB12ab12AB12ab12AB12",
        ] {
            let key = format!("{prefix}{hex}");
            assert_masked(&key, "", &key, "", HIGH_ENTROPY);
        }
    }
}

#[test]
fn redaction_masks_only_the_card_number_in_text_and_fields() {
    for (prefix, card, suffix) in [
        ("Pay with ", "4111111111111111", " today."),
        ("credit_card_number=", "378282246310005", ""),
        (r#"{"credit_card_number":""#, "5555555555554444", r#""}"#),
        (
            "/finance/Customers/Payments/9823746501/credit_card_number=",
            "4111111111111111",
            "",
        ),
    ] {
        let text = format!("{prefix}{card}{suffix}");
        assert_masked(&text, prefix, card, suffix, "card_number");
    }
}

#[test]
fn redaction_includes_card_group_separators_in_the_mask() {
    for card in [
        "4111 1111 1111 1111",
        "5555-5555-5555-4444",
        "3782 822463 10005",
        "3782-822463-10005",
    ] {
        assert_masked(card, "", card, "", "card_number");
    }
}

#[test]
fn redaction_masks_only_the_card_number_next_to_other_numbers() {
    for (prefix, card, suffix) in [
        ("2026-12-12 ", "4111111111111111", ""),
        ("2026 ", "4111 1111 1111 1111", " 12/30"),
        ("", "378282246310005", " 123"),
        ("", "4111-1111-1111-1111", " 123"),
    ] {
        let text = format!("{prefix}{card}{suffix}");
        assert_masked(&text, prefix, card, suffix, "card_number");
    }
}

#[test]
fn redaction_preserves_numbers_that_fail_card_validation() {
    for text in [
        "4111111111111112",
        "1765500000000000",
        "4111111111111111000",
        "x4111111111111111",
        "4111111111111111a",
        "0.4111111111111111",
        "41111111-11111111",
        "1234567890123452",
    ] {
        assert_preserved(text);
    }
}

#[test]
fn redaction_exempts_a_single_64_bit_hash_only_in_paths() {
    let hash = "1949cf8c6b5b557f";
    assert_preserved(&format!("/cargo/registry/io-{hash}/src"));
    assert_masked(
        &format!("MY_SETTING={hash}"),
        "MY_SETTING=",
        hash,
        "",
        HIGH_ENTROPY,
    );
}

#[test]
fn redaction_masks_gitlab_personal_access_tokens() {
    let token = "glpat-abcdefghijklmnopqrst";
    assert_masked(token, "", token, "", "api_token");
}

#[test]
fn redaction_preserves_a_generated_card_marker() {
    let first = redact_text("credit_card_number=4111111111111111", |_| [0x42; 32]);
    assert_eq!(first.counts["card_number"], 1);
    assert_preserved(&first.value);
}

#[test]
fn redaction_masks_entire_token_with_a_short_secret_component() {
    let token = "k3J9xQ7vLmP2wR8tY4uI6oA1sD5fG0hJ/Abc/Kzq/n8Bv2Cx4Zq7Wm1Lp3R";
    assert_masked(token, "", token, "", HIGH_ENTROPY);
}

#[test]
fn redaction_masks_entire_long_base64_token_with_slashes() {
    let mut random = TestRandom(197);
    let token = random.sample(
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/",
        400,
    );
    assert!(token.matches('/').count() >= 3);
    assert_masked(&token, "", &token, "", HIGH_ENTROPY);
}

#[test]
fn redaction_masks_a_path_secret_across_a_chunk_boundary() {
    let prefix = format!("{}/", "/api/keys".repeat(453));
    let secret = "025d360cc51634cd4d67cc2ca1ed3bedac4f6af9";
    let suffix = "/worker/dispatcher";
    let text = format!("{prefix}{secret}{suffix}");
    assert_masked(&text, &prefix, secret, suffix, HIGH_ENTROPY);
}

#[test]
fn redaction_masks_only_the_value_in_escaped_json_fields() {
    for (prefix, value, suffix) in [
        (r#"curl -d "{\"password\": \""#, "hunter2", r#"\"}""#),
        (r#"{\"token\":\""#, "abc123def456", r#"\"}"#),
        (
            r#"{\"token\":\""#,
            "ghp_abcdefghijklmnop",
            r#"\",\"public\":1}"#,
        ),
        (r#"{\"secret\":\""#, r#"before\\\"after\\\\"#, r#"\"}"#),
    ] {
        let input = format!("{prefix}{value}{suffix}");
        assert_masked(&input, prefix, value, suffix, "structured");
    }
}

#[test]
fn redaction_masks_only_the_captured_bearer_token() {
    let prefix = "Authorization: Bearer ";
    for token in ["a", "Auth"] {
        let text = format!("{prefix}{token}");
        assert_masked(&text, prefix, token, "", "bearer_token");
    }
}

#[test]
fn entropy_after_an_explicit_aws_match_is_still_redacted() {
    for separator in ["/", "+", "-"] {
        let suffix = format!("{separator}wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY");
        let text = format!("AKIAABCDEFGHIJKLMNOP{suffix}");
        let result = redact_text(&text, |_| [0x42; 32]);
        assert!(!result.value.contains("wJalrXUtnFEMI"), "{text}");
        assert_eq!(
            result
                .ranges
                .iter()
                .map(|range| range.kind)
                .collect::<Vec<_>>(),
            ["aws_access_key", HIGH_ENTROPY],
            "{text}"
        );
    }
}

#[test]
fn entropy_after_a_pem_block_is_redacted() {
    let entropy = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMN";
    assert_eq!(entropy.len(), 40);
    let pem = "-----BEGIN PRIVATE KEY-----\nline one\n-----END PRIVATE KEY-----";
    let text = format!("{pem}{entropy}");
    let result = redact_text(&text, |_| [0x42; 32]);
    assert!(!result.value.contains(entropy));
    assert_eq!(
        result
            .ranges
            .iter()
            .map(|range| range.kind)
            .collect::<Vec<_>>(),
        ["pem_private_key", HIGH_ENTROPY]
    );
}

fn assert_masked(text: &str, prefix: &str, secret: &str, suffix: &str, kind: &'static str) {
    let result = redact_text(text, |_| [0x42; 32]);
    let marker = format!("[REDACTED:{kind}:{}]", "42".repeat(16));
    assert_eq!(
        result.value,
        format!("{prefix}{marker}{suffix}"),
        "{text:?}"
    );
    let start = prefix.encode_utf16().count();
    assert_eq!(
        result.ranges,
        [RedactionRange {
            start,
            end: start + secret.encode_utf16().count(),
            kind
        }],
        "{text:?}"
    );
    assert_eq!(result.counts.len(), 1, "{text:?}");
    assert_eq!(result.counts[kind], 1, "{text:?}");
}

struct TestRandom(u64);

impl TestRandom {
    fn sample(&mut self, alphabet: &[u8], length: usize) -> String {
        (0..length)
            .map(|_| {
                self.0 ^= self.0 << 13;
                self.0 ^= self.0 >> 7;
                self.0 ^= self.0 << 17;
                char::from(alphabet[(self.0 % alphabet.len() as u64) as usize])
            })
            .collect()
    }
}

#[test]
fn redaction_detects_random_secrets() {
    const SAMPLES: usize = 2_000;
    const BASE64: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    const BASE64URL: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let cases = [
        ("Base64 32", BASE64, 32, "", 1_990),
        ("Base64 43 + padding", BASE64, 43, "=", 1_990),
        ("Base64URL 43", BASE64URL, 43, "", 1_990),
        ("Base64URL 64", BASE64URL, 64, "", 1_990),
        ("alphanumeric 32", &BASE64[..62], 32, "", 1_990),
        ("alphanumeric 40", &BASE64[..62], 40, "", 1_990),
        ("lowercase alphanumeric 32", &BASE64[26..62], 32, "", 1_900),
        ("lowercase alphanumeric 40", &BASE64[26..62], 40, "", 1_990),
        ("mixed-case letters 40", &BASE64[..52], 40, "", 1_980),
        ("lowercase letters 40", &BASE64[26..52], 40, "", 1_800),
        ("hex 32", HEX, 32, "", SAMPLES),
        ("hex 40", HEX, 40, "", SAMPLES),
        ("hex 64", HEX, 64, "", SAMPLES),
    ];

    let mut random = TestRandom(0x98ce_431f_fb72_6a0d);
    let mut failures = Vec::new();
    for (label, alphabet, length, suffix, minimum) in cases {
        let detected = (0..SAMPLES)
            .filter(|_| {
                let mut value = random.sample(alphabet, length);
                value.push_str(suffix);
                let result = redact_text(&value, |_| [0; 32]);
                result.ranges
                    == [RedactionRange {
                        start: 0,
                        end: value.len(),
                        kind: HIGH_ENTROPY,
                    }]
            })
            .count();
        let rate = detected as f64 / SAMPLES as f64 * 100.0;
        println!("{label}: {detected}/{SAMPLES} ({rate:.2}%)");
        if detected < minimum {
            failures.push(format!(
                "{label}: {rate:.2}% ({detected}/{SAMPLES}, need {minimum})"
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
