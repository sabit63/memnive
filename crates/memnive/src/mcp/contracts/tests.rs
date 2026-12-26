use super::diagnostic_branches;
use crate::mcp::{tests, tools};
use serde_json::json;

#[tokio::test]
async fn http_capture_requires_a_conversation_id_before_contacting_the_worker() {
    let home = tempfile::tempdir().unwrap();
    let mut server = tests::server_without_worker(home.path());
    server.http = true;
    let input = json!({"action":"capture","speaker":"user","content":"hello"});
    let result = server.call_tool("memory_write", input).await;
    let text = tests::text(&result);
    assert!(
        result["isError"] == true && text.contains("INVALID_ARGUMENT"),
        "{text}"
    );
    assert!(text.contains("conversationId"), "{text}");
}

#[tokio::test]
async fn times_before_the_epoch_report_the_argument_before_contacting_the_worker() {
    let home = tempfile::tempdir().unwrap();
    let mut server = tests::server_without_worker(home.path());
    for (tool, field, mut arguments) in [
        ("memory_read", "knownAt", json!({"action":"remembered"})),
        (
            "memory_write",
            "observedAt",
            json!({"action":"remember","content":"x"}),
        ),
    ] {
        arguments[field] = json!("1969-12-31T23:00:00-01:00");
        assert!(super::valid(tool, &arguments));
        for before in [
            "1970-01-01T00:00:00+00:01",
            "1969-12-31T23:59:59.999999999Z",
        ] {
            arguments[field] = json!(before);
            let result = server.call_tool(tool, arguments.clone()).await;
            let text = tests::text(&result);
            assert!(
                result["isError"] == true && text.contains("INVALID_ARGUMENT"),
                "{text}"
            );
            assert!(
                text.contains(field) && text.contains("Unix epoch"),
                "{text}"
            );
        }
    }
    let mut preview = json!({"action":"memory.forget","mode":"preview","targets":[{"ref":{
        "kind":"claim","id":"01900000-0000-4000-8000-000000000001","knownAt":"1969-12-31T23:00:00-01:00"
    }}]});
    assert!(super::valid("memory_admin", &preview));
    preview["targets"][0]["ref"]["knownAt"] = json!("1969-12-31T23:59:59Z");
    let result = server.call_tool("memory_admin", preview).await;
    let text = tests::text(&result);
    assert!(
        text.contains("INVALID_ARGUMENT") && text.contains("targets[0].ref.knownAt"),
        "{text}"
    );
}

#[tokio::test]
async fn invalid_arguments_follow_the_action_and_continuation_form() {
    let home = tempfile::tempdir().unwrap();
    let mut server = tests::server_without_worker(home.path());
    for (action, input, guidance) in [
        ("get", json!({}), "missing arguments: ref"),
        ("sources", json!({}), "missing arguments: ref"),
        ("context", json!({}), "missing arguments: ref"),
        ("related", json!({}), "missing arguments: ref"),
        ("get", json!({"cursor":"abc"}), "Invalid cursor format"),
        (
            "find",
            json!({"cursor":"abc"}),
            "previous response unchanged",
        ),
        ("get", json!({"cursor":"m1.e30","ref":"x"}), "only action"),
        ("session", json!({"cursor":"abc"}), "only the action field"),
        (
            "recent",
            json!({"conversations":"query", "query":"release","limit":5}),
            "Omit conversations or supply an integer count",
        ),
        ("recent", json!({"limit":5}), "omit limit"),
        ("find", json!({"query":"ORBIT-782"}), "string in words"),
        (
            "find",
            json!({"words":"ORBIT-782","kinds":["conversation"]}),
            "for utterances",
        ),
        (
            "sources",
            json!({"ref":"m_0123456789abcdef0123456789abcdef"}),
            "use get for the full text",
        ),
    ] {
        let mut input = input;
        input["action"] = json!(action);
        let result = server.call_tool("memory_read", input).await;
        let text = tests::text(&result);
        assert!(text.contains("INVALID_ARGUMENT"), "{text}");
        assert!(text.contains(guidance), "{text}");
    }
}

#[tokio::test]
async fn char_budget_guidance_uses_the_selected_operation() {
    let home = tempfile::tempdir().unwrap();
    let mut server = tests::server_without_worker(home.path());
    for (tool, action, guidance) in [
        ("memory_read", "session", "only the action field"),
        (
            "memory_write",
            "remember",
            "unexpected arguments: charBudget",
        ),
        (
            "memory_forget",
            "execute",
            "unexpected arguments: charBudget",
        ),
        (
            "memory_admin",
            "topic.rebuild",
            "unexpected arguments: charBudget",
        ),
        ("memory_read", "find", "integer from 1000 to 32000"),
        ("memory_forget", "preview", "integer from 1000 to 32000"),
        ("memory_admin", "export", "integer from 1000 to 256000"),
    ] {
        let result = server
            .call_tool(tool, json!({"action":action, "charBudget":5}))
            .await;
        let text = tests::text(&result);
        assert!(
            text.contains("INVALID_ARGUMENT") && text.contains("charBudget"),
            "{text}"
        );
        assert!(text.contains(guidance), "{text}");
        assert_eq!(
            text.contains("integer from"),
            guidance.contains("integer from"),
            "{text}"
        );
    }
}

#[test]
fn diagnostics_resolve_referenced_branches() {
    let schema = json!({
        "$defs":{"get":{
            "properties":{"action":{"const":"get"},"ref":{"type":"string"}},
            "required":["action","ref"]
        }},
        "oneOf":[{"$ref":"#/$defs/get"}]
    });
    let branches = diagnostic_branches(&schema);
    assert_eq!(branches[0].required, ["action", "ref"]);
    assert!(!branches[0].properties["ref"].is_valid(&json!(3)));
    assert_eq!(branches[0].discriminators[0].1, [json!("get")]);
}

#[test]
fn listed_input_and_output_schemas_omit_the_lone_surrogate_pattern() {
    let forbidden = json!(r"^[^\uD800-\uDFFF]*$").to_string();
    for (admin, http, persona) in [
        (false, false, false),
        (false, true, false),
        (false, true, true),
        (true, false, false),
    ] {
        let list = tools::tools(admin, http, persona);
        for tool in list["tools"].as_array().unwrap() {
            for schema in ["inputSchema", "outputSchema"] {
                if let Some(schema) = tool.get(schema) {
                    assert!(!schema.to_string().contains(&forbidden), "{}", tool["name"]);
                }
            }
            if tool["name"] == "memory_write" {
                let mut capture = json!({"action":"capture","speaker":"assistant","content":"hello","conversationId":"chat"});
                let schema = memnive_protocol::contract::compile(tool["inputSchema"].clone());
                assert_eq!(schema.is_valid(&capture), http);
                capture["messageId"] = json!("reply");
                assert_eq!(schema.is_valid(&capture), http);
                if http {
                    capture["conversationId"] = json!("😀".repeat(512));
                    assert!(schema.is_valid(&capture));
                    capture["conversationId"] = json!("😀".repeat(513));
                    assert!(!schema.is_valid(&capture));
                    capture["conversationId"] = json!("chat");
                    capture["messageId"] = json!("😀".repeat(512));
                    assert!(schema.is_valid(&capture));
                    capture["messageId"] = json!("😀".repeat(513));
                    assert!(!schema.is_valid(&capture));
                }
            }
            if tool["name"] == "memory_read" {
                let cursor = json!(r"^m1\.[A-Za-z0-9_-]+$").to_string();
                assert!(tool["inputSchema"].to_string().contains(&cursor));
            }
        }
    }
}
