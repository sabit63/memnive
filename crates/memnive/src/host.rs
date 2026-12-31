//! Host identities, persona context budgets and delivery metrics shared by runtime clients.
use serde_json::Value;
pub(crate) mod metrics;
pub use metrics::ContextMetrics;

/// Includes Worker startup, authentication and the context search.
pub const PERSONA_CONTEXT_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(1_250);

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
}

pub(crate) fn delegated_codex_originator(originator: &str) -> bool {
    // Claude Code's Codex plugin sets app-server clientInfo.name, recorded here as originator.
    originator == "Claude Code"
}

pub(crate) const QUERY_LIMIT: usize = 2_048;

pub(crate) fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

pub(crate) fn bytes(chars: impl Iterator<Item = char>, mut left: usize) -> usize {
    chars
        .map_while(|c| {
            left = left.checked_sub(c.len_utf16())?;
            Some(c.len_utf8())
        })
        .sum::<usize>()
}

pub(crate) fn excerpt(text: &str, limit: usize) -> String {
    if text.encode_utf16().nth(limit).is_none() {
        return text.to_owned();
    }
    const GAP: &str = " […] ";
    let available = limit - units(GAP);
    let head = bytes(text.chars(), available / 2);
    let tail = bytes(text.chars().rev(), available - available / 2);
    format!("{}{GAP}{}", &text[..head], &text[text.len() - tail..])
}

pub(crate) fn persona_query(prompt: &str) -> String {
    excerpt(prompt, QUERY_LIMIT)
}

/// Map a memory_write direction action to its Worker operation argument.
pub(crate) fn direction_action(action: &str) -> Option<&'static str> {
    match action {
        "persona_direction_set" => Some("set"),
        "persona_direction_clear" => Some("clear"),
        "persona_direction_reset" => Some("reset"),
        _ => None,
    }
}
