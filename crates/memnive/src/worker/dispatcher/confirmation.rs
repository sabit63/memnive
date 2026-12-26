use super::{DispatchError, DispatchResult, conflict, reason, records};
use crate::{
    encoding::hex,
    keys::{self, FINGERPRINT_KEY},
};
use serde_json::{Value, json};

const LIFETIME_MS: i64 = 60 * 60 * 1000;

pub(super) fn issue(
    key: &[u8; 32],
    now: i64,
    message: impl FnOnce(&Value) -> DispatchResult<Vec<u8>>,
) -> DispatchResult {
    let issued = records::date(now);
    let hmac = keys::digest(key, FINGERPRINT_KEY, &message(&issued)?);
    Ok(json!({"issuedAt":issued,"hmac":hex(&hmac)}))
}

pub(super) fn rejected(message: &'static str) -> DispatchError {
    reason(conflict(message), "CONFIRMATION_REQUIRED")
}

/// Returns the verified tag, which identifies this confirmation.
pub(super) fn verify(
    key: &[u8; 32],
    confirmation: &Value,
    now: i64,
    error: &'static str,
    message: impl FnOnce(&Value) -> DispatchResult<Vec<u8>>,
) -> DispatchResult<[u8; 32]> {
    let reject = || rejected(error);
    let issued = &confirmation["issuedAt"];
    let at = records::time(issued)?.ok_or_else(reject)?;
    if !(0..=LIFETIME_MS).contains(&now.saturating_sub(at)) {
        return Err(reject());
    }
    let tag = confirmation["hmac"].as_str().ok_or_else(reject)?;
    let mut bytes = [0; 32];
    for (offset, byte) in bytes.iter_mut().enumerate() {
        let start = offset * 2;
        *byte = u8::from_str_radix(tag.get(start..start + 2).ok_or_else(reject)?, 16)
            .map_err(|_| reject())?;
    }
    if !keys::verify(key, FINGERPRINT_KEY, &message(issued)?, &bytes) {
        return Err(reject());
    }
    Ok(bytes)
}
