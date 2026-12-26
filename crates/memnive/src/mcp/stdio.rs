use super::McpServer;
use memnive_protocol::frame::MAX_JSON_PAYLOAD_BYTES;
use serde_json::Value;
use std::{collections::VecDeque, future::Future, io};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};

/// LF-framed UTF-8 MCP with an 8 MiB frame limit. While waiting for a Worker,
/// it keeps reading to see EOF and holds at most 8 MiB of queued frames. The
/// host owns I/O and shutdown; this library installs no signal handlers. EOF or
/// shutdown drops a pending Worker call.
pub async fn serve<R, W>(
    mut server: McpServer,
    input: R,
    mut output: W,
    shutdown: impl Future<Output = ()>,
) -> io::Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut input = BufReader::with_capacity(8192, input);
    let mut partial = Vec::new();
    let mut queued = VecDeque::<Vec<u8>>::new();
    let mut queued_bytes = 0;
    tokio::pin!(shutdown);
    loop {
        let line = if let Some(line) = queued.pop_front() {
            queued_bytes -= queued_size(&line);
            line
        } else {
            tokio::select! {
                biased;
                _ = &mut shutdown => return Ok(()),
                line = read_line(&mut input, &mut partial) => {
                    let Some(line) = line? else { return Ok(()) };
                    line
                },
            }
        };
        // Like the TS SDK, a line that is not JSON does not terminate the
        // transport. It gets no reply: no request ID can be read from it, and
        // the rejected bytes may contain private memory content.
        let Ok(value) = serde_json::from_slice::<Value>(&line) else {
            continue;
        };
        let call = server.receive(value);
        tokio::pin!(call);
        let reply = loop {
            tokio::select! {
                biased;
                _ = &mut shutdown => return Ok(()),
                reply = &mut call => break reply,
                line = read_line(&mut input, &mut partial) => {
                    let Some(line) = line? else { return Ok(()) };
                    queued_bytes += queued_size(&line);
                    if !queued.is_empty() && queued_bytes > MAX_JSON_PAYLOAD_BYTES {
                        return Err(invalid("queued messages exceed 8 MiB"));
                    }
                    queued.push_back(line);
                },
            }
        };
        if let Some(reply) = reply {
            let mut bytes = serde_json::to_vec(&reply)?;
            bytes.push(b'\n');
            tokio::select! {
                biased;
                _ = &mut shutdown => return Ok(()),
                result = async {
                    output.write_all(&bytes).await?;
                    output.flush().await
                } => result?,
            }
        }
    }
}
// The caller owns the partial frame so racing a read against a Worker reply
// never discards bytes already consumed from the host.
async fn read_line<R: tokio::io::AsyncBufRead + Unpin>(
    input: &mut R,
    line: &mut Vec<u8>,
) -> io::Result<Option<Vec<u8>>> {
    loop {
        let bytes = input.fill_buf().await?;
        if bytes.is_empty() {
            return if line.is_empty() {
                Ok(None)
            } else {
                Err(invalid("message is not LF terminated"))
            };
        }
        let end = bytes.iter().position(|b| *b == b'\n');
        let length = end.unwrap_or(bytes.len());
        if line.len() + length > MAX_JSON_PAYLOAD_BYTES {
            return Err(invalid("message exceeds 8 MiB"));
        }
        line.extend_from_slice(&bytes[..length]);
        input.consume(length + usize::from(end.is_some()));
        if end.is_some() {
            return Ok(Some(std::mem::take(line)));
        }
    }
}
// Counts the entry itself too, so a flood of empty lines is bounded as well.
fn queued_size(line: &[u8]) -> usize {
    line.len() + size_of::<Vec<u8>>()
}
fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::tests::server_without_worker;
    use serde_json::json;

    #[tokio::test]
    async fn shutdown_interrupts_blocked_output() {
        use tokio::io::AsyncReadExt;
        let home = tempfile::tempdir().unwrap();
        let input = b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n";
        let (output, mut reader) = tokio::io::duplex(1);
        let shutdown = async {
            assert_eq!(reader.read_u8().await.unwrap(), b'{');
        };
        tokio::time::timeout(
            std::time::Duration::from_secs(2),
            serve(
                server_without_worker(home.path()),
                input.as_slice(),
                output,
                shutdown,
            ),
        )
        .await
        .unwrap()
        .unwrap();
    }

    #[tokio::test]
    async fn stdio_answers_only_requests_with_an_id_and_continues() {
        let home = tempfile::tempdir().unwrap();
        let input = concat!(
            "\n",
            " \r\n",
            "{\"private\":\"synthetic memory\"\n",
            "{\"jsonrpc\":\"1.0\",\"id\":\"request\",\"method\":\"ping\"}\n",
            "[]\n",
            "{\"jsonrpc\":\"2.0\",\"id\":5,\"method\":\"ping\"}\n",
        );
        let mut output = Vec::new();
        serve(
            server_without_worker(home.path()),
            input.as_bytes(),
            &mut output,
            std::future::pending(),
        )
        .await
        .unwrap();
        let replies = std::str::from_utf8(&output)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            replies,
            [
                json!({"jsonrpc":"2.0","id":"request","error":{"code":-32600,"message":"Invalid Request"}}),
                json!({"jsonrpc":"2.0","id":5,"result":{}}),
            ]
        );
    }

    #[tokio::test]
    async fn stdio_skips_invalid_utf8_and_continues() {
        let home = tempfile::tempdir().unwrap();
        let input = b"\"\xff\"\n{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n";
        let mut output = Vec::new();
        serve(
            server_without_worker(home.path()),
            input.as_slice(),
            &mut output,
            std::future::pending(),
        )
        .await
        .unwrap();
        let replies = std::str::from_utf8(&output)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(replies, [json!({"jsonrpc":"2.0","id":1,"result":{}}),]);
    }

    #[tokio::test]
    async fn framing_is_bounded_and_requires_lf() {
        let mut partial = Vec::new();
        let mut input = BufReader::with_capacity(1, b"{}\n\r\n".as_slice());
        assert_eq!(
            read_line(&mut input, &mut partial).await.unwrap(),
            Some(b"{}".to_vec())
        );
        assert_eq!(
            read_line(&mut input, &mut partial).await.unwrap(),
            Some(b"\r".to_vec())
        );
        assert!(read_line(&mut input, &mut partial).await.unwrap().is_none());
        assert!(
            read_line(&mut BufReader::new(b"{}".as_slice()), &mut Vec::new())
                .await
                .unwrap_err()
                .to_string()
                .contains("LF terminated")
        );
        let mut max = vec![b' '; MAX_JSON_PAYLOAD_BYTES];
        max.push(b'\n');
        assert_eq!(
            read_line(&mut BufReader::new(max.as_slice()), &mut Vec::new())
                .await
                .unwrap()
                .unwrap()
                .len(),
            MAX_JSON_PAYLOAD_BYTES
        );
        max.insert(0, b' ');
        assert!(
            read_line(&mut BufReader::new(max.as_slice()), &mut Vec::new())
                .await
                .unwrap_err()
                .to_string()
                .contains("8 MiB")
        );
    }
}
