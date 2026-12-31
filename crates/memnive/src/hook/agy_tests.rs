use super::*;
use crate::history::{agy_step, write_steps};
use serde_json::json;
use std::fs;

fn event(dir: &Path, name: &str) -> Value {
    json!({"cwd":dir,"conversationId":"C","rootConversationId":"C","transcriptPath":dir.join("transcript.jsonl"),
        "hookEventName":name,"invocationNum":0,"lastUserInput":"ignored","initialNumSteps":999})
}

#[test]
fn prompt_and_stop_use_the_last_user_step_and_final_response() {
    let temp = tempfile::tempdir().unwrap();
    let log = temp.path().join("transcript_full.jsonl");
    let mut activity = agy_step(12, "PLANNER_RESPONSE", "tool call text");
    activity["tool_calls"] = json!([{"name":"read_file"}]);
    let mut rows = vec![
        agy_step(0, "USER_INPUT", "old"),
        agy_step(7, "PLANNER_RESPONSE", "old answer"),
        agy_step(
            8,
            "USER_INPUT",
            "prefix<USER_REQUEST>\nquestion\n</USER_REQUEST>tail",
        ),
    ];
    write_steps(&log, &rows);
    let input = event(temp.path(), "PreInvocation");
    let prompt = normalize(&input).unwrap().unwrap();
    assert_eq!(
        (prompt.session, prompt.turn.as_ref(), prompt.directory),
        ("C", "8", temp.path().to_str().unwrap())
    );
    assert!(
        matches!(prompt.kind,CaptureKind::Prompt(Record{body:Content::User{content}, ..}) if content=="question")
    );
    let stop = event(temp.path(), "Stop");
    assert!(matches!(
        normalize(&stop).unwrap().unwrap().kind,
        CaptureKind::Stop(None)
    ));
    rows.extend([
        agy_step(9, "PLANNER_RESPONSE", "first"),
        agy_step(11, "PLANNER_RESPONSE", "final"),
        activity,
    ]);
    write_steps(&log, &rows);
    let answer = normalize(&stop).unwrap().unwrap().into_record().unwrap();
    assert_eq!(answer.turn, "8");
    assert!(matches!(answer.body, Content::Assistant{content} if content=="final"));
}

#[test]
fn prompt_and_stop_follow_step_indices_after_reappended_rows() {
    let temp = tempfile::tempdir().unwrap();
    let log = temp.path().join("transcript_full.jsonl");
    write_steps(
        &log,
        &[
            agy_step(0, "USER_INPUT", "first prompt"),
            agy_step(1, "PLANNER_RESPONSE", "first"),
            agy_step(2, "USER_INPUT", "second prompt"),
            agy_step(3, "PLANNER_RESPONSE", "second"),
            agy_step(1, "PLANNER_RESPONSE", "first revised"),
            agy_step(0, "USER_INPUT", "first prompt revised"),
        ],
    );

    let stop = event(temp.path(), "Stop");
    let answer = normalize(&stop).unwrap().unwrap().into_record().unwrap();
    assert_eq!(answer.turn, "2");
    assert!(matches!(answer.body, Content::Assistant { content } if content == "second"));

    let input = event(temp.path(), "PreInvocation");
    let prompt = normalize(&input).unwrap().unwrap();
    assert_eq!(prompt.turn.as_ref(), "2");
    assert!(
        matches!(prompt.kind, CaptureKind::Prompt(Record { body: Content::User { content }, .. }) if content == "second prompt")
    );
}

/// Rows as agy 1.6.1 writes them: `/rewind` appends to the same file and reuses
/// the step indices, so the abandoned rows stay above the replacement.
#[test]
fn prompt_and_stop_ignore_the_steps_abandoned_by_a_rewind() {
    let temp = tempfile::tempdir().unwrap();
    let log = temp.path().join("transcript_full.jsonl");
    let at = |second: usize, mut row: Value| {
        row["created_at"] = json!(format!("2000-01-01T00:00:{second:02}Z"));
        row
    };
    let check = |rows: &[Value], turn: &str, question: &str, answer: Option<&str>| {
        write_steps(&log, rows);
        let input = event(temp.path(), "PreInvocation");
        let prompt = normalize(&input).unwrap().unwrap();
        assert_eq!(prompt.turn, turn);
        assert!(
            matches!(prompt.kind, CaptureKind::Prompt(Record { body: Content::User { content }, .. }) if content == question)
        );
        let input = event(temp.path(), "Stop");
        let stop = normalize(&input).unwrap().unwrap();
        assert_eq!(stop.turn, turn);
        let CaptureKind::Stop(record) = stop.kind else {
            panic!("Stop was not normalized as Stop");
        };
        let content = record.map(|record| match record.body {
            Content::Assistant { content } => content,
            _ => panic!("Stop carried no answer"),
        });
        assert_eq!(content.as_deref(), answer);
    };
    let mut rows = vec![
        agy_step(0, "USER_INPUT", "first"),
        agy_step(1, "PLANNER_RESPONSE", "first answer"),
        agy_step(2, "USER_INPUT", "second"),
        agy_step(3, "PLANNER_RESPONSE", ""),
        agy_step(4, "GENERIC", "tool output"),
        agy_step(5, "PLANNER_RESPONSE", "second answer"),
        agy_step(6, "USER_INPUT", "third"),
        agy_step(7, "PLANNER_RESPONSE", "third answer"),
    ];
    // Back to the second prompt, past the third: neither abandoned turn is current.
    rows.push(at(20, agy_step(2, "USER_INPUT", "replacement")));
    check(&rows, "2@2000-01-01T00:00:20Z", "replacement", None);
    rows.push(at(21, agy_step(3, "PLANNER_RESPONSE", "new answer")));
    check(
        &rows,
        "2@2000-01-01T00:00:20Z",
        "replacement",
        Some("new answer"),
    );
    rows.push(at(22, agy_step(4, "USER_INPUT", "next")));
    check(&rows, "4", "next", None);
    // A second rewind abandons the replacement as well.
    rows.push(at(30, agy_step(0, "USER_INPUT", "restart")));
    check(&rows, "0@2000-01-01T00:00:30Z", "restart", None);
    // A background task can resume the conversation after a rewind without a prompt.
    // Its first event comes before its rows; only the step count shows the rewind.
    rows.truncate(8);
    write_steps(&log, &rows);
    let mut resumed = event(temp.path(), "PreInvocation");
    resumed["invocationNum"] = json!(0.0);
    for steps in [json!(6), json!(6.0)] {
        resumed["initialNumSteps"] = steps;
        assert_eq!(normalize(&resumed).unwrap().unwrap().turn, "2");
    }
    resumed["initialNumSteps"] = json!(6.5);
    assert!(matches!(normalize(&resumed), Err(Rejection::InvalidEvent)));
    rows.push(at(40, agy_step(6, "SYSTEM_MESSAGE", "task finished")));
    rows.push(at(40, agy_step(7, "PLANNER_RESPONSE", "resumed answer")));
    check(&rows, "2", "second", Some("resumed answer"));
}

#[test]
fn repeated_rewinds_use_the_prompt_time_for_both_records() {
    let temp = tempfile::tempdir().unwrap();
    let log = temp.path().join("transcript_full.jsonl");
    let mut rows = Vec::new();
    for (at, expected) in [
        ("2000-01-01T00:00:00Z", "2"),
        ("2000-01-01T09:00:00+09:00", "2"),
        (
            "2000-01-01T09:00:10.123456789+09:00",
            "2@2000-01-01T00:00:10.123456789Z",
        ),
        (
            "2000-01-01T00:00:10.123456789Z",
            "2@2000-01-01T00:00:10.123456789Z",
        ),
        ("2000-01-01T00:00:20Z", "2@2000-01-01T00:00:20Z"),
    ] {
        let mut row = agy_step(2, "USER_INPUT", "question");
        row["created_at"] = json!(at);
        rows.push(row);
        write_steps(&log, &rows);
        let prompt = event(temp.path(), "PreInvocation");
        let record = normalize(&prompt).unwrap().unwrap().into_record().unwrap();
        assert_eq!(record.turn, expected);
        let mut answer = agy_step(3, "PLANNER_RESPONSE", "answer");
        answer["created_at"] = json!(at);
        rows.push(answer);
        write_steps(&log, &rows);
        let stop = event(temp.path(), "Stop");
        let record = normalize(&stop).unwrap().unwrap().into_record().unwrap();
        assert_eq!(record.turn, expected);
    }
}

#[test]
fn missing_prompt_time_keeps_the_original_index() {
    let temp = tempfile::tempdir().unwrap();
    let log = temp.path().join("transcript_full.jsonl");
    let prompt = event(temp.path(), "PreInvocation");
    for missing in [0, 2] {
        let mut rows = vec![agy_step(2, "USER_INPUT", "question"); 3];
        rows[1]["created_at"] = json!("2000-01-01T00:00:10Z");
        rows[2]["created_at"] = json!("2000-01-01T00:00:20Z");
        rows[missing].as_object_mut().unwrap().remove("created_at");
        write_steps(&log, &rows);
        assert_eq!(normalize(&prompt).unwrap().unwrap().turn, "2");
    }
}

#[test]
fn repeated_invocations_and_child_conversations_skip_the_transcript() {
    let temp = tempfile::tempdir().unwrap();
    let mut input = event(temp.path(), "PreInvocation");
    input["invocationNum"] = json!(1);
    assert!(normalize(&input).unwrap().is_none());
    input["invocationNum"] = json!(0);
    input["rootConversationId"] = json!("parent");
    assert!(normalize(&input).unwrap().is_none());
}

#[test]
fn tool_events_filter_server_tool_and_write_errors() {
    let temp = tempfile::tempdir().unwrap();
    let mut input = event(temp.path(), "PostToolUse");
    input["toolCall"] =
        json!({"name":"call_mcp_tool","args":{"ServerName":"memnive","ToolName":"memory_forget"}});
    for (name, server, tool, error) in [
        ("read_file", "memnive", "memory_forget", ""),
        ("call_mcp_tool", "other", "memory_forget", ""),
        ("call_mcp_tool", "memnive", "memory_read", ""),
        ("call_mcp_tool", "memnive", "memory_write", "failed"),
    ] {
        let mut ignored = input.clone();
        ignored["toolCall"] = json!({"name":name,"args":{"ServerName":server,"ToolName":tool}});
        ignored["error"] = json!(error);
        assert!(normalize(&ignored).unwrap().is_none());
    }
    write_steps(
        &temp.path().join("transcript_full.jsonl"),
        &[agy_step(77, "USER_INPUT", "forget")],
    );
    for error in ["", "failed"] {
        input["error"] = json!(error);
        let mut eager = input.clone();
        eager["toolCall"] = json!({"name":"mcp_memnive_memory_forget"});
        assert!(matches!(
            normalize(&eager).unwrap().unwrap().kind,
            CaptureKind::Forget(_)
        ));
        eager["toolCall"] = json!({"name":"mcp_memnive_memory_write"});
        assert_eq!(
            matches!(
                normalize(&eager).unwrap().map(|event| event.kind),
                Some(CaptureKind::Write)
            ),
            error.is_empty()
        );
        let event = normalize(&input).unwrap().unwrap();
        assert_eq!(event.turn, "77");
        assert!(matches!(
            event.kind,
            CaptureKind::Forget(Record {
                body: Content::ForgetTurn,
                ..
            })
        ));
    }
    input["error"] = json!("");
    input["toolCall"]["args"]["ToolName"] = json!("memory_write");
    fs::remove_file(temp.path().join("transcript_full.jsonl")).unwrap();
    assert!(matches!(
        normalize(&input).unwrap().unwrap().kind,
        CaptureKind::Write
    ));
}

#[test]
fn host_and_embedded_guest_agree_on_forget_calls() {
    let temp = tempfile::tempdir().unwrap();
    let log = temp.path().join("transcript_full.jsonl");
    let mut input = event(temp.path(), "PreToolUse");
    for (server, tool, expected) in [
        ("memnive", "memory_forget", true),
        ("psynive", "forget", true),
        ("psynive", "forget_search", true),
        ("memnive", "memory_write", false),
        ("other", "memory_forget", false),
        ("memnive", "forget", false),
        ("psynive", "memory_forget", false),
    ] {
        for call in [
            json!({"name":format!("mcp_{server}_{tool}")}),
            json!({"name":"call_mcp_tool","args":{"ServerName":server,"ToolName":tool}}),
        ] {
            let mut step = agy_step(1, "PLANNER_RESPONSE", "tool call");
            step["tool_calls"] = json!([call]);
            write_steps(&log, &[agy_step(0, "USER_INPUT", "question"), step]);
            input["toolCall"] = call;
            let host = matches!(
                normalize(&input).unwrap().map(|event| event.kind),
                Some(CaptureKind::Forget(_))
            );
            let (_, _, _, guest) = last_turn(&log, None).unwrap();
            assert_eq!(host, expected, "{input}");
            assert_eq!(guest, host, "{input}");
        }
    }
}

#[test]
fn forgotten_turn_is_not_captured_again_after_resume() {
    let temp = tempfile::tempdir().unwrap();
    let log = temp.path().join("transcript_full.jsonl");
    let mut forget = agy_step(1, "PLANNER_RESPONSE", "forget request");
    forget["tool_calls"] = json!([{"name":"call_mcp_tool","args":{"ServerName":"memnive","ToolName":"memory_forget"}}]);
    let mut rows = vec![
        agy_step(0, "USER_INPUT", "question"),
        forget,
        agy_step(2, "PLANNER_RESPONSE", "forgotten response"),
    ];
    write_steps(&log, &rows);

    let prompt = event(temp.path(), "PreInvocation");
    assert!(normalize(&prompt).unwrap().is_none());
    let stop = event(temp.path(), "Stop");
    assert!(matches!(
        normalize(&stop).unwrap().unwrap().kind,
        CaptureKind::Stop(None)
    ));

    let mut post_tool = event(temp.path(), "PostToolUse");
    post_tool["toolCall"] =
        json!({"name":"call_mcp_tool","args":{"ServerName":"memnive","ToolName":"memory_forget"}});
    assert!(matches!(
        normalize(&post_tool).unwrap().unwrap().kind,
        CaptureKind::Forget(Record {
            body: Content::ForgetTurn,
            ..
        })
    ));

    rows.push(agy_step(3, "USER_INPUT", "next question"));
    write_steps(&log, &rows);
    let next_prompt = event(temp.path(), "PreInvocation");
    let normalized = normalize(&next_prompt).unwrap().unwrap();
    assert_eq!(normalized.turn, "3");
    assert!(matches!(
        normalized.kind,
        CaptureKind::Prompt(Record {
                body: Content::User { content },
                ..
            }) if content == "next question"
    ));

    let mut replacement = agy_step(0, "USER_INPUT", "replacement");
    replacement["created_at"] = json!("2000-01-01T00:00:20Z");
    rows.push(replacement);
    write_steps(&log, &rows);
    let record = normalize(&prompt).unwrap().unwrap().into_record().unwrap();
    assert_eq!(record.turn, "0@2000-01-01T00:00:20Z");
    assert!(matches!(record.body, Content::User { content } if content == "replacement"));
}

#[test]
fn invalid_metadata_files_and_oversized_bodies_are_rejected() {
    let temp = tempfile::tempdir().unwrap();
    let input = event(temp.path(), "Stop");
    let invalid = |input: &Value| assert!(matches!(normalize(input), Err(Rejection::InvalidEvent)));
    invalid(&input); // Missing file
    let log = temp.path().join("transcript_full.jsonl");
    fs::create_dir(&log).unwrap();
    invalid(&input);
    fs::remove_dir(&log).unwrap();
    fs::File::create(&log)
        .unwrap()
        .set_len(MAX_CONVERSATION_BYTES + 1)
        .unwrap();
    invalid(&input);
    write_steps(&log, &[agy_step(1, "PLANNER_RESPONSE", "orphan")]);
    invalid(&input);
    write_steps(&log, &[agy_step(0, "USER_INPUT", "question")]);
    for (field, value) in [("cwd", json!("")), ("rootConversationId", json!(0))] {
        let mut bad = input.clone();
        bad[field] = value;
        invalid(&bad);
    }
    let mut bad = input.clone();
    bad.as_object_mut().unwrap().remove("rootConversationId");
    invalid(&bad);
    assert!(matches!(
        normalize(&event(temp.path(), "SessionStart")),
        Err(Rejection::UnsupportedEvent)
    ));
    let oversized = "x".repeat(crate::history::agy_projection::MAX_MESSAGE_BYTES + 1);
    write_steps(&log, &[agy_step(0, "USER_INPUT", &oversized)]);
    invalid(&input);
    invalid(&event(temp.path(), "PreInvocation"));
    write_steps(
        &log,
        &[
            agy_step(0, "USER_INPUT", "question"),
            agy_step(1, "PLANNER_RESPONSE", &oversized),
        ],
    );
    invalid(&input);
}

#[test]
fn oversized_bodies_do_not_reject_forget_or_write_events() {
    let temp = tempfile::tempdir().unwrap();
    let log = temp.path().join("transcript_full.jsonl");
    let oversized = "x".repeat(crate::history::agy_projection::MAX_MESSAGE_BYTES + 1);
    let mut forget = event(temp.path(), "PostToolUse");
    forget["toolCall"] =
        json!({"name":"call_mcp_tool","args":{"ServerName":"memnive","ToolName":"memory_forget"}});
    let mut write = forget.clone();
    write["toolCall"]["args"]["ToolName"] = json!("memory_write");
    write["error"] = json!("");
    let oversized = oversized.as_str();
    for (prompt, answer) in [("question", oversized), (oversized, "answer")] {
        write_steps(
            &log,
            &[
                agy_step(0, "USER_INPUT", prompt),
                agy_step(1, "PLANNER_RESPONSE", answer),
            ],
        );
        let forgotten = normalize(&forget).unwrap().unwrap();
        assert_eq!(forgotten.turn, "0");
        assert!(matches!(
            forgotten.kind,
            CaptureKind::Forget(Record {
                body: Content::ForgetTurn,
                ..
            })
        ));
        assert!(matches!(
            normalize(&write).unwrap().unwrap().kind,
            CaptureKind::Write
        ));
        assert!(matches!(
            normalize(&event(temp.path(), "Stop")),
            Err(Rejection::InvalidEvent)
        ));
    }
}

#[test]
fn forget_runs_before_tool_use_and_accepts_legacy_post_events() {
    let temp = tempfile::tempdir().unwrap();
    write_steps(
        &temp.path().join("transcript_full.jsonl"),
        &[agy_step(77, "USER_INPUT", "forget")],
    );
    for name in ["PreToolUse", "PostToolUse"] {
        let mut input = event(temp.path(), name);
        for call in [
            json!({"name":"mcp_memnive_memory_forget"}),
            json!({"name":"call_mcp_tool","args":{"ServerName":"memnive","ToolName":"memory_forget"}}),
            json!({"name":"mcp_psynive_forget_search"}),
            json!({"name":"call_mcp_tool","args":{"ServerName":"psynive","ToolName":"forget"}}),
        ] {
            input["toolCall"] = call;
            let captured = normalize(&input).unwrap().unwrap();
            assert_eq!(captured.turn, "77");
            assert!(matches!(captured.kind, CaptureKind::Forget(_)));
        }
    }
}

#[test]
fn writes_require_a_post_event_without_an_error() {
    let temp = tempfile::tempdir().unwrap();
    for call in [
        json!({"name":"mcp_memnive_memory_write"}),
        json!({"name":"call_mcp_tool","args":{"ServerName":"memnive","ToolName":"memory_write"}}),
    ] {
        let mut input = event(temp.path(), "PreToolUse");
        input["toolCall"] = call;
        assert!(normalize(&input).unwrap().is_none());
        input["hookEventName"] = json!("PostToolUse");
        for error in [None, Some(Value::Null), Some(json!(""))] {
            if let Some(value) = error {
                input["error"] = value;
            }
            assert!(matches!(
                normalize(&input).unwrap().unwrap().kind,
                CaptureKind::Write
            ));
        }
        for error in [json!("failed"), json!({"message":"failed"})] {
            input["error"] = error;
            assert!(normalize(&input).unwrap().is_none());
        }
    }
}
