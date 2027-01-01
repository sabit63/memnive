//! Local memory runtime with embedded and IPC access through a shared Worker.
//!
//! [Worker] owns the dispatcher and optional IPC server. Embedded callers use
//! [WorkerConnection] to send the same handshake and requests as socket clients.
//! A closed [WorkerResponse] requires a new connection and handshake. Call
//! [Worker::shutdown] to wait for cleanup before exiting the host.

/// What an agent saves on its own with memory_write remember. One source for the
/// MCP instructions, the installed usage instructions, the save skill and the Hook reminder.
macro_rules! save_criteria {
    () => {
        "- Lasting beyond this session.
- Consequential for a future decision or action.
- Specific to this user, Scope or folder.
- Hard to recover from code, docs or git history.

Omit doubtful items and anything the user asks to forget or not to save. Use one standalone sentence per item in the conversation's language. Include reasons for decisions or how to avoid a mistake. Group work bullets by speaker, one call each (user for their decisions and preferences, assistant for your findings). Save each persona note separately. Set source to your agent name, e.g. codex or claude-code.

Save on your own only to work Scopes. Write to the persona notes Scope only when the user explicitly asks the persona for something lasting, including changes and withdrawals. If unsure which Scope, save to work without asking."
    };
}

/// Work is blocked until the Scope grants the required permission.
pub const SCOPE_PERMISSION_REQUIRED: &str = "SCOPE_PERMISSION_REQUIRED";

mod api;
pub mod canonical;
pub mod capture;
pub mod claude_code_hook;
mod contract_validation;
#[cfg(feature = "dashboard-http")]
pub mod dashboard;
#[cfg(feature = "dashboard-assets")]
pub mod dashboard_assets;
#[cfg(feature = "dashboard-client")]
#[path = "dashboard/worker.rs"]
pub mod dashboard_client;
mod dashboard_protocol;
mod dashboard_staging;
pub mod directory_settings;
pub mod encoding;
mod error;
mod history;
pub mod hook;
mod host;
#[cfg(feature = "cli")]
pub mod host_setup;
#[cfg(any(feature = "dashboard-http", feature = "mcp-http"))]
mod http;
mod integration;
pub mod ipc;
pub mod keys;
mod markdown;
#[cfg(feature = "mcp")]
pub mod mcp;
pub mod memory_export;
pub mod platform;
mod presentation;
pub mod process_environment;
#[cfg(feature = "cli")]
pub mod provider_credentials;
mod providers;
pub mod redaction;
#[cfg(feature = "cli")]
pub mod release;
pub mod scope_host;
#[cfg(feature = "cli")]
pub mod shortcut;
#[cfg(feature = "mcp")]
#[doc(hidden)]
pub mod status_command;
#[cfg(all(test, windows))]
#[path = "../tests/common/windows.rs"]
mod test_private;
pub mod transfer_ledger;
#[cfg(feature = "cli")]
pub mod user_path;
mod worker;
pub mod worker_logs;
#[cfg(feature = "cli")]
pub use worker::upload;
pub use worker::{
    DatabaseUpload, Download, TransferProgress, Worker, WorkerConnection, WorkerResponse,
    WorkerSettings, WorkerStatus,
};

#[derive(Debug)]
pub enum RuntimeError {
    Io(std::io::Error),
    Stopped,
    Internal(&'static str),
}
impl std::fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "{e}"),
            Self::Stopped => write!(f, "WORKER_STOPPED"),
            Self::Internal(reason) => write!(f, "{reason}"),
        }
    }
}
impl std::error::Error for RuntimeError {}
impl From<std::io::Error> for RuntimeError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}
pub type Result<T> = std::result::Result<T, RuntimeError>;
