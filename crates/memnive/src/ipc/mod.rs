//! The existing length-prefixed JSON transport, shared by Worker adapters.
pub(crate) mod accept;
mod client;
#[cfg(any(feature = "cli", feature = "dashboard-client"))]
pub mod launcher;
mod local;
pub use client::WorkerIpcClient;
pub(crate) use local::ServerStream;
pub use local::{LocalAddress, LocalListener, LocalStream, WorkerEndpoint, connect};

/// Maximum time to establish a Worker connection, including its hello.
#[cfg(unix)]
pub const CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
#[cfg(windows)]
pub const CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);
