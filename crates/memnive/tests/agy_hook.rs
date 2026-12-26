use super::claude_code_hook::{
    access, call, create_common_scope, enable_capture, hook_command, hook_output, pending,
    register, temporary_home, worker,
};
use memnive::capture::{Content, Record, Store};
use memnive::hook::{Host, NUDGE_MESSAGE};
use serde_json::json;
use std::{fs, io::Write, time::Duration};

#[tokio::test]
async fn oversized_last_prompt_allows_tool_events_to_reset_a_due_nudge() {
    let fixture = temporary_home();
    let home = fs::canonicalize(fixture.path()).unwrap();
    let id = register(&home, Host::Agy);
    enable_capture(&home, true);
    memnive::keys::MemoryKeyStore::for_home(&home)
        .unwrap()
        .ensure_base_keys()
        .unwrap();
    let worker = memnive::Worker::start_initialized(&home, None)
        .await
        .unwrap();
    create_common_scope(&worker).await;
    let store = Store::for_home(&home).unwrap();
    let grant = json!({"memoryAccess":access()});
    let row = json!({"step_index":3,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"x".repeat(8 * 1024 * 1024 + 1)});
    fs::write(home.join("transcript_full.jsonl"), row.to_string()).unwrap();

    for tool in ["memory_forget", "memory_write"] {
        for turn in 0..3 {
            let record = Record {
                source: "agy".into(),
                session: tool.into(),
                directory: home.to_str().unwrap().into(),
                turn: turn.to_string(),
                body: Content::User {
                    content: "hello".into(),
                },
            };
            let queued = store
                .enqueue(Host::Agy.permission_source(), &grant, &record)
                .unwrap();
            assert_eq!(queued["status"], "queued");
        }
        let input = json!({"hookEventName":"PostToolUse","conversationId":tool,"rootConversationId":tool,
            "cwd":home,"transcriptPath":home.join("transcript.jsonl"),"error":"",
            "toolCall":{"name":"call_mcp_tool","args":{"ServerName":"memnive","ToolName":tool}}});
        assert_eq!(
            hook_output(hook_command(&home, Host::Agy, &id, None), &input).await,
            json!({})
        );
        assert!(!store.take_nudge("agy", tool, "common").unwrap(), "{tool}");
        if tool == "memory_forget" {
            assert_eq!(
                store.enqueue_stop_only("agy", tool, "3").unwrap()["forgotten"],
                true
            );
        }
    }
    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn third_invocation_prompt_nudges_and_stop_saves_transcript_answer() {
    check_conversation(true).await;
}

#[tokio::test]
async fn queued_conversation_delivers_the_nudge_and_persists_the_answer() {
    check_conversation(false).await;
}

async fn check_conversation(listen: bool) {
    let fixture = temporary_home();
    let home = fs::canonicalize(fixture.path()).unwrap();
    let id = register(&home, Host::Agy);
    enable_capture(&home, true);
    let worker = if listen {
        worker(&home).await
    } else {
        memnive::keys::MemoryKeyStore::for_home(&home)
            .unwrap()
            .ensure_base_keys()
            .unwrap();
        memnive::Worker::start_initialized(&home, None)
            .await
            .unwrap()
    };
    create_common_scope(&worker).await;
    let mut log = fs::File::create(home.join("transcript_full.jsonl")).unwrap();
    let mut input = json!({"hookEventName":"PreInvocation","conversationId":"conversation","rootConversationId":"conversation",
        "cwd":home,"transcriptPath":home.join("transcript.jsonl"),"invocationNum":0});
    for index in 0..3 {
        let row = json!({"step_index":index,"source":"USER_EXPLICIT","type":"USER_INPUT","content":format!("<USER_REQUEST> question {index} </USER_REQUEST>")});
        writeln!(log, "{row}").unwrap();
        let expected = if index == 2 {
            json!({"injectSteps":[{"systemMessage":{"systemMessage":NUDGE_MESSAGE}}]})
        } else {
            json!({})
        };
        assert_eq!(
            hook_output(hook_command(&home, Host::Agy, &id, None), &input).await,
            expected
        );
    }
    let answer =
        json!({"step_index":3,"type":"PLANNER_RESPONSE","content":"The windsock is ready."});
    writeln!(log, "{answer}").unwrap();
    input["hookEventName"] = json!("Stop");
    assert_eq!(
        hook_output(hook_command(&home, Host::Agy, &id, None), &input).await,
        json!({})
    );
    let mut reader = worker.connect().await.unwrap();
    let hello = json!({"protocolVersion":1,"connectionKind":"scoped","client":{"kind":"mcp","adapterId":"personal:directory"},"projectPath":home,"externalSessionId":"reader","memoryAccess":access()});
    assert!(
        call(&mut reader, "system.hello", hello)
            .await
            .get("result")
            .is_some()
    );
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let found = call(&mut reader, "memory.find", json!({"words":"windsock"})).await;
        if found["result"]["value"]["hits"]
            .as_array()
            .is_some_and(|hits| hits.len() == 1)
            && pending(&home) == 0
        {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "{found}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    worker.shutdown().await.unwrap();
}
