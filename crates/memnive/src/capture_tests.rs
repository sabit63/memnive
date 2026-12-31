use super::*;
use crate::hook::{CaptureEvent, Host, capture_event};

#[test]
fn tool_source_rejects_secrets_and_preserves_host_reservations() {
    assert!(validate_tool_source("sk-aaaaaaaaaaaaa").is_err());
    assert!(validate_tool_source("my-agent").is_ok());
    assert!(!crate::redaction::contains_secret("codex"));
    assert!(validate_tool_source("codex").is_err());
}

fn pending_path(store: &Store, entry: &Entry) -> std::path::PathBuf {
    store.root.join("pending").join(Store::pending_name(entry))
}
fn receipt_path(store: &Store, entry: &Entry) -> std::path::PathBuf {
    store
        .root
        .join("receipts")
        .join(format!("{}.json", entry.id))
}

fn enqueue(store: &Store, host: Host, hello: &Value, input: &Value) -> io::Result<Value> {
    match capture_event(host, input)
        .expect("valid fixture event")
        .and_then(CaptureEvent::into_record)
    {
        Some(record) => store.enqueue(host.permission_source(), hello, &record),
        None => Ok(json!({"status":"skipped","stored":false})),
    }
}
fn prepared(
    store: &Store,
    host: Host,
    connection: &str,
    directory: &str,
    input: &Value,
) -> io::Result<Option<Prepared>> {
    capture_event(host, input)
        .expect("valid fixture event")
        .and_then(CaptureEvent::into_record)
        .as_ref()
        .map(|record| prepare(&store.keys, connection, directory, record))
        .transpose()
}

#[test]
fn pending_sequence_requires_a_canonical_uuid() {
    let id = Uuid::new_v4();
    let sequence = |suffix: &str| {
        Store::pending_sequence(&format!("{}-{:020}-{suffix}.json", "a".repeat(64), 42))
    };
    assert_eq!(sequence(&id.to_string()), Some(42));
    for other in [
        id.simple().to_string(),
        id.braced().to_string(),
        id.urn().to_string(),
        "AAAAAAAA-AAAA-AAAA-AAAA-AAAAAAAAAAAA".into(),
    ] {
        assert_eq!(sequence(&other), None);
    }
}

#[test]
fn only_typed_record_errors_identify_corruption() {
    let (_home, store, _, _) = fixture();
    let path = store.root.join("test-record.json");
    platform::open_private_file(&path, true).unwrap();
    for (bytes, limit, expected) in [
        (&b" "[..], 0, RecordError::FileTooLarge),
        (&b"{"[..], 100, RecordError::InvalidFile),
        (
            &br#"{"payload":null,"mac":"wrong"}"#[..],
            100,
            RecordError::InvalidSignature,
        ),
    ] {
        fs::write(&path, bytes).unwrap();
        let err = store.read::<Value>(&path, limit).unwrap_err();
        assert_eq!(
            err.get_ref().and_then(|e| e.downcast_ref::<RecordError>()),
            Some(&expected)
        );
        assert!(invalid_record(&err));
        assert!(!invalid_record(&io::Error::other(err.to_string())));
    }
}

#[test]
fn quarantined_remote_saves_expire_a_day_after_quarantine() {
    let (_home, store, _, _) = fixture();
    let path = store.root.join(REMOTE_SAVE);
    let other = store.root.join("unrelated.invalid");
    fs::write(&other, b"keep").unwrap();
    let now = chrono::Utc::now().timestamp_millis();
    {
        let _lock = store.lock().unwrap();
        for _ in 0..2 {
            let file = platform::open_private_file(&path, true).unwrap();
            file.set_modified(std::time::UNIX_EPOCH).unwrap();
            drop(file);
            store.discard_remote_save_locked().unwrap();
        }
    }
    let invalid: Vec<_> = fs::read_dir(&store.root)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|p| p != &other && p.extension().is_some_and(|ext| ext == "invalid"))
        .collect();
    assert_eq!(invalid.len(), 2);
    fs::write(&path, b"live").unwrap();
    store
        .cleanup_old_turns(now + TURN_RETENTION_MS - 1)
        .unwrap();
    assert!(invalid.iter().all(|file| file.is_file()));
    store
        .cleanup_old_turns(chrono::Utc::now().timestamp_millis() + TURN_RETENTION_MS + 1000)
        .unwrap();
    assert!(invalid.iter().all(|file| !file.exists()));
    assert!(path.is_file() && other.is_file());
}

#[test]
fn absent_rejections_are_empty_without_creating_files() {
    let home = tempfile::tempdir().unwrap();
    let store = Store::for_home(home.path()).unwrap();
    assert!(store.rejections("claude-code").unwrap().is_empty());
    assert!(!home.path().join(".memnive").exists());
}

#[test]
fn rejection_counts_and_timestamps_persist_by_source_and_reason_without_keys() {
    let home = tempfile::tempdir().unwrap();
    let store = Store::for_home(home.path()).unwrap();
    store
        .record_rejection("claude-code", RejectionReason::MissingPromptId, 100)
        .unwrap();
    store
        .record_rejection("claude-code", RejectionReason::MissingPromptId, 200)
        .unwrap();
    store
        .record_rejection("claude-code", RejectionReason::InvalidEvent, 300)
        .unwrap();
    store
        .record_rejection("codex", RejectionReason::InvalidEvent, 400)
        .unwrap();
    let store = Store::for_home(home.path()).unwrap();
    let counts = store.rejections("claude-code").unwrap();
    assert_eq!(counts.len(), 2);
    assert_eq!(
        counts[&RejectionReason::MissingPromptId],
        RejectionCount {
            count: 2,
            last_at: 200
        }
    );
    assert_eq!(
        counts[&RejectionReason::InvalidEvent],
        RejectionCount {
            count: 1,
            last_at: 300
        }
    );
    assert_eq!(
        store.rejections("codex").unwrap()[&RejectionReason::InvalidEvent],
        RejectionCount {
            count: 1,
            last_at: 400
        }
    );
    assert!(!home.path().join(".memnive/keys").exists());
    assert!(
        fs::metadata(store.root.join("rejections.json"))
            .unwrap()
            .len()
            <= REJECTION_LIMIT
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(store.root.join("rejections.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(&store.root).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }
}

#[test]
fn rejection_counts_saturate_and_reading_rejects_oversized_or_invalid_files() {
    let home = tempfile::tempdir().unwrap();
    let store = Store::for_home(home.path()).unwrap();
    store
        .record_rejection("claude-code", RejectionReason::MissingPromptId, 100)
        .unwrap();
    let path = store.root.join("rejections.json");
    let mut records = store.read_rejections().unwrap();
    records
        .sources
        .get_mut("claude-code")
        .unwrap()
        .get_mut(&RejectionReason::MissingPromptId)
        .unwrap()
        .count = u64::MAX;
    fs::write(&path, serde_json::to_vec(&records).unwrap()).unwrap();
    store
        .record_rejection("claude-code", RejectionReason::MissingPromptId, 200)
        .unwrap();
    assert_eq!(
        store.rejections("claude-code").unwrap()[&RejectionReason::MissingPromptId],
        RejectionCount {
            count: u64::MAX,
            last_at: 200
        }
    );
    fs::write(&path, vec![b' '; REJECTION_LIMIT as usize + 1]).unwrap();
    assert_eq!(
        store.rejections("claude-code").unwrap_err().to_string(),
        "CAPTURE_FILE_TOO_LARGE"
    );
    for invalid in [json!({}), json!({"version":1,"sources":{}})] {
        fs::write(&path, invalid.to_string()).unwrap();
        assert_eq!(
            store.rejections("claude-code").unwrap_err().to_string(),
            "CAPTURE_INVALID_FILE"
        );
    }
    // A damaged file starts over instead of stopping later counts.
    for damaged in [vec![b' '; REJECTION_LIMIT as usize + 1], b"{}".to_vec()] {
        fs::write(&path, damaged).unwrap();
        store
            .record_rejection("claude-code", RejectionReason::InvalidEvent, 300)
            .unwrap();
        assert_eq!(
            store.rejections("claude-code").unwrap(),
            BTreeMap::from([(
                RejectionReason::InvalidEvent,
                RejectionCount {
                    count: 1,
                    last_at: 300
                }
            )])
        );
    }
}

#[test]
fn rejection_writes_require_the_capture_lock() {
    let home = tempfile::tempdir().unwrap();
    let store = Store::for_home(home.path())
        .unwrap()
        .with_lock_timeout(Duration::from_millis(50));
    let lock = store.lock().unwrap();
    assert_eq!(
        store
            .record_rejection("claude-code", RejectionReason::InvalidEvent, 100)
            .unwrap_err()
            .to_string(),
        "CAPTURE_QUEUE_BUSY"
    );
    assert!(store.rejections("claude-code").unwrap().is_empty());
    drop(lock);
    store
        .record_rejection("claude-code", RejectionReason::InvalidEvent, 200)
        .unwrap();
    assert_eq!(
        store.rejections("claude-code").unwrap()[&RejectionReason::InvalidEvent].count,
        1
    );
}

fn fixture() -> (tempfile::TempDir, Store, Value, Value) {
    let home = tempfile::tempdir().unwrap();
    let (store, hello, input) = fixture_at(home.path());
    (home, store, hello, input)
}

fn fixture_at(home: &std::path::Path) -> (Store, Value, Value) {
    let keys = MemoryKeyStore::for_home(home).unwrap();
    keys.ensure_base_keys().unwrap();
    let store = Store::for_home(home).unwrap();
    store
        .publish(&Policy {
            persona_generation: None,
            scopes: vec![PolicyScope {
                allow_capture: true,
                scope: Scope {
                    id: Uuid::now_v7(),
                    name: "fixture".into(),
                    epoch: "epoch".into(),
                },
            }],
        })
        .unwrap();
    let hello = json!({"client":{"adapterId":"personal:fixture"},"memoryAccess":{"readScopes":["fixture"],"writeScopes":[],"captureScope":"fixture"}});
    let input = json!({"cwd":home,"hook_event_name":"UserPromptSubmit","session_id":"external","transcript_path":null,"model":"synthetic","permission_mode":"default","turn_id":"one","prompt":"ordinary message Authorization: Bearer synthetic-secret-1234567890"});
    (store, hello, input)
}

#[test]
fn unconfirmed_codex_sessions_are_captured_only_for_work() {
    for deferred in [false, true] {
        let (_home, store, hello, input) = fixture();
        crate::platform::config::select_persona(&store.paths, Some("mira"));
        let event = capture_event(Host::Codex, &input).unwrap().unwrap();
        assert!(matches!(
            store.stage_persona(&event).unwrap(),
            persona::Action::None
        ));
        let direct = event.direct_host.is_some();
        let record = event.into_record().unwrap();
        store
            .enqueue_record(
                Host::Codex.permission_source(),
                (!deferred).then_some(&hello),
                &record,
                direct,
            )
            .unwrap();
        let entry = store.next(&mut None).unwrap().unwrap();
        assert!(!store.work_turn_receipt(&entry).unwrap().persona_bound);
    }
}

#[test]
fn masked_event_survives_host_exit_with_its_original_identity() {
    let (home, store, hello, input) = fixture();
    let expected = prepared(
        &store,
        Host::Codex,
        "fixture",
        &crate::platform::directory(&input["cwd"]).unwrap(),
        &input,
    )
    .unwrap()
    .unwrap();
    let queued = enqueue(&store, Host::Codex, &hello, &input).unwrap();
    let path = store.root.join("pending").join(Store::pending_name(
        &store.next(&mut None).unwrap().unwrap(),
    ));
    let bytes = fs::read_to_string(&path).unwrap();
    assert!(!bytes.contains("synthetic-secret"));
    assert!(bytes.contains("[REDACTED:"));
    assert!(bytes.contains("ordinary message"));
    drop(store);
    let store = Store::for_home(home.path()).unwrap();
    let entry = store.next(&mut None).unwrap().unwrap();
    assert_eq!(
        serde_json::to_value(&entry.prepared).unwrap(),
        serde_json::to_value(expected).unwrap()
    );
    store.finish(&entry, "stored", None).unwrap();
    assert!(store.next(&mut None).unwrap().is_none());
    assert!(
        !store
            .root
            .join("receipts")
            .join(format!("{}.json", queued["captureId"].as_str().unwrap()))
            .exists()
    );
    assert!(!path.exists());
}

#[test]
fn maximum_nul_content_is_normalized_before_queueing_and_oversized_content_is_not_admitted() {
    let (home, store, hello, _) = fixture();
    let content = "\0".repeat(1_048_576);
    let mut input = json!({"cwd":home.path(),"hook_event_name":"UserPromptSubmit","session_id":"external","transcript_path":null,"model":"synthetic","permission_mode":"default","prompt":content,"turn_id":"maximum"});
    assert_eq!(
        enqueue(&store, Host::Codex, &hello, &input).unwrap()["status"],
        "queued"
    );
    let entry = store.next(&mut None).unwrap().unwrap();
    let size = fs::metadata(pending_path(&store, &entry)).unwrap().len();
    assert!(
        size > 2 * 1024 * 1024 && size <= memnive_protocol::frame::MAX_JSON_PAYLOAD_BYTES as u64
    );
    let chunks = entry.prepared.body.chunks;
    let expected = "\u{fffd}".repeat(1_048_576);
    assert_eq!(chunks[0].content, expected);
    assert_eq!(
        chunks[0].content_hash,
        crate::encoding::sha256_hex(expected)
    );
    input["prompt"] = json!(format!("{content}x"));
    input["turn_id"] = json!("oversized");
    assert!(
        enqueue(&store, Host::Codex, &hello, &input)
            .unwrap_err()
            .to_string()
            .contains("CAPTURE_CONTENT_TOO_LARGE")
    );
    assert_eq!(store.pending_counts().unwrap()["pendingCount"], 1);
}

#[test]
fn concurrent_hooks_do_not_overwrite_or_lose_accepted_events() {
    let (home, store, hello, input) = fixture();
    drop(store);
    std::thread::scope(|threads| {
        for n in 0..8 {
            let home = home.path();
            let hello = &hello;
            let mut input = input.clone();
            threads.spawn(move || {
                input["turn_id"] = json!(format!("turn-{n}"));
                input["session_id"] = json!(format!("session-{n}"));
                let store = Store::for_home(home).unwrap();
                // The store caps lock waits at 250 ms, and Hooks retry busy once.
                // This test checks accepted-event preservation, not lock-wait timing.
                let deadline = std::time::Instant::now() + Duration::from_secs(10);
                loop {
                    match enqueue(&store, Host::Codex, hello, &input) {
                        Ok(result) => {
                            assert_eq!(result["status"], "queued");
                            break;
                        }
                        Err(error) if error.to_string() == "CAPTURE_QUEUE_BUSY" => {
                            assert!(
                                std::time::Instant::now() < deadline,
                                "timed out retrying capture queue lock"
                            );
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        Err(error) => panic!("capture enqueue failed: {error}"),
                    }
                }
            });
        }
    });
    let store = Store::for_home(home.path()).unwrap();
    assert_eq!(store.pending_counts().unwrap()["pendingCount"], 8);
    let mut after = None;
    let mut ids = std::collections::HashSet::new();
    for _ in 0..8 {
        ids.insert(store.next(&mut after).unwrap().unwrap().id);
    }
    assert_eq!(ids.len(), 8);
}

#[test]
fn a_conversation_retries_its_oldest_event_before_the_next_one() {
    let (_home, store, hello, mut input) = fixture();
    let first = enqueue(&store, Host::Codex, &hello, &input).unwrap();
    input["turn_id"] = json!("turn-2");
    let second = enqueue(&store, Host::Codex, &hello, &input).unwrap();
    let mut cursor = None;
    let entry = store.next(&mut cursor).unwrap().unwrap();
    assert_eq!(entry.id.to_string(), first["captureId"].as_str().unwrap());
    assert_eq!(store.next(&mut cursor).unwrap().unwrap().id, entry.id);
    store.finish(&entry, "stored", None).unwrap();
    let next = store.next(&mut cursor).unwrap().unwrap();
    assert_eq!(next.id.to_string(), second["captureId"].as_str().unwrap());
    assert!(next.sequence > entry.sequence);
}

#[test]
fn terminal_receipts_survive_interrupted_cleanup_without_replay() {
    for status in ["stored", "stopped"] {
        let (home, store, hello, input) = fixture();
        enqueue(&store, Host::Codex, &hello, &input).unwrap();
        let entry = store.next(&mut None).unwrap().unwrap();
        let pending = pending_path(&store, &entry);
        let receipt = receipt_path(&store, &entry);
        // Crash after publishing the terminal receipt, before removing the body.
        store
            .write(
                &receipt,
                &json!({"captureId":entry.id,"status":status,"stored":status=="stored","reason":null}),
            )
            .unwrap();
        drop(store);
        let store = Store::for_home(home.path()).unwrap();
        assert!(store.next(&mut None).unwrap().is_none());
        assert!(!pending.exists());
        assert!(!store.has_pending().unwrap());
        assert!(!receipt.exists());
    }
}

#[test]
fn orphan_entry_receipt_is_removed_on_the_next_queue_scan() {
    let (_home, store, hello, input) = fixture();
    enqueue(&store, Host::Codex, &hello, &input).unwrap();
    let entry = store.next(&mut None).unwrap().unwrap();
    let pending = pending_path(&store, &entry);
    let receipt = receipt_path(&store, &entry);
    store
        .write(
            &receipt,
            &json!({"captureId":entry.id,"status":"stored","stored":true,"reason":null}),
        )
        .unwrap();
    fs::remove_file(pending).unwrap();

    assert!(store.next(&mut None).unwrap().is_none());
    assert!(!receipt.exists());
}

#[test]
fn damaged_orphan_receipts_do_not_stop_work_only_capture() {
    let (_home, store, hello, input) = fixture();
    let receipts = store.root.join("receipts");
    for damage in ["json", "mac", "status"] {
        let id = Uuid::new_v4();
        let path = receipts.join(format!("{id}.json"));
        store
            .write(
                &path,
                &json!({"captureId":id,"status":"stored","stored":false}),
            )
            .unwrap();
        match damage {
            "json" => fs::write(&path, b"{").unwrap(),
            "mac" => fs::write(&path, br#"{"payload":null,"mac":"wrong"}"#).unwrap(),
            _ => {}
        }
    }
    enqueue(&store, Host::Codex, &hello, &input).unwrap();
    let entry = store.next(&mut None).unwrap().unwrap();
    store.finish(&entry, "stored", None).unwrap();
    assert!(store.next(&mut None).unwrap().is_none());
    let files: Vec<_> = fs::read_dir(receipts)
        .unwrap()
        .map(|f| f.unwrap().path())
        .collect();
    assert_eq!(files.len(), 3);
    assert!(
        files
            .iter()
            .all(|path| path.extension().unwrap() == "invalid")
    );
    assert!(!store.root.join("persona").exists());
    assert!(
        fs::read_to_string(store.paths.root.join("logs/worker.v1.jsonl"))
            .unwrap()
            .contains("CAPTURE_INVALID_RECEIPT")
    );
}

#[test]
fn queue_accepts_capture_when_pending_directory_exceeds_old_limit() {
    let (_home, store, hello, input) = fixture();
    let mut old_input = input.clone();
    old_input["turn_id"] = json!("old-turn");
    let old_prepared = prepared(
        &store,
        Host::Codex,
        "fixture",
        &crate::platform::directory(&input["cwd"]).unwrap(),
        &old_input,
    )
    .unwrap()
    .unwrap();
    let old_turn_receipt = store.turn_receipt(&old_prepared).unwrap();
    store
        .write_turn_receipt(&old_prepared, &old_turn_receipt)
        .unwrap();
    let old_turn_path = store
        .root
        .join("receipts")
        .join(old_prepared.turn_receipt_name());
    let old = std::time::SystemTime::now() - Duration::from_secs(8 * 86_400);
    fs::File::options()
        .write(true)
        .open(&old_turn_path)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(old))
        .unwrap();
    let reservation =
        platform::open_private_file(&store.root.join("pending/quota-reservation"), true).unwrap();
    reservation.set_len(256 * 1024 * 1024).unwrap();

    assert_eq!(
        enqueue(&store, Host::Codex, &hello, &input).unwrap()["status"],
        "queued"
    );
    assert!(old_turn_path.exists());
    assert!(store.next(&mut None).unwrap().is_some());
    assert!(old_turn_path.exists());
}

#[test]
fn failed_completion_keeps_the_body_until_the_receipt_can_be_written() {
    let (_home, store, hello, input) = fixture();
    enqueue(&store, Host::Codex, &hello, &input).unwrap();
    let entry = store.next(&mut None).unwrap().unwrap();
    let body = pending_path(&store, &entry);
    let receipt = receipt_path(&store, &entry);
    platform::ensure_private_directory(&receipt).unwrap();
    assert!(store.finish(&entry, "stored", None).is_err());
    assert!(body.exists());
    fs::remove_dir(&receipt).unwrap();
    assert_eq!(store.next(&mut None).unwrap().unwrap().id, entry.id);
    store.finish(&entry, "stored", None).unwrap();
    assert!(!body.exists());
    assert!(!receipt.exists());
}

#[test]
fn invalid_completion_metadata_never_replays_or_removes_an_accepted_event() {
    let (_home, store, hello, input) = fixture();
    enqueue(&store, Host::Codex, &hello, &input).unwrap();
    let entry = store.next(&mut None).unwrap().unwrap();
    let body = pending_path(&store, &entry);
    let receipt = receipt_path(&store, &entry);
    for value in [
        json!({"captureId":Uuid::now_v7(),"status":"stored","stored":true}),
        json!({"captureId":entry.id,"status":"queued","stored":false}),
        json!({"captureId":entry.id,"status":"stopped","stored":true}),
    ] {
        store.write(&receipt, &value).unwrap();
        assert!(store.next(&mut None).is_err());
        assert!(store.finish(&entry, "stored", None).is_err());
        assert!(body.exists());
    }
    fs::write(&receipt, b"invalid completion metadata").unwrap();
    assert!(store.next(&mut None).is_err());
    assert!(body.exists());
    store
        .write(
            &receipt,
            &json!({"captureId":entry.id,"status":"stopped","stored":false,"reason":"CAPTURE_DISABLED"}),
        )
        .unwrap();
    assert!(store.next(&mut None).unwrap().is_none());
    assert!(!body.exists());
}

#[test]
fn missing_verification_keys_do_not_turn_a_terminal_receipt_back_into_queued() {
    let (_home, store, hello, input) = fixture();
    enqueue(&store, Host::Codex, &hello, &input).unwrap();
    let entry = store.next(&mut None).unwrap().unwrap();
    let body = pending_path(&store, &entry);
    let receipt = receipt_path(&store, &entry);
    store
        .write(
            &receipt,
            &json!({"captureId":entry.id,"status":"stopped","stored":false,"reason":"CAPTURE_DISABLED"}),
        )
        .unwrap();
    let expected = fs::read(&receipt).unwrap();
    let keys = store.root.parent().unwrap().join("keys");
    let unavailable = keys.with_file_name("unavailable-keys");
    fs::rename(&keys, &unavailable).unwrap();
    assert!(store.next(&mut None).is_err());
    assert!(store.finish(&entry, "stored", None).is_err());
    assert!(body.exists());
    assert_eq!(fs::read(&receipt).unwrap(), expected);
    fs::rename(unavailable, keys).unwrap();
    assert!(store.next(&mut None).unwrap().is_none());
    assert!(!body.exists());
    assert!(!receipt.exists());
}

#[test]
fn an_invalid_record_is_stopped_without_blocking_the_next_event() {
    let (_home, store, hello, mut input) = fixture();
    enqueue(&store, Host::Codex, &hello, &input).unwrap();
    let entry = store.next(&mut None).unwrap().unwrap();
    fs::write(pending_path(&store, &entry), b"invalid").unwrap();
    let Destination::Bound(scope) = &entry.scope else {
        panic!("expected a bound scope")
    };
    let scope = memnive_core::ScopeId::from_bytes(*scope.id.as_bytes());
    assert_eq!(
        store.pending_session_ids(scope).unwrap_err().to_string(),
        "CAPTURE_INVALID_FILE"
    );
    input["turn_id"] = json!("turn-2");
    enqueue(&store, Host::Codex, &hello, &input).unwrap();
    assert!(store.next(&mut None).unwrap().is_none());
    assert!(store.has_pending().unwrap());
    let next = store.next(&mut None).unwrap().unwrap();
    store.finish(&next, "stored", None).unwrap();
    assert!(!store.has_pending().unwrap());
}

#[test]
fn pending_counts_include_only_delivery_files() {
    let (_home, store, hello, input) = fixture();
    enqueue(&store, Host::Codex, &hello, &input).unwrap();
    let entry = store.next(&mut None).unwrap().unwrap();
    let pending = store.root.join("pending");
    let size = fs::metadata(pending.join(Store::pending_name(&entry)))
        .unwrap()
        .len();
    fs::write(pending.join(".DS_Store"), b"metadata").unwrap();
    fs::write(pending.join("unrelated.json"), b"{}").unwrap();

    assert_eq!(
        store.pending_counts().unwrap(),
        json!({"pendingCount":1,"pendingBytes":size}),
    );
}

#[test]
fn queue_accepts_new_capture_without_evicting_an_accepted_event() {
    let (_home, store, hello, input) = fixture();
    let original = enqueue(&store, Host::Codex, &hello, &input).unwrap();
    let reservation =
        platform::open_private_file(&store.root.join("pending/quota-reservation"), true).unwrap();
    reservation.set_len(256 * 1024 * 1024).unwrap();
    let second = enqueue(&store, Host::Codex, &hello, &input).unwrap();
    assert_eq!(second["status"], "queued");
    let entry = store.next(&mut None).unwrap().unwrap();
    assert_eq!(
        entry.id.to_string(),
        original["captureId"].as_str().unwrap()
    );
    assert!(store.has_pending().unwrap());
}

#[test]
fn disabled_capture_is_not_persisted_and_invalid_policy_never_grants_access() {
    let (_home, store, hello, input) = fixture();
    let mut policy = store.policy().unwrap();
    policy.scopes[0].allow_capture = false;
    store.publish(&policy).unwrap();
    assert_eq!(
        enqueue(&store, Host::Codex, &hello, &input).unwrap()["status"],
        "skipped"
    );
    assert_eq!(store.pending_counts().unwrap()["pendingCount"], 0);
    let deferred = capture_event(Host::Codex, &input)
        .unwrap()
        .unwrap()
        .into_record()
        .unwrap();
    assert_eq!(
        store.enqueue_deferred_codex(&deferred).unwrap()["status"],
        "skipped"
    );
    assert!(!store.has_pending().unwrap());
    policy.scopes[0].allow_capture = true;
    store.publish(&policy).unwrap();
    let path = store.root.join("policy.json");
    let mut policy: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    policy["payload"]["scopes"][0]["scope"]["name"] = json!("tampered");
    fs::write(&path, serde_json::to_vec(&policy).unwrap()).unwrap();
    assert_eq!(
        enqueue(&store, Host::Codex, &hello, &input)
            .unwrap_err()
            .to_string(),
        "CAPTURE_INVALID_SIGNATURE"
    );
    assert_eq!(store.pending_counts().unwrap()["pendingCount"], 0);
}

#[test]
fn source_values_separate_events_but_share_session_identity() {
    let (home, store, _hello, prompt) = fixture();
    let directory = crate::platform::directory(&json!(home.path())).unwrap();
    let stop = json!({"cwd":home.path(),"session_id":"external","hook_event_name":"Stop","transcript_path":null,"turn_id":"one","last_assistant_message":"same content","stop_hook_active":false,"model":"synthetic","permission_mode":"default"});
    for input in [prompt, stop] {
        let codex = prepared(&store, Host::Codex, "fixture", &directory, &input)
            .unwrap()
            .unwrap();
        let claude = prepared(&store, Host::ClaudeCode, "fixture", &directory, &input)
            .unwrap()
            .unwrap();
        assert_eq!(codex.identity, claude.identity);
        assert_ne!(codex.turn, claude.turn);
        let a = codex.body.chunks;
        let b = claude.body.chunks;
        assert_ne!(a[0].event, b[0].event);
        assert_eq!(a[0].session, b[0].session);
        assert_eq!(a[0].content, b[0].content);
    }
}

#[test]
fn entries_authenticate_source_and_permission_source() {
    let (_home, store, hello, input) = fixture();
    enqueue(&store, Host::Codex, &hello, &input).unwrap();
    let entry = store.next(&mut None).unwrap().unwrap();
    let path = pending_path(&store, &entry);
    // Source and policy origin are explicit values in the MAC-protected payload.
    store.write(&path, &entry).unwrap();
    let mut signed: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert!(signed["payload"].get("host").is_none());
    assert_eq!(signed["payload"]["source"], "codex");
    assert_eq!(signed["payload"]["permissionSource"], "directoryConfig");
    assert_eq!(signed["payload"]["version"], 4);
    signed["payload"]["permissionSource"] = json!("memniveDirectories");
    fs::write(&path, serde_json::to_vec(&signed).unwrap()).unwrap();
    assert!(
        store
            .read::<Entry>(&path, RECORD_LIMIT)
            .err()
            .unwrap()
            .to_string()
            .contains("CAPTURE_INVALID_SIGNATURE")
    );
}

#[test]
fn forget_marker_persists_only_the_signed_turn_digest() {
    let (_home, store, hello, mut input) = fixture();
    input.as_object_mut().unwrap().remove("prompt");
    input["hook_event_name"] = json!("PostToolUse");
    input["tool_name"] = json!("mcp__memnive__memory_forget");
    input["turn_id"] = json!("private-turn-id");
    input["tool_use_id"] = json!("private-call-id");
    input["tool_input"] = json!({"refs":["private-target"]});
    input["tool_response"] = json!("private-result");
    enqueue(&store, Host::Codex, &hello, &input).unwrap();
    assert!(!store.has_pending().unwrap());
    assert!(!store.root.join("sequence.json").exists());
    let path = fs::read_dir(store.root.join("forget"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let bytes = fs::read_to_string(&path).unwrap();
    assert!(!bytes.contains("private-"));
    let mut signed: Value = serde_json::from_str(&bytes).unwrap();
    assert!(!signed["payload"]["turn"].as_str().unwrap().is_empty());
    signed["payload"]["turn"] = json!("0".repeat(64));
    fs::write(&path, signed.to_string()).unwrap();
    assert!(invalid_record(
        &store.read::<Value>(&path, RECORD_LIMIT).unwrap_err()
    ));
    assert!(
        !store
            .expire_forgotten_turns(chrono::Utc::now().timestamp_millis(), |_| panic!(
                "invalid record"
            ))
            .unwrap()
    );
    assert!(!path.exists());
}

#[test]
fn persona_oversized_pair_is_not_a_content_conflict_even_on_retry() {
    use persona::{Admission, Message, Turn};
    let (_home, store, _, _) = fixture();
    let turn = Turn::pair(
        "a".repeat(64),
        crate::platform::persona::PersonaBinding {
            persona_id: "mira".into(),
        },
        Uuid::new_v4(),
        "b".repeat(40),
        Message {
            text: "x".repeat(persona::LIMIT as usize),
            occurred_at: 1,
        },
        Message {
            text: "answer".into(),
            occurred_at: 2,
        },
        false,
    );
    for _ in 0..2 {
        assert!(matches!(
            store.receive_pair(&turn).unwrap(),
            Admission::TooLarge
        ));
        assert!(!store.persona_path(&turn.key).exists());
    }
}

#[test]
fn persona_links_reject_unsupported_versions_on_read_and_write() {
    let (_home, store, _, _) = fixture();
    store.record_committed_turn("first", "", "mira").unwrap();
    let db = rusqlite::Connection::open(store.root.join("persona-links.v1.sqlite")).unwrap();
    for version in [3, -1] {
        db.pragma_update(None, "user_version", version).unwrap();
        for error in [
            store.committed_persona("first").unwrap_err(),
            store
                .record_committed_turn("second", "", "mira")
                .unwrap_err(),
        ] {
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        }
        assert_eq!(
            db.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
                .unwrap(),
            version
        );
    }
}

#[test]
fn persona_turns_observes_first_publication_while_waiting_for_the_queue() {
    use persona_links::Destination;
    let (_home, store, _, _) = fixture();
    let scope = Uuid::new_v4();
    let input = Uuid::new_v4();
    let receipt = TurnReceipt {
        turn: "a".repeat(64),
        persona_bound: true,
        completed_entries: BTreeMap::new(),
        inputs: [(input, scope)].into(),
        deliveries: BTreeMap::new(),
    };
    let lock = store.lock().unwrap();
    store.stage_work_links(&receipt).unwrap();
    let index = store.root.join("persona-links.v1.sqlite");
    assert!(!index.exists());
    std::thread::scope(|threads| {
        let reader = threads.spawn(|| store.persona_turns(scope, &[input]).unwrap());
        std::thread::sleep(Duration::from_millis(100));
        store.publish_work_links(&receipt).unwrap();
        store
            .record_committed_turn(&receipt.turn, "", "mira")
            .unwrap();
        drop(lock);
        let turns = reader.join().unwrap();
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].turn, receipt.turn);
        assert_eq!(turns[0].destination, Destination::Committed("mira".into()));
    });
    // Migrate an existing version-zero database without losing its rows.
    let db = rusqlite::Connection::open(index).unwrap();
    db.execute_batch("PRAGMA user_version = 0").unwrap();
    store.publish_work_links(&receipt).unwrap();
    assert_eq!(
        db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        2
    );
    db.execute_batch("DROP TABLE http_turns; PRAGMA user_version = 1")
        .unwrap();
    store.publish_work_links(&receipt).unwrap();
    db.execute(
        "INSERT INTO http_turns VALUES ('turn', 'fingerprint', 1, 0, 1)",
        [],
    )
    .unwrap();
    // Some v1 databases already have HTTP receipts.
    db.execute_batch("PRAGMA user_version = 1").unwrap();
    store.publish_work_links(&receipt).unwrap();
    assert!(store.http_receipt("turn").unwrap().captured);
    assert_eq!(
        db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        2
    );
    db.execute_batch("BEGIN EXCLUSIVE").unwrap();
    std::thread::scope(|threads| {
        let reader = threads.spawn(|| store.persona_turns(scope, &[input]).unwrap());
        let writer = threads.spawn(|| store.publish_work_links(&receipt).unwrap());
        std::thread::sleep(Duration::from_millis(100));
        db.execute_batch("COMMIT").unwrap();
        writer.join().unwrap();
        let turns = reader.join().unwrap();
        assert_eq!(turns[0].destination, Destination::Committed("mira".into()));
    });
}

#[test]
fn work_receipt_waits_for_the_persona_commit_under_the_capture_lock() {
    let (_home, store, hello, input) = fixture();
    enqueue(&store, Host::ClaudeCode, &hello, &input).unwrap();
    let entry = store.next(&mut None).unwrap().unwrap();
    assert!(!entry.prepared.persona_bound);
    let lock = store.lock().unwrap();
    std::thread::scope(|scope| {
        let reader = scope.spawn(|| store.work_turn_receipt(&entry).unwrap());
        std::thread::sleep(Duration::from_millis(100));
        store
            .record_committed_turn(&entry.prepared.turn, &entry.prepared.identity, "mira")
            .unwrap();
        drop(lock);
        assert!(reader.join().unwrap().persona_bound);
    });
}

#[test]
fn both_hosts_queue_events_with_extensible_metadata_and_keep_their_permission_source() {
    for (host, source) in [
        (Host::Codex, PermissionSource::DirectoryConfig),
        (Host::ClaudeCode, PermissionSource::MemniveDirectories),
    ] {
        let (_home, store, hello, mut input) = fixture();
        input.as_object_mut().unwrap().remove("model");
        input["permission_mode"] = json!("future-mode");
        input[concat!("memnive", "Operation")] = json!({"future": true});
        assert_eq!(
            enqueue(&store, host, &hello, &input).unwrap()["status"],
            "queued"
        );
        let entry = store.next(&mut None).unwrap().unwrap();
        assert_eq!(entry.permission_source, source);
        assert_eq!(entry.prepared.body.speaker, "user");
    }
}

#[cfg(windows)]
#[test]
fn capture_queues_and_completes_when_the_pending_path_exceeds_max_path() {
    let base = tempfile::tempdir().unwrap();
    // The home itself is past 260 characters, so keys, directories, temporary
    // files and pending files all are, whatever the temporary directory is.
    let home = base.path().join("h".repeat(130)).join("o".repeat(130));
    fs::create_dir_all(&home).unwrap();
    assert!(home.as_os_str().len() > 260);
    let (store, hello, input) = fixture_at(&home);
    let queued = enqueue(&store, Host::ClaudeCode, &hello, &input).unwrap();
    assert_eq!(queued["status"], "queued");
    let entry = store.next(&mut None).unwrap().unwrap();
    let file = store.root.join("pending").join(Store::pending_name(&entry));
    assert!(file.as_os_str().len() > 260, "{}", file.display());
    // Still owner-only, as at a short path.
    crate::platform::read_private_file(&file).unwrap();
    store.finish(&entry, "stored", None).unwrap();
    assert!(store.next(&mut None).unwrap().is_none());
    assert!(
        !store
            .root
            .join("receipts")
            .join(format!("{}.json", queued["captureId"].as_str().unwrap()))
            .exists()
    );
    assert!(!file.exists());
}

mod persona_queue {
    use super::*;
    use crate::{
        capture::persona::Action,
        platform::{config, persona::PersonaBinding},
    };

    fn setup() -> (tempfile::TempDir, Store, PersonaBinding) {
        let (home, store, _, _) = fixture();
        let binding = PersonaBinding {
            persona_id: "mira".into(),
        };
        config::select_persona(&store.paths, Some("mira"));
        (home, store, binding)
    }

    fn stage(store: &Store, turn: &str, name: &str) -> Action {
        let input = json!({"cwd":store.paths.home,"hook_event_name":name,"session_id":"session","turn_id":turn,
            "prompt":"private question","last_assistant_message":"private answer"});
        let event = capture_event(Host::ClaudeCode, &input).unwrap().unwrap();
        store.stage_persona(&event).unwrap()
    }

    fn prompt(store: &Store, turn: &str) -> String {
        let Action::Context(request) = stage(store, turn, "UserPromptSubmit") else {
            panic!("prompt not staged")
        };
        request.key
    }

    fn forget(store: &Store, turn: &str) -> io::Result<Value> {
        store.enqueue(
            Host::ClaudeCode.permission_source(),
            &json!({}),
            &Record {
                source: "claude-code".into(),
                session: "session".into(),
                turn: turn.into(),
                directory: store.paths.home.to_str().unwrap().into(),
                body: Content::ForgetTurn,
            },
        )
    }

    #[test]
    fn unrepresentable_message_time_is_invalid() {
        let message = persona::Message {
            text: "answer".into(),
            occurred_at: i64::MAX,
        };
        assert!(!message.valid());
    }

    impl Store {
        pub(crate) fn set_test_delivery_time(&self, key: &str, at: i64) {
            let _lock = self.lock().unwrap();
            if self.registration.is_some() {
                let path = self.outgoing(key);
                let mut record: Value = self.read(&path, persona::LIMIT).unwrap();
                let pair = &mut record["state"]["Pair"];
                assert_eq!(pair["started"], false);
                assert!(pair["deliver_after"].is_i64());
                pair["deliver_after"] = json!(at);
                self.write(&path, &record).unwrap();
                return;
            }
            let mut turn = self.read_turn(key).unwrap().unwrap();
            assert!(!turn.started && turn.deliver_after.is_some());
            turn.deliver_after = Some(at);
            self.write(&self.persona_path(key), &turn).unwrap();
        }
    }

    #[test]
    fn agy_staging_survives_reopen_and_only_a_new_session_turn_seals_it() {
        let (_home, store, binding) = setup();
        let agy = |session, turn, reply: Option<&str>| {
            let input = json!({"cwd":store.paths.home, "session_id":session, "turn_id":turn,
                "hook_event_name":if reply.is_some() { "Stop" } else { "UserPromptSubmit" },
                "prompt":"question","last_assistant_message":reply});
            let mut event = capture_event(Host::ClaudeCode, &input).unwrap().unwrap();
            event.direct_host = Some(Host::Agy);
            store.stage_persona(&event).unwrap()
        };
        let Action::Context(prompt) = agy("session", "1", None) else {
            panic!()
        };
        let key = &prompt.key;
        agy("session", "1", Some("interim"));
        let reopened = Store::for_home(&store.paths.home).unwrap();
        let read = || reopened.read_turn(key).unwrap().unwrap();
        let first = read();
        assert_eq!(
            first.deliver_after,
            Some(first.reply.unwrap().occurred_at + 60_000)
        );
        assert!(
            reopened
                .persona_pair(key, Some(&binding))
                .unwrap()
                .is_none()
        );
        store.set_test_delivery_time(key, 1);
        agy("session", "1", Some("final"));
        let updated = read();
        let reply = updated.reply.unwrap();
        assert_eq!(reply.text, "final");
        assert_eq!(updated.deliver_after, Some(reply.occurred_at + 60_000));
        agy("session", "1", Some(""));
        assert_eq!(read().deliver_after, updated.deliver_after);
        let old = reply.occurred_at + 10_000;
        store.set_test_delivery_time(key, old);
        agy("session", "1", None);
        let extended = read().deliver_after.unwrap();
        assert!(extended > old);
        agy("another", "2", None);
        assert_eq!(read().deliver_after, Some(extended));
        persona::PENDING_SCANS.set(0);
        stage(&store, "other-host", "UserPromptSubmit");
        assert_eq!(persona::PENDING_SCANS.get(), 0);
        assert_eq!(read().deliver_after, Some(extended));
        // An unreadable entry must not block a new prompt or sealing.
        fs::create_dir(store.persona_path(&"f".repeat(64))).unwrap();
        assert!(reopened.persona_pair(key, None).unwrap().is_none());
        let Action::Context(next) = agy("session", "2", None) else {
            panic!()
        };
        assert!(next.wake_before_context);
        let ready = reopened.persona_pair(key, Some(&binding)).unwrap().unwrap();
        assert!(ready.started && ready.deliver_after.is_none());
        assert_eq!(ready.reply.unwrap().text, "final");
    }

    #[test]
    fn staged_delivery_expires_after_a_backward_clock_jump() {
        let (_home, store, binding) = setup();
        let key = prompt(&store, "clock");
        stage(&store, "clock", "Stop");
        let mut turn = store.read_turn(&key).unwrap().unwrap();
        let now = chrono::Utc::now().timestamp_millis();
        assert_eq!(persona::staged_delay(now + 60_000, now).as_millis(), 60_000);
        assert!(persona::staged_delay(now + 60_001, now).is_zero());
        assert!(persona::staged_delay(now, now).is_zero());
        turn.deliver_after = Some(now + 120_000);
        store.write(&store.persona_path(&key), &turn).unwrap();
        assert!(
            store
                .persona_pair(&key, Some(&binding))
                .unwrap()
                .unwrap()
                .started
        );
    }

    #[test]
    fn remote_agy_defers_replaces_and_seals_only_the_same_session() {
        use crate::history::{agy_step, write_steps};
        use remote_persona::Delivery;
        let (_home, local, _) = setup();
        let store = connect_remote(&local);
        let registration = store.registration.as_deref().unwrap();
        store
            .stage_policy(
                registration,
                &Policy {
                    persona_generation: Some(Uuid::new_v4()),
                    scopes: vec![],
                },
            )
            .unwrap();
        let path = store.paths.home.join("transcript_full.jsonl");
        let prompt = |session: &str, turn| {
            write_steps(&path, &[agy_step(turn, "USER_INPUT", "question")]);
            let input = json!({"cwd": store.paths.home, "conversationId":session, "rootConversationId":session,
                "hookEventName":"PreInvocation","transcriptPath":path,"invocationNum":0});
            let event = capture_event(Host::Agy, &input).unwrap().unwrap();
            store.begin_remote_prompt(&event).unwrap()
        };
        let stop = |answer| {
            write_steps(
                &path,
                &[
                    agy_step(1, "USER_INPUT", "question"),
                    agy_step(2, "PLANNER_RESPONSE", answer),
                ],
            );
            let input = json!({"cwd": store.paths.home, "conversationId":"session", "rootConversationId":"session",
                "hookEventName":"Stop","transcriptPath":path});
            let event = capture_event(Host::Agy, &input).unwrap().unwrap();
            assert!(store.stage_remote_stop(&event).unwrap());
        };
        let request = prompt("session", 1).unwrap();
        let key = request.key.clone();
        let ticket = Uuid::new_v4();
        assert!(store.finish_remote_context(request, Some(ticket)).unwrap());
        stop("interim");
        let start = || store.start_remote_delivery(&key, registration).unwrap();
        let (ready, deadline) = store.next_remote_delivery(None).unwrap();
        assert!(ready.is_none() && deadline.is_some());
        assert!(start().is_none());
        store.set_test_delivery_time(&key, 1);
        assert!(prompt("session", 1).is_none());
        assert!(start().is_none());
        stop("final");
        assert!(prompt("another", 3).is_some());
        assert!(store.next_remote_key(None).unwrap().is_none());
        assert!(start().is_none());
        assert!(prompt("session", 3).is_some());
        assert_eq!(
            store.next_remote_delivery(None).unwrap(),
            (Some(key.clone()), None)
        );
        let Some(Delivery::Pair {
            answer,
            ticket: saved,
            started,
            deliver_after,
            ..
        }) = start()
        else {
            panic!()
        };
        assert!(started && deliver_after.is_none());
        assert_eq!(saved, ticket);
        assert_eq!(answer.text, "final");
    }

    #[test]
    fn remote_replacement_preserves_the_ticket_and_stops_at_start_or_cancel() {
        use remote_persona::Delivery;
        let (_home, local, _) = setup();
        let store = connect_remote(&local);
        let registration = store.registration.as_deref().unwrap();
        store
            .stage_policy(
                registration,
                &Policy {
                    persona_generation: Some(Uuid::new_v4()),
                    scopes: vec![],
                },
            )
            .unwrap();
        let input = json!({"cwd":store.paths.home,"hook_event_name":"UserPromptSubmit",
            "session_id":"session","turn_id":"1","prompt":"question"});
        let event = capture_event(Host::ClaudeCode, &input).unwrap().unwrap();
        let request = store.begin_remote_prompt(&event).unwrap().unwrap();
        let key = request.key.clone();
        let ticket = Uuid::new_v4();
        assert!(store.finish_remote_context(request, Some(ticket)).unwrap());
        let stop = |reply: &str| {
            let input = json!({"cwd":store.paths.home,"hook_event_name":"Stop",
                "session_id":"session","turn_id":"1","last_assistant_message":reply});
            let event = capture_event(Host::ClaudeCode, &input).unwrap().unwrap();
            assert!(store.stage_remote_stop(&event).unwrap());
        };
        stop("interim");
        stop("final");
        let bytes = || fs::read(store.outgoing(&key)).unwrap();
        let pending = bytes();
        for reply in ["", &"x".repeat(1_048_577)] {
            stop(reply);
            assert_eq!(bytes(), pending);
        }
        let start = || {
            store
                .start_remote_delivery(&key, registration)
                .unwrap()
                .unwrap()
        };
        let Delivery::Pair {
            ticket: saved,
            prompt,
            answer,
            started,
            ..
        } = start()
        else {
            panic!()
        };
        assert!(started);
        assert_eq!(saved, ticket);
        assert_eq!(prompt.text, "question");
        assert_eq!(answer.text, "final");
        let started = bytes();
        stop("too late");
        assert_eq!(bytes(), started);
        forget(&store, "1").unwrap();
        stop("cancelled");
        assert!(matches!(start(), Delivery::Cancel));
    }

    #[test]
    fn stop_expires_a_day_old_prompt_before_cleanup() {
        let (_home, store, _) = setup();
        let key = prompt(&store, "late");
        let mut turn = store.read_turn(&key).unwrap().unwrap();
        turn.prompt.occurred_at -= TURN_RETENTION_MS;
        store.write(&store.persona_path(&key), &turn).unwrap();
        assert!(matches!(stage(&store, "late", "Stop"), Action::None));
        assert!(!store.persona_path(&key).exists());
        assert!(store.has_receipt(&key, "persona/receipts").unwrap());
    }

    #[test]
    fn damaged_pending_does_not_block_local_forget_or_remote_cancel() {
        let (_home, store, _) = setup();
        for name in ["local", "remote", "finish"] {
            let key = prompt(&store, name);
            let path = store.persona_path(&key);
            fs::write(&path, b"{").unwrap();
            match name {
                "local" => {
                    forget(&store, name).unwrap();
                }
                "remote" => assert!(store.cancel_remote_pair(&key).unwrap().is_none()),
                _ => {
                    let _lock = store.lock().unwrap();
                    store.finish_locked(&key, "forgotten").unwrap();
                }
            }
            assert!(store.has_receipt(&key, "persona/forgotten").unwrap());
            assert!(!path.exists() && !path.with_extension("invalid").exists());
        }
    }

    #[test]
    fn directory_stop_suppresses_new_prompts_and_undelivered_pairs() {
        let (home, store, _) = setup();
        let key = prompt(&store, "first");
        stage(&store, "first", "Stop");
        let dirs = crate::platform::directories::DirectoryStore::for_home(home.path()).unwrap();
        dirs.upsert(None, home.path(), false, &Default::default())
            .unwrap();
        assert!(matches!(
            stage(&store, "second", "UserPromptSubmit"),
            Action::None
        ));
        assert!(store.persona_pair(&key, None).unwrap().is_none());
        assert!(!store.persona_path(&key).exists());
    }

    #[test]
    fn prompt_waits_for_a_busy_queue_but_context_does_not() {
        let (_home, store, _) = setup();
        let lock = store.lock().unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(180));
            drop(lock);
        });
        let key = prompt(&store, "busy");
        release.join().unwrap();
        let lock = store.lock().unwrap();
        assert!(store.persona_prompt(&key, "session").unwrap().is_some());
        drop(lock);
        assert!(matches!(stage(&store, "busy", "Stop"), Action::Wake));
        assert!(store.persona_pair(&key, None).unwrap().is_some());
    }

    #[test]
    fn a_delivered_context_is_recorded_after_a_busy_queue() {
        let (_home, store, _) = setup();
        let Action::Context(request) = stage(&store, "busy", "UserPromptSubmit") else {
            panic!("prompt not staged")
        };
        let lock = store.lock().unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(180));
            drop(lock);
        });
        store.confirm_context(&request).unwrap();
        release.join().unwrap();
        let turn = store.persona_prompt(&request.key, "session").unwrap();
        assert!(turn.unwrap().context_supplied);
    }

    #[test]
    fn forget_outlives_capture_cleanup_and_prevents_late_replay() {
        let (home, store, _) = setup();
        forget(&store, "early").unwrap();
        let key = prompt(&store, "one");
        stage(&store, "one", "Stop");
        let file = store.root.join(format!("persona/pending/{key}.json"));
        let signed = fs::read(&file).unwrap();
        forget(&store, "one").unwrap();
        assert!(!file.exists());
        let later = chrono::Utc::now().timestamp_millis() + 2 * TURN_RETENTION_MS;
        store.expire_forgotten_turns(later, |_| Ok(())).unwrap();
        store.cleanup_old_turns(later).unwrap();
        assert!(!store.forget_path(&key).exists());
        assert!(!store.forget_path(&key).with_extension("expired").exists());
        // Model a crash between publishing the forget decision and removing the pair.
        platform::open_private_file(&file, true).unwrap();
        fs::write(&file, signed).unwrap();
        let reopened = Store::for_home(home.path()).unwrap();
        assert!(reopened.persona_pair(&key, None).unwrap().is_none());
        assert!(!file.exists());
        for turn in ["one", "early"] {
            for name in ["UserPromptSubmit", "Stop"] {
                assert!(matches!(stage(&reopened, turn, name), Action::None));
            }
        }
    }

    #[test]
    fn repeated_forgets_and_stops_share_one_started_turn_ticket() {
        let (_home, store, binding) = setup();
        let key = prompt(&store, "pair");
        stage(&store, "pair", "Stop");
        store.persona_pair(&key, Some(&binding)).unwrap().unwrap();
        forget(&store, "pair").unwrap();
        let ticket = store.unfinished_forgetting().unwrap()[0].0;
        for _ in 0..2 {
            assert!(matches!(stage(&store, "pair", "Stop"), Action::None));
            forget(&store, "pair").unwrap();
        }
        let intents = store.unfinished_forgetting().unwrap();
        assert_eq!(intents.len(), 1);
        assert_eq!(intents[0].0, ticket);
        assert_eq!(intents[0].1.saved["mira"], [key]);
    }

    fn connect_remote(store: &Store) -> Store {
        let settings = serde_json::from_value(json!({"schemaVersion":1,"upstream":{"registrationId":uuid::Uuid::now_v7(),"token":"a".repeat(64),"host":"localhost","port":1}})).unwrap();
        crate::WorkerSettings::replace(&store.paths, Some(&settings)).unwrap();
        let remote = Store::for_home(&store.paths.home).unwrap();
        assert!(remote.registration.is_some());
        remote
    }

    fn urgent_forget(store: &Store, name: &str) {
        let replacement = store.paths.bundle_replacement();
        platform::ensure_private_directory(&replacement).unwrap();
        forget(store, name).unwrap();
        fs::remove_dir(replacement).unwrap();
        assert!(store.has_persona_forgets().unwrap());
        assert!(Store::refuse_pending_forgets(&store.paths).is_err());
    }

    #[test]
    fn persona_learning_scans_both_destinations_without_locking_or_quarantining() {
        let (_home, store, _) = setup();
        let intent = persona_links::ForgetIntent {
            scope: Uuid::nil(),
            originals: vec![],
            saved: [("mira".into(), vec!["a".repeat(64)])].into(),
            pending: [("b".repeat(64), Some("yuki".into()))].into(),
        };
        let ticket = store.begin_forgetting(&intent).unwrap();
        let _queue = store.lock().unwrap();
        let dir = store.root.join("persona/forgetting");
        let path = dir.join(format!("{ticket}.json"));
        fs::write(dir.join(".capture-inflight.tmp"), b"partial").unwrap();
        assert!(!store.permits_learning("mira").unwrap());
        assert!(!store.permits_learning("yuki").unwrap());
        assert!(store.permits_learning("nova").unwrap());
        fs::write(&path, b"{").unwrap();
        assert!(!store.permits_learning("nova").unwrap_or(false));
        assert_eq!(fs::read(&path).unwrap(), b"{");
        fs::rename(&path, path.with_extension("invalid")).unwrap();
        assert!(!store.permits_learning("nova").unwrap());
    }

    #[test]
    fn urgent_persona_forget_preserves_started_pair_for_repair_and_gates_delivery() {
        let (_home, store, binding) = setup();
        let key = prompt(&store, "pair");
        stage(&store, "pair", "Stop");
        store.persona_pair(&key, Some(&binding)).unwrap().unwrap();
        urgent_forget(&store, "pair");
        assert!(store.persona_pair(&key, Some(&binding)).unwrap().is_none());
        assert!(store.persona_path(&key).exists());
        assert_eq!(
            store
                .enqueue_stop_only("claude-code", "session", "pair")
                .unwrap()["forgotten"],
            true
        );
        assert_eq!(
            store.unfinished_forgetting().unwrap()[0].1.saved["mira"],
            [key]
        );
        assert!(store.urgent_files().unwrap().is_empty());
    }

    #[test]
    fn urgent_forget_isolates_strays_and_quarantines_corrupt_markers() {
        let (_home, store, _) = setup();
        let dir = store.shared.join("forget-urgent");
        platform::ensure_private_directory(&dir).unwrap();
        for stray in [".DS_Store", "other.json", ".capture-inflight.tmp"] {
            fs::write(dir.join(stray), b"stray").unwrap();
        }
        assert_eq!(store.pending_forgets().unwrap(), 0);
        assert!(store.permits_learning("mira").unwrap());
        let bad = dir.join(format!("{}.json", Uuid::new_v4()));
        persist_json(&bad, &json!({})).unwrap();
        urgent_forget(&store, "valid");
        store.promote_urgent().unwrap();
        assert!(bad.with_extension("invalid").is_file());
        assert!(
            fs::read_to_string(store.paths.root.join("logs/worker.v1.jsonl"))
                .unwrap()
                .contains("URGENT_FORGET_INVALID")
        );
        assert!(store.urgent_files().unwrap().is_empty());
        // The valid turn has no linked inputs. Only the quarantine remains pending.
        assert_eq!(store.pending_forgets().unwrap(), 1);
        assert!(!store.permits_learning("mira").unwrap());
        assert_eq!(
            store
                .enqueue_stop_only("claude-code", "session", "valid")
                .unwrap()["forgotten"],
            true
        );
        fs::remove_file(bad.with_extension("invalid")).unwrap();
        assert_eq!(store.pending_forgets().unwrap(), 0);
        assert!(store.permits_learning("mira").unwrap());
    }

    #[test]
    fn urgent_forget_keeps_a_failed_marker_and_promotes_the_rest() {
        let (_home, store, _) = setup();
        urgent_forget(&store, "one");
        urgent_forget(&store, "two");
        let files = store.urgent_files().unwrap();
        let first: Value = store.read(&files[0], RECORD_LIMIT).unwrap();
        let blocked = store.forget_path(first["turn"].as_str().unwrap());
        platform::ensure_private_directory(blocked.parent().unwrap()).unwrap();
        fs::create_dir(&blocked).unwrap();
        assert!(store.promote_urgent().is_err());
        assert_eq!(store.urgent_files().unwrap(), files[..1]);
        fs::remove_dir(&blocked).unwrap();
        store.promote_urgent().unwrap();
        assert!(store.urgent_files().unwrap().is_empty());
        assert!(blocked.is_file());
    }

    fn damage_urgent_receipt(store: &Store) -> (String, std::path::PathBuf) {
        let file = &store.urgent_files().unwrap()[0];
        let marker: Value = store.read(file, RECORD_LIMIT).unwrap();
        let key = marker["turn"].as_str().unwrap();
        let name = turn_receipt_name(marker["identity"].as_str().unwrap(), key);
        store.initialize().unwrap();
        let receipt = store.root.join("receipts").join(name);
        platform::open_private_file(&receipt, true).unwrap();
        fs::write(&receipt, b"{").unwrap();
        (key.into(), receipt)
    }

    #[test]
    fn urgent_forget_marks_the_healthy_store_despite_a_damaged_turn_receipt() {
        for offline in [false, true] {
            let (_home, local, _) = setup();
            let remote = connect_remote(&local);
            let (healthy, damaged) = if offline {
                let settings = crate::WorkerSettings::read(&local.paths).unwrap().unwrap();
                crate::WorkerSettings::replace(&local.paths, Some(&settings.offline())).unwrap();
                (&local, &remote)
            } else {
                (&remote, &local)
            };
            urgent_forget(healthy, "pair");
            let (key, receipt) = damage_urgent_receipt(damaged);
            assert!(local.promote_urgent().is_err());
            assert!(healthy.forget_path(&key).is_file(), "offline={offline}");
            assert!(remote.outgoing(&key).is_file());
            assert!(local.has_receipt(&key, "persona/forgotten").unwrap());
            assert_eq!(local.urgent_files().unwrap().len(), 1);
            fs::remove_file(receipt).unwrap();
            local.promote_urgent().unwrap();
            assert!(damaged.forget_path(&key).is_file());
            assert!(local.urgent_files().unwrap().is_empty());
        }
    }

    #[test]
    fn urgent_failure_does_not_block_unrelated_expiry_or_delivery() {
        let (_home, local, _) = setup();
        let remote = connect_remote(&local);
        forget(&remote, "ready").unwrap();
        let ready = remote.next_remote_key(None).unwrap().unwrap();
        let path = remote.forget_path(&ready);
        let mut record = remote.read_forget(&path).unwrap().unwrap();
        record.inputs.insert(Uuid::new_v4(), Uuid::new_v4());
        remote.write(&path, &record).unwrap();
        urgent_forget(&remote, "blocked");
        let (blocked, _) = damage_urgent_receipt(&remote);
        let mut sent = Vec::new();
        assert!(
            remote
                .expire_forgotten_turns(record.expires_at, |turn| {
                    sent.push(turn.turn.clone());
                    Ok(())
                })
                .unwrap()
        );
        assert_eq!(sent, std::slice::from_ref(&ready));
        assert!(
            remote
                .expire_forgotten_turns(record.expires_at + 1, |_| panic!())
                .is_err()
        );
        assert!(path.with_extension("expired").exists());
        let registration = remote.registration.as_deref().unwrap();
        assert!(
            remote
                .start_remote_delivery(&blocked, registration)
                .is_err()
        );
        assert!(matches!(
            remote.start_remote_delivery(&ready, registration).unwrap(),
            Some(remote_persona::Delivery::Cancel)
        ));
        assert_eq!(remote.urgent_files().unwrap().len(), 1);
    }

    #[test]
    fn urgent_forget_after_switch_marks_local_without_recreating_a_departed_queue() {
        for leave in [false, true] {
            let (_home, local, _) = setup();
            let remote = connect_remote(&local);
            let settings = crate::WorkerSettings::read(&local.paths).unwrap().unwrap();
            let snapshot = if leave {
                remote.prepare_leave()
            } else {
                remote.prepare_switch()
            }
            .unwrap();
            let next = (!leave).then(|| settings.offline());
            remote
                .change_destination(&settings, next.as_ref(), &snapshot, false)
                .unwrap();
            drop(snapshot);
            // The Hook retained its online destination while the switch committed.
            urgent_forget(&remote, "late");
            local.promote_urgent().unwrap();
            assert_eq!(
                local
                    .enqueue_stop_only("claude-code", "session", "late")
                    .unwrap()["forgotten"],
                true
            );
            assert_eq!(remote.root.exists(), !leave);
            if !leave {
                let key = remote.next_remote_key(None).unwrap().unwrap();
                assert!(remote.forget_path(&key).exists());
            }
        }
    }

    #[test]
    fn urgent_forget_stays_bound_to_the_original_online_or_offline_registration() {
        for offline in [true, false] {
            let (_home, local, _) = setup();
            let original = connect_remote(&local);
            original.initialize().unwrap();
            let destination = if offline {
                let settings = crate::WorkerSettings::read(&local.paths).unwrap().unwrap();
                crate::WorkerSettings::replace(&local.paths, Some(&settings.offline())).unwrap();
                &local
            } else {
                &original
            };
            urgent_forget(destination, "pair");
            let replacement = connect_remote(&local);
            assert_eq!(replacement.pending_forgets().unwrap(), 1);
            assert!(replacement.prepare_leave().unwrap().pending.empty());
            assert_eq!(original.pending_persona_forgets().unwrap(), 1);
            assert_eq!(replacement.pending_persona_forgets().unwrap(), 0);
            let key = original.next_remote_key(None).unwrap().unwrap();
            assert!(destination.forget_path(&key).exists());
            assert!(!replacement.forget_path(&key).exists());
            assert!(local.urgent_files().unwrap().is_empty());
        }
    }

    #[test]
    fn offline_persona_receipt_does_not_suppress_a_later_cancel() {
        let (_home, local, _) = setup();
        let remote = connect_remote(&local);
        let settings = crate::WorkerSettings::read(&local.paths).unwrap().unwrap();
        crate::WorkerSettings::replace(&local.paths, Some(&settings.offline())).unwrap();
        assert!(!remote.root.exists());
        forget(&local, "first").unwrap();
        let key = remote.next_remote_key(None).unwrap().unwrap();
        remote.acknowledge_remote(&key, true).unwrap();
        {
            let _lock = remote.lock().unwrap();
            remote.finish_locked(&key, "offline").unwrap();
        }
        forget(&local, "first").unwrap();
        assert_eq!(remote.next_remote_key(None).unwrap(), Some(key.clone()));
        remote.acknowledge_remote(&key, true).unwrap();
        forget(&local, "first").unwrap();
        assert!(remote.next_remote_key(None).unwrap().is_none());
    }

    fn corrupt_remote_record(store: &Store, path: &Path) {
        let _lock = store.lock().unwrap();
        platform::ensure_private_directory(&store.root.join("persona")).unwrap();
        platform::ensure_private_directory(path.parent().unwrap()).unwrap();
        persist_json(path, &json!({"prompt":"private question"})).unwrap();
    }

    #[test]
    fn quarantined_remote_outbox_expires_after_a_day_or_immediately_on_forget() {
        let (_home, local, _) = setup();
        let store = connect_remote(&local);
        let registration = store.registration.as_deref().unwrap();
        let quarantine = |key: &str| {
            let path = store.outgoing(key);
            corrupt_remote_record(&store, &path);
            assert!(
                store
                    .start_remote_delivery(key, registration)
                    .unwrap()
                    .is_none()
            );
            assert!(!path.exists());
            let invalid = path.with_extension("invalid");
            assert!(invalid.is_file());
            invalid
        };
        let key = "a".repeat(64);
        let forgotten = quarantine(&key);
        let expired = quarantine(&"b".repeat(64));
        {
            let _lock = store.lock().unwrap();
            store.forget_remote_locked(&key).unwrap();
        }
        assert!(!forgotten.exists());
        let modified = chrono::DateTime::<chrono::Utc>::from(
            fs::metadata(&expired).unwrap().modified().unwrap(),
        )
        .timestamp_millis();
        store
            .cleanup_old_turns(modified + TURN_RETENTION_MS - 1)
            .unwrap();
        assert!(expired.is_file());
        store
            .cleanup_old_turns(modified + TURN_RETENTION_MS + 1)
            .unwrap();
        assert!(!expired.exists());
    }

    #[test]
    fn corrupt_remote_pending_does_not_block_delivery_stop_or_forget() {
        let (_home, local, _, input) = fixture();
        let store = connect_remote(&local);
        let prepared = prepared(
            &store,
            Host::ClaudeCode,
            "fixture",
            input["cwd"].as_str().unwrap(),
            &input,
        )
        .unwrap()
        .unwrap();
        let key = &prepared.turn;
        let path = store.persona_path(key);
        let invalid = path.with_extension("invalid");
        corrupt_remote_record(&store, &path);
        let receipt = store
            .begin_delivery(&prepared, "first", 0)
            .unwrap()
            .unwrap();
        assert!(!receipt.persona_bound);
        assert!(!path.exists() && invalid.is_file());

        let stop = json!({"cwd":store.paths.home,"hook_event_name":"Stop",
            "session_id":input["session_id"],"turn_id":input["turn_id"],"last_assistant_message":"answer"});
        let event = capture_event(Host::ClaudeCode, &stop).unwrap().unwrap();
        corrupt_remote_record(&store, &path);
        assert!(!store.stage_remote_stop(&event).unwrap());
        assert!(!path.exists() && invalid.is_file());

        corrupt_remote_record(&store, &path);
        let _lock = store.lock().unwrap();
        store.forget_remote_locked(key).unwrap();
        assert!(store.has_receipt(key, "persona/forgotten").unwrap());
        assert!(!path.exists() && !invalid.exists());
    }

    #[test]
    fn remote_confirmation_survives_flush_boundary_but_not_a_backward_clock_jump() {
        let (_home, local, _) = setup();
        let store = connect_remote(&local);
        store
            .stage_policy(
                store.registration.as_deref().unwrap(),
                &Policy {
                    persona_generation: Some(Uuid::new_v4()),
                    scopes: vec![],
                },
            )
            .unwrap();
        for (turn, flushed) in [("flushed", true), ("clock-jump", false)] {
            let input = json!({"cwd":store.paths.home,"hook_event_name":"UserPromptSubmit",
                "session_id":"session","turn_id":turn,"prompt":"question"});
            let event = capture_event(Host::ClaudeCode, &input).unwrap().unwrap();
            let request = store.begin_remote_prompt(&event).unwrap().unwrap();
            let path = store.persona_path(&request.key);
            if flushed {
                // The output was flushed before the deadline, but confirmation
                // only took the queue lock after it.
                let mut record: Value = store.read(&path, RECORD_LIMIT).unwrap();
                record["state"]["Waiting"]["deadline"] = json!(0);
                store.write(&path, &record).unwrap();
            } else {
                let _lock = store.lock().unwrap();
                assert_eq!(store.remote_link(&request.key, 0).unwrap(), Some(false));
                assert!(!path.exists());
            }
            assert_eq!(
                store
                    .finish_remote_context(request, Some(Uuid::new_v4()))
                    .unwrap(),
                flushed
            );
        }
    }

    #[test]
    fn remote_forget_before_prompt_blocks_offline_replay_only_for_enabled_selection() {
        let (home, store, _) = setup();
        let remote = connect_remote(&store);
        forget(&remote, "selected").unwrap();
        config::select_persona(&store.paths, None);
        forget(&remote, "unselected").unwrap();
        config::select_persona(&store.paths, Some("mira"));
        let dirs = crate::platform::directories::DirectoryStore::for_home(home.path()).unwrap();
        let revision = dirs
            .upsert(None, home.path(), false, &Default::default())
            .unwrap();
        forget(&remote, "disabled").unwrap();

        crate::WorkerSettings::replace(&store.paths, None).unwrap();
        dirs.upsert(Some(&revision), home.path(), true, &Default::default())
            .unwrap();
        assert!(matches!(
            stage(&store, "selected", "UserPromptSubmit"),
            Action::None
        ));
        for turn in ["unselected", "disabled"] {
            prompt(&store, turn);
        }
    }

    #[test]
    fn remote_forget_suppresses_a_local_turn_but_keeps_started_pairs() {
        let (_home, store, binding) = setup();
        let key = prompt(&store, "one");
        let started = prompt(&store, "two");
        stage(&store, "two", "Stop");
        store
            .persona_pair(&started, Some(&binding))
            .unwrap()
            .unwrap();
        let remote = connect_remote(&store);
        forget(&remote, "one").unwrap();
        forget(&remote, "two").unwrap();
        crate::WorkerSettings::replace(&store.paths, None).unwrap();
        assert!(matches!(stage(&store, "one", "Stop"), Action::None));
        assert!(matches!(
            stage(&store, "one", "UserPromptSubmit"),
            Action::None
        ));
        assert!(store.persona_pair(&key, None).unwrap().is_none());
        assert!(store.persona_pair(&started, None).unwrap().is_some());
    }

    #[test]
    fn work_only_forget_leaves_persona_storage_absent() {
        let (_home, store, _, _) = fixture();
        forget(&store, "work-only").unwrap();
        assert!(!store.root.join("persona").exists());
    }

    #[test]
    fn broken_work_receipt_cannot_prevent_persona_forget() {
        let (_home, store, _) = setup();
        let key = prompt(&store, "one");
        let identity = capture_keys(&store.keys).unwrap().session_digest("session");
        let name = turn_receipt_name(&identity, &key);
        let receipt = store.root.join("receipts").join(name);
        platform::open_private_file(&receipt, true).unwrap();
        fs::write(receipt, b"{").unwrap();
        assert!(forget(&store, "one").is_err());
        assert!(store.persona_keys().unwrap().next().is_none());
        assert!(matches!(
            stage(&store, "one", "UserPromptSubmit"),
            Action::None
        ));
    }

    #[test]
    fn expired_broken_work_receipt_does_not_stop_retention() {
        let (_home, store, binding) = setup();
        let key = prompt(&store, "expired");
        let bad = prompt(&store, "bad");
        let done = prompt(&store, "done");
        let identity = capture_keys(&store.keys).unwrap().session_digest("session");
        store.complete_persona(&done, &identity, &binding).unwrap();
        let receipt = store
            .root
            .join("receipts")
            .join(turn_receipt_name(&identity, &key));
        platform::open_private_file(&receipt, true).unwrap();
        fs::write(&receipt, b"{").unwrap();
        let pending = store.persona_path(&bad);
        fs::write(&pending, b"{").unwrap();
        forget(&store, "early").unwrap();
        let later = chrono::Utc::now().timestamp_millis() + 2 * TURN_RETENTION_MS;
        store.expire_forgotten_turns(later, |_| Ok(())).unwrap();
        store.cleanup_old_turns(later).unwrap();
        assert!(!receipt.exists());
        assert!(!pending.with_extension("invalid").exists());
        assert!(!store.persona_path(&key).exists());
        assert!(
            !store
                .root
                .join(format!("persona/receipts/{done}.json"))
                .exists()
        );
        assert!(
            fs::read_dir(store.root.join("forget"))
                .unwrap()
                .next()
                .is_none()
        );
    }

    #[test]
    fn quarantined_turns_expire_after_a_day_or_immediately_on_forget() {
        let (_home, store, _) = setup();
        let quarantine = |turn| {
            let key = prompt(&store, turn);
            let path = store.persona_path(&key);
            fs::write(&path, b"{").unwrap();
            assert!(store.persona_pair(&key, None).unwrap().is_none());
            path.with_extension("invalid")
        };
        let expired = quarantine("expired");
        let forgotten = quarantine("forgotten");
        let modified = chrono::DateTime::<chrono::Utc>::from(
            fs::metadata(&expired).unwrap().modified().unwrap(),
        )
        .timestamp_millis();
        store
            .cleanup_old_turns(modified + TURN_RETENTION_MS - 1)
            .unwrap();
        assert!(expired.is_file() && forgotten.is_file());
        // Quarantine must remain discoverable even after persona off.
        config::select_persona(&store.paths, None);
        forget(&store, "forgotten").unwrap();
        assert!(!forgotten.exists());
        assert!(expired.is_file());
        store
            .cleanup_old_turns(modified + TURN_RETENTION_MS + 1)
            .unwrap();
        assert!(!expired.exists());
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_pending_does_not_stop_retention() {
        use std::os::unix::fs::PermissionsExt;
        let (_home, store, _) = setup();
        prompt(&store, "one");
        prompt(&store, "two");
        let mut entries = store.persona_keys().unwrap().map(Result::unwrap);
        let denied = store.persona_path(&entries.next().unwrap());
        let other = store.persona_path(&entries.next().unwrap());
        fs::set_permissions(&denied, fs::Permissions::from_mode(0o644)).unwrap();
        let later = chrono::Utc::now().timestamp_millis() + TURN_RETENTION_MS + 1000;
        let error = store.cleanup_old_turns(later).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(denied.is_file());
        assert!(!other.exists());
    }

    #[test]
    fn retention_expires_only_interrupted_prompts_and_ordinary_receipts() {
        let (_home, store, binding) = setup();
        prompt(&store, "interrupted");
        let waiting = prompt(&store, "waiting");
        stage(&store, "waiting", "Stop");
        let done = prompt(&store, "done");
        let identity = capture_keys(&store.keys).unwrap().session_digest("session");
        store.complete_persona(&done, &identity, &binding).unwrap();
        let receipt = store.root.join(format!("persona/receipts/{done}.json"));
        let started = prompt(&store, "started");
        stage(&store, "started", "Stop");
        store
            .persona_pair(&started, Some(&binding))
            .unwrap()
            .unwrap();
        forget(&store, "started").unwrap();
        let now = chrono::Utc::now().timestamp_millis();
        store.cleanup_old_turns(now).unwrap();
        assert!(receipt.exists());
        assert_eq!(store.persona_keys().unwrap().count(), 3);
        store
            .cleanup_old_turns(now + 2 * TURN_RETENTION_MS)
            .unwrap();
        assert!(!receipt.exists());
        assert_eq!(store.persona_keys().unwrap().count(), 2);
        assert!(store.persona_pair(&waiting, None).unwrap().is_some());
        assert!(store.persona_pair(&started, None).unwrap().is_some());
    }
}

#[test]
fn interrupted_bundle_replacement_blocks_hooks_even_after_lock_release() {
    let (_home, store, hello, input) = fixture();
    platform::ensure_private_directory(&store.root.join("forget")).unwrap();
    let dir = store.paths.bundle_replacement();
    {
        let _queue = store.lock().unwrap();
        platform::ensure_private_directory(&dir).unwrap();
    }
    for marker in [None, Some("pending.json"), Some("committed")] {
        if let Some(name) = marker {
            fs::write(dir.join(name), b"interrupted").unwrap();
        }
        let error = enqueue(&store, Host::Codex, &hello, &input).unwrap_err();
        assert_eq!(error.to_string(), "CAPTURE_QUEUE_BUSY");
        assert!(store.enqueue_stop_only("codex", "external", "one").is_err());
        assert!(
            store
                .record_rejection("codex", RejectionReason::InvalidEvent, 1)
                .is_err()
        );
        assert_eq!(fs::read_dir(store.root.join("pending")).unwrap().count(), 0);
        assert!(!store.shared.join("rejections.json").exists());
    }
    fs::remove_dir_all(dir).unwrap();
    assert_eq!(
        enqueue(&store, Host::Codex, &hello, &input).unwrap()["status"],
        "queued"
    );
}
