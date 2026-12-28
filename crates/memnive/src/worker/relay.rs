//! Authenticated TCP transport shared by registration and Worker sessions.
mod capture;
mod client;
pub(super) use capture::start_capture;

#[derive(Clone)]
pub(super) struct WorkerPeer {
    pub registration: String,
    pub revoked: tokio::sync::watch::Receiver<()>,
    pub environment: Environment,
}
pub(super) mod config;
mod devices;
mod server;
pub(super) mod snapshot;

#[cfg(feature = "cli")]
pub use client::upload;
pub(super) use client::{Client, Link};
pub use config::Settings;
pub(super) use devices::Registry;
pub(super) use server::Server;

use super::environment::LocalEnvironment;
use memnive_protocol::{
    frame,
    relay::{self, Environment, Version},
};
use serde::{Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::{io, sync::OnceLock, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::TcpStream,
};

const HANDSHAKE: Duration = Duration::from_secs(4);
const REQUEST: Duration = Duration::from_secs(25);
const HEARTBEAT: Duration = Duration::from_secs(10);
const SILENCE: Duration = Duration::from_secs(30);
const APP: &str = env!("CARGO_PKG_VERSION");

impl From<&LocalEnvironment> for Environment {
    fn from(local: &LocalEnvironment) -> Self {
        Self {
            id: local.id.to_string(),
            name: local.info.name.clone(),
            os: local.info.os.clone(),
            os_version: local.info.os_version.clone(),
        }
    }
}

fn version() -> &'static Version {
    static VERSION: OnceLock<Version> = OnceLock::new();
    VERSION.get_or_init(|| Version {
        application: APP.into(),
        relay: relay::VERSION,
        contract: crate::encoding::hex(&Sha256::digest(relay::contracts().to_string())),
    })
}

fn configure(stream: &TcpStream) -> io::Result<()> {
    stream.set_nodelay(true)?;
    socket2::SockRef::from(stream).set_tcp_keepalive(
        &socket2::TcpKeepalive::new()
            .with_time(Duration::from_secs(60))
            .with_interval(HEARTBEAT),
    )
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "Invalid Worker relay frame.")
}

trait Stream: AsyncRead + AsyncWrite + Unpin + Send {
    fn disconnected(&mut self) -> bool;
}

impl Stream for TcpStream {
    fn disconnected(&mut self) -> bool {
        !self
            .try_read(&mut [0])
            .is_err_and(|err| err.kind() == io::ErrorKind::WouldBlock)
    }
}

fn encode(value: &impl Serialize) -> io::Result<Vec<u8>> {
    frame::encode_frame(&serde_json::to_value(value)?)
}

async fn send(
    stream: &mut (impl AsyncWrite + Unpin + ?Sized),
    value: &impl Serialize,
) -> io::Result<()> {
    let bytes = encode(value)?;
    stream.write_all(&bytes).await
}

async fn read<T: DeserializeOwned>(
    stream: &mut (impl AsyncRead + Unpin + ?Sized),
    limit: usize,
) -> io::Result<T> {
    let length = stream.read_u32().await? as usize;
    if !(1..=limit).contains(&length) {
        return Err(invalid());
    }
    let mut bytes = vec![0; length];
    stream.read_exact(&mut bytes).await?;
    serde_json::from_slice(&bytes).map_err(|_| invalid())
}

async fn negotiate(stream: &mut (impl Stream + ?Sized)) -> io::Result<Version> {
    send(stream, version()).await?;
    let peer: Version = read(stream, 1024).await?;
    if peer.application.is_empty()
        || peer.application.len() > 80
        || !peer
            .application
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".+-".contains(&b))
    {
        return Err(invalid());
    }
    Ok(peer)
}

fn compatible(peer: &Version) -> bool {
    peer.relay == version().relay && peer.contract == version().contract
}

pub(super) use client::{failure, local, status, time_zone};

#[derive(Default)]
pub(super) enum Context {
    #[default]
    Local,
    Peer(Environment, tokio::sync::watch::Receiver<()>),
    Operation {
        time_zone: Option<String>,
        persona_enabled: bool,
    },
    Transfer {
        generation: String,
        action: Box<relay::Transfer>,
    },
    Terminal {
        hello: Option<serde_json::Value>,
        persona_inventory: Option<serde_json::Value>,
        status: serde_json::Value,
        stale: bool,
    },
    Reply(super::WorkerResponse),
}

pub(super) fn local_state(home: &std::path::Path, state: &str) -> io::Result<serde_json::Value> {
    let store = crate::capture::Store::for_home(home)?;
    let ingestion = store.ingestion()?;
    Ok(serde_json::json!({"workerState":state,"ingestion":ingestion}))
}

pub(super) fn diagnosis(status: &serde_json::Value) -> serde_json::Value {
    let database = if status["state"] == "unchecked" {
        serde_json::json!({"id":"database","state":"skipped"})
    } else {
        serde_json::json!({"id":"database","state":"warning","reason":"DATABASE_USAGE_UNAVAILABLE"})
    };
    serde_json::json!({"pathDisplay":"Upstream Worker","storage":{"state":"unavailable","reason":"CAPABILITY_UNAVAILABLE"},
        "upstream":status,"checks":[database,{"id":"capture","state":"skipped"}]})
}

pub(super) fn diagnostics(
    home: &std::path::Path,
    method: &str,
    status: &serde_json::Value,
) -> crate::error::DispatchResult {
    let local =
        local_state(home, "ready").map_err(crate::error::DispatchError::internal_with_cause)?;
    if method == "system.diagnose" {
        let mut value = diagnosis(status);
        value["local"] = local;
        return Ok(value);
    }
    Ok(
        serde_json::json!({"upstream":status,"workerState":"ready","storage":{"state":"unavailable","reason":"CAPABILITY_UNAVAILABLE"},
        "capabilities":{"fts":"unavailable","vector":"unavailable"},"work":{"running":false,"pending":false,"blocked":false},"providerHealth":[],"local":local,"ingestion":local["ingestion"],"reasons":["DATABASE_USAGE_UNAVAILABLE"]}),
    )
}

#[cfg(test)]
mod tests;
