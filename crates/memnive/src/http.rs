//! HTTP/1 peers may spend as long as necessary waiting for a Worker response.
//! Only a socket write that stops making progress starts the write timer.

use crate::ipc::accept::Acceptor;
pub(super) use crate::ipc::accept::accept_with_retry;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use http_body_util::{BodyExt, Limited};
use hyper::{HeaderMap, Request, body::Incoming, server::conn::http1};
use hyper_util::rt::TokioTimer;
use serde_json::Value;
use sha2::{Digest, Sha256, digest::CtOutput};
use std::{
    io::{self, IoSlice},
    net::SocketAddr,
    pin::Pin,
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::TcpListener,
    time::Sleep,
};

pub(super) const HEADER_LIMIT: usize = 64 * 1024;
pub(super) const CONNECTION_LIMIT: usize = 64;

pub(super) fn random_token() -> io::Result<String> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).map_err(io::Error::other)?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

// CtOutput compares fixed-size digests in constant time.
pub(super) fn digest(token: &str) -> CtOutput<Sha256> {
    Sha256::digest(token.as_bytes()).into()
}

pub(super) fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?.to_str().ok()?;
    if values.next().is_some() {
        return None;
    }
    Some(value)
}

pub(super) async fn json_body(
    request: Request<Incoming>,
    limit: usize,
    timeout: Duration,
) -> std::result::Result<Value, (u16, &'static str)> {
    if let Some(length) = header(request.headers(), "content-length")
        && length
            .parse::<u64>()
            .map_or(true, |length| length > limit as u64)
    {
        return Err((413, "request body is too large"));
    }
    let collected =
        tokio::time::timeout(timeout, Limited::new(request.into_body(), limit).collect()).await;
    let bytes = match collected {
        Ok(Ok(body)) => body.to_bytes(),
        Ok(Err(error)) if error.is::<http_body_util::LengthLimitError>() => {
            return Err((413, "request body is too large"));
        }
        _ => return Err((408, "request timeout")),
    };
    serde_json::from_slice(&bytes).map_err(|_| (400, "invalid json"))
}
impl Acceptor for TcpListener {
    type Stream = (tokio::net::TcpStream, SocketAddr);
    async fn accept(&mut self) -> io::Result<Self::Stream> {
        TcpListener::accept(self).await
    }
}
pub(super) fn http1(timeout: Duration) -> http1::Builder {
    let mut builder = http1::Builder::new();
    builder
        .timer(TokioTimer::new())
        // Dashboard requests rely on EOF dropping the service future and its Worker socket.
        .half_close(false)
        .header_read_timeout(timeout)
        .max_buf_size(HEADER_LIMIT)
        .max_headers(128);
    builder
}

pub(super) struct WriteTimeout<I> {
    io: I,
    timeout: Duration,
    stalled: Option<Pin<Box<Sleep>>>,
}

impl<I> WriteTimeout<I> {
    pub(super) fn new(io: I, timeout: Duration) -> Self {
        Self {
            io,
            timeout,
            stalled: None,
        }
    }

    fn check(
        &mut self,
        write: Poll<io::Result<usize>>,
        cx: &mut Context<'_>,
    ) -> Poll<io::Result<usize>> {
        if write.is_ready() {
            self.stalled = None;
            return write;
        }
        let timer = self
            .stalled
            .get_or_insert_with(|| Box::pin(tokio::time::sleep(self.timeout)));
        timer
            .as_mut()
            .poll(cx)
            .map(|()| Err(io::ErrorKind::TimedOut.into()))
    }
}

impl<I: AsyncRead + Unpin> AsyncRead for WriteTimeout<I> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_read(cx, buf)
    }
}

impl<I: AsyncWrite + Unpin> AsyncWrite for WriteTimeout<I> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let write = Pin::new(&mut self.io).poll_write(cx, buf);
        self.check(write, cx)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let write = Pin::new(&mut self.io).poll_write_vectored(cx, bufs);
        self.check(write, cx)
    }

    fn is_write_vectored(&self) -> bool {
        self.io.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::Full;
    use hyper::{Response, body::Bytes, service::service_fn};
    use hyper_util::rt::TokioIo;
    use std::convert::Infallible;
    use tokio::{
        io::{AsyncWriteExt, duplex},
        time::timeout,
    };

    #[tokio::test]
    async fn stalled_response_releases_the_http_connection() {
        let (mut peer, socket) = duplex(256);
        let deadline = Duration::from_millis(30);
        let connection = http1(deadline).serve_connection(
            TokioIo::new(WriteTimeout::new(socket, deadline)),
            service_fn(|_| async {
                Ok::<_, Infallible>(Response::new(Full::new(Bytes::from_static(&[7; 4096]))))
            }),
        );
        peer.write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .await
            .unwrap();
        let error = timeout(Duration::from_secs(2), connection)
            .await
            .unwrap()
            .unwrap_err();
        let mut cause: &dyn std::error::Error = &error;
        while let Some(source) = cause.source() {
            cause = source;
        }
        assert_eq!(
            cause.downcast_ref::<io::Error>().unwrap().kind(),
            io::ErrorKind::TimedOut
        );
    }
}
