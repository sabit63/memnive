#[path = "common/worker.rs"]
mod worker_fixture;

#[cfg(windows)]
#[path = "common/windows.rs"]
mod test_private;

#[cfg(feature = "cli")]
mod agy_hook;
#[cfg(feature = "cli")]
mod claude_code_hook;
mod cli_maintenance;
mod cli_memory_export;
#[cfg(feature = "cli")]
mod cli_setup_persona_template;
#[cfg(feature = "cli")]
mod cli_status;
#[cfg(feature = "cli")]
mod cli_tool;
#[cfg(feature = "cli")]
mod gemini_hook;
mod ipc;
mod ipc_client;
mod keys;
mod worker;
mod worker_admin;
mod worker_idle;

#[cfg(feature = "cli")]
#[path = "common/cli_invoke.rs"]
mod cli_invoke;

mod access_redaction_canonical;
