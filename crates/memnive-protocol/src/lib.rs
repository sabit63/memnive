//! Worker protocol shared by local transports and embedded clients.
//!
//! Use [frame] to exchange JSON objects over a byte stream. Give each connection
//! its own [session::Session] and provide a [session::Dispatcher] for Worker
//! operations. Embedded clients can pass JSON values directly to the same session.
//! [methods] describes operation policy, [access] the launch grants, and
//! [contract] the input and output checks. [error] and [relay] define RPC
//! failures and the additional messages used between Workers.

pub mod access;
pub mod contract;
pub mod error;
pub mod frame;
pub mod methods;
pub mod relay;
pub mod session;

use serde_json::Value;

pub(crate) fn object_keys(value: &Value, required: &[&str], optional: &[&str]) -> bool {
    value.as_object().is_some_and(|o| {
        required.iter().all(|k| o.contains_key(*k))
            && o.keys()
                .all(|k| required.contains(&k.as_str()) || optional.contains(&k.as_str()))
    })
}

pub(crate) fn public_id(value: &Value) -> bool {
    value.as_str().is_some_and(|s| {
        s.len() == 36
            && s.bytes().enumerate().all(|(i, b)| match i {
                8 | 13 | 18 | 23 => b == b'-',
                14 => b == b'7',
                19 => matches!(b, b'8' | b'9' | b'a' | b'b'),
                _ => b.is_ascii_digit() || (b'a'..=b'f').contains(&b),
            })
    })
}
