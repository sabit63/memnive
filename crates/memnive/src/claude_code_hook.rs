//! Normalize Claude Code's extensible Hook input using its project and prompt identifiers.
pub use crate::hook::Rejection;
use crate::hook::{CaptureEvent, Host, capture_event_with_ids};
use serde_json::{Value, json};

pub fn normalize<'a>(
    input: &'a Value,
    project_dir: Option<&'a str>,
) -> Result<Option<CaptureEvent<'a>>, Rejection> {
    capture_event_with_ids(Host::ClaudeCode, input, project_dir, input.get("prompt_id"))
}

/// Use the same real-path spelling as Hook queueing and Worker session binding.
/// This helper resolves filesystem paths only; it does not open a database.
pub fn project_directory(path: &std::path::Path) -> std::io::Result<std::path::PathBuf> {
    crate::platform::directory(&json!(path))
        .map(std::path::PathBuf::from)
        .map_err(|_| std::io::Error::other("Invalid Claude Code project directory"))
}

#[cfg(test)]
#[path = "claude_code_hook_tests.rs"]
mod tests;
