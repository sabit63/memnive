use super::{WorkerClient, WorkerConnection};
use crate::{
    Result, RuntimeError,
    ipc::{LocalListener, ServerStream, accept::accept_with_retry},
};
use memnive_core::Cancel;
use memnive_protocol::frame::{FrameDecoder, encode_frame};
use std::time::Duration;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::{oneshot, watch},
    task::{JoinHandle, JoinSet},
    time::Instant,
};

/// How long a stopping server waits for replies that are already being sent.
const REPLY_GRACE: Duration = Duration::from_secs(2);

pub(crate) struct IpcServer {
    stop: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<Result<()>>>,
}
impl IpcServer {
    pub fn start(mut listener: LocalListener, client: WorkerClient) -> Self {
        let (stop, mut stopping) = oneshot::channel();
        let task = tokio::spawn(async move {
            let (closing, closed) = watch::channel(false);
            let mut peers = JoinSet::new();
            let mut retry_at = Instant::now();
            let result = loop {
                tokio::select! {
                    biased;
                    _ = &mut stopping => break Ok(()),
                    _ = peers.join_next(), if !peers.is_empty() => {},
                    next = async {
                        // Reserve before accept/spawn: slow peers cannot create
                        // unbounded connection tasks waiting for a DB permit.
                        let permit=client.reserve_connection().await?;
                        let stream=accept_with_retry(&mut listener, &mut retry_at).await;
                        let connection=client.open_connection(permit)?;
                        Ok::<_,RuntimeError>((connection,stream))
                    } => match next {
                        Ok((connection,stream)) => { peers.spawn(serve_peer(connection,stream,closed.clone())); }
                        Err(RuntimeError::Stopped) => break Ok(()),
                        Err(error) => break Err(error),
                    }
                }
            };
            // A reply such as the one to `admin.worker.stop` may still be in
            // flight. Peers stop reading new requests and finish that reply;
            // a peer that cannot finish in time is cancelled.
            let _ = closing.send(true);
            let drained = tokio::time::timeout(REPLY_GRACE, async {
                while peers.join_next().await.is_some() {}
            })
            .await;
            if drained.is_err() {
                peers.abort_all();
                while peers.join_next().await.is_some() {}
            }
            drop(listener);
            result
        });
        Self {
            stop: Some(stop),
            task: Some(task),
        }
    }
    pub async fn shutdown(mut self) -> Result<()> {
        self.stop.take();
        if let Some(task) = self.task.take() {
            task.await
                .map_err(|_| RuntimeError::Internal("IPC server panicked"))??;
        }
        Ok(())
    }
}
impl Drop for IpcServer {
    fn drop(&mut self) {
        self.stop.take();
    }
}
async fn serve_peer(
    mut connection: WorkerConnection,
    mut stream: ServerStream,
    mut closing: watch::Receiver<bool>,
) -> Result<()> {
    let mut decoder = FrameDecoder::default();
    let mut bytes = [0_u8; 16 * 1024];
    loop {
        // Closing interrupts only the wait for the next request, never a reply.
        let count = tokio::select! {
            biased;
            _ = closing.wait_for(|closing| *closing) => return Ok(()),
            count = stream.read(&mut bytes) => count?,
            () = async {
                if let Some(link) = &mut connection.link {
                    link.disconnected().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => return Ok(()),
        };
        if count == 0 {
            decoder.end()?;
            return Ok(());
        }
        for request in decoder.push(&bytes[..count])? {
            let cancel = Cancel::new();
            let request_id = request.get("requestId").cloned();
            let response = tokio::select! {
                biased;
                result = connection.request_with_cancel(request, cancel.clone()) => result?,
                () = peer_disconnected(&stream) => {
                    cancel.cancel();
                    return Ok(());
                }
            };
            stream
                .write_all(&encode_reply(&response.value, request_id.as_ref())?)
                .await?;
            if response.closed {
                stream.shutdown().await?;
                return Ok(());
            }
        }
    }
}

fn encode_reply(
    response: &serde_json::Value,
    request_id: Option<&serde_json::Value>,
) -> std::io::Result<Vec<u8>> {
    encode_frame(response).or_else(|error| {
        // Protocol replies are JSON objects, so a rejected frame is oversized.
        if error.kind() != std::io::ErrorKind::InvalidData {
            return Err(error);
        }
        encode_frame(&oversized(&response["id"], request_id))
    })
}

pub(super) fn oversized(
    id: &serde_json::Value,
    request_id: Option<&serde_json::Value>,
) -> serde_json::Value {
    memnive_protocol::error::RpcError::new(
        "PAYLOAD_TOO_LARGE",
        -32000,
        "Response exceeds the IPC frame limit",
    )
    .response(id, request_id)
}

async fn peer_disconnected(stream: &ServerStream) {
    // Readable EOF alone can be a client that finished sending requests but
    // is still reading replies. Preserve queued frames and check the write side.
    if stream.readable().await.is_ok() {
        loop {
            tokio::time::sleep(Duration::from_millis(100)).await;
            if write_side_closed(stream) {
                return;
            }
        }
    }
    std::future::pending::<()>().await;
}

#[cfg(unix)]
fn write_side_closed(stream: &ServerStream) -> bool {
    use std::os::fd::AsRawFd;
    // On macOS polling for read events also reports HUP after SHUT_WR.
    let mut fd = libc::pollfd {
        fd: stream.as_raw_fd(),
        events: libc::POLLOUT,
        revents: 0,
    };
    // SAFETY: the borrowed socket remains open and poll receives one live entry.
    let ready = unsafe { libc::poll(&mut fd, 1, 0) };
    ready > 0 && fd.revents & (libc::POLLHUP | libc::POLLERR) != 0
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::worker::Command;
    use serde_json::json;
    use std::sync::mpsc;

    #[test]
    fn oversized_reply_returns_a_framed_error() {
        let request_id = json!("01900000-0000-7000-8000-000000000001");
        let response = json!({
            "jsonrpc":"2.0","id":1,
            "result":{"body":"a".repeat(memnive_protocol::frame::MAX_JSON_PAYLOAD_BYTES)}
        });
        let frame = encode_reply(&response, Some(&request_id)).unwrap();
        let mut decoder = FrameDecoder::default();
        let decoded = decoder.push(&frame).unwrap();
        assert_eq!(decoded[0]["id"], 1);
        assert_eq!(decoded[0]["error"]["data"]["code"], "PAYLOAD_TOO_LARGE");
        assert_eq!(decoded[0]["error"]["data"]["requestId"], request_id);
    }

    #[tokio::test]
    async fn peer_disconnect_cancels_its_in_flight_request() {
        let (sender, receiver) = mpsc::channel();
        let client = WorkerClient::new(sender);
        let connection = client.connect().await.unwrap();
        assert!(matches!(receiver.try_recv().unwrap(), Command::Open { .. }));
        let (mut peer, stream) = ServerStream::pair().unwrap();
        let (_closing, closed) = watch::channel(false);
        let serving = tokio::spawn(serve_peer(connection, stream, closed));

        let request = json!({"jsonrpc": "2.0", "id": 1, "method": "system.status"});
        peer.write_all(&encode_frame(&request).unwrap())
            .await
            .unwrap();
        let command = tokio::task::spawn_blocking(move || receiver.recv_timeout(REPLY_GRACE))
            .await
            .unwrap()
            .unwrap();
        // Hold the reply sender open so the request remains in flight.
        let Command::Request { cancel, reply, .. } = command else {
            panic!("expected an in-flight request");
        };
        assert!(!cancel.is_cancelled());
        drop(peer);
        tokio::time::timeout(REPLY_GRACE, serving)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(cancel.is_cancelled());
        drop(reply);
    }
}

#[cfg(windows)]
fn write_side_closed(stream: &ServerStream) -> bool {
    use std::os::windows::io::AsRawHandle;
    use std::ptr::null_mut;
    use windows_sys::Win32::Foundation::{ERROR_BROKEN_PIPE, ERROR_PIPE_NOT_CONNECTED};
    // SAFETY: the borrowed pipe remains open. All optional outputs are omitted.
    let ok = unsafe {
        windows_sys::Win32::System::Pipes::PeekNamedPipe(
            stream.as_raw_handle(),
            null_mut(),
            0,
            null_mut(),
            null_mut(),
            null_mut(),
        )
    };
    ok == 0
        && std::io::Error::last_os_error()
            .raw_os_error()
            .is_some_and(|n| matches!(n as u32, ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED))
}
