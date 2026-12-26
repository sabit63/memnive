use crate::keys::{self, FINGERPRINT_KEY, REDACTION_KEY};
use crate::{canonical::canonical_bytes, redaction::redact_text};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub(crate) const MAX_CHUNK_UTF16_UNITS: usize = 1_048_576;

#[derive(Clone)]
pub(crate) struct Keys {
    pub fingerprint: [u8; 32],
    pub redaction: [u8; 32],
}
impl Keys {
    pub(crate) fn mask(&self, content: &str) -> String {
        redact_text(content, |bytes| {
            keys::digest(&self.redaction, REDACTION_KEY, bytes)
        })
        .value
    }

    pub(crate) fn session_digest(&self, session: &str) -> String {
        self.digest(&json!(["personal-session-v2", session]))
    }

    pub(crate) fn digest(&self, value: &Value) -> String {
        crate::encoding::hex(&keys::digest(
            &self.fingerprint,
            FINGERPRINT_KEY,
            &canonical_bytes(value),
        ))
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Chunk {
    pub session: String,
    pub event: String,
    pub content_hash: String,
    pub content: String,
    pub index: usize,
    pub total: usize,
    pub speaker: String,
}
pub(crate) fn prepare(
    keys: &Keys,
    source: &str,
    session: &str,
    turn: &str,
    speaker: &str,
    content: &str,
) -> Vec<Chunk> {
    let normalized;
    let content = if content.contains('\0') {
        normalized = content.replace('\0', "\u{fffd}");
        &normalized
    } else {
        content
    };
    let event = if source == "agy" {
        keys.digest(&json!(["capture-event-v1", source, session, turn, speaker]))
    } else {
        keys.digest(&json!([
            "capture-event-v1",
            source,
            session,
            turn,
            speaker,
            content
        ]))
    };
    let session = keys.session_digest(session);
    let redacted = keys.mask(content);
    if redacted.is_empty() {
        return vec![];
    }
    // Bound transport chunks before scan/apply; SQLite may further split each
    // chunk into an atomic Memory group for the provider input budget.
    let mut content = Vec::new();
    let mut start = 0;
    let mut units = 0;
    for (offset, character) in redacted.char_indices() {
        if units + character.len_utf16() > MAX_CHUNK_UTF16_UNITS {
            content.push(&redacted[start..offset]);
            start = offset;
            units = 0;
        }
        units += character.len_utf16();
    }
    content.push(&redacted[start..]);
    let total = content.len();
    content
        .into_iter()
        .enumerate()
        .map(|(index, content)| Chunk {
            session: session.clone(),
            event: event.clone(),
            content_hash: crate::encoding::sha256_hex(content),
            content: content.to_owned(),
            index,
            total,
            speaker: speaker.into(),
        })
        .collect()
}
