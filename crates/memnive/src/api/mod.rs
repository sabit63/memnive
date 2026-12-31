//! Boundary validation shared by transports and application entry points.
use serde_json::Value;
pub(crate) mod maintenance;
pub(crate) mod memory;

use chrono::{DateTime, Timelike};
use std::sync::LazyLock;
pub(crate) static RFC3339: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(?:\.[0-9]{1,9})?(?:Z|[+-][0-9]{2}:[0-9]{2})$").expect("constant pattern")
});
pub(crate) const UTC_MILLIS: std::ops::RangeInclusive<i64> = 0..=253_402_300_799_999;

fn parse_timestamp(value: &Value) -> Option<DateTime<chrono::FixedOffset>> {
    let text = value.as_str()?;
    if !RFC3339.is_match(text) {
        return None;
    }
    let date = DateTime::parse_from_rfc3339(text).ok()?;
    // chrono accepts leap seconds, while the public Zod ISO contract does not.
    (date.nanosecond() < 1_000_000_000 && date.timestamp_millis() <= *UTC_MILLIS.end())
        .then_some(date)
}
pub(crate) fn timestamp(value: &Value) -> Option<i64> {
    Some(parse_timestamp(value)?.timestamp_millis())
}
pub(crate) fn exact_millis(value: &Value) -> Option<i64> {
    let date = parse_timestamp(value)?;
    let millis = date.timestamp_millis();
    (date.nanosecond().is_multiple_of(1_000_000) && UTC_MILLIS.contains(&millis)).then_some(millis)
}
pub(crate) fn valid_period(period: &Value) -> bool {
    let from = period.get("from").map(timestamp);
    let to = period.get("to").map(timestamp);
    if from == Some(None) || to == Some(None) {
        return false;
    }
    from.flatten()
        .zip(to.flatten())
        .is_none_or(|(from, to)| from < to)
}

#[cfg(feature = "mcp")]
pub(crate) fn invalid_time(input: &Value) -> Option<(&'static str, &'static str)> {
    for key in ["knownAt", "knownSince", "nearTime", "validAt", "observedAt"] {
        if input.get(key).is_some_and(|v| timestamp(v).is_none()) {
            return Some((key, "value must be an RFC 3339 time"));
        }
    }
    if input.get("validAt").is_some() && input.get("validPeriod").is_some() {
        return Some(("validAt", "use either validAt or validPeriod"));
    }
    for key in ["observedPeriod", "validPeriod", "occurredPeriod"] {
        if !valid_period(&input[key]) {
            return Some((
                key,
                "from must be earlier than to, and both must be RFC 3339 times",
            ));
        }
    }
    None
}
