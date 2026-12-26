//! Unsigned continuation data. The Worker checks permissions on every replay.
use crate::presentation::mcp::models::Position;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub(super) const MAX_LENGTH: usize = 16_384;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Cursor {
    #[serde(rename = "a")]
    pub action: String,
    #[serde(rename = "t", default, skip_serializing_if = "std::ops::Not::not")]
    pub timeline: bool,
    #[serde(rename = "i")]
    pub input: Value,
    #[serde(rename = "w", skip_serializing_if = "Option::is_none")]
    pub worker: Option<String>,
    /// The time fields the Worker cursor was first asked with (`knownAt` and
    /// the target ref's time, each possibly absent). Core compares them on
    /// every continuation of that cursor.
    #[serde(rename = "k", skip_serializing_if = "Option::is_none")]
    pub worker_times: Option<Value>,
    #[serde(rename = "p")]
    pub position: Position,
    #[serde(rename = "b")]
    pub budget: usize,
    #[serde(rename = "h")]
    pub hash: String,
    #[serde(rename = "r", skip_serializing_if = "Option::is_none")]
    pub route: Option<Value>,
    #[serde(rename = "g", skip_serializing_if = "Option::is_none")]
    pub generation: Option<String>,
}

impl Cursor {
    /// Whether replay also checks the semantic route and Worker generation.
    pub(super) fn is_search(&self) -> bool {
        self.action == "search" || self.action == "recent" && self.input.get("query").is_some()
    }

    pub fn encode(&self) -> String {
        let json = serde_json::to_vec(self).expect("cursor is serializable");
        format!("m1.{}", URL_SAFE_NO_PAD.encode(json))
    }

    pub fn decode(token: &str, action: &str) -> Option<Self> {
        if token.len() > MAX_LENGTH {
            return None;
        }
        let data = URL_SAFE_NO_PAD.decode(token.strip_prefix("m1.")?).ok()?;
        let cursor: Self = serde_json::from_slice(&data).ok()?;
        let search = cursor.is_search();
        let has_worker_cursor = matches!(action, "find" | "related" | "remembered" | "get");
        let route = cursor.route.as_ref();
        let valid_route = route.is_some_and(|route| {
            route.as_object().is_some_and(|fields| fields.len() == 2)
                && route["lexical"].is_boolean()
                && matches!(
                    route["semantic"].as_str(),
                    Some("disabled" | "available" | "unavailable")
                )
        });
        let known_at = crate::api::timestamp(&cursor.input["knownAt"]).is_some();
        (cursor.action == action
            && (!cursor.timeline || action == "search")
            && (1000..=32000).contains(&cursor.budget)
            && digest(&cursor.hash)
            && if search {
                valid_route && cursor.generation.as_deref().is_some_and(digest)
            } else {
                route.is_none() && cursor.generation.is_none()
            }
            && (!matches!(
                action,
                "search" | "find" | "related" | "remembered" | "context" | "recent"
            ) || known_at)
            && cursor.input.is_object()
            && cursor.input.get("cursor").is_none()
            && (has_worker_cursor || cursor.worker.is_none())
            && cursor.worker_times.as_ref().is_none_or(|times| {
                matches!(action, "find" | "related" | "remembered")
                    && cursor.worker.is_some()
                    && times.as_object().is_some_and(|fields| {
                        fields.iter().all(|(key, value)| {
                            matches!(key.as_str(), "knownAt" | "ref")
                                && crate::api::timestamp(value).is_some()
                        })
                    })
            })
            && cursor.position.number > 0
            && cursor.position.number < usize::MAX / 2)
            .then_some(cursor)
    }
}

fn digest(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn search_and_worker_page_cursors_round_trip_with_action_binding() {
        let generation = "0123456789abcdef".repeat(2);
        let mut cursor = Cursor {
            timeline: false,
            action: "search".into(),
            input: json!({"query":"星🙂","knownAt":"2026-01-02T03:04:05.000Z"}),
            worker: None,
            worker_times: None,
            position: Position {
                item: 2,
                number: 3,
                offset: 169,
            },
            budget: 1000,
            hash: "0".repeat(32),
            route: Some(json!({"lexical":true,"semantic":"unavailable"})),
            generation: Some(generation),
        };
        let token = cursor.encode();
        let mut legacy = serde_json::to_value(&cursor).unwrap();
        legacy["p"] = json!({"item":2,"number":3,"offset":169});
        let old = format!("m1.{}", URL_SAFE_NO_PAD.encode(legacy.to_string()));
        assert!(token.len() < old.len());
        assert_eq!(
            Cursor::decode(&old, "search").unwrap().position,
            cursor.position
        );
        assert!(!token.contains('='));
        assert!(Cursor::decode(&token, "get").is_none());
        let decoded = Cursor::decode(&token, "search").unwrap();
        assert_eq!(decoded.input, cursor.input);
        assert_eq!(decoded.position, cursor.position);
        assert_eq!(decoded.route, cursor.route);
        assert_eq!(decoded.generation, cursor.generation);
        cursor.worker = Some("invalid for search".into());
        assert!(Cursor::decode(&cursor.encode(), "search").is_none());

        cursor.action = "find".into();
        cursor.route = None;
        cursor.generation = None;
        cursor.input.as_object_mut().unwrap().remove("query");
        cursor.input["words"] = json!("星🙂");
        cursor.worker = Some(r#"find:{"known_at":1767323045000}"#.into());
        let decoded = Cursor::decode(&cursor.encode(), "find").unwrap();
        assert_eq!(decoded.worker, cursor.worker);
        cursor.input.as_object_mut().unwrap().remove("knownAt");
        assert!(Cursor::decode(&cursor.encode(), "find").is_none());
    }
}
