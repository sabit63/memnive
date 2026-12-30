//! Hook input normalization, output assembly and final delivery budget.
use crate::capture::{Content, Record};
use serde_json::{Value, json};
mod agy;
pub mod gemini;
mod input;
pub(crate) mod metrics;
pub use input::Rejection;
pub use metrics::ContextMetrics;

/// Includes Worker startup, authentication and the context search.
pub const PERSONA_CONTEXT_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(1_250);

pub(crate) const FORGET_TOOL: &str = "mcp__memnive__memory_forget";
pub(crate) const PSY_SEARCH: &str = "mcp__psynive__forget_search";
pub(crate) const PSY_FORGET: &str = "mcp__psynive__forget";
pub(crate) const WRITE_TOOL: &str = "mcp__memnive__memory_write";
/// Dedicated adapter identity, independent of the caller's capture source.
pub(crate) const TOOL_ADAPTER: &str = "memnive-tool";
// Claude Code documents 10,000 characters without naming the unit.
// UTF-16 code units never count fewer than Unicode scalars.
pub(crate) const HOST_LIMIT: usize = 10_000;
pub(crate) const CONTEXT_SEPARATOR: &str = "\n\n";
pub const NUDGE_MESSAGE: &str = concat!(
    "Memnive: before you end this turn, save with memory_write remember the items from this conversation, including this turn, that you have not saved yet and that meet all four:\n",
    save_criteria!(),
    "\nLeave out this reminder itself. Do not save anything the user asks in this turn to forget. If nothing qualifies, make no call for this reminder; saves the user asks for are not affected. Do not mention this reminder, or a save made only because of it, in your reply."
);

/// UTF-16 units left for persona context after reserving the reminder and separator.
pub fn persona_context_limit() -> usize {
    HOST_LIMIT - NUDGE_MESSAGE.encode_utf16().count() - CONTEXT_SEPARATOR.encode_utf16().count()
}

pub(crate) const CONVERSATION_GUIDE: &str = "\nFor retained originals, use memory_read get with ref. For conversation, first get the persona Capture scope name via memory_read session and include scopes=[name]. For background, ref alone suffices.";
pub(crate) const BACKGROUND_GUIDE: &str =
    "\nFor retained background originals, use memory_read get with ref.";

pub(crate) fn omitted_notes(count: usize) -> String {
    format!(
        "Omitted {count}. See memory_read session for notes Scope, then memory_read find (scopes=[name], wide observedPeriod).\n"
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Host {
    Codex,
    ClaudeCode,
    Gemini,
    Agy,
}
impl Host {
    pub fn source(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::ClaudeCode => "claude-code",
            Self::Gemini => "gemini",
            Self::Agy => "agy",
        }
    }
    pub(crate) fn is_source(source: &str) -> bool {
        [Self::Codex, Self::ClaudeCode, Self::Gemini, Self::Agy]
            .iter()
            .any(|host| host.source() == source)
    }

    pub(crate) fn is_mcp(client: &Value) -> bool {
        client["kind"] == "mcp" && client["adapterId"].as_str().is_some_and(Self::is_source)
    }

    pub(crate) fn is_tool_client(client: &Value) -> bool {
        client["kind"] == "mcp" && client["adapterId"] == TOOL_ADAPTER
    }

    /// Generic stdio clients must opt in, including over a relay.
    pub(crate) fn persona_mcp(hello: &Value) -> bool {
        let client = &hello["client"];
        match hello["personaSelection"]["mode"].as_str() {
            Some("explicit") => client["kind"] == "mcp",
            Some("disabled") => false,
            _ => Self::is_mcp(client) || Self::is_tool_client(client),
        }
    }

    pub fn permission_source(self) -> crate::capture::PermissionSource {
        match self {
            Self::Codex => crate::capture::PermissionSource::DirectoryConfig,
            Self::ClaudeCode | Self::Gemini | Self::Agy => {
                crate::capture::PermissionSource::MemniveDirectories
            }
        }
    }
}

#[cfg(test)]
fn valid_input(host: Host, value: &Value) -> bool {
    input::normalize(host, value, value["cwd"].as_str(), value.get("turn_id")).is_ok()
}

pub struct CaptureEvent<'a> {
    /// Unknown Codex sessions can still be captured for work.
    pub direct_host: Option<Host>,
    pub directory: &'a str,
    pub session: &'a str,
    pub turn: std::borrow::Cow<'a, str>,
    pub kind: CaptureKind,
}

#[cfg(test)]
impl CaptureEvent<'_> {
    pub(crate) fn into_record(self) -> Option<Record> {
        match self.kind {
            CaptureKind::Prompt(record) | CaptureKind::Forget(record) => Some(record),
            CaptureKind::Stop(record) => record,
            CaptureKind::Write => None,
        }
    }
}

pub enum CaptureKind {
    Prompt(Record),
    Stop(Option<Record>),
    Forget(Record),
    Write,
}

pub fn capture_event(host: Host, input: &Value) -> Result<Option<CaptureEvent<'_>>, Rejection> {
    if host == Host::Agy {
        return agy::normalize(input);
    }
    capture_event_with_ids(host, input, input["cwd"].as_str(), input.get("turn_id"))
}

pub(crate) fn capture_event_with_ids<'a>(
    host: Host,
    value: &'a Value,
    directory: Option<&'a str>,
    turn_id: Option<&'a Value>,
) -> Result<Option<CaptureEvent<'a>>, Rejection> {
    let Some(input) = input::normalize(host, value, directory, turn_id)? else {
        return Ok(None);
    };
    Ok(from_input(host, input))
}

fn from_input(host: Host, input: input::Input<'_>) -> Option<CaptureEvent<'_>> {
    let input::Input {
        directory,
        session,
        turn,
        direct,
        body,
    } = input;
    let record = |body| Record {
        source: host.source().into(),
        directory: directory.into(),
        session: session.into(),
        turn: turn.to_string(),
        body,
    };
    let kind = match body {
        input::Body::Prompt(prompt) => {
            if host == Host::ClaudeCode && task_notifications(prompt) {
                return None;
            }
            CaptureKind::Prompt(record(Content::User {
                content: prompt.into(),
            }))
        }
        input::Body::Stop(message) => {
            CaptureKind::Stop(message.filter(|s| !s.is_empty()).map(|content| {
                record(Content::Assistant {
                    content: content.into(),
                })
            }))
        }
        input::Body::Forget => CaptureKind::Forget(record(Content::ForgetTurn)),
        input::Body::Write => CaptureKind::Write,
    };
    Some(CaptureEvent {
        direct_host: direct.then_some(host),
        directory,
        session,
        turn,
        kind,
    })
}

#[derive(Debug, PartialEq, Eq)]
enum Delegation {
    Delegated,
    Direct,
    Unknown,
}

fn codex_delegation(path: Option<&str>) -> Delegation {
    use std::io::{BufRead, Read};

    const FIRST_LINE_LIMIT: u64 = 1 << 20;

    let Some(path) = path.filter(|path| !path.is_empty()) else {
        return Delegation::Unknown;
    };
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let Ok(file) = options.open(path) else {
        return Delegation::Unknown;
    };
    if !file.metadata().is_ok_and(|metadata| metadata.is_file()) {
        return Delegation::Unknown;
    }
    // The extra byte distinguishes EOF at the limit from a truncated first line.
    let mut reader = std::io::BufReader::new(file.take(FIRST_LINE_LIMIT + 1));
    let mut line = Vec::new();
    if reader.read_until(b'\n', &mut line).is_err() || line.len() as u64 > FIRST_LINE_LIMIT {
        return Delegation::Unknown;
    }
    let Ok(metadata) = serde_json::from_slice::<Value>(&line) else {
        return Delegation::Unknown;
    };
    if metadata["type"] != "session_meta" {
        return Delegation::Unknown;
    }
    let Some(payload) = metadata["payload"].as_object() else {
        return Delegation::Unknown;
    };
    // Forks have new turns of their own. Only the history importer skips their replay.
    if ["parent_thread_id", "agent_path", "agent_role"]
        .iter()
        .any(|field| payload.get(*field).is_some_and(|value| !value.is_null()))
        || !matches!(
            payload.get("source").and_then(Value::as_str),
            Some("cli" | "vscode" | "exec")
        )
        || payload
            .get("thread_source")
            .is_some_and(|value| !value.is_null() && value.as_str() != Some("user"))
    {
        return Delegation::Delegated;
    }
    match payload.get("originator").and_then(Value::as_str) {
        Some(originator) if delegated_codex_originator(originator) => Delegation::Delegated,
        Some(_) => Delegation::Direct,
        None => Delegation::Unknown,
    }
}

pub(crate) fn delegated_codex_originator(originator: &str) -> bool {
    // Claude Code's Codex plugin sets app-server clientInfo.name, recorded here as originator.
    originator == "Claude Code"
}

/// Claude Code submits background task completions as prompts. Its Hook payload
/// carries no origin, unlike the transcript the history import reads, so only a
/// prompt made entirely of notifications is left out.
fn task_notifications(prompt: &str) -> bool {
    const OPEN: &str = "<task-notification>";
    const CLOSE: &str = "</task-notification>";
    let mut rest = prompt.trim();
    while let Some(body) = rest.strip_prefix(OPEN) {
        let Some(end) = body.find(CLOSE).filter(|&end| !body[..end].contains(OPEN)) else {
            return false;
        };
        rest = body[end + CLOSE.len()..].trim_start();
        if rest.is_empty() {
            return true;
        }
    }
    false
}

/// One host response for the reminder and any local persona context.
/// A capture failure is never returned, so it cannot reach the conversation.
#[derive(Default)]
pub struct CaptureOutput {
    pub nudge: bool,
    pub context: Option<String>,
}

impl CaptureOutput {
    pub fn json(&self, host: Host) -> Value {
        let limit = if self.nudge {
            persona_context_limit()
        } else {
            HOST_LIMIT
        };
        let persona = self
            .context
            .as_deref()
            .filter(|text| text.encode_utf16().nth(limit).is_none());
        if !self.nudge && persona.is_none() {
            return json!({});
        }
        let context = [self.nudge.then_some(NUDGE_MESSAGE), persona]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(CONTEXT_SEPARATOR);
        if host == Host::Agy {
            return json!({"injectSteps":[{"systemMessage":{"systemMessage":context}}]});
        }
        let event = if host == Host::Gemini {
            "BeforeAgent"
        } else {
            "UserPromptSubmit"
        };
        json!({"hookSpecificOutput":{
            "hookEventName":event, "additionalContext":context
        }})
    }
}

#[cfg(test)]
mod input_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oversized_context_never_reaches_the_host() {
        for nudge in [true, false] {
            let limit = if nudge {
                persona_context_limit()
            } else {
                HOST_LIMIT
            };
            let mut output = CaptureOutput {
                nudge,
                context: Some(format!("🌌{}", "a".repeat(limit - 2))),
            };
            let delivered = output.json(Host::ClaudeCode);
            assert_eq!(
                delivered["hookSpecificOutput"]["additionalContext"]
                    .as_str()
                    .unwrap()
                    .encode_utf16()
                    .count(),
                HOST_LIMIT
            );
            output.context.as_mut().unwrap().push('a');
            assert_eq!(
                output.json(Host::ClaudeCode),
                CaptureOutput {
                    nudge,
                    context: None
                }
                .json(Host::ClaudeCode)
            );
        }
    }

    #[test]
    fn all_hosts_deliver_context_with_or_without_a_nudge() {
        for host in [Host::Codex, Host::ClaudeCode, Host::Gemini, Host::Agy] {
            for nudge in [false, true] {
                let output = CaptureOutput {
                    nudge,
                    context: Some("private context".into()),
                }
                .json(host);
                let text = if host == Host::Agy {
                    &output["injectSteps"][0]["systemMessage"]["systemMessage"]
                } else {
                    &output["hookSpecificOutput"]["additionalContext"]
                };
                let expected = if nudge {
                    format!("{NUDGE_MESSAGE}\n\nprivate context")
                } else {
                    "private context".into()
                };
                assert_eq!(text, &expected);
            }
        }
    }

    fn codex_input(event: &str, transcript_path: &Value) -> Value {
        let mut input = json!({
            "cwd":"/project", "session_id":"session", "hook_event_name":event,
            "transcript_path":transcript_path, "model":"synthetic",
            "permission_mode":"default", "turn_id":"turn"
        });
        match event {
            "UserPromptSubmit" => input["prompt"] = json!("prompt"),
            "Stop" => input["last_assistant_message"] = json!("response"),
            "PostToolUse" => {
                input["tool_name"] = json!(FORGET_TOOL);
                input["tool_use_id"] = json!("tool");
                input["tool_input"] = json!({"action":"preview"});
                input["tool_response"] = json!("private");
            }
            _ => panic!("unsupported test event: {event}"),
        }
        input
    }

    fn write_transcript(path: &std::path::Path, originator: &str) {
        let metadata = json!({
            "type":"session_meta",
            "payload":{"source":"cli","originator":originator}
        });
        std::fs::write(path, format!("{metadata}\n{{}}\n")).unwrap();
    }

    fn write_input(host: Host, path: &Value) -> Value {
        let mut input = match host {
            Host::Codex => codex_input("PostToolUse", path),
            Host::Gemini | Host::Agy => unreachable!("Codex/Claude fixture"),
            Host::ClaudeCode => json!({
                "cwd":"/project", "session_id":"session", "hook_event_name":"PostToolUse",
                "transcript_path":path, "turn_id":"turn"
            }),
        };
        input["tool_name"] = json!(WRITE_TOOL);
        input
    }

    #[test]
    fn successful_memory_writes_are_events_for_both_hosts() {
        for host in [Host::Codex, Host::ClaudeCode] {
            let mut input = write_input(host, &Value::Null);
            assert!(matches!(
                capture_event(host, &input).unwrap().unwrap().kind,
                CaptureKind::Write
            ));
            if host == Host::ClaudeCode {
                input["hook_event_name"] = json!("PostToolUseFailure");
                assert!(capture_event(host, &input).unwrap().is_none());
            }
        }
    }

    #[test]
    fn empty_stops_retain_their_session_and_turn() {
        for host in [Host::ClaudeCode, Host::Codex] {
            for empty in [Value::Null, json!("")] {
                let mut input = codex_input("Stop", &Value::Null);
                input["last_assistant_message"] = empty;
                let event = capture_event(host, &input).unwrap().unwrap();
                assert_eq!((event.session, event.turn.as_ref()), ("session", "turn"));
                assert!(matches!(event.kind, CaptureKind::Stop(None)));
            }
        }
    }

    #[test]
    fn only_a_confirmed_direct_codex_transcript_can_be_nudged() {
        let directory = tempfile::tempdir().unwrap();
        let transcript = directory.path().join("transcript.jsonl");
        let input = codex_input("UserPromptSubmit", &json!(transcript));
        for path in [Value::Null, json!(""), json!(transcript)] {
            assert_eq!(codex_delegation(path.as_str()), Delegation::Unknown);
        }
        for data in [
            "",
            "not json\n",
            "{\"type\":\"event_msg\"}\n",
            "{\"type\":\"session_meta\"}\n",
            "{\"type\":\"session_meta\",\"payload\":{\"source\":\"cli\"}}\n",
        ] {
            std::fs::write(&transcript, data).unwrap();
            assert_eq!(
                codex_delegation(input["transcript_path"].as_str()),
                Delegation::Unknown
            );
            assert_eq!(
                capture_event(Host::Codex, &input)
                    .unwrap()
                    .unwrap()
                    .direct_host,
                None
            );
        }
        write_transcript(&transcript, "Claude Code");
        assert_eq!(
            codex_delegation(input["transcript_path"].as_str()),
            Delegation::Delegated
        );
        write_transcript(&transcript, "codex-tui");
        assert_eq!(
            codex_delegation(input["transcript_path"].as_str()),
            Delegation::Direct
        );
        assert_eq!(
            capture_event(Host::Codex, &input)
                .unwrap()
                .unwrap()
                .direct_host,
            Some(Host::Codex)
        );
    }

    #[test]
    fn codex_delegation_accepts_a_complete_first_line_up_to_one_mib() {
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("session.jsonl");
        let meta = br#"{"type":"session_meta","payload":{"originator":"Claude Code"}}"#;
        let limit = 1 << 20;
        for (len, newline, expected) in [
            (meta.len(), false, Delegation::Delegated),
            (limit, false, Delegation::Delegated),
            (limit, true, Delegation::Delegated),
            (limit + 1, false, Delegation::Unknown),
            (limit + 1, true, Delegation::Unknown),
        ] {
            let mut data = meta.to_vec();
            data.resize(len, b' ');
            if newline {
                data[len - 1] = b'\n';
                data.extend_from_slice(b"ignored second line");
            }
            std::fs::write(&transcript, data).unwrap();
            assert_eq!(
                codex_delegation(transcript.to_str()),
                expected,
                "{len} {newline}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn codex_delegation_follows_regular_file_symlinks_and_returns_promptly_for_a_fifo() {
        use std::{os::unix::fs::symlink, process::Command, sync::mpsc, time::Duration};
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("session.jsonl");
        write_transcript(&transcript, "Claude Code");
        let link = dir.path().join("link");
        symlink(&transcript, &link).unwrap();
        assert_eq!(codex_delegation(link.to_str()), Delegation::Delegated);

        let fifo = dir.path().join("fifo");
        assert!(
            Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || tx.send(codex_delegation(fifo.to_str())).unwrap());
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            Delegation::Unknown
        );
    }

    #[test]
    fn codex_delegated_transcripts_are_skipped_for_capture_events() {
        let directory = tempfile::tempdir().unwrap();
        let transcript = directory.path().join("transcript.jsonl");
        let transcript_path = json!(transcript.to_str().unwrap());

        write_transcript(&transcript, "Claude Code");
        for event in ["UserPromptSubmit", "Stop", "PostToolUse"] {
            assert!(
                capture_event(Host::Codex, &codex_input(event, &transcript_path))
                    .unwrap()
                    .is_none(),
                "{event} should be skipped for a delegated Codex conversation"
            );
        }

        write_transcript(&transcript, "codex-tui");
        for event in ["UserPromptSubmit", "Stop", "PostToolUse"] {
            assert!(
                capture_event(Host::Codex, &codex_input(event, &transcript_path))
                    .unwrap()
                    .is_some(),
                "{event} should still be captured for codex-tui"
            );
        }
    }

    #[test]
    fn codex_session_metadata_filters_non_user_threads_and_keeps_forks() {
        let directory = tempfile::tempdir().unwrap();
        let transcript = directory.path().join("session.jsonl");
        let input = codex_input("UserPromptSubmit", &json!(transcript));
        let direct = json!({"originator":"codex-tui","source":"cli"});
        for (field, value, skip) in [
            ("parent_thread_id", json!("parent"), true),
            ("agent_path", json!([]), true),
            ("agent_role", json!("worker"), true),
            ("parent_thread_id", Value::Null, false),
            ("forked_from_id", json!("parent"), false),
            ("source", json!("vscode"), false),
            ("source", json!("exec"), false),
            ("source", json!("appServer"), true),
            ("source", json!({"subagent":"review"}), true),
            ("source", Value::Null, true),
            ("thread_source", json!("user"), false),
            ("thread_source", Value::Null, false),
            ("thread_source", json!("subagent"), true),
            ("thread_source", json!({}), true),
        ] {
            let mut payload = direct.clone();
            payload[field] = value;
            std::fs::write(
                &transcript,
                json!({"type":"session_meta","payload":payload}).to_string(),
            )
            .unwrap();
            let event = capture_event(Host::Codex, &input).unwrap();
            assert_eq!(event.is_none(), skip, "{payload}");
            if let Some(event) = event {
                assert_eq!(event.direct_host, Some(Host::Codex));
            }
        }
    }

    #[test]
    fn codex_transcript_filter_applies_only_to_codex() {
        let directory = tempfile::tempdir().unwrap();
        let transcript = directory.path().join("transcript.jsonl");
        write_transcript(&transcript, "Claude Code");
        let raw = json!({
            "cwd":"/project", "session_id":"session", "hook_event_name":"UserPromptSubmit",
            "transcript_path":transcript.to_str().unwrap(), "prompt_id":"turn", "prompt":"prompt"
        });
        let claude = crate::claude_code_hook::normalize(&raw, Some("/project")).unwrap();
        assert!(claude.is_some());
    }

    #[test]
    fn claude_task_notifications_are_not_captured_as_user_utterances() {
        use crate::capture::Content;

        let prompt = |text: &str| {
            json!({
                "cwd":"/project", "session_id":"session", "hook_event_name":"UserPromptSubmit",
                "transcript_path":null, "turn_id":"turn", "prompt":text
            })
        };
        let notification = "<task-notification>\n<task-id>b1</task-id>\n<status>completed</status>\n</task-notification>";
        for text in [
            notification.to_owned(),
            format!("{notification}\n{notification}\n"),
        ] {
            assert!(
                capture_event(Host::ClaudeCode, &prompt(&text))
                    .unwrap()
                    .is_none()
            );
        }
        for kept in [
            format!("Why did this arrive?\n{notification}"),
            format!("{notification}\nWhy did both arrive?\n{notification}"),
            format!("<task-notification>\nWhere is the closing tag?\n{notification}"),
        ] {
            assert!(matches!(
                capture_event(Host::ClaudeCode, &prompt(&kept)).unwrap().unwrap().kind,
                CaptureKind::Prompt(Record { body: Content::User { content }, .. }) if content == kept
            ));
        }
        let codex = json!({
            "cwd":"/project", "session_id":"session", "hook_event_name":"UserPromptSubmit",
            "transcript_path":null, "model":"synthetic", "permission_mode":"default",
            "turn_id":"turn", "prompt":notification
        });
        assert!(matches!(
            capture_event(Host::Codex, &codex).unwrap().unwrap().kind,
            CaptureKind::Prompt(Record { body: Content::User { content }, .. }) if content == notification
        ));
    }
}
