use super::{Reply, Request, invalid};
use crate::worker::relay::{self, Environment, HANDSHAKE, SILENCE, client, config, read, send};
use memnive_core::Cancel;
use memnive_protocol::{
    frame::MAX_JSON_PAYLOAD_BYTES,
    relay::{Admission, Handshake},
};
use std::{io, time::Duration};
use tokio::time::{sleep, timeout};
use uuid::Uuid;

// Keep CLI diagnostics and retry decisions independent of the upstream failure category.
#[derive(Debug)]
struct Upstream(io::ErrorKind, io::Error);

impl std::fmt::Display for Upstream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.1.fmt(f)
    }
}

impl std::error::Error for Upstream {}

pub(in crate::worker::relay) fn upstream_error(kind: io::ErrorKind, error: io::Error) -> io::Error {
    io::Error::new(error.kind(), Upstream(kind, error))
}

pub(super) fn upstream_kind(error: &io::Error) -> Option<io::ErrorKind> {
    error.get_ref()?.downcast_ref::<Upstream>().map(|e| e.0)
}

pub(in crate::worker::relay) fn transport(error: io::Error) -> io::Error {
    if upstream_kind(&error).is_some() || error.kind() == io::ErrorKind::InvalidData {
        error
    } else {
        upstream_error(io::ErrorKind::NotConnected, error)
    }
}

pub(super) struct Channel {
    pub upstream: config::Upstream,
    pub environment: Environment,
    pub database: Uuid,
    pub stream: Option<Box<dyn relay::Stream>>,
    pub cancel: Cancel,
}

pub(super) async fn connect(
    upstream: &config::Upstream,
    environment: &Environment,
) -> io::Result<(Box<dyn relay::Stream>, Uuid)> {
    let stream = client::dial(&upstream.host, upstream.port)
        .await
        .map_err(transport)?;
    authenticate(Box::new(stream), upstream, environment)
        .await
        .map_err(transport)
}

pub(super) async fn authenticate(
    mut stream: Box<dyn relay::Stream>,
    upstream: &config::Upstream,
    environment: &Environment,
) -> io::Result<(Box<dyn relay::Stream>, Uuid)> {
    timeout(HANDSHAKE, async {
        if !relay::compatible(&relay::negotiate(stream.as_mut()).await?) {
            return Err(upstream_error(io::ErrorKind::Unsupported, invalid()));
        }
        send(
            &mut stream,
            &Handshake::Snapshot {
                registration_id: upstream.registration_id.clone(),
                token: upstream.token.clone(),
                environment: environment.clone(),
            },
        )
        .await?;
        let Admission::Accepted { database_id } = read(&mut stream, 4096).await? else {
            return Err(upstream_error(io::ErrorKind::PermissionDenied, invalid()));
        };
        Ok((stream, database_id.parse().map_err(|_| invalid())?))
    })
    .await?
}

async fn exchange(stream: &mut Box<dyn relay::Stream>, request: &Request) -> io::Result<Reply> {
    timeout(SILENCE, send(stream, request)).await??;
    loop {
        let reply = timeout(SILENCE, read(stream, MAX_JSON_PAYLOAD_BYTES)).await??;
        if !matches!(reply, Reply::Alive) {
            return Ok(reply);
        }
    }
}

impl Channel {
    pub async fn request(&mut self, request: Request) -> io::Result<Reply> {
        let upstream = &self.upstream;
        for attempt in 0..=3 {
            self.cancel.check().map_err(io::Error::other)?;
            let operation = async {
                if self.stream.is_none() {
                    let (stream, database) = connect(upstream, &self.environment).await?;
                    if let Request::Restore { id } = &request
                        && *id == database.to_string()
                    {
                        return Ok(Reply::Restored);
                    }
                    if database != self.database {
                        return Err(upstream_error(
                            io::ErrorKind::InvalidInput,
                            io::Error::other("Upstream database changed. Retry the transfer."),
                        ));
                    }
                    self.stream = Some(stream);
                }
                exchange(self.stream.as_mut().expect("connected"), &request).await
            };
            let result = tokio::select! {
                result=operation=>result,
                ()=async{while !self.cancel.is_cancelled(){sleep(Duration::from_millis(100)).await}}=>Err(io::Error::other("Transfer cancelled.")),
            };
            match result {
                Ok(Reply::Failed) => {
                    return Err(io::Error::other(
                        "Upstream snapshot failed. Check available space and database status.",
                    ));
                }
                Ok(reply) => return Ok(reply),
                Err(e) => {
                    self.stream = None;
                    if attempt == 3
                        || self.cancel.is_cancelled()
                        || matches!(e.kind(), io::ErrorKind::InvalidData | io::ErrorKind::Other)
                    {
                        return Err(transport(e));
                    }
                    eprintln!("Connection lost. Reconnecting to the upstream Worker…");
                    sleep(Duration::from_millis(250 << attempt)).await;
                }
            }
        }
        unreachable!()
    }
}
