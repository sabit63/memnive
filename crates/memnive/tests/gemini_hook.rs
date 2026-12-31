//! Exercise the installed command with Gemini CLI's stdin and stdout shapes.
use super::claude_code_hook::{
    access, call, create_common_scope, embedded_worker, enable_capture, hook_command, hook_output,
    persona::{create, originals, select, supplied_turns, traces},
    register, temporary_home, wait_for_hits, worker,
};
use memnive::hook::{Host, NUDGE_MESSAGE};
use serde_json::{Value, json};
use std::{fs, path::Path, process::Stdio, time::Duration};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

fn event(home: &Path, name: &str, mut input: Value) -> Value {
    input["session_id"] = json!("gemini-session");
    input["transcript_path"] = json!(home.join("missing.json"));
    input["cwd"] = json!(home);
    input["hook_event_name"] = json!(name);
    input["timestamp"] = json!("2026-12-23T00:00:00Z");
    input
}

#[cfg(unix)]
#[tokio::test]
async fn claude_and_gemini_persona_forget_survives_a_busy_queue() {
    for (host, begin, tool, name, end) in [
        (
            Host::ClaudeCode,
            "UserPromptSubmit",
            "PostToolUse",
            "mcp__memnive__memory_forget",
            "Stop",
        ),
        (
            Host::Gemini,
            "BeforeAgent",
            "BeforeTool",
            "mcp_memnive_memory_forget",
            "AfterAgent",
        ),
    ] {
        let fixture = temporary_home();
        let home = &fs::canonicalize(fixture.path()).unwrap();
        let id = register(home, host);
        enable_capture(home, true);
        let worker = embedded_worker(home).await;
        create_common_scope(&worker).await;
        create(&worker, "mira").await;
        select(home, Some("mira"));
        worker.shutdown().await.unwrap();
        super::claude_code_hook::persona::block_endpoint(home);
        let hook = async |kind, fields| {
            let mut input = event(home, kind, fields);
            input["prompt_id"] = json!("one");
            hook_output(hook_command(home, host, &id, Some(home)), &input).await
        };
        hook(begin, json!({"prompt":"discardme"})).await;
        let capture = home.join(".memnive/capture");
        assert_eq!(super::claude_code_hook::pending(home), 1);
        assert_eq!(
            fs::read_dir(capture.join("persona/pending"))
                .unwrap()
                .count(),
            1
        );
        let lock = fs::File::open(capture.join("queue.lock")).unwrap();
        lock.lock().unwrap();
        hook(
            tool,
            json!({"tool_name":name,"tool_input":{},"tool_response":"ok","tool_use_id":"tool-1"}),
        )
        .await;
        let urgent = capture.join("forget-urgent");
        assert_eq!(fs::read_dir(&urgent).unwrap().count(), 1);
        drop(lock);
        hook(
            end,
            json!({"prompt":"discardme","prompt_response":"discardme too",
            "last_assistant_message":"discardme too","stop_hook_active":false}),
        )
        .await;
        assert_eq!(fs::read_dir(urgent).unwrap().count(), 0);
        let worker = embedded_worker(home).await;
        let mut reader = worker.connect().await.unwrap();
        call(
            &mut reader,
            "system.hello",
            json!({"protocolVersion":1,"connectionKind":"scoped",
            "client":{"kind":"mcp","adapterId":"personal:directory"},"projectPath":home,
            "externalSessionId":"reader","memoryAccess":access()}),
        )
        .await;
        wait_for_hits(&mut reader, home, "discardme", 0).await;
        drop(reader);
        worker.shutdown().await.unwrap();
        assert_eq!(traces(home, "mira"), 0);
    }
}

#[tokio::test]
async fn repeated_prompts_nudge_and_save_both_sides_except_before_tool_forgets() {
    let fixture = temporary_home();
    let home = fs::canonicalize(fixture.path()).unwrap();
    let home = home.as_path();
    let id = register(home, Host::Gemini);
    enable_capture(home, true);
    let worker = embedded_worker(home).await;
    create_common_scope(&worker).await;
    create(&worker, "mira").await;
    select(home, Some("mira"));
    #[cfg(unix)]
    super::claude_code_hook::persona::block_endpoint(home);
    // A duplex client gets AccessDenied on an outbound-only pipe. A missing
    // pipe would instead launch an on-demand Worker during the restart.
    #[cfg(windows)]
    let _blocked = tokio::net::windows::named_pipe::ServerOptions::new()
        .first_pipe_instance(true)
        .access_inbound(false)
        .create(
            memnive::platform::PlatformPaths::for_home(home)
                .unwrap()
                .worker_endpoint,
        )
        .unwrap();
    let hook = async |name: &str, fields: Value| {
        hook_output(
            hook_command(home, Host::Gemini, &id, None),
            &event(home, name, fields),
        )
        .await
    };
    let prompt = "windsock question";
    let answer = "checking\nThe windsock is ready.";
    for index in 0..5 {
        let output = hook("BeforeAgent", json!({"prompt":prompt})).await;
        if index == 4 {
            assert_eq!(
                output,
                json!({"hookSpecificOutput":{"hookEventName":"BeforeAgent","additionalContext":NUDGE_MESSAGE}})
            );
        } else {
            assert_eq!(output, json!({}));
        }
        if index == 1 || index == 3 {
            let mut result = json!({"llmContent":"ok","returnDisplay":"ok"});
            if index == 3 {
                result["error"] = json!({"message":"failed"});
            }
            let fields = json!({
                "tool_name":"mcp_memnive_memory_write",
                "tool_input":{"action":"remember"},
                "tool_response":result
            });
            assert_eq!(hook("AfterTool", fields).await, json!({}));
        }
        let response = if index == 0 {
            "[no response text]"
        } else {
            answer
        };
        assert_eq!(
            hook(
                "AfterAgent",
                json!({"prompt":prompt,"prompt_response":response,"stop_hook_active":false})
            )
            .await,
            json!({})
        );
    }
    for tool in [
        "mcp_memnive_memory_forget",
        "mcp_psynive_forget_search",
        "mcp_psynive_forget",
    ] {
        assert_eq!(
            hook("BeforeAgent", json!({"prompt":"discardme"})).await,
            json!({})
        );
        assert_eq!(
            hook("BeforeTool", json!({"tool_name":tool,"tool_input":{}})).await,
            json!({})
        );
        // Cancellation: no AfterTool.
        let fields = json!({
            "prompt":"discardme","prompt_response":"discardme too","stop_hook_active":false
        });
        assert_eq!(hook("AfterAgent", fields).await, json!({}));
    }
    worker.shutdown().await.unwrap();
    // Startup drains both queues even when the Hook could not reach a Worker.
    let worker = embedded_worker(home).await;
    let mut reader = worker.connect().await.unwrap();
    let hello = json!({"protocolVersion":1,"connectionKind":"scoped","client":{"kind":"mcp","adapterId":"personal:directory"},"projectPath":home,"externalSessionId":"reader","memoryAccess":access()});
    call(&mut reader, "system.hello", hello).await;
    wait_for_hits(&mut reader, home, "windsock", 9).await;
    wait_for_hits(&mut reader, home, "discardme", 0).await;
    wait_for_hits(&mut reader, home, "response", 0).await;
    drop(reader);
    worker.shutdown().await.unwrap();
    assert_eq!(traces(home, "mira"), 4);
    let saved = originals(home, "mira");
    assert_eq!(saved.len(), 8);
    for text in [prompt, answer] {
        assert_eq!(saved.iter().filter(|m| m.body == text).count(), 4);
    }
}

#[tokio::test]
async fn persona_context_and_stdio_session_include_the_selected_persona() {
    let fixture = temporary_home();
    let home = fixture.path();
    let id = register(home, Host::Gemini);
    let worker = worker(home).await;
    create(&worker, "mira").await;
    select(home, Some("mira"));
    let prompt = event(home, "BeforeAgent", json!({"prompt":"hello"}));
    let output = hook_output(hook_command(home, Host::Gemini, &id, None), &prompt).await;
    assert_eq!(output["hookSpecificOutput"]["hookEventName"], "BeforeAgent");
    assert!(
        output["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .contains("星空の案内人 mira")
    );
    let stop = event(
        home,
        "AfterAgent",
        json!({"prompt":"hello","prompt_response":"stars","stop_hook_active":false}),
    );
    assert_eq!(
        hook_output(hook_command(home, Host::Gemini, &id, None), &stop).await,
        json!({})
    );

    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_memnive"))
        .args(["serve", "--host", "gemini", "--home"])
        .arg(home)
        .env_clear()
        .env("HOME", home)
        .env("USERPROFILE", home)
        .current_dir(home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let requests = [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
            "protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"test","version":"1"}
        }}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{
            "name":"memory_read","arguments":{"action":"session"}
        }}),
    ];
    tokio::time::timeout(Duration::from_secs(10), async {
        for request in requests {
            stdin
                .write_all(format!("{request}\n").as_bytes())
                .await
                .unwrap();
            if request.get("id").is_none() {
                continue;
            }
            let line = lines.next_line().await.unwrap().unwrap();
            let response: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(response["id"], request["id"]);
            if request["id"] == 2 {
                let text = response["result"]["content"][0]["text"].as_str().unwrap();
                assert!(text.contains("(persona notes)"), "{text}");
            }
        }
        drop(stdin);
        assert!(child.wait().await.unwrap().success());
    })
    .await
    .unwrap();
    worker.shutdown().await.unwrap();
    assert_eq!(supplied_turns(home, "mira"), 1);
}
