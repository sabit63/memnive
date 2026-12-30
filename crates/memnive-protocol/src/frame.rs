//! Length-prefixed JSON objects for Worker streams.
//!
//! A four-byte unsigned big-endian header counts UTF-8 payload bytes only.
//! Use a fresh [FrameDecoder] for each incoming stream.

use serde_json::Value;
use std::io;

/// One complete JSON message or queued event, including escaping and metadata.
pub const MAX_JSON_PAYLOAD_BYTES: usize = 8 * 1024 * 1024;

/// Serialize an object with its length prefix, ready to write to the stream.
///
/// # Errors
/// Returns an I/O error if serialization fails, the value is not an object,
/// or its serialized size exceeds [MAX_JSON_PAYLOAD_BYTES].
pub fn encode_frame(value: &Value) -> io::Result<Vec<u8>> {
    require_object(value)?;
    let bytes = serde_json::to_vec(value)?;
    // An oversized outbound request is distinguishable from malformed inbound data.
    if bytes.len() > MAX_JSON_PAYLOAD_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::FileTooLarge,
            "JSON payload exceeds 8 MiB",
        ));
    }
    let mut frame = Vec::with_capacity(4 + bytes.len());
    frame.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    frame.extend_from_slice(&bytes);
    Ok(frame)
}

/// Retains at most one partial frame. An error permanently closes the decoder.
#[derive(Default)]
pub struct FrameDecoder {
    buffer: Vec<u8>,
    length: Option<usize>,
    closed: bool,
}

impl FrameDecoder {
    /// Consume a chunk and return all complete objects in wire order.
    /// An incomplete header or body is retained for the next call.
    ///
    /// # Errors
    /// Returns [io::ErrorKind::InvalidData] for a closed decoder, zero or excessive
    /// length, invalid UTF-8, malformed JSON, trailing data or a non-object.
    /// An error discards even the objects completed earlier in this call.
    pub fn push(&mut self, mut bytes: &[u8]) -> io::Result<Vec<Value>> {
        if self.closed {
            return Err(invalid("frame decoder is closed"));
        }
        let result = (|| {
            let mut values = Vec::new();
            while !bytes.is_empty() {
                let target = self.length.unwrap_or(4);
                let count = (target - self.buffer.len()).min(bytes.len());
                self.buffer.extend_from_slice(&bytes[..count]);
                bytes = &bytes[count..];
                if self.buffer.len() != target {
                    continue;
                }
                if self.length.is_none() {
                    let length =
                        u32::from_be_bytes(self.buffer[..4].try_into().expect("four-byte header"))
                            as usize;
                    check_length(length)?;
                    self.length = Some(length);
                } else {
                    let text = std::str::from_utf8(&self.buffer)
                        .map_err(|_| invalid("JSON payload is not valid UTF-8"))?;
                    let value: Value = serde_json::from_str(text).map_err(|_| {
                        invalid("JSON payload is invalid or contains trailing data")
                    })?;
                    require_object(&value)?;
                    values.push(value);
                    self.length = None;
                }
                self.buffer.clear();
            }
            Ok(values)
        })();
        if result.is_err() {
            self.closed = true;
            self.buffer.clear();
        }
        result
    }

    /// Signal EOF and close this decoder permanently.
    ///
    /// # Errors
    /// Returns [io::ErrorKind::InvalidData] if a header or payload remains
    /// incomplete or the decoder was already closed.
    pub fn end(&mut self) -> io::Result<()> {
        if self.closed {
            return Err(invalid("frame decoder is closed"));
        }
        self.closed = true;
        if self.length.is_some() || !self.buffer.is_empty() {
            return Err(invalid("truncated frame"));
        }
        Ok(())
    }
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
fn check_length(length: usize) -> io::Result<()> {
    if length == 0 {
        return Err(invalid("zero-length JSON payload is not allowed"));
    }
    if length > MAX_JSON_PAYLOAD_BYTES {
        return Err(invalid("JSON payload exceeds 8 MiB"));
    }
    Ok(())
}
fn require_object(value: &Value) -> io::Result<()> {
    if !value.is_object() {
        return Err(invalid("JSON payload must be a top-level object"));
    }
    Ok(())
}
