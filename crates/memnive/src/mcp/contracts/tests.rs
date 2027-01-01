use super::diagnostic_branches;
use crate::mcp::{tests, tools};
use serde_json::{Value, json};

#[tokio::test]
async fn http_capture_requires_a_conversation_id_before_contacting_the_worker() {
    let home = tempfile::tempdir().unwrap();
    let mut server = tests::server_without_worker(home.path());
    server.http = Some(Default::default());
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
    let id = "01900000-0000-4000-8000-000000000001";
    let epoch = "1969-12-31T23:00:00-01:00";
    let preview = json!({"action":"memory.forget","mode":"preview","targets":[
        {"ref":{"kind":"claim","id":id,"knownAt":epoch}},
        {"ref":{"kind":"topic","id":id,"knownAt":epoch}}
    ]});
    for (contract, path, field, mut arguments) in [
        (
            "memory_read",
            "/knownAt",
            "knownAt",
            json!({"action":"remembered","knownAt":epoch}),
        ),
        (
            "memory_read_http",
            "/knownAt",
            "knownAt",
            json!({"action":"remembered","knownAt":epoch}),
        ),
        (
            "memory_write",
            "/observedAt",
            "observedAt",
            json!({"action":"remember","content":"x","observedAt":epoch}),
        ),
        (
            "memory_write_capture",
            "/observedAt",
            "observedAt",
            json!({"action":"capture","speaker":"user","content":"x","conversationId":"chat","observedAt":epoch}),
        ),
        (
            "memory_write_http",
            "/observedAt",
            "observedAt",
            json!({"action":"persona_turn","prompt":"x","reply":"y","conversationId":"chat","turnId":"turn","observedAt":epoch}),
        ),
        (
            "memory_admin",
            "/confirmation/issuedAt",
            "confirmation.issuedAt",
            json!({"action":"memory.forget","mode":"execute","ids":[id],"scope":id,
                   "confirmation":{"issuedAt":epoch,"hmac":"a".repeat(64)}}),
        ),
        (
            "memory_admin",
            "/knownAt",
            "knownAt",
            json!({"action":"export","ids":[id],"knownAt":epoch}),
        ),
        (
            "memory_admin",
            "/targets/0/ref/knownAt",
            "targets[0].ref.knownAt",
            preview.clone(),
        ),
        (
            "memory_admin",
            "/targets/1/ref/knownAt",
            "targets[1].ref.knownAt",
            preview,
        ),
    ] {
        server.http =
            (contract.ends_with("_http") || contract.ends_with("_capture")).then(Default::default);
        server.hello = if contract.ends_with("_http") {
            json!({"client":{"kind":"mcp"},"personaSelection":{"mode":"explicit"}})
        } else {
            Value::Null
        };
        let tool = contract
            .trim_end_matches("_http")
            .trim_end_matches("_capture");
        server.admin = tool == "memory_admin";
        for at in [
            epoch,
            "1970-01-01T23:59:00+23:59",
            "1970-01-01T00:00:00Z",
            "1970-01-02T00:00:00+23:59",
            "1971-01-01T00:00:00Z",
            "1999-01-01T00:00:00Z",
            "9999-12-31T00:00:00Z",
        ] {
            *arguments.pointer_mut(path).unwrap() = json!(at);
            assert!(super::valid(contract, &arguments), "{contract} {arguments}");
        }
        for before in [
            "0000-01-01T23:59:59-23:59",
            "1969-12-30T23:59:59-23:59",
            "1970-01-01T00:00:00+00:01",
            "1969-12-31T23:59:59.999999999Z",
        ] {
            *arguments.pointer_mut(path).unwrap() = json!(before);
            let result = server.call_tool(tool, arguments.clone()).await;
            let text = tests::text(&result);
            assert!(
                result["isError"] == true
                    && text.contains("INVALID_ARGUMENT")
                    && text.contains(&format!("{field}: time must be at or after the Unix epoch")),
                "{contract} {arguments} {text}"
            );
        }
    }
}

#[test]
fn epoch_errors_keep_other_field_diagnostics() {
    let before = "1969-12-31T23:59:59Z";
    let input = json!({"action":"remember","content":"","observedAt":before});
    let message = super::argument_error("memory_write", &input);
    assert!(
        message.starts_with("content: ")
            && message.contains("; observedAt: time must be at or after the Unix epoch"),
        "{message}"
    );
}

#[tokio::test]
async fn search_times_are_checked_in_utc_before_worker_lookup() {
    let home = tempfile::tempdir().unwrap();
    let mut server = tests::server_without_worker(home.path());
    let start = "1969-12-31T23:00:00-01:00";
    let end = "9999-12-31T23:59:59.999Z";
    for field in [
        "knownSince",
        "nearTime",
        "validAt",
        "observedPeriod",
        "occurredPeriod",
        "validPeriod",
    ] {
        let mut input = json!({"action":"search","query":"x"});
        let period = field.ends_with("Period");
        input[field] = if period {
            json!({"from":start,"to":end})
        } else {
            json!(start)
        };
        assert!(super::valid("memory_read", &input), "{input}");
        for (endpoint, invalid) in [
            ("from", "1970-01-01T00:00:00+00:01"),
            ("to", "9999-12-31T23:59:59-00:01"),
        ] {
            let mut args = input.clone();
            if period {
                args[field][endpoint] = json!(invalid);
            } else {
                args[field] = json!(invalid);
            }
            for source in [None, Some("cli".to_owned())] {
                server.tool_source = source;
                let result = server.call_tool("memory_read", args.clone()).await;
                let text = tests::text(&result);
                assert!(
                    text.contains("INVALID_ARGUMENT") && text.contains(field),
                    "{args} {text}"
                );
            }
        }
    }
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
        server.admin = tool == "memory_admin";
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
fn listed_input_and_output_schemas_use_portable_patterns() {
    fn check_patterns(node: &Value) {
        match node {
            Value::Object(map) => {
                if let Some(pattern) = map.get("pattern") {
                    regex::Regex::new(pattern.as_str().unwrap()).unwrap();
                }
                map.values().for_each(check_patterns);
            }
            Value::Array(items) => items.iter().for_each(check_patterns),
            _ => {}
        }
    }
    for (admin, http, persona) in [
        (false, false, false),
        (false, false, true),
        (false, true, false),
        (false, true, true),
        (true, false, false),
    ] {
        let list = tools::ToolPolicy {
            admin,
            hookless: http,
            persona,
            ..Default::default()
        }
        .list();
        for tool in list["tools"].as_array().unwrap() {
            for schema in ["inputSchema", "outputSchema"] {
                if let Some(schema) = tool.get(schema) {
                    check_patterns(schema);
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
