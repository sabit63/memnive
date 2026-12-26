//! Translate public MCP refs to and from Worker record refs.
use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{Value, json};
use uuid::Uuid;

pub(super) const INVALID: &str = "Invalid ref. Copy a ref returned by memory_read or memory_write.";

pub(super) fn date(millis: i64) -> Option<String> {
    let date = DateTime::<Utc>::from_timestamp_millis(millis)?
        .to_rfc3339_opts(SecondsFormat::Millis, true);
    crate::api::RFC3339.is_match(&date).then_some(date)
}

pub(super) fn parse_date(millis: &str) -> Option<String> {
    if !millis.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    date(millis.parse().ok()?)
}

pub(super) fn parse(text: &Value) -> Result<Value, &'static str> {
    parse_ref(text).ok_or(INVALID)
}

fn parse_ref(value: &Value) -> Option<Value> {
    let value = value.as_str()?;
    let (prefix, rest) = value.split_once('_')?;
    let (kind, id, time) = if prefix == "m" {
        ("memory", rest, None)
    } else {
        let kind = match prefix {
            "c" => "claim",
            "t" => "topic",
            "e" => "entity",
            _ => return None,
        };
        let (id, time) = rest.split_once('_')?;
        (kind, id, Some(parse_date(time)?))
    };
    if id.len() != 32 || !id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let mut reference = json!({"kind":kind,"id":Uuid::parse_str(id).ok()?.to_string()});
    if let Some(time) = time {
        reference["knownAt"] = time.into();
    }
    Some(reference)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knowledge_refs_accept_the_epoch() {
        let id = "01900000000040008000000000000001";
        for prefix in ["c", "t", "e"] {
            let epoch = parse(&json!(format!("{prefix}_{id}_0"))).unwrap();
            assert_eq!(epoch["knownAt"], "1970-01-01T00:00:00.000Z");
        }
        assert!(parse(&json!("m_ABCDEF012345432189ABCDEF01234567")).is_ok());
        let historical = parse(&json!("c_abcdef012345432189abcdef01234567_1234")).unwrap();
        assert_eq!(historical["knownAt"], "1970-01-01T00:00:01.234Z");
        assert!(
            parse(&json!(
                "c_abcdef012345432189abcdef01234567_9999999999999999999999999"
            ))
            .is_err()
        );
    }
}
