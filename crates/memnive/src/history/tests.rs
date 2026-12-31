use super::*;
use serde_json::{Value, json};
use std::fmt::Write as _;
use std::fs;
use std::path::Path;
fn keys() -> chunks::Keys {
    chunks::Keys {
        fingerprint: [0x31; 32],
        redaction: [0x42; 32],
    }
}

#[test]
fn forget_projection_recognizes_only_completed_forget_calls() {
    let parser = parser::HistoryParser::new().unwrap();
    let unsupported = json!({"kind":"issue","reason":"RECORD_UNSUPPORTED"});
    let check = |row: Value, expected: &Value| {
        let bytes = serde_json::to_vec(&row).unwrap();
        let native = projection::project(&bytes);
        assert_eq!(serde_json::to_value(&native).unwrap(), *expected);
        assert_eq!(parser.parse(&bytes).unwrap(), native);
    };
    check(
        completed_call("session", "turn", "memnive", "memory_forget"),
        &json!({"kind":"forget","thread":"session","turn":"turn"}),
    );
    for tool in ["forget_search", "forget"] {
        check(
            completed_call("session", "turn", "psynive", tool),
            &json!({"kind":"forget","thread":"session","turn":"turn"}),
        );
        check(
            completed_call("session", "turn", "other", tool),
            &unsupported,
        );
    }
    check(
        completed_call("session", "turn", "other", "memory_forget"),
        &unsupported,
    );
    check(
        completed_call("session", "turn", "memnive", "memory_read"),
        &unsupported,
    );
    check(
        json!({"type":"response_item","payload":{"type":"function_call","name":"memory_forget"}}),
        &unsupported,
    );
}

fn completed_call(thread: &str, turn: &str, server: &str, tool: &str) -> Value {
    json!({"type":"event_msg","payload":{"type":"item_completed","thread_id":thread,"turn_id":turn,
        "item":{"type":"McpToolCall","server":server,"tool":tool,"status":"failed",
                "arguments":{"mode":"preview"},"result":{"error":"example"}}}})
}

const OBSERVED: &str = "2000-01-01T00:00:00Z";
const OBSERVED_UTC: &str = "2000-01-01T00:00:00.000Z";
const COMPLETED_UTC: &str = "2000-01-01T00:00:02.123Z";
const COMPLETED: &str = "2000-01-01T09:00:02.123456+09:00";

fn started(turn: &str) -> Value {
    json!({"type":"event_msg","payload":{"type":"task_started","turn_id":turn}})
}

fn user(content: &str) -> Value {
    json!({"type":"event_msg","timestamp":OBSERVED,"payload":{"type":"user_message","message":content}})
}

fn complete(turn: &str, timestamp: &str) -> Value {
    json!({"type":"event_msg","timestamp":timestamp,"payload":{"type":"task_complete","turn_id":turn}})
}

#[test]
fn completion_projection_reads_the_record_timestamp() {
    let mut row = complete("turn", COMPLETED);
    row["payload"]["timestamp"] = json!(OBSERVED);
    let parser = parser::HistoryParser::new().unwrap();
    for timestamp in [Some(COMPLETED), None] {
        let bytes = serde_json::to_vec(&row).unwrap();
        let expected = Projection::Complete {
            turn: Some("turn".into()),
            timestamp: timestamp.map(str::to_owned),
        };
        assert_eq!(projection::project(&bytes), expected);
        assert_eq!(parser.parse(&bytes).unwrap(), expected);
        row.as_object_mut().unwrap().remove("timestamp");
    }
}

fn session(cwd: &str) -> Value {
    json!({"type":"session_meta","payload":{"id":"session","cwd":cwd,"timestamp":OBSERVED,"source":"cli","originator":"codex-tui"}})
}

fn codex_history(originator: Option<&str>) -> [Value; 4] {
    let mut metadata = session("/project");
    if let Some(originator) = originator {
        metadata["payload"]["originator"] = json!(originator);
    } else {
        metadata["payload"]
            .as_object_mut()
            .unwrap()
            .remove("originator");
    }
    [
        metadata,
        started("t"),
        user("visible conversation"),
        complete("t", COMPLETED),
    ]
}

fn append(root: &Path, rows: impl IntoIterator<Item = Value>) {
    use std::io::Write;
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(root.join("session.jsonl"))
        .unwrap();
    for row in rows {
        writeln!(file, "{row}").unwrap();
    }
}

fn reader_input(root: &Path) -> reader::Input {
    reader::Input {
        agent: crate::platform::capture_since::CaptureAgent::Codex,
        root: root.into(),
        now: 1800000000000,
        capture: Default::default(),
        keys: keys(),
    }
}

fn turn_output(root: &Path) -> Vec<Value> {
    let mut output = Vec::new();
    reader::read_fresh(
        &reader_input(root),
        &memnive_core::Cancel::default(),
        |_| Ok(true),
        |message| {
            if matches!(message["type"].as_str(), Some("event" | "chunk" | "issue"))
                || matches!(message["name"].as_str(), Some("chunks" | "media"))
            {
                output.push(message);
            }
            Ok(())
        },
    )
    .unwrap();
    output
}

#[test]
fn raw_codex_messages_accept_missing_ids_but_reject_contradictions() {
    let temp = tempfile::tempdir().unwrap();
    let mut wrong_turn = user("wrong turn");
    wrong_turn["payload"]["turn_id"] = json!("other");
    let mut wrong_thread = user("wrong thread");
    wrong_thread["payload"]["thread_id"] = json!("other");
    let mut matched = user("matched");
    matched["payload"]["turn_id"] = json!("t");
    matched["payload"]["thread_id"] = json!("session");
    append(
        temp.path(),
        [
            session("/project"),
            started("t"),
            user("legacy"),
            wrong_turn,
            wrong_thread,
            matched,
            complete("t", COMPLETED),
        ],
    );
    let output = turn_output(temp.path());
    assert_eq!(
        output
            .iter()
            .filter_map(|m| m["chunk"]["content"].as_str())
            .collect::<Vec<_>>(),
        ["legacy", "matched"]
    );
    assert_eq!(
        output
            .iter()
            .filter_map(|m| m["reason"].as_str())
            .collect::<Vec<_>>(),
        ["TURN_INVALID", "TURN_INVALID"]
    );
}

#[test]
fn codex_history_skips_claude_code_delegations_as_child_tasks() {
    let root = tempfile::tempdir().unwrap();
    append(root.path(), codex_history(Some("Claude Code")));

    let output = turn_output(root.path());
    assert_eq!(
        output
            .iter()
            .filter(|message| message["type"] == "issue")
            .map(|message| message["reason"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["CHILD_TASK"]
    );
    assert!(!output.iter().any(|message| message["type"] == "chunk"));
}

#[test]
fn codex_history_imports_missing_originators() {
    let root = tempfile::tempdir().unwrap();
    append(root.path(), codex_history(None));

    let output = turn_output(root.path());
    assert!(output.iter().any(|message| {
        message["type"] == "chunk" && message["chunk"]["content"] == "visible conversation"
    }));
}

fn jsonl(rows: impl IntoIterator<Item = Value>) -> String {
    let mut text = String::new();
    for row in rows {
        writeln!(text, "{row}").unwrap();
    }
    text
}

fn compress_history(text: &str) -> Vec<u8> {
    use ruzstd::encoding::{CompressionLevel, compress_to_vec};
    compress_to_vec(text.as_bytes(), CompressionLevel::Fastest)
}

#[test]
fn codex_zstd_matches_plain_history_on_import() {
    let mut rows = codex_history(Some("codex-tui"));
    let content = "visible conversation. ".repeat(64) + "end";
    rows[2] = user(&content);
    let complete = jsonl(rows);
    let text = format!("{complete}partial final record");
    let compressed = compress_history(&text);
    assert!(compressed.len() < complete.len());
    let plain = tempfile::tempdir().unwrap();
    let archived = tempfile::tempdir().unwrap();
    fs::write(plain.path().join("rollout-session.jsonl"), &text).unwrap();
    fs::write(
        archived.path().join("rollout-session.jsonl.zst"),
        compressed,
    )
    .unwrap();

    let read = |root: &Path| {
        let mut messages = Vec::new();
        reader::read_fresh(
            &reader_input(root),
            &memnive_core::Cancel::default(),
            |_| Ok(true),
            |message| {
                assert_ne!(message["type"], "issue", "unexpected issue: {message}");
                messages.push(message);
                Ok(())
            },
        )
        .unwrap();
        messages
    };
    let messages = read(archived.path());
    assert_eq!(messages, read(plain.path()));
    for name in ["bytes", "processedBytes"] {
        assert!(
            messages
                .iter()
                .any(|m| m["name"] == name && m["amount"] == complete.len())
        );
    }
    assert!(messages.iter().any(|m| m["chunk"]["content"] == content));
}

#[test]
fn listing_and_unselected_import_verify_only_the_compressed_header() {
    let root = tempfile::tempdir().unwrap();
    let header = jsonl([session("/project")]);
    let mut archive = compress_history(&header);
    archive.extend_from_slice(&[0x28, 0xb5]); // Truncated second frame.
    fs::write(root.path().join("history.jsonl.zst"), archive).unwrap();

    for mode in [
        reader::ReadMode::List,
        reader::ReadMode::Import(&|_| Ok(false)),
    ] {
        let mut output = Vec::new();
        reader::read_inner(
            &reader_input(root.path()),
            mode,
            1,
            || Ok(()),
            |message| {
                output.push(message);
                Ok(())
            },
        )
        .unwrap();
        assert!(
            output
                .iter()
                .all(|m| m["type"] != "issue" && m["type"] != "file")
        );
        assert!(
            output
                .iter()
                .any(|m| m["name"] == "processedBytes" && m["amount"] == header.len())
        );
        assert_eq!(
            output
                .iter()
                .any(|m| m["type"] == "session" && m["directory"] == "/project"),
            matches!(mode, reader::ReadMode::List)
        );
    }
    assert_eq!(turn_output(root.path())[0]["reason"], "FILE_INVALID");
}

#[test]
fn codex_zstd_reads_records_across_frames_and_rejects_a_truncated_tail() {
    let root = tempfile::tempdir().unwrap();
    let text = jsonl(codex_history(Some("codex-tui")));
    let split = text.find("visible conversation").unwrap() + 3;
    let mut archive = compress_history(&text[..split]);
    // A skippable frame contains an opaque length-delimited payload.
    archive.extend_from_slice(&[0x50, 0x2a, 0x4d, 0x18, 2, 0, 0, 0, 42, 43]);
    archive.extend(compress_history(&text[split..]));
    let path = root.path().join("history.jsonl.zst");
    fs::write(&path, &archive).unwrap();
    let messages = turn_output(root.path());
    assert!(messages.iter().all(|m| m["type"] != "issue"));
    assert_eq!(messages.iter().filter(|m| m["type"] == "event").count(), 1);
    assert!(
        messages
            .iter()
            .any(|m| m["chunk"]["content"] == "visible conversation")
    );
    archive.extend_from_slice(&[0x28, 0xb5]);
    fs::write(path, archive).unwrap();
    let output = turn_output(root.path());
    assert_eq!(output.len(), 1);
    assert_eq!(output[0]["reason"], "FILE_INVALID");
}

#[test]
fn codex_zstd_invalid_files_allow_the_next_history_to_be_read() {
    let root = tempfile::tempdir().unwrap();
    let rows = codex_history(Some("codex-tui"));
    let frame = compress_history(&jsonl(rows));
    let mut oversized_window = frame.clone();
    // The window descriptor follows the frame descriptor; exponent 14 requests 16 MiB.
    oversized_window[5] = 14 << 3;
    // A valid header must not let a later frame bypass the body limit.
    let [header, start, prompt, end] = codex_history(None);
    let mut body = compress_history(&jsonl([start, prompt, end]));
    body[5] = 14 << 3;
    let oversized_body = [compress_history(&jsonl([header])), body].concat();
    for (name, data) in [
        ("a-invalid.jsonl.zst", b"not a frame".as_slice()),
        ("b-truncated.jsonl.zst", &frame[..frame.len() / 2]),
        ("c-window.jsonl.zst", oversized_window.as_slice()),
        ("d-other.zst", frame.as_slice()),
        ("e-body.jsonl.zst", oversized_body.as_slice()),
    ] {
        fs::write(root.path().join(name), data).unwrap();
    }
    fs::write(root.path().join("rollout-healthy.jsonl.zst"), frame).unwrap();
    let output = turn_output(root.path());
    let issues: Vec<_> = output.iter().filter_map(|m| m["reason"].as_str()).collect();
    assert_eq!(issues, ["FILE_INVALID"; 5]);
    assert!(
        output
            .iter()
            .any(|m| m["chunk"]["content"] == "visible conversation")
    );
}

#[test]
fn capture_cutoff_uses_completion_instant_and_launch_directory() {
    use crate::platform::{
        capture_since::{CaptureAgent, CaptureSnapshot, CaptureUpdate},
        directories::{CodexDirectoryStore, match_key},
    };
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let root = home.join("sessions");
    let project = home.join("project");
    fs::create_dir(&root).unwrap();
    fs::create_dir(&project).unwrap();
    let context = |cwd: &Path| json!({"type":"turn_context","payload":{"cwd":cwd}});
    append(
        &root,
        [
            session(project.to_str().unwrap()),
            started("early"),
            user("before"),
            complete("early", "2000-01-01T00:00:02.123455Z"),
            started("equal"),
            user("at boundary"),
            complete("equal", COMPLETED),
            context(home),
            started("mixed"),
            user("outside first"),
            context(&project),
            user("inside"),
            context(home),
            user("outside again"),
            complete("mixed", "2000-01-01T00:00:02.123457Z"),
            started("unconfigured"),
            user("outside"),
            complete("unconfigured", COMPLETED),
        ],
    );
    CodexDirectoryStore::for_home(home)
        .unwrap()
        .record(&project)
        .unwrap();
    for recorded in [false, true] {
        if recorded {
            CaptureUpdate::prepare(home, &[CaptureAgent::Codex], &match_key(&project).unwrap())
                .unwrap()
                .record(Some("2000-01-01T00:00:02.123456Z".parse().unwrap()))
                .unwrap();
        }
        let mut input = reader_input(&root);
        input.capture = CaptureSnapshot::read(home, &[CaptureAgent::Codex]).unwrap();
        let mut issues = Vec::new();
        let mut chunks = Vec::new();
        let mut events = 0;
        reader::read_fresh(
            &input,
            &memnive_core::Cancel::default(),
            |_| Ok(true),
            |message| {
                match message["type"].as_str() {
                    Some("issue") => issues.push(message["reason"].clone()),
                    Some("event") => events += 1,
                    Some("chunk") => chunks.push(message["chunk"]["content"].clone()),
                    _ => {}
                }
                Ok(())
            },
        )
        .unwrap();
        if recorded {
            assert_eq!(issues, ["AFTER_CAPTURE_START"; 3]);
            assert_eq!(events, 1);
            assert_eq!(chunks, ["before"]);
        } else {
            assert!(issues.is_empty());
            assert_eq!(events, 6);
        }
    }
}

#[test]
fn incomplete_turn_then_appended_forget_never_publishes_messages() {
    let root = tempfile::tempdir().unwrap();
    append(
        root.path(),
        [session("/project"), started("t"), user("private")],
    );
    let assert_only_issue = |reason: &str| {
        let output = turn_output(root.path());
        assert_eq!(output.len(), 1, "{output:?}");
        assert_eq!(output[0]["reason"], reason);
    };
    assert_only_issue("TURN_INCOMPLETE");
    append(
        root.path(),
        [
            completed_call("session", "t", "memnive", "memory_forget"),
            complete("t", COMPLETED),
        ],
    );
    assert_only_issue("FORGET_TURN");
}

#[test]
fn interrupted_turn_is_discarded_and_next_turn_keeps_its_completion_time() {
    let root = tempfile::tempdir().unwrap();
    append(
        root.path(),
        [
            session("/abandoned"),
            started("old"),
            user("interrupted"),
            started("new"),
            json!({"type":"turn_context","payload":{"cwd":"/kept"}}),
            user("kept"),
            complete("new", COMPLETED),
        ],
    );
    let output = turn_output(root.path());
    let types: Vec<_> = output.iter().map(|m| m["type"].as_str().unwrap()).collect();
    assert_eq!(types, ["issue", "chunk", "count", "count", "event"]);
    assert_eq!(output[0]["reason"], "TURN_INCOMPLETE");
    assert_eq!(output[1]["directory"], "/abandoned");
    assert_eq!(output[1]["chunk"]["content"], "kept");
    assert_eq!(output[1]["observedAt"], OBSERVED_UTC);
    assert_eq!(output[1]["completedAt"], COMPLETED_UTC);
    assert_eq!(output[4]["completedAt"], COMPLETED);
}

#[test]
fn invalid_completion_timestamp_discards_all_messages() {
    let root = tempfile::tempdir().unwrap();
    append(
        root.path(),
        [
            session("/project"),
            started("t"),
            user("a"),
            user("b"),
            complete("t", "invalid"),
        ],
    );
    let output = turn_output(root.path());
    assert_eq!(output.len(), 1, "{output:?}");
    assert_eq!(output[0]["reason"], "TIMESTAMP_INVALID");
}

#[test]
fn import_canonicalizes_timestamps_and_normalizes_nul_before_import_deduplication() {
    let root = tempfile::tempdir().unwrap();
    let mut message = user("before\0after");
    message["timestamp"] = json!("2000-01-01t09:00:00.12345678901+09:00");
    append(
        root.path(),
        [
            session("/project"),
            started("t"),
            message,
            complete("t", "2000-01-01t00:00:02z"),
        ],
    );
    let expected = chunks::prepare(&keys(), "codex", "session", "t", "user", "before�after");
    let output = turn_output(root.path());
    let event = output.iter().find(|m| m["type"] == "event").unwrap();
    assert_eq!(event["event"], expected[0].event);
    assert_eq!(event["observedAt"], "2000-01-01t09:00:00.12345678901+09:00");
    assert_eq!(event["completedAt"], "2000-01-01t00:00:02z");
    let chunk = output.iter().find(|m| m["type"] == "chunk").unwrap();
    assert_eq!(chunk["observedAt"], "2000-01-01T00:00:00.123Z");
    assert_eq!(chunk["completedAt"], "2000-01-01T00:00:02.000Z");
    assert_eq!(chunk["chunk"]["event"], event["event"]);
    assert_eq!(chunk["chunk"]["content"], "before�after");
    assert_eq!(chunk["chunk"]["contentHash"], expected[0].content_hash);
}

#[test]
fn oversized_turn_discards_every_message_and_reports_once() {
    let root = tempfile::tempdir().unwrap();
    append(root.path(), [session("/project"), started("large")]);
    let content = "a ".repeat(256 * 1024);
    append(root.path(), (0..17).map(|_| user(&content)));
    append(root.path(), [complete("large", COMPLETED)]);
    let output = turn_output(root.path());
    assert_eq!(output.len(), 1);
    assert_eq!(output[0]["reason"], "EVENT_FRAME_TOO_LARGE");
}

#[test]
fn forget_turn_messages_are_skipped_in_import() {
    let root = tempfile::tempdir().unwrap();
    let observed = "2000-01-01T00:00:00Z";
    let rows = [
        session("/forgotten"),
        started("forgotten"),
        user("forget request"),
        completed_call("session", "forgotten", "memnive", "memory_forget"),
        json!({"type":"event_msg","timestamp":observed,"payload":{"type":"item_completed","thread_id":"session","turn_id":"forgotten",
            "item":{"type":"AgentMessage","phase":"final_answer","content":[{"type":"text","text":"forget reply"}]}}}),
        complete("forgotten", COMPLETED),
        started("kept"),
        json!({"type":"turn_context","payload":{"cwd":"/kept"}}),
        completed_call("other", "kept", "memnive", "memory_forget"),
        completed_call("session", "kept", "other", "memory_forget"),
        completed_call("session", "kept", "memnive", "memory_read"),
        user("kept message"),
        complete("kept", COMPLETED),
    ];
    fs::write(root.path().join("session.jsonl"), jsonl(rows)).unwrap();
    let mut issues = Vec::new();
    let mut groups = Vec::new();
    let mut chunks = Vec::new();
    let mut events = 0;
    reader::read_fresh(
        &reader_input(root.path()),
        &memnive_core::Cancel::default(),
        |_| Ok(true),
        |message| {
            match message["type"].as_str().unwrap() {
                "issue" => issues.push(message["reason"].clone()),
                "chunk" => chunks.push(message["chunk"]["content"].clone()),
                "event" => {
                    groups.push(message["directory"].clone());
                    events += 1;
                }
                _ => {}
            }
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(
        issues,
        [
            "FORGET_TURN",
            "FORGET_TURN",
            "RECORD_UNSUPPORTED",
            "RECORD_UNSUPPORTED"
        ]
    );
    assert_eq!(groups, ["/forgotten"]);
    assert_eq!(events, 1);
    assert_eq!(chunks, ["kept message"]);
}

#[test]
fn codex_final_forget_without_lf_is_included_in_the_verified_prefix() {
    let text = jsonl([
        session("/project"),
        started("safe"),
        user("safe"),
        complete("safe", COMPLETED),
        started("private"),
        user("private"),
        complete("private", COMPLETED),
        completed_call("session", "private", "memnive", "memory_forget"),
    ]);
    let text = text.trim_end();
    for (name, bytes) in [
        ("a.jsonl", text.as_bytes().to_vec()),
        ("a.jsonl.zst", compress_history(text)),
    ] {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join(name), bytes).unwrap();
        let output = turn_output(root.path());
        let chunks: Vec<_> = output
            .iter()
            .filter_map(|m| m["chunk"]["content"].as_str())
            .collect();
        assert_eq!(chunks, ["safe"], "{output:?}");
    }
}

#[test]
fn codex_oversized_final_forget_rejects_the_entire_file() {
    let mut call = completed_call("session", "private", "memnive", "memory_forget");
    call["padding"] = Value::String("x".repeat(parser::MAX_RECORD_BYTES));
    let text = jsonl([
        session("/project"),
        started("private"),
        user("private"),
        complete("private", COMPLETED),
        call,
    ]);
    for body in [text.as_str(), text.trim_end()] {
        for (name, bytes) in [
            ("a.jsonl", body.as_bytes().to_vec()),
            ("a.jsonl.zst", compress_history(body)),
        ] {
            let root = tempfile::tempdir().unwrap();
            fs::write(root.path().join(name), bytes).unwrap();
            let output = turn_output(root.path());
            assert_eq!(output.len(), 1, "{name}: {output:?}");
            assert_eq!(output[0]["reason"], "FILE_INVALID", "{name}: {output:?}");
        }
    }
}

#[test]
fn codex_forget_without_thread_or_turn_excludes_only_the_matching_turn() {
    for missing in ["thread_id", "turn_id", "both"] {
        let root = tempfile::tempdir().unwrap();
        let mut call = completed_call("session", "forgotten", "memnive", "memory_forget");
        let payload = call["payload"].as_object_mut().unwrap();
        for key in ["thread_id", "turn_id"] {
            if missing == key || missing == "both" {
                payload.remove(key);
            }
        }
        append(
            root.path(),
            [
                session("/project"),
                started("forgotten"),
                user("private"),
                call,
                user("also private"),
                complete("forgotten", COMPLETED),
                started("safe"),
                user("safe"),
                complete("safe", COMPLETED),
            ],
        );
        let output = turn_output(root.path());
        let chunks: Vec<_> = output
            .iter()
            .filter_map(|m| m["chunk"]["content"].as_str())
            .collect();
        assert_eq!(chunks, ["safe"], "{missing}");
    }
}

#[test]
fn codex_unattributed_forget_outside_a_turn_holds_the_file() {
    let root = tempfile::tempdir().unwrap();
    let mut call = completed_call("session", "unknown", "memnive", "memory_forget");
    call["payload"].as_object_mut().unwrap().remove("turn_id");
    append(
        root.path(),
        [
            session("/project"),
            started("a"),
            user("private"),
            complete("a", COMPLETED),
            call,
        ],
    );
    let output = turn_output(root.path());
    assert_eq!(output.len(), 1);
    assert_eq!(output[0]["reason"], "FILE_INVALID");
}

#[test]
fn unreadable_lines_exclude_open_turns_and_oversized_codex_records_hold_the_file() {
    for line in [
        "{invalid".to_owned(),
        "x".repeat(parser::MAX_RECORD_BYTES + 1),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let mut text = jsonl([session("/project"), started("a"), user("private")]);
        writeln!(text, "{line}").unwrap();
        text.push_str(&jsonl([
            user("after"),
            complete("a", COMPLETED),
            started("b"),
            user("safe"),
            complete("b", COMPLETED),
        ]));
        fs::write(temp.path().join("session.jsonl"), text).unwrap();
        let codex = turn_output(temp.path());

        let temp = tempfile::tempdir().unwrap();
        let (cwd, project) = claude_project(temp.path());
        let mut text = jsonl([json!({"cwd":cwd}), claude_user("a", "private")]);
        writeln!(text, "{line}").unwrap();
        text.push_str(&jsonl([
            claude_assistant("a", json!([{"type":"text","text":"private reply"}])),
            claude_user("b", "safe"),
            json!({"type":"system","subtype":"turn_duration","timestamp":COMPLETED}),
        ]));
        fs::write(project.join("session.jsonl"), text).unwrap();
        let claude = claude_output(temp.path(), Default::default());
        let mut outputs = vec![claude];
        if line.len() > parser::MAX_RECORD_BYTES {
            assert_eq!(codex.len(), 1);
            assert_eq!(codex[0]["reason"], "FILE_INVALID");
        } else {
            outputs.push(codex);
        }
        for output in outputs {
            let chunks: Vec<_> = output
                .iter()
                .filter_map(|m| m["chunk"]["content"].as_str())
                .collect();
            assert_eq!(chunks, ["safe"], "{output:?}");
            assert!(output.iter().any(|m| m["reason"] == "RECORD_INVALID"));
        }
    }
}

#[test]
fn reader_skips_the_turn_containing_a_guest_failure() {
    let root = tempfile::tempdir().unwrap();
    let observed = "2000-01-01T00:00:00Z";
    let start = [
        session("/synthetic"),
        json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"turn"}}),
    ];
    let message = |content| json!({"type":"event_msg","timestamp":observed,"payload":{"type":"user_message","message":content}});
    let mut text = format!("{}\n{}\n{}\n", start[0], start[1], message("before"));
    // The line fits the input limit, but deserializing its array exceeds guest memory.
    text.push_str(r#"{"type":"other","payload":{"array":["#);
    text.push_str(&"0,".repeat(3_000_000));
    writeln!(text, "0]}}}}\n{}", message("after")).unwrap();
    writeln!(text, "{}", complete("turn", COMPLETED)).unwrap();
    fs::write(root.path().join("session.jsonl"), text).unwrap();

    let mut records = 0;
    let mut output = Vec::new();
    reader::read_fresh(
        &reader_input(root.path()),
        &memnive_core::Cancel::default(),
        |_| Ok(true),
        |message| {
            match message["type"].as_str().unwrap() {
                "chunk" => output.push(message["chunk"]["content"].as_str().unwrap().to_owned()),
                "issue" => output.push(message["reason"].as_str().unwrap().to_owned()),
                "count" if message["name"] == "records" => {
                    records += message["amount"].as_u64().unwrap();
                }
                "done" => output.push("done".into()),
                _ => {}
            }
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(output, ["RECORD_INVALID", "done"]);
    assert_eq!(records, 6);
}

#[test]
fn large_chunks_split_at_utf16_boundaries_without_losing_surrogate_pairs() {
    for prefix in [1_048_574, 1_048_575, 1_048_576] {
        let content = format!(
            "{}{}🙂tail",
            "a ".repeat(prefix / 2),
            if prefix % 2 == 1 { "a" } else { "" }
        );
        let chunks = chunks::prepare(&keys(), "codex", "session", "turn", "user", &content);
        assert_eq!(chunks.len(), 2);
        assert_eq!(
            chunks
                .iter()
                .map(|chunk| chunk.content.as_str())
                .collect::<String>(),
            content
        );
        for (index, chunk) in chunks.iter().enumerate() {
            assert_eq!((chunk.index, chunk.total), (index, 2));
            assert!(chunk.content.encode_utf16().count() <= 1_048_576);
            assert_eq!(chunk.event, chunks[0].event);
            assert_eq!(chunk.session, chunks[0].session);
            assert_eq!(
                chunk.content_hash,
                crate::encoding::sha256_hex(&chunk.content)
            );
        }
    }
}

#[test]
fn large_reader_event_matches_its_bounded_chunks() {
    let root = tempfile::tempdir().unwrap();
    let content = format!("{}a🙂tail", "a ".repeat(524_287));
    let observed = "2000-01-01T00:00:00Z";
    let text = jsonl([
        json!({"type":"session_meta","payload":{"id":"large","cwd":"/synthetic","timestamp":observed,"source":"cli","originator":"codex-tui"}}),
        json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"turn"}}),
        json!({"type":"event_msg","timestamp":observed,"payload":{"type":"user_message","message":content}}),
        complete("turn", COMPLETED),
    ]);
    fs::write(root.path().join("session.jsonl"), text).unwrap();
    let mut saved = Vec::<chunks::Chunk>::new();
    let mut event = Value::Null;
    reader::read_fresh(
        &reader_input(root.path()),
        &memnive_core::Cancel::default(),
        |_| Ok(true),
        |message| {
            match message["type"].as_str().unwrap() {
                "chunk" => saved.push(serde_json::from_value(message["chunk"].clone()).unwrap()),
                "event" => event = message,
                "issue" => panic!("unexpected issue: {message}"),
                _ => {}
            }
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(saved.len(), 2);
    assert_eq!(event["chunks"], 2);
    assert_eq!(event["session"], saved[0].session);
    assert_eq!(event["event"], saved[0].event);
    assert!(event.get("content").is_none());
    assert!(
        saved
            .iter()
            .all(|chunk| chunk.content.encode_utf16().count() <= 1_048_576)
    );
    assert_eq!(
        saved
            .into_iter()
            .map(|chunk| chunk.content)
            .collect::<String>(),
        content
    );
}
#[test]
fn reader_messages_preserve_projection_with_whole_event_chunks() {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../../test/fixtures/rust-migration/history-reader.json"
    ))
    .unwrap();
    for case in fixture["cases"].as_array().unwrap() {
        let root = tempfile::tempdir().unwrap();
        for (name, text) in case["files"].as_object().unwrap() {
            for line in text.as_str().unwrap().lines() {
                assert_eq!(
                    parser::HistoryParser::new()
                        .unwrap()
                        .parse(line.as_bytes())
                        .unwrap(),
                    projection::project(line.as_bytes())
                );
            }
            let path = root.path().join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text.as_str().unwrap()).unwrap();
        }
        let mut messages = Vec::new();
        let result = reader::read_inner(
            &reader::Input {
                agent: crate::platform::capture_since::CaptureAgent::Codex,
                root: root.path().to_owned(),
                now: fixture["now"].as_i64().unwrap(),
                capture: Default::default(),
                keys: keys(),
            },
            reader::ReadMode::Import(&|_| Ok(true)),
            1,
            || Ok(()),
            |mut message| {
                if message["type"] == "chunk" {
                    let chunk = &mut message["chunk"];
                    let body = chunk.as_object_mut().unwrap().remove("content").unwrap();
                    assert_eq!(
                        chunk["contentHash"],
                        crate::encoding::sha256_hex(body.as_str().unwrap())
                    );
                }
                messages.push(message);
                Ok(())
            },
        );
        assert_eq!(
            &messages,
            case["messages"].as_array().unwrap(),
            "{}",
            case["name"]
        );
        assert_eq!(
            result.err().map(Value::String),
            case.get("error").cloned(),
            "{}",
            case["name"]
        );
    }
}
#[cfg(unix)]
#[test]
fn symlink_files_and_world_writable_roots_are_rejected() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::NamedTempFile::new().unwrap();
    symlink(outside.path(), root.path().join("session.jsonl")).unwrap();
    let mut unsafe_file = false;
    reader::read_fresh(
        &reader_input(root.path()),
        &memnive_core::Cancel::default(),
        |_| Ok(true),
        |message| {
            unsafe_file |= message["reason"] == "SOURCE_UNSAFE";
            Ok(())
        },
    )
    .unwrap();
    assert!(unsafe_file);
    fs::set_permissions(root.path(), fs::Permissions::from_mode(0o702)).unwrap();
    assert_eq!(
        reader::read_fresh(
            &reader_input(root.path()),
            &memnive_core::Cancel::default(),
            |_| Ok(true),
            |_| Ok(())
        )
        .unwrap_err(),
        "SOURCE_UNSAFE"
    );
}

#[cfg(unix)]
#[test]
fn discovery_skips_unsafe_directories_and_entries_that_disappear() {
    use std::os::unix::fs::PermissionsExt;

    let root = tempfile::tempdir().unwrap();
    let unsafe_dir = root.path().join("a-unsafe");
    fs::create_dir(&unsafe_dir).unwrap();
    append(&unsafe_dir, codex_history(Some("codex-tui")));
    // A privileged runner can exercise the foreign-owner case directly.
    // Unprivileged runs trigger the same directory check with its mode bits.
    if std::os::unix::fs::MetadataExt::uid(&fs::metadata(root.path()).unwrap()) == 0 {
        std::os::unix::fs::chown(&unsafe_dir, Some(65534), None).unwrap();
    } else {
        fs::set_permissions(&unsafe_dir, fs::Permissions::from_mode(0o707)).unwrap();
    }
    let file = root.path().join("b-gone.jsonl");
    let dir = root.path().join("c-gone");
    fs::write(&file, []).unwrap();
    fs::create_dir(&dir).unwrap();
    append(root.path(), codex_history(Some("codex-tui")));

    let mut issues = Vec::new();
    let mut events = 0;
    reader::read_fresh(
        &reader_input(root.path()),
        &memnive_core::Cancel::new(),
        |_| Ok(true),
        |message| {
            if let Some(reason) = message["reason"].as_str() {
                issues.push(reason.to_owned());
                if reason == "SOURCE_UNSAFE" {
                    // Both entries are in the sorted list, but their metadata is now gone.
                    fs::remove_file(&file).unwrap();
                    fs::remove_dir(&dir).unwrap();
                }
            }
            events += usize::from(message["type"] == "event");
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(
        issues,
        ["SOURCE_UNSAFE", "SOURCE_MISSING", "SOURCE_MISSING"]
    );
    assert_eq!(events, 1);
}

fn claude_user(prompt: &str, text: &str) -> Value {
    json!({"type":"user","sessionId":"original-session","promptId":prompt,"timestamp":OBSERVED,"message":{"content":text}})
}

fn claude_command(prompt: &str, name: &str) -> Value {
    claude_user(prompt, &format!("<command-name>{name}</command-name>"))
}

fn claude_assistant(id: &str, blocks: Value) -> Value {
    let mut row = json!({"type":"assistant","sessionId":"original-session","timestamp":OBSERVED,"message":{"id":id}});
    row["message"]["content"] = blocks;
    row
}

fn parallel_files(
    root: &Path,
    agent: crate::platform::capture_since::CaptureAgent,
) -> reader::Input {
    use crate::platform::capture_since::CaptureAgent;
    let (cwd, folder) = if cfg!(windows) {
        (r"C:\project", "C--project")
    } else {
        ("/project", "-project")
    };
    let directory = root.join(folder);
    fs::create_dir(&directory).unwrap();
    for index in 0..12 {
        let question = format!("question {index}");
        let answer = format!("answer {index}");
        let rows = match agent {
            CaptureAgent::Agy => unreachable!("file reader fixture"),
            CaptureAgent::Codex => vec![
                session(cwd),
                started("t"),
                user(&question),
                user(&answer),
                complete("t", COMPLETED),
            ],
            CaptureAgent::ClaudeCode => vec![
                json!({"cwd":cwd}),
                claude_user("t", &question),
                claude_assistant("reply", json!([{"type":"text","text":answer}])),
                json!({"type":"system","subtype":"turn_duration","timestamp":COMPLETED}),
            ],
        };
        append(&directory, rows);
        fs::rename(
            directory.join("session.jsonl"),
            directory.join(format!("{index:02}.jsonl")),
        )
        .unwrap();
    }
    let mut input = reader_input(root);
    input.agent = agent;
    input
}

fn transcript(
    input: &reader::Input,
    workers: usize,
    mut reply: impl FnMut(&Value) -> reader::Result<()>,
) -> (Vec<Value>, reader::Result<()>) {
    let mut messages = Vec::new();
    let result = reader::read_inner(
        input,
        reader::ReadMode::Import(&|_| Ok(true)),
        workers,
        || Ok(()),
        |message| {
            let response = reply(&message);
            messages.push(message);
            response
        },
    );
    (messages, result)
}

// Compare file totals independently of where a serial reader streams each count.
fn per_file_output(
    messages: &[Value],
) -> (Vec<Value>, Vec<std::collections::BTreeMap<String, u64>>) {
    let mut output = Vec::new();
    let mut totals = Vec::<std::collections::BTreeMap<String, u64>>::new();
    for message in messages {
        if message["type"] == "count" {
            let name = message["name"].as_str().unwrap();
            if name == "files" {
                totals.push(Default::default());
            }
            *totals
                .last_mut()
                .unwrap()
                .entry(name.to_owned())
                .or_default() += message["amount"].as_u64().unwrap();
        } else {
            let mut message = message.clone();
            message.as_object_mut().unwrap().remove("sequence");
            output.push(message);
        }
    }
    (output, totals)
}

fn single_turn_jsonl(question: &str) -> String {
    let cwd = if cfg!(windows) {
        r"C:\project"
    } else {
        "/project"
    };
    jsonl([
        session(cwd),
        started("t"),
        user(question),
        complete("t", COMPLETED),
    ])
}

#[test]
fn oversized_history_is_skipped_without_replaying_its_valid_prefix() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("large.jsonl");
    fs::write(&path, single_turn_jsonl("must not import")).unwrap();
    fs::OpenOptions::new()
        .write(true)
        .open(path)
        .unwrap()
        .set_len(reader::MAX_EXPANDED_BYTES + 1)
        .unwrap();
    fs::write(root.path().join("small.jsonl"), single_turn_jsonl("valid")).unwrap();
    for workers in [1, 8] {
        let (messages, result) = transcript(&reader_input(root.path()), workers, |_| Ok(()));
        result.unwrap();
        assert!(
            messages
                .iter()
                .any(|m| m["reason"] == "CONVERSATION_TOO_LARGE")
        );
        let chunks: Vec<_> = messages.iter().filter(|m| m["type"] == "chunk").collect();
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0]["chunk"]["content"], "valid");
    }
}

#[test]
fn prefetch_reservations_are_held_through_replay() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let root = tempfile::tempdir().unwrap();
    let count = 3 * reader::READ_AHEAD_FILES;
    for i in 0..count {
        fs::write(
            root.path().join(format!("{i}.jsonl")),
            single_turn_jsonl("valid"),
        )
        .unwrap();
    }
    let active = AtomicUsize::new(0);
    let mut processed = 0;
    reader::read_inner(
        &reader_input(root.path()),
        reader::ReadMode::Import(&|_| {
            assert!(active.fetch_add(1, Ordering::SeqCst) < reader::READ_AHEAD_FILES);
            Ok(true)
        }),
        8,
        || Ok(()),
        |message| {
            if message["name"] == "processedFiles" {
                active.fetch_sub(1, Ordering::SeqCst);
                processed += 1;
            }
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(processed, count);
    assert_eq!(active.into_inner(), 0);
}

#[test]
fn parallel_history_matches_serial_across_read_ahead_windows() {
    use crate::platform::capture_since::CaptureAgent;
    for (agent, workers, extra_files) in [
        (CaptureAgent::Codex, 4, 0),
        (CaptureAgent::ClaudeCode, 4, 0),
        (CaptureAgent::Codex, 8, reader::READ_AHEAD_FILES),
    ] {
        let root = tempfile::tempdir().unwrap();
        let input = parallel_files(root.path(), agent);
        for index in 0..extra_files {
            let question = format!("question {index} {}", "abcd".repeat((index % 5) * 64));
            let text = single_turn_jsonl(&question);
            if index % 3 == 0 {
                fs::write(
                    root.path().join(format!("extra-{index}.jsonl.zst")),
                    compress_history(&text),
                )
                .unwrap();
            } else {
                fs::write(root.path().join(format!("extra-{index}.jsonl")), text).unwrap();
            }
        }
        let serial = transcript(&input, 1, |_| Ok(()));
        serial.1.as_ref().unwrap();
        assert_eq!(
            serial
                .0
                .iter()
                .filter(|m| m["name"] == "processedFiles")
                .count(),
            12 + extra_files
        );
        let parallel = transcript(&input, workers, |_| Ok(()));
        parallel.1.unwrap();
        assert_eq!(per_file_output(&parallel.0), per_file_output(&serial.0));
        if extra_files == 0 {
            assert_eq!(serial.0.iter().filter(|m| m["type"] == "event").count(), 24);
            assert_eq!(serial.0.iter().filter(|m| m["type"] == "chunk").count(), 24);
            for (name, expected) in [("records", 12), ("chunks", 12), ("media", 12)] {
                assert_eq!(
                    parallel.0.iter().filter(|m| m["name"] == name).count(),
                    expected
                );
            }
        }
    }
}

#[test]
fn parallel_history_exits_with_a_full_read_ahead_window() {
    use std::{
        sync::{
            atomic::{AtomicUsize, Ordering},
            mpsc,
        },
        thread,
        time::Duration,
    };

    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("0000.jsonl"),
        single_turn_jsonl("question"),
    )
    .unwrap();
    for index in 1..reader::READ_AHEAD_FILES + 8 {
        if index == reader::READ_AHEAD_FILES - 1 {
            fs::write(
                root.path().join(format!("{index:04}.jsonl")),
                format!("{}\n{}", session("/project"), "\n".repeat(4096)),
            )
            .unwrap();
        } else {
            fs::write(root.path().join(format!("{index:04}.invalid")), []).unwrap();
        }
    }
    for reason in ["CANCELLED", "READER_FAILED"] {
        let input = reader_input(root.path());
        let (finished, completion) = mpsc::channel();
        let caller_thread = thread::spawn(move || {
            let caller = thread::current().id();
            let cancel = memnive_core::Cancel::new();
            let checks = AtomicUsize::new(0);
            let (full, window) = mpsc::channel();
            let mut events = 0;
            let mut done = false;
            let result = reader::read_inner(
                &input,
                reader::ReadMode::Import(&|_| Ok(true)),
                8,
                || {
                    // Only the last file in the first window contains enough lines to reach this check.
                    if thread::current().id() != caller
                        && checks.fetch_add(1, Ordering::Relaxed) == 1024
                    {
                        full.send(()).unwrap();
                    }
                    cancel.check().map_err(|_| "CANCELLED".to_owned())
                },
                |message| {
                    if message["name"] == "files" {
                        window
                            .recv_timeout(Duration::from_secs(10))
                            .map_err(|_| "read-ahead window did not fill")?;
                    }
                    if message["type"] == "event" {
                        events += 1;
                        if reason == "CANCELLED" {
                            cancel.cancel();
                        } else {
                            return Err(reason.into());
                        }
                    }
                    done |= message["type"] == "done";
                    Ok(())
                },
            );
            finished.send((result, events, done)).unwrap();
        });
        let (result, events, done) = completion
            .recv_timeout(Duration::from_secs(30))
            .expect("read_inner did not return");
        caller_thread.join().unwrap();
        assert_eq!(events, 1);
        assert!(!done);
        assert_eq!(result.unwrap_err(), reason);
    }
}

#[test]
fn parallel_history_checks_cancellation_inside_the_parser_threads() {
    use std::{
        sync::atomic::{AtomicUsize, Ordering},
        thread,
    };
    let root = tempfile::tempdir().unwrap();
    let input = parallel_files(
        root.path(),
        crate::platform::capture_since::CaptureAgent::Codex,
    );
    let caller = thread::current().id();
    let cancel = memnive_core::Cancel::new();
    let worker_checks = AtomicUsize::new(0);
    let mut messages = Vec::new();
    let result = reader::read_inner(
        &input,
        reader::ReadMode::Import(&|_| Ok(true)),
        4,
        || {
            if thread::current().id() != caller
                && worker_checks.fetch_add(1, Ordering::Relaxed) == 8
            {
                cancel.cancel();
            }
            cancel.check().map_err(|_| "CANCELLED".to_owned())
        },
        |message| {
            messages.push(message);
            Ok(())
        },
    );
    assert_eq!(result.unwrap_err(), "CANCELLED");
    assert!(worker_checks.into_inner() > 8);
    assert!(messages.iter().all(|m| m["type"] != "done"));
}

#[test]
fn parallel_history_preserves_mid_file_issue_and_fatal_error_order() {
    use crate::platform::capture_since::CaptureAgent;
    let root = tempfile::tempdir().unwrap();
    let input = parallel_files(root.path(), CaptureAgent::Codex);
    let dir = fs::read_dir(root.path())
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let path = dir.join("01.jsonl");
    let original = fs::read(&path).unwrap();
    // This file fails metadata validation on a parser thread, before its first event.
    fs::write(dir.join("00-invalid.jsonl"), b"{}\n").unwrap();
    for fatal in [false, true] {
        let run = |workers, truncate| {
            fs::write(&path, &original).unwrap();
            let mut events = 0;
            transcript(&input, workers, |message| {
                if message["type"] == "event" {
                    events += 1;
                    if events == 3 {
                        if fatal {
                            return Err("READER_FAILED".into());
                        }
                        if truncate {
                            fs::write(&path, []).unwrap();
                        }
                    }
                }
                Ok(())
            })
        };
        let serial = run(1, false);
        // Parallel readers have already checked the prefix when the event is delivered.
        let parallel = run(4, true);
        assert_eq!(parallel.1, serial.1);
        let (parallel_output, mut parallel_counts) = per_file_output(&parallel.0);
        let (serial_output, mut serial_counts) = per_file_output(&serial.0);
        assert_eq!(parallel_output, serial_output);
        if fatal {
            // The consumer stopped in the middle of a file, before its final counts.
            parallel_counts.pop();
            serial_counts.pop();
        }
        assert_eq!(parallel_counts, serial_counts);
        let messages = &serial.0;
        assert!(messages.iter().any(|m| m["reason"] == "FILE_INVALID"));
        if fatal {
            assert_eq!(serial.1.as_ref().unwrap_err(), "READER_FAILED");
            assert_eq!(messages.last().unwrap()["type"], "event");
        } else {
            serial.1.as_ref().unwrap();
            assert_eq!(messages.last().unwrap()["type"], "done");
            let (messages, result) = run(1, true);
            result.unwrap();
            assert!(messages.iter().any(|m| m["reason"] == "SOURCE_CHANGED"));
            assert_eq!(
                messages
                    .iter()
                    .filter(|m| m["name"] == "processedFiles")
                    .count(),
                11
            );
            assert_eq!(messages.last().unwrap()["type"], "done");
        }
    }
}

#[test]
fn parallel_history_replays_partial_output_before_parser_errors() {
    use std::{
        cell::Cell,
        sync::{Condvar, Mutex},
        thread,
        time::Duration,
    };
    thread_local! { static CHECKS: Cell<usize> = const { Cell::new(0) }; }

    let root = tempfile::tempdir().unwrap();
    for (name, records) in [("a", 1), ("b", 128), ("c", 1)] {
        append(
            root.path(),
            [session("/project"), started("turn")]
                .into_iter()
                .chain((0..records).map(|_| user("text")))
                .chain([complete("turn", COMPLETED)]),
        );
        fs::rename(
            root.path().join("session.jsonl"),
            root.path().join(format!("{name}.jsonl")),
        )
        .unwrap();
    }
    let input = reader_input(root.path());
    for reason in ["SOURCE_CHANGED", "READER_FAILED"] {
        let run = |workers| {
            let caller = thread::current().id();
            let started = Mutex::new(0);
            let ready = Condvar::new();
            CHECKS.set(0);
            let mut messages = Vec::new();
            let result = reader::read_inner(
                &input,
                reader::ReadMode::Import(&|_| Ok(true)),
                workers,
                || {
                    // Only the long middle file reaches this checkpoint in its record pass.
                    if workers == 1 || thread::current().id() != caller {
                        if workers > 1 && CHECKS.get() == 0 {
                            // Each file needs a fresh check counter to inject the same error as serial.
                            let mut count = started.lock().unwrap();
                            *count += 1;
                            ready.notify_all();
                            let (_count, wait) = ready
                                .wait_timeout_while(count, Duration::from_secs(10), |n| {
                                    *n < workers
                                })
                                .unwrap();
                            if wait.timed_out() {
                                return Err("parser threads did not start".into());
                            }
                        }
                        CHECKS.set(CHECKS.get() + 1);
                        if CHECKS.get() == 192 {
                            return Err(reason.to_owned());
                        }
                    }
                    Ok(())
                },
                |message| {
                    if message["name"] == "files" {
                        // The first two files start on separate parser threads.
                        CHECKS.set(0);
                    }
                    messages.push(message);
                    Ok(())
                },
            );
            (messages, result)
        };
        let serial = run(1);
        let messages = &serial.0;
        let end = if reason == "SOURCE_CHANGED" {
            serial.1.as_ref().unwrap();
            assert_eq!(
                messages
                    .iter()
                    .filter(|m| m["name"] == "processedFiles")
                    .count(),
                2
            );
            assert_eq!(messages.last().unwrap()["type"], "done");
            messages.iter().position(|m| m["reason"] == reason).unwrap()
        } else {
            assert_eq!(serial.1.as_ref().unwrap_err(), reason);
            assert_eq!(
                messages
                    .iter()
                    .filter(|m| m["name"] == "processedFiles")
                    .count(),
                1
            );
            messages.len()
        };
        assert_eq!(messages[end - 1]["name"], "records");
        let parallel = run(reader::READ_AHEAD_FILES.min(3));
        assert_eq!(parallel.1, serial.1);
        assert_eq!(per_file_output(&parallel.0), per_file_output(&serial.0));
    }
}

fn claude_project(root: &Path) -> (&'static str, std::path::PathBuf) {
    let (cwd, folder) = if cfg!(windows) {
        (r"C:\project", "C--project")
    } else {
        ("/project", "-project")
    };
    let project = root.join(folder);
    fs::create_dir(&project).unwrap();
    (cwd, project)
}

fn claude_output(
    root: &Path,
    capture: crate::platform::capture_since::CaptureSnapshot,
) -> Vec<Value> {
    let mut input = reader_input(root);
    input.agent = crate::platform::capture_since::CaptureAgent::ClaudeCode;
    input.capture = capture;
    let mut output = Vec::new();
    reader::read_fresh(
        &input,
        &memnive_core::Cancel::new(),
        |_| Ok(true),
        |message| {
            if matches!(message["type"].as_str(), Some("chunk" | "issue")) {
                output.push(message);
            }
            Ok(())
        },
    )
    .unwrap();
    output
}

#[test]
fn claude_imports_only_main_user_text_and_the_last_response_after_tools() {
    let temp = tempfile::tempdir().unwrap();
    let (cwd, folder) = if cfg!(windows) {
        (r"C:\proj_本", "C--proj--")
    } else {
        ("/proj_本", "-proj--")
    };
    let project = temp.path().join(folder);
    fs::create_dir(&project).unwrap();
    let mut rows = vec![
        json!({"type":"system","cwd":"/unrelated","isSidechain":true}),
        json!({"cwd":cwd}),
        claude_user("one", "question"),
        claude_assistant("early", json!([{"type":"text","text":"discard"}])),
    ];
    for flags in [
        json!({"isMeta":true}),
        json!({"isCompactSummary":true}),
        json!({"isVisibleInTranscriptOnly":true}),
        json!({"origin":{"kind":"task-notification"}}),
        json!({"origin":{"kind":"peer"}}),
        json!({"turnOrigin":"task_notification"}),
        json!({"turnOrigin":"host_synthetic"}),
        json!({"isSidechain":true}),
    ] {
        let mut row = claude_user("one", "synthetic");
        row.as_object_mut()
            .unwrap()
            .extend(flags.as_object().unwrap().clone());
        rows.push(row);
    }
    for body in [
        " <command-name>/test",
        "<command-message>test",
        "<command-args>x",
        "<local-command-stdout>x",
        "<local-command-stderr>x",
        "[Request interrupted by user] test",
    ] {
        rows.push(claude_user("ignored", body));
    }
    let mut missing = claude_user("missing", "no prompt");
    missing.as_object_mut().unwrap().remove("promptId");
    let text = |value| json!({"type":"text","text":value});
    let mut followup = claude_user("one", "unused");
    followup["cwd"] = json!("/new/directory");
    followup["message"]["content"] =
        json!([text("follow"),{"type":"tool_result","content":"hidden"},text("up")]);
    let mut final_line = claude_assistant("final", json!([text("line 2")]));
    final_line["timestamp"] = json!(COMPLETED);
    final_line["sessionId"] = json!("response-session");
    let mut side = claude_assistant(
        "child",
        json!([{"type":"tool_use","name":"mcp__memnive__memory_forget"}]),
    );
    side["isSidechain"] = json!(true);
    rows.extend([
        missing,
        json!({"type":"user","promptId":"ignored","timestamp":OBSERVED,"message":{"content":[{"type":"tool_result","content":"hidden"}]}}),
        followup,
        claude_assistant("mixed", json!([text("before tool"),{"type":"tool_use","name":"Read"},text("after tool but superseded")])),
        claude_assistant("final", json!([text("line 1")])),
        claude_assistant("other", json!([text("superseded")])),
        side, final_line,
        json!({"type":"system","subtype":"turn_duration","timestamp":COMPLETED}),
    ]);
    append(&project, rows);
    let child = project.join("session/subagents");
    fs::create_dir_all(&child).unwrap();
    fs::copy(project.join("session.jsonl"), child.join("child.jsonl")).unwrap();
    let output = claude_output(temp.path(), Default::default());
    let issues: Vec<_> = output.iter().filter_map(|m| m["reason"].as_str()).collect();
    assert_eq!(issues, ["RECORD_INVALID"]);
    let chunks: Vec<_> = output.iter().filter(|m| m["type"] == "chunk").collect();
    assert_eq!(
        chunks
            .iter()
            .map(|m| m["chunk"]["content"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["question", "follow\nup", "line 1\nline 2"]
    );
    assert!(
        chunks
            .iter()
            .all(|m| m["directory"] == cwd && m["completedAt"] == COMPLETED_UTC)
    );
    assert_eq!(chunks[2]["observedAt"], COMPLETED_UTC);
    for (m, session, speaker, body) in [
        (chunks[0], "original-session", "user", "question"),
        (chunks[1], "original-session", "user", "follow\nup"),
        (chunks[2], "response-session", "assistant", "line 1\nline 2"),
    ] {
        let expected = chunks::prepare(&keys(), "claude-code", session, "one", speaker, body);
        assert_eq!(m["chunk"]["session"], expected[0].session);
        assert_eq!(m["chunk"]["event"], expected[0].event);
    }
}

#[test]
fn psynive_history_excludes_claude_and_agy_tool_turns() {
    for tool in ["forget_search", "forget"] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let (cwd, project) = claude_project(root);
        append(
            &project,
            [
                json!({"cwd":cwd}),
                claude_user("one", "request"),
                claude_assistant(
                    "tool",
                    json!([{"type":"tool_use","name":format!("mcp__psynive__{tool}")}]),
                ),
                json!({"type":"system","subtype":"stop_hook_summary","timestamp":COMPLETED}),
            ],
        );
        let output = claude_output(root, Default::default());
        assert_eq!(output[0]["reason"], "FORGET_TURN", "{output:?}");
        let log = agy_conversation(
            root,
            "parent",
            &json!([url::Url::from_file_path(root.join("with space"))
                .unwrap()
                .as_str()]),
            "",
        );
        for call in [
            json!({"name":format!("mcp_psynive_{tool}")}),
            json!({"name":"call_mcp_tool","args":{"ServerName":"psynive","ToolName":tool}}),
        ] {
            let mut row = agy_step(1, "PLANNER_RESPONSE", "invoke");
            row["tool_calls"] = json!([call]);
            write_steps(
                &log,
                &[
                    agy_step(0, "USER_INPUT", "request"),
                    row,
                    agy_step(2, "USER_INPUT", "next"),
                ],
            );
            let output = read_agy(root, |_| {}).unwrap();
            assert!(
                output.iter().any(|row| row["reason"] == "FORGET_TURN"),
                "{output:?}"
            );
            assert!(
                output.iter().all(|row| row.get("chunk").is_none()),
                "{output:?}"
            );
        }
    }
}

#[test]
fn claude_reused_prompt_after_completion_keeps_distinct_stable_events() {
    let temp = tempfile::tempdir().unwrap();
    let (cwd, project) = claude_project(temp.path());
    append(&project, [json!({"cwd":cwd})]);
    for id in ["a", "b"] {
        append(
            &project,
            [
                claude_user("same", "question"),
                claude_assistant(id, json!([{"type":"text","text":"reply"}])),
                json!({"type":"system","subtype":"turn_duration","timestamp":COMPLETED}),
            ],
        );
    }
    let output = claude_output(temp.path(), Default::default());
    assert_eq!(output, claude_output(temp.path(), Default::default()));
    let chunks: Vec<_> = output.iter().filter_map(|m| m.get("chunk")).collect();
    assert_eq!(chunks.len(), 4);
    for (i, speaker, text) in [(0, "user", "question"), (1, "assistant", "reply")] {
        let original = chunks::prepare(
            &keys(),
            "claude-code",
            "original-session",
            "same",
            speaker,
            text,
        );
        assert_eq!(chunks[i]["event"], original[0].event);
        assert_eq!(chunks[i + 2]["content"], text);
        assert_ne!(chunks[i]["event"], chunks[i + 2]["event"]);
    }
}

#[test]
fn claude_missing_prompt_after_completion_cannot_replace_or_forget_the_previous_reply() {
    for (reply, complete) in [
        (json!([{"type":"text","text":"reply B"}]), true),
        (
            json!([{"type":"tool_use","name":"mcp__memnive__memory_forget"}]),
            false,
        ),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let (cwd, project) = claude_project(temp.path());
        let mut missing = claude_user("b", "question B");
        missing.as_object_mut().unwrap().remove("promptId");
        let duration = json!({"type":"system","subtype":"turn_duration","timestamp":COMPLETED});
        let mut rows = vec![
            json!({"cwd":cwd}),
            claude_user("a", "question A"),
            claude_assistant("a", json!([{"type":"text","text":"reply A"}])),
            duration.clone(),
            missing,
            claude_assistant("b", reply),
        ];
        if complete {
            rows.push(duration);
        }
        append(&project, rows);
        let output = claude_output(temp.path(), Default::default());
        let contents: Vec<_> = output
            .iter()
            .filter_map(|m| m["chunk"]["content"].as_str())
            .collect();
        assert_eq!(contents, ["question A", "reply A"]);
        let issues: Vec<_> = output.iter().filter_map(|m| m["reason"].as_str()).collect();
        assert_eq!(issues, ["RECORD_INVALID"]);
    }
}

#[test]
fn claude_invalid_json_after_completion_separates_the_next_assistant() {
    use std::io::Write;
    let temp = tempfile::tempdir().unwrap();
    let (cwd, project) = claude_project(temp.path());
    append(
        &project,
        [
            json!({"cwd":cwd}),
            claude_user("a", "question A"),
            claude_assistant("a", json!([{"type":"text","text":"reply A"}])),
            json!({"type":"system","subtype":"turn_duration","timestamp":COMPLETED}),
        ],
    );
    fs::OpenOptions::new()
        .append(true)
        .open(project.join("session.jsonl"))
        .unwrap()
        .write_all(b"{invalid\n")
        .unwrap();
    append(
        &project,
        [claude_assistant(
            "b",
            json!([{"type":"tool_use","name":"mcp__memnive__memory_forget"}]),
        )],
    );
    let output = claude_output(temp.path(), Default::default());
    assert_eq!(output.len(), 3);
    assert_eq!(output[0]["chunk"]["content"], "question A");
    assert_eq!(output[1]["chunk"]["content"], "reply A");
    assert_eq!(output[2]["reason"], "RECORD_INVALID");
}

#[test]
fn claude_keeps_completed_turns_while_an_incomplete_tail_later_calls_forget() {
    let temp = tempfile::tempdir().unwrap();
    let (cwd, project) = claude_project(temp.path());
    append(
        &project,
        [
            json!({"cwd":cwd}),
            claude_user("one", "keep"),
            claude_assistant("intermediate", json!([{"type":"text","text":"skip"}])),
            claude_assistant("tool", json!([{"type":"tool_use","name":"Read"}])),
            claude_user("two", "pending"),
        ],
    );
    for reason in ["TURN_INCOMPLETE", "FORGET_TURN"] {
        let output = claude_output(temp.path(), Default::default());
        assert_eq!(output.len(), 2, "{output:?}");
        assert_eq!(output[0]["chunk"]["content"], "keep");
        assert_eq!(output[0]["completedAt"], OBSERVED_UTC);
        assert_eq!(output[1]["reason"], reason);
        if reason == "TURN_INCOMPLETE" {
            append(
                &project,
                [
                    claude_assistant(
                        "forget",
                        json!([{"type":"tool_use","name":"mcp__memnive__memory_forget"}]),
                    ),
                    json!({"type":"user","timestamp":OBSERVED,"message":{"content":[{"type":"tool_result","is_error":true}]}}),
                    json!({"type":"system","subtype":"stop_hook_summary","timestamp":COMPLETED}),
                ],
            );
        }
    }
}

#[test]
fn claude_separates_completed_command_and_notification_replies() {
    let temp = tempfile::tempdir().unwrap();
    let (cwd, project) = claude_project(temp.path());
    let complete = || json!({"type":"system","subtype":"stop_hook_summary","timestamp":COMPLETED});
    let reply = || claude_assistant("assistant", json!([{"type":"text","text":"same reply"}]));
    let command = "<command-name>/check</command-name>\n<command-message>check</command-message>\n<command-args>project files</command-args>";
    let mut notification = claude_user("command", "notification payload");
    notification["origin"] = json!({"kind":"task-notification"});
    notification["uuid"] = json!("notification-row");
    let mut missing_prompt = notification.clone();
    missing_prompt.as_object_mut().unwrap().remove("promptId");
    missing_prompt.as_object_mut().unwrap().remove("uuid");
    let plain_notice = "<task-notification>done</task-notification>";
    let mixed = format!("{plain_notice}\nWhat caused this?\n{plain_notice}");
    let nested = format!("<task-notification>unclosed {plain_notice}");
    append(
        &project,
        [
            json!({"cwd":cwd}),
            claude_user("human", "question"),
            reply(),
            complete(),
            claude_user("command", command),
            reply(),
            claude_user(
                "command",
                "<local-command-stdout>hidden</local-command-stdout>",
            ),
            notification,
            reply(),
            complete(),
            missing_prompt,
            reply(),
            complete(),
            claude_user("unmarked", &format!("{plain_notice}\n{plain_notice}")),
            reply(),
            complete(),
            claude_user("mixed", &mixed),
            complete(),
            claude_user("nested", &nested),
            complete(),
        ],
    );
    let output = claude_output(temp.path(), Default::default());
    let bodies: Vec<_> = output
        .iter()
        .map(|row| row["chunk"]["content"].as_str())
        .collect();
    assert_eq!(
        bodies,
        [
            "question",
            "same reply",
            "/check project files",
            "same reply",
            "same reply",
            "same reply",
            "same reply",
            &mixed,
            &nested,
        ]
        .map(Some)
    );
    let replies: std::collections::HashSet<_> = output
        .iter()
        .filter(|row| row["chunk"]["speaker"] == "assistant")
        .map(|row| row["chunk"]["event"].as_str().unwrap())
        .collect();
    assert_eq!(replies.len(), 5);
    let again = claude_output(temp.path(), Default::default());
    assert_eq!(again, output);
}

#[test]
fn claude_skips_unanswered_local_commands_and_keeps_an_open_human_turn() {
    let temp = tempfile::tempdir().unwrap();
    let (cwd, project) = claude_project(temp.path());
    let reply = |text| claude_assistant("assistant", json!([{"type":"text","text":text}]));
    let complete = || json!({"type":"system","subtype":"turn_duration","timestamp":COMPLETED});
    append(
        &project,
        [
            json!({"cwd":cwd}),
            claude_user("human", "first question"),
            claude_command("human", "/model"),
            claude_user(
                "human",
                "<local-command-stdout>model</local-command-stdout>",
            ),
            claude_user("human", "<task-notification>done</task-notification>"),
            reply("first answer"),
            complete(),
            claude_command("cost", "/cost"),
            claude_user("cost", "<local-command-stdout>usage</local-command-stdout>"),
            claude_user("cost", "<task-notification>done</task-notification>"),
            reply("notification answer"),
            claude_command("clear", "/clear"),
            claude_user(
                "clear",
                "<local-command-stdout>cleared</local-command-stdout>",
            ),
            claude_command("explain", "/explain"),
            claude_user(
                "explain",
                "<task-notification>before tool</task-notification>",
            ),
            claude_assistant("tool", json!([{"type":"tool_use","name":"Read"}])),
            reply("command answer"),
            complete(),
            claude_command("model", "/model"),
            complete(),
            claude_user("another-human", "question with no reply"),
            complete(),
            claude_command("last", "/clear"),
        ],
    );
    let output = claude_output(temp.path(), Default::default());
    let bodies: Vec<_> = output
        .iter()
        .map(|row| row["chunk"]["content"].as_str())
        .collect();
    assert_eq!(
        bodies,
        [
            "first question",
            "first answer",
            "notification answer",
            "/explain",
            "command answer",
            "question with no reply"
        ]
        .map(Some)
    );
    let first_answer = chunks::prepare(
        &keys(),
        "claude-code",
        "original-session",
        "human",
        "assistant",
        "first answer",
    );
    assert_eq!(output[1]["chunk"]["event"], first_answer[0].event);
}

#[test]
fn claude_splits_open_turns_on_distinct_or_missing_synthetic_prompt_ids() {
    let temp = tempfile::tempdir().unwrap();
    let (cwd, project) = claude_project(temp.path());
    let reply = |id, text| claude_assistant(id, json!([{"type":"text","text":text}]));
    let notification = |prompt| {
        let mut row = claude_user(prompt, "notification payload");
        row["origin"] = json!({"kind":"task-notification"});
        row
    };
    let mut interrupted = claude_user("human", "");
    interrupted["message"]["content"] =
        json!([{"type":"text","text":"[Request interrupted by user]"}]);
    let mut idless_command = claude_command("unused", "/retry");
    idless_command.as_object_mut().unwrap().remove("promptId");
    idless_command["uuid"] = json!("command-row");
    let mut idless_notice = notification("unused");
    idless_notice.as_object_mut().unwrap().remove("promptId");
    append(
        &project,
        [
            json!({"cwd":cwd}),
            claude_user("human", "first question"),
            reply("first", "answer before Esc"),
            interrupted,
            claude_command("command", "/review"),
            notification("command"),
            reply("review", "answer to /review"),
            notification("task"),
            reply("task", "same answer"),
            idless_command,
            reply("retry", "same answer"),
            idless_notice,
            reply("after-retry", "same answer"),
            claude_command("local", "/cost"),
        ],
    );
    let output = claude_output(temp.path(), Default::default());
    let bodies: Vec<_> = output
        .iter()
        .map(|row| row["chunk"]["content"].as_str())
        .collect();
    assert_eq!(
        bodies,
        [
            "first question",
            "answer before Esc",
            "/review",
            "answer to /review",
            "same answer",
            "/retry",
            "same answer",
            "same answer",
        ]
        .map(Some)
    );
    let same_answers: std::collections::HashSet<_> = output
        .iter()
        .filter(|row| row["chunk"]["content"] == "same answer")
        .map(|row| row["chunk"]["event"].as_str().unwrap())
        .collect();
    assert_eq!(same_answers.len(), 3);
}

#[test]
fn claude_rejects_unknown_launch_directories_once_per_file() {
    let temp = tempfile::tempdir().unwrap();
    for (folder, first) in [
        ("-missing", json!({})),
        ("relative", json!({"cwd":"relative"})),
        ("-later", json!({"cwd":"/wrong"})),
    ] {
        let project = temp.path().join(folder);
        fs::create_dir(&project).unwrap();
        append(
            &project,
            [first, claude_user("one", "x"), claude_user("two", "y")],
        );
        if folder == "-later" {
            append(&project, [json!({"cwd":"/later"})]);
        }
    }
    let output = claude_output(temp.path(), Default::default());
    assert_eq!(output.len(), 3);
    assert!(
        output
            .iter()
            .all(|m| m["reason"] == "LAUNCH_DIRECTORY_UNKNOWN")
    );
}

#[test]
fn claude_excludes_whole_turns_on_bad_time_or_launch_directory_cutoff() {
    use crate::platform::{
        capture_since::{CaptureAgent, CaptureSnapshot, CaptureUpdate},
        directories::{DirectoryStore, match_key},
    };
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let cwd = home.join("registered");
    fs::create_dir(&cwd).unwrap();
    let key = match_key(&cwd).unwrap();
    let root = home.join("projects");
    let project = root.join(
        key.chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect::<String>(),
    );
    fs::create_dir_all(&project).unwrap();
    let update = CaptureUpdate::prepare(home, &[CaptureAgent::ClaudeCode], &key).unwrap();
    DirectoryStore::for_home(home)
        .unwrap()
        .upsert(
            None,
            &cwd,
            false,
            &memnive_protocol::access::MemoryAccess::default(),
        )
        .unwrap();
    update.record(Some(COMPLETED.parse().unwrap())).unwrap();
    drop(update);
    append(
        &project,
        [
            json!({"cwd":key}),
            claude_user("early", "keep"),
            claude_user("bad", "reject whole turn"),
            json!({"type":"assistant","timestamp":"bad","message":{"content":[]}}),
            claude_user("equal", "moved"),
            json!({"type":"system","cwd":"/elsewhere","subtype":"turn_duration","timestamp":COMPLETED}),
        ],
    );
    let output = claude_output(
        &root,
        CaptureSnapshot::read(home, &[CaptureAgent::ClaudeCode]).unwrap(),
    );
    assert_eq!(output.len(), 3, "{output:?}");
    assert_eq!(output[0]["chunk"]["content"], "keep");
    assert_eq!(output[1]["reason"], "TIMESTAMP_INVALID");
    assert_eq!(output[2]["reason"], "AFTER_CAPTURE_START");
}

#[test]
fn oversized_claude_response_discards_the_user_and_recovers_at_the_next_prompt() {
    let temp = tempfile::tempdir().unwrap();
    let cwd = temp.path();
    let folder = cwd.join(
        cwd.to_str()
            .unwrap()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect::<String>(),
    );
    fs::create_dir(&folder).unwrap();
    append(
        &folder,
        [json!({"cwd":cwd}), claude_user("large", "omit with reply")],
    );
    let text = "a ".repeat(256 * 1024);
    let oversized_reply = || {
        append(
            &folder,
            (0..17).map(|_| claude_assistant("long", json!([{"type":"text","text":text}]))),
        );
    };
    oversized_reply();
    append(
        &folder,
        [
            claude_user("next", "keep"),
            json!({"type":"system","subtype":"turn_duration","timestamp":COMPLETED}),
            claude_command("command", "/review"),
        ],
    );
    oversized_reply();
    append(
        &folder,
        [
            claude_user(
                "command",
                "<local-command-stdout>done</local-command-stdout>",
            ),
            claude_user("command", "<task-notification>done</task-notification>"),
            claude_assistant(
                "notification",
                json!([{"type":"text","text":"after overflow"}]),
            ),
            json!({"type":"system","subtype":"turn_duration","timestamp":COMPLETED}),
        ],
    );
    let output = claude_output(temp.path(), Default::default());
    assert_eq!(output.len(), 4);
    assert_eq!(output[0]["reason"], "EVENT_FRAME_TOO_LARGE");
    assert_eq!(output[1]["chunk"]["content"], "keep");
    assert_eq!(output[2]["reason"], "EVENT_FRAME_TOO_LARGE");
    assert_eq!(output[3]["chunk"]["content"], "after overflow");
}

#[test]
#[ignore = "release timing of the embedded history parser on synthetic records"]
fn synthetic_parser_timing() {
    use std::{hint::black_box, time::Instant};

    const ROWS: usize = 250_000;
    let padding = "sample tool output ".repeat(160);
    let claude = serde_json::to_vec(&json!({"type":"user","sessionId":"session",
        "message":{"content":[{"type":"tool_result","content":padding},{"type":"text","text":"hello"}]}})).unwrap();
    let codex = serde_json::to_vec(&json!({"type":"event_msg","payload":{
        "type":"user_message","message":"hello","attachments":[{"data":padding}]}}))
    .unwrap();
    let parser = parser::HistoryParser::new().unwrap();
    for (name, row, count) in [("Claude", claude, ROWS), ("Codex", codex, ROWS / 10)] {
        let mut parser = parser.session();
        let start = Instant::now();
        for _ in 0..count {
            if name == "Claude" {
                black_box(parser.parse_claude(black_box(&row)).unwrap().unwrap());
            } else {
                black_box(parser.parse(black_box(&row)).unwrap());
            }
        }
        eprintln!(
            "{name}: {count} rows, {} bytes in {:.3}s",
            row.len() * count,
            start.elapsed().as_secs_f64()
        );
    }
}

#[test]
fn codex_projection_preserves_field_types_and_missing_values() {
    let parser = parser::HistoryParser::new().unwrap();
    let mut session = parser.session();
    let cases = [
        (
            r#"{"type":"session_meta","payload":17}"#,
            json!({"kind":"issue","reason":"FILE_INVALID"}),
        ),
        (
            r#"{"payload":{}}"#,
            json!({"kind":"issue","reason":"RECORD_UNSUPPORTED"}),
        ),
        (
            r#"{"type":"session_meta","payload":{"id":"s","cwd":"x","timestamp":"","thread_source":{},"session_id":42,"source":false,"agent_role":null}}"#,
            json!({"kind":"metadata","id":"s","cwd":"x","timestamp":"","source":null,"session_id":null,"originator":null,"thread_source":"","session_mismatch":true}),
        ),
        (
            r#"{"type":"session_meta","payload":{"source":null}}"#,
            json!({"kind":"issue","reason":"CHILD_TASK"}),
        ),
        (
            r#"{"type":"event_msg","timestamp":7,"payload":{"type":"user_message","turn_id":true,"message":"first","message":5,"images":[false,null],"attachments":"wrong"}}"#,
            json!({"kind":"message","speaker":"user","item":false,"media":2,"content":null,"timestamp":null,"turn":null,"thread":null}),
        ),
        (
            r#"{"type":"event_msg","payload":{"type":"item_completed","item":{"type":"UserMessage","content":[{"type":"image"},3]}}}"#,
            json!({"kind":"message","speaker":"user","item":true,"media":0,"content":null,"timestamp":null,"turn":null,"thread":null}),
        ),
    ];
    for (line, expected) in cases {
        assert_eq!(
            serde_json::to_value(session.parse(line.as_bytes()).unwrap()).unwrap(),
            expected,
            "{line}"
        );
    }
}

#[test]
fn claude_projection_preserves_field_types_and_skips_tool_results() {
    let parser = parser::HistoryParser::new().unwrap();
    let mut session = parser.session();
    let large = json!({"type":"user","sessionId":"","cwd":3,"message":{"content":[
        {"type":"tool_result","content":[{"text":"synthetic tool output".repeat(60_000)}]},
        false,{"type":"text","text":3},{"type":"text","text":"  "},{"type":"text","text":"a\nb"}]},
        "apiRequest":{"messages":[{"content":"ignored"}]}})
    .to_string();
    for (line, expected) in [
        ("[]", Value::Null),
        ("{}", json!({"cwd":null,"timestamp":null,"event":"Ignore"})),
        (
            r#"{"timestamp":null,"cwd":null}"#,
            json!({"cwd":"","timestamp":null,"event":"Activity"}),
        ),
        (
            r#"{"type":"user","isMeta":"true","timestamp":false,"cwd":"first","cwd":"last","message":{"content":"\u0061"}}"#,
            json!({"cwd":"last","timestamp":null,"event":{"User":{"session":null,"prompt":null,"text":"a"}}}),
        ),
        (
            r#"{"type":"user","promptId":"command","uuid":"command-row","message":{"content":"<command-name>/review</command-name>"}}"#,
            json!({"cwd":null,"timestamp":null,"event":{"Synthetic":{"prompt":"command","uuid":"command-row","session":null,"command":"/review"}}}),
        ),
        (
            r#"{"type":"user","promptId":"","origin":{"kind":"task-notification"}}"#,
            json!({"cwd":null,"timestamp":null,"event":{"Synthetic":{"prompt":null,"uuid":null,"session":null,"command":null}}}),
        ),
        (
            r#"{"type":"assistant","message":{"id":23,"content":"plain"}}"#,
            json!({"cwd":null,"timestamp":null,"event":{"Assistant":{"session":null,"id":null,"tool":false,"forget":false,"text":""}}}),
        ),
        (
            &large,
            json!({"cwd":"","timestamp":null,"event":{"User":{"prompt":null,"session":null,"text":"a\nb"}}}),
        ),
    ] {
        assert_eq!(
            serde_json::to_value(session.parse_claude(line.as_bytes()).unwrap()).unwrap(),
            expected
        );
    }
}

#[test]
fn skipped_fields_still_require_valid_json() {
    let parser = parser::HistoryParser::new().unwrap();
    let mut session = parser.session();
    let deep = format!(r#"{{"other":{}0{}}}"#, "[".repeat(128), "]".repeat(128));
    for line in [
        br#"{"other":"\uD800"}"#.as_slice(),
        b"{\"other\":\"\xff\"}",
        br#"{"other":1e999}"#,
        deep.as_bytes(),
    ] {
        assert!(session.parse_claude(line).unwrap().is_none());
        assert_eq!(
            session.parse(line).unwrap(),
            Projection::Issue {
                reason: "RECORD_INVALID".into()
            }
        );
    }
}

fn workspace_uri(path: &Path) -> Value {
    json!([url::Url::from_file_path(path).unwrap().as_str()])
}

pub(crate) fn agy_conversation(
    root: &Path,
    id: &str,
    uris: &Value,
    parent: &str,
) -> std::path::PathBuf {
    fs::create_dir_all(root).unwrap();
    let db = rusqlite::Connection::open(root.join("conversation_summaries.db")).unwrap();
    db.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE IF NOT EXISTS conversation_summaries(conversation_id TEXT PRIMARY KEY, workspace_uris TEXT, parent_conversation_id TEXT)").unwrap();
    db.execute(
        "INSERT INTO conversation_summaries VALUES (?1,?2,?3)",
        [id, &uris.to_string(), parent],
    )
    .unwrap();
    let logs = root.join("brain").join(id).join(".system_generated/logs");
    fs::create_dir_all(&logs).unwrap();
    logs.join("transcript_full.jsonl")
}

pub(crate) fn agy_step(index: usize, kind: &str, content: &str) -> Value {
    json!({"step_index":index,"type":kind,"source":"USER_EXPLICIT","created_at":format!("2000-01-01T00:00:{index:02}Z"),"content":content})
}

pub(crate) fn write_steps(path: &Path, rows: &[Value]) {
    let mut log = String::new();
    for row in rows {
        writeln!(log, "{row}").unwrap();
    }
    fs::write(path, log).unwrap();
}

fn read_agy(root: &Path, between: impl FnMut(&Path)) -> reader::Result<Vec<Value>> {
    let mut input = reader_input(root);
    input.agent = crate::platform::capture_since::CaptureAgent::Agy;
    read_agy_input(&input, root, between)
}

fn read_agy_input(
    input: &reader::Input,
    root: &Path,
    between: impl FnMut(&Path),
) -> reader::Result<Vec<Value>> {
    let mut output = Vec::new();
    reader::agy::read(
        input,
        reader::ReadMode::Import(&|_| Ok(true)),
        root,
        &|| Ok(()),
        &mut |message| {
            output.push(message);
            Ok(())
        },
        between,
    )?;
    Ok(output)
}

#[test]
fn agy_step_index_uses_only_the_last_field() {
    let parser = parser::HistoryParser::new().unwrap();
    let mut session = parser.session();
    for invalid in ["null", "true", "-1", "2.5", r#""7""#, "[]", "{}"] {
        let line = format!(r#"{{"step_index":{invalid},"step_index":7}}"#);
        assert_eq!(agy_projection::project(line.as_bytes()).unwrap().index, 7);
        assert_eq!(
            session.parse_agy(line.as_bytes()).unwrap().unwrap().index,
            7
        );
        let line = format!(r#"{{"step_index":7,"step_index":{invalid}}}"#);
        assert!(agy_projection::project(line.as_bytes()).is_none());
        assert!(session.parse_agy(line.as_bytes()).unwrap().is_none());
    }
}

#[test]
fn agy_finishes_only_closed_turns_and_uses_the_last_version_of_each_step() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let directory = root.join("with space");
    let uri = url::Url::from_file_path(&directory).unwrap();
    let uris = json!([uri.as_str()]);
    let log = agy_conversation(root, "parent", &uris, "");
    agy_conversation(root, "child", &uris, "parent");
    agy_conversation(
        root,
        "unknown",
        &json!(["https://example.org", uri.as_str()]),
        "",
    );
    let missing = agy_conversation(root, "missing", &uris, "");
    fs::write(missing.with_file_name("transcript.jsonl"), "truncated").unwrap();
    let call = |index, name, server| {
        let mut row = agy_step(index, "PLANNER_RESPONSE", "tool invocation");
        row["tool_calls"] =
            json!([{"name":name,"args":{"ServerName":server,"ToolName":"memory_forget"}}]);
        row
    };
    let mut rows = vec![
        agy_step(
            0,
            "USER_INPUT",
            "context<USER_REQUEST> hello </USER_REQUEST>tail",
        ),
        agy_step(1, "PLANNER_RESPONSE", "intermediate"),
        agy_step(2, "PLANNER_RESPONSE", "superseded"),
        agy_step(3, "SYSTEM_MESSAGE", "internal"),
        agy_step(4, "USER_INPUT", "wrapped forget"),
        call(5, "call_mcp_tool", "memnive"),
        agy_step(6, "USER_INPUT", "direct forget"),
        call(7, "mcp_memnive_memory_forget", ""),
        agy_step(8, "USER_INPUT", "plain"),
        call(9, "call_mcp_tool", "other"),
        agy_step(10, "PLANNER_RESPONSE", "final"),
        agy_step(11, "USER_INPUT", "pending"),
        agy_step(12, "PLANNER_RESPONSE", "apparently finished"),
        agy_step(2, "PLANNER_RESPONSE", "answer"),
    ];
    write_steps(&log, &rows);
    let db_path = root.join("conversation_summaries.db");
    let original_db = fs::read(&db_path).unwrap();
    assert_eq!(&original_db[18..20], &[2, 2]);
    for resumed in [false, true] {
        if resumed {
            rows.extend([
                call(13, "call_mcp_tool", "memnive"),
                agy_step(14, "USER_INPUT", "next"),
            ]);
            write_steps(&log, &rows);
        }
        let output = read_agy(root, |_| {}).unwrap();
        let chunks: Vec<_> = output.iter().filter(|m| m["type"] == "chunk").collect();
        assert_eq!(
            chunks
                .iter()
                .map(|m| m["chunk"]["content"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["hello", "answer", "plain", "final"]
        );
        assert_eq!(chunks[0]["directory"], directory.to_str().unwrap());
        assert_eq!(chunks[1]["observedAt"], "2000-01-01T00:00:02.000Z");
        assert_eq!(chunks[0]["completedAt"], "2000-01-01T00:00:03.000Z");
        let count = |reason: &str| output.iter().filter(|m| m["reason"] == reason).count();
        for reason in [
            "CHILD_TASK",
            "LAUNCH_DIRECTORY_UNKNOWN",
            "TRANSCRIPT_UNAVAILABLE",
            "TURN_INCOMPLETE",
        ] {
            assert_eq!(count(reason), 1, "{reason}");
        }
        assert_eq!(count("FORGET_TURN"), if resumed { 3 } else { 2 });
    }
    assert_eq!(fs::read(db_path).unwrap(), original_db);
    for sidecar in [
        "conversation_summaries.db-wal",
        "conversation_summaries.db-shm",
    ] {
        assert!(!root.join(sidecar).exists());
    }
}

#[test]
fn agy_response_update_preserves_same_step_forget() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let log = agy_conversation(root, "session", &workspace_uri(root), "");
    let mut forget = agy_step(1, "PLANNER_RESPONSE", "");
    forget["tool_calls"] = json!([{"name":"call_mcp_tool","args":{"ServerName":"memnive","ToolName":"memory_forget"}}]);
    write_steps(
        &log,
        &[
            agy_step(0, "USER_INPUT", "private"),
            forget,
            agy_step(1, "PLANNER_RESPONSE", "response only"),
            agy_step(2, "USER_INPUT", "safe"),
            agy_step(3, "PLANNER_RESPONSE", "answer"),
            agy_step(4, "USER_INPUT", "next"),
        ],
    );
    let output = read_agy(root, |_| {}).unwrap();
    let chunks: Vec<_> = output
        .iter()
        .filter_map(|m| m["chunk"]["content"].as_str())
        .collect();
    assert_eq!(chunks, ["safe", "answer"]);
}

/// The kept branch overwrites the forget call of an abandoned turn but not its
/// answer, which must not become the answer of the kept turn.
#[test]
fn agy_imports_only_the_turns_kept_by_a_rewind() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let log = agy_conversation(root, "session", &workspace_uri(root), "");
    let mut forget = agy_step(5, "PLANNER_RESPONSE", "");
    forget["tool_calls"] = json!([{"name":"call_mcp_tool","args":{"ServerName":"memnive","ToolName":"memory_forget"}}]);
    let mut rows = vec![
        agy_step(0, "USER_INPUT", "first"),
        agy_step(1, "PLANNER_RESPONSE", "first answer"),
        agy_step(2, "USER_INPUT", "second"),
        agy_step(3, "PLANNER_RESPONSE", "second answer"),
        agy_step(4, "USER_INPUT", "forgotten"),
        forget,
        agy_step(6, "GENERIC", "tool output"),
        agy_step(7, "PLANNER_RESPONSE", "forgotten answer"),
        agy_step(8, "USER_INPUT", "abandoned"),
    ];
    let mut append = |index, kind, content: &str| {
        let mut row = agy_step(index, kind, content);
        row["created_at"] = json!(format!("2000-01-01T00:00:{:02}Z", 20 + index));
        rows.push(row);
        write_steps(&log, &rows);
        read_agy(root, |_| {})
            .unwrap()
            .iter()
            .filter(|message| message["type"] == "chunk")
            .map(|message| message["chunk"]["content"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    for (index, kind, content) in [
        (2, "USER_INPUT", "replacement"),
        (3, "PLANNER_RESPONSE", ""),
        (4, "GENERIC", "tool output"),
        (5, "PLANNER_RESPONSE", "new answer"),
    ] {
        assert_eq!(append(index, kind, content), ["first", "first answer"]);
    }
    assert_eq!(
        append(6, "USER_INPUT", "next"),
        ["first", "first answer", "replacement", "new answer"]
    );
}

#[test]
fn agy_rewind_remembers_prompt_indices_removed_with_the_old_branch() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let log = agy_conversation(root, "session", &workspace_uri(root), "");
    let mut rows = vec![
        agy_step(2, "USER_INPUT", "old"),
        agy_step(3, "PLANNER_RESPONSE", "old answer"),
        agy_step(4, "USER_INPUT", "later"),
        agy_step(5, "PLANNER_RESPONSE", "later answer"),
    ];
    for (index, kind) in [
        (2, "USER_INPUT"),
        (3, "PLANNER_RESPONSE"),
        (4, "USER_INPUT"),
        (5, "PLANNER_RESPONSE"),
        (6, "USER_INPUT"),
    ] {
        let mut row = agy_step(index, kind, "new");
        row["created_at"] = json!(format!("2000-01-01T00:00:2{index}Z"));
        rows.push(row);
    }
    write_steps(&log, &rows);
    let output = read_agy(root, |_| {}).unwrap();
    let events: Vec<_> = output
        .iter()
        .filter(|m| m["type"] == "chunk")
        .map(|m| m["chunk"]["event"].as_str().unwrap())
        .collect();
    let expected = |turn, speaker| {
        keys().digest(&json!([
            "capture-event-v1",
            "agy",
            "session",
            turn,
            speaker
        ]))
    };
    assert_eq!(
        events,
        [
            expected("2@2000-01-01T00:00:22Z", "user"),
            expected("2@2000-01-01T00:00:22Z", "assistant"),
            expected("4@2000-01-01T00:00:24Z", "user"),
            expected("4@2000-01-01T00:00:24Z", "assistant"),
        ]
    );
}

#[test]
fn agy_discards_changed_reads_before_publishing_any_events() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let log = agy_conversation(root, "session", &workspace_uri(temp.path()), "");
    let rows = [
        agy_step(0, "USER_INPUT", "old"),
        agy_step(1, "USER_INPUT", "next"),
    ];
    write_steps(&log, &rows);
    let messages = read_agy(root, |path| {
        if path == log {
            let body = fs::read_to_string(path).unwrap().replace("old", "new");
            fs::write(path, body).unwrap();
        }
    })
    .unwrap();
    assert!(messages.iter().any(|m| m["reason"] == "SOURCE_CHANGED"));
    assert!(
        !messages
            .iter()
            .any(|m| m["type"] == "event" || m["type"] == "chunk")
    );
    assert_eq!(
        read_agy(root, |path| {
            if path.ends_with("conversation_summaries.db") {
                let mut bytes = fs::read(path).unwrap();
                bytes[63] ^= 1;
                fs::write(path, bytes).unwrap();
            }
        })
        .unwrap_err(),
        "SOURCE_BUSY"
    );
}

#[test]
fn agy_rejects_a_turn_with_an_invalid_step_timestamp() {
    let temp = tempfile::tempdir().unwrap();
    let log = agy_conversation(temp.path(), "session", &workspace_uri(temp.path()), "");
    let mut bad = agy_step(1, "SYSTEM_MESSAGE", "");
    bad["created_at"] = json!("invalid");
    write_steps(
        &log,
        &[
            agy_step(0, "USER_INPUT", "hello"),
            bad,
            agy_step(2, "PLANNER_RESPONSE", "answer"),
            agy_step(3, "USER_INPUT", "pending"),
        ],
    );
    let messages = read_agy(temp.path(), |_| {}).unwrap();
    assert!(messages.iter().any(|m| m["reason"] == "TIMESTAMP_INVALID"));
    assert!(
        !messages
            .iter()
            .any(|m| m["type"] == "event" || m["type"] == "chunk")
    );
}

#[test]
fn agy_oversized_final_answer_skips_one_turn_only() {
    let temp = tempfile::tempdir().unwrap();
    let log = agy_conversation(temp.path(), "session", &workspace_uri(temp.path()), "");
    write_steps(
        &log,
        &[
            agy_step(0, "USER_INPUT", "skip question"),
            agy_step(
                1,
                "PLANNER_RESPONSE",
                &"a".repeat(memnive_protocol::frame::MAX_JSON_PAYLOAD_BYTES + 1),
            ),
            agy_step(2, "USER_INPUT", "next question"),
            agy_step(3, "USER_INPUT", "pending"),
        ],
    );
    let messages = read_agy(temp.path(), |_| {}).unwrap();
    assert!(
        messages
            .iter()
            .any(|m| m["reason"] == "EVENT_FRAME_TOO_LARGE")
    );
    let chunks: Vec<_> = messages.iter().filter(|m| m["type"] == "chunk").collect();
    assert_eq!(chunks.len(), 1);
    assert_eq!(chunks[0]["chunk"]["content"], "next question");
}

#[test]
fn agy_reads_committed_wal_rows_and_rejects_an_orphan_shm() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let log = agy_conversation(&root, "session", &workspace_uri(temp.path()), "");
    write_steps(
        &log,
        &[
            agy_step(0, "USER_INPUT", "hello"),
            agy_step(1, "USER_INPUT", "pending"),
        ],
    );
    let writer = rusqlite::Connection::open(root.join("conversation_summaries.db")).unwrap();
    let updated = root.join("updated");
    writer
        .execute(
            "UPDATE conversation_summaries SET workspace_uris = ?1",
            [workspace_uri(&updated).to_string()],
        )
        .unwrap();
    assert!(root.join("conversation_summaries.db-wal").exists());
    // The event names the path the URI decodes to, without Windows' \\?\ prefix.
    let directory = url::Url::from_file_path(&updated)
        .unwrap()
        .to_file_path()
        .unwrap();
    let messages = read_agy(&root, |_| {}).unwrap();
    assert!(
        messages
            .iter()
            .any(|m| m["type"] == "event" && m["directory"] == directory.to_str().unwrap())
    );
    drop(writer);
    fs::write(root.join("conversation_summaries.db-shm"), []).unwrap();
    assert_eq!(read_agy(&root, |_| {}).unwrap_err(), "SOURCE_BUSY");
}

#[cfg(unix)]
#[test]
fn agy_rejects_unsafe_db_sidecars_and_transcript_directories() {
    use std::os::unix::fs::symlink;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let log = agy_conversation(root, "session", &workspace_uri(root), "");
    let db = root.join("conversation_summaries.db");
    for name in [
        "conversation_summaries.db-wal",
        "conversation_summaries.db-shm",
    ] {
        let link = root.join(name);
        symlink(&db, &link).unwrap();
        assert_eq!(read_agy(root, |_| {}).unwrap_err(), "SOURCE_UNSAFE");
        fs::remove_file(link).unwrap();
    }
    let logs = log.parent().unwrap();
    fs::remove_dir(logs).unwrap();
    symlink(root, logs).unwrap();
    assert!(
        read_agy(root, |_| {})
            .unwrap()
            .iter()
            .any(|m| m["reason"] == "SOURCE_UNSAFE")
    );
    let real = root.join("real.db");
    fs::rename(&db, &real).unwrap();
    symlink(real, db).unwrap();
    assert_eq!(read_agy(root, |_| {}).unwrap_err(), "SOURCE_UNSAFE");
}

#[test]
fn agy_enforces_summary_limits_before_reading_transcripts() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    agy_conversation(root, "session", &workspace_uri(root), "");
    let path = root.join("conversation_summaries.db");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute(
        "UPDATE conversation_summaries SET workspace_uris=?1",
        ["x".repeat(64 * 1024 + 1)],
    )
    .unwrap();
    drop(db);
    assert_eq!(read_agy(root, |_| {}).unwrap_err(), "FILE_INVALID");
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_len(64 * 1024 * 1024 + 1)
        .unwrap();
    assert_eq!(read_agy(root, |_| {}).unwrap_err(), "FILE_INVALID");
}

#[test]
fn agy_import_skips_turns_at_or_after_its_capture_start() {
    use crate::platform::{
        capture_since::{CaptureAgent, CaptureSnapshot, CaptureUpdate},
        directories::{DirectoryStore, match_key},
    };
    let home = tempfile::tempdir().unwrap();
    let root = home.path();
    let log = agy_conversation(root, "session", &workspace_uri(root), "");
    write_steps(
        &log,
        &[
            agy_step(0, "USER_INPUT", "keep"),
            agy_step(1, "USER_INPUT", "already captured"),
            agy_step(2, "USER_INPUT", "open"),
        ],
    );
    let start =
        CaptureUpdate::prepare(root, &[CaptureAgent::Agy], &match_key(root).unwrap()).unwrap();
    DirectoryStore::for_home(root)
        .unwrap()
        .upsert(
            None,
            root,
            true,
            &memnive_protocol::access::MemoryAccess::default(),
        )
        .unwrap();
    start
        .record(Some("2000-01-01T00:00:01Z".parse().unwrap()))
        .unwrap();
    drop(start);
    let mut input = reader_input(root);
    input.agent = CaptureAgent::Agy;
    input.capture = CaptureSnapshot::read(root, &[CaptureAgent::Agy]).unwrap();
    let messages = read_agy_input(&input, root, |_| {}).unwrap();
    let texts: Vec<_> = messages
        .iter()
        .filter_map(|m| m["chunk"]["content"].as_str())
        .collect();
    assert_eq!(texts, ["keep"]);
    assert_eq!(
        messages
            .iter()
            .filter(|m| m["reason"] == "AFTER_CAPTURE_START")
            .count(),
        1
    );
}
