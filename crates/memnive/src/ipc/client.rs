use super::{LocalStream, WorkerEndpoint, connect};
use memnive_protocol::frame::{FrameDecoder, MAX_JSON_PAYLOAD_BYTES, encode_frame};
use serde_json::{Value, json};
use std::{
    io,
    pin::Pin,
    task::{Context, Poll, Waker},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt, ReadBuf};

/// A single ordered connection to the existing Worker. A cancelled or malformed
/// exchange closes the connection, so a late response cannot satisfy another call.
pub struct WorkerIpcClient {
    stream: Option<Box<dyn LocalStream>>,
}
impl WorkerIpcClient {
    /// Provides a framed in-memory peer for request and replay tests.
    #[cfg(all(test, any(feature = "mcp", feature = "dashboard-client")))]
    pub(crate) fn test_pair() -> (Self, tokio::io::DuplexStream) {
        let (client, peer) = tokio::io::duplex(8192);
        (
            Self {
                stream: Some(Box::new(client)),
            },
            peer,
        )
    }

    pub async fn connect(endpoint: &WorkerEndpoint) -> io::Result<Self> {
        Ok(Self {
            stream: Some(connect(endpoint.address()).await?),
        })
    }

    /// Reports whether the Worker has closed this connection or sent data no
    /// request asked for, and then closes it. Nothing is sent and nothing waits.
    pub fn is_closed(&mut self) -> bool {
        let Some(stream) = self.stream.as_mut() else {
            return true;
        };
        let mut byte = [0; 1];
        let mut buffer = ReadBuf::new(&mut byte);
        // An exhausted cooperative budget answers Pending without reading the socket.
        let mut probe = tokio::task::unconstrained(std::future::poll_fn(|context| {
            Poll::Ready(
                Pin::new(stream.as_mut())
                    .poll_read(context, &mut buffer)
                    .is_ready(),
            )
        }));
        let closed = matches!(
            Pin::new(&mut probe).poll(&mut Context::from_waker(Waker::noop())),
            Poll::Ready(true)
        );
        if closed {
            self.stream = None;
        }
        closed
    }

    /// Returns the Worker JSON-RPC envelope, including application errors.
    /// The first request must be system.hello. This client never starts a Worker.
    pub async fn request(
        &mut self,
        method: &str,
        params: Value,
        request_id: &str,
    ) -> io::Result<Value> {
        self.request_with_credential(method, params, request_id, None)
            .await
    }

    /// CLI provider configuration can forward a transient environment credential.
    /// The Worker authorizes the client and method before using it.
    pub async fn request_with_credential(
        &mut self,
        method: &str,
        params: Value,
        request_id: &str,
        credential: Option<(&str, &str)>,
    ) -> io::Result<Value> {
        self.request_tracked(method, params, request_id, credential, || {})
            .await
    }

    /// Signal dispatch only after the complete frame is on the stream.
    pub(crate) async fn request_tracked(
        &mut self,
        method: &str,
        params: Value,
        request_id: &str,
        credential: Option<(&str, &str)>,
        sent: impl FnOnce(),
    ) -> io::Result<Value> {
        let mut request = json!({"jsonrpc":"2.0","id":request_id,"requestId":request_id,"method":method,"params":params});
        if let Some((variable_name, value)) = credential {
            request["credential"] = json!({"variableName":variable_name,"value":value});
        }
        let frame = encode_frame(&request)?;
        let mut stream = self.stream.take().ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotConnected, "Worker connection is closed")
        })?;
        stream.write_all(&frame).await?;
        sent();
        let mut header = [0; 4];
        stream.read_exact(&mut header).await?;
        let length = u32::from_be_bytes(header) as usize;
        if length == 0 || length > MAX_JSON_PAYLOAD_BYTES {
            return Err(invalid());
        }
        let mut payload = vec![0; length];
        stream.read_exact(&mut payload).await?;
        let mut decoder = FrameDecoder::default();
        decoder.push(&header)?;
        let mut messages = decoder.push(&payload)?;
        decoder.end()?;
        let reply = messages.pop().ok_or_else(invalid)?;
        if reply["jsonrpc"] != "2.0"
            || reply["id"] != request_id
            || reply.get("result").is_some() == reply.get("error").is_some()
            || reply.get("error").is_some_and(|error| {
                !error["code"].is_i64()
                    || !error["message"].is_string()
                    || !error["data"].is_object()
            })
        {
            return Err(invalid());
        }
        self.stream = Some(stream);
        Ok(reply)
    }
}
fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "Invalid Worker response")
}
