//! Standalone stdio peer for integration tests with an isolated PATH.
use std::env;

fn main() {
    let agent = env::var("EXPECTED_AGENT").unwrap_or_else(|_| "claude-code".into());
    let args: Vec<_> = env::args().skip(1).collect();
    if agent == "codex" {
        assert_eq!(args, ["serve"]);
        assert_eq!(env::var("MEMNIVE_MCP_HOST").unwrap(), "codex");
        assert_eq!(env::var("MEMNIVE_PERSONA").unwrap(), "");
    } else {
        let mut expected = vec!["serve", "--host", &agent];
        if env::var_os("EXPECTED_AGENT").is_some() {
            expected.push("--no-persona");
        }
        assert_eq!(args, expected);
        if agent == "claude-code" {
            let project = env::var_os("CLAUDE_PROJECT_DIR").unwrap();
            assert!(std::path::Path::new(&project).is_absolute());
            if let Some(expected) = env::var_os("EXPECTED_PROJECT") {
                assert_eq!(project, expected);
            }
        }
    }
    let mut lines = std::io::stdin().lines();
    for (method, reply) in [
        (
            "initialize",
            r#"{"jsonrpc":"2.0","id":1,"result":{"serverInfo":{"name":"memnive"}}}"#,
        ),
        ("notifications/initialized", ""),
        (
            "tools/list",
            r#"{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"memory_read"},{"name":"memory_write"},{"name":"memory_forget"}]}}"#,
        ),
        (
            "tools/call",
            r#"{"jsonrpc":"2.0","id":3,"result":{"content":[{"type":"text","text":"session"}]}}"#,
        ),
    ] {
        let line = lines.next().unwrap().unwrap();
        assert!(line.contains(&format!(r#""method":"{method}""#)));
        if method == "tools/call" {
            assert!(line.contains(r#""name":"memory_read""#));
            assert!(line.contains(r#""action":"session""#));
        }
        if !reply.is_empty() {
            println!("{reply}");
        }
    }
    // Stay alive until the parent closes stdin after reading the last response.
    let _ = lines.next();
}
