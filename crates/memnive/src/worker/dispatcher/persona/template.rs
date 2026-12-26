use super::{BeliefScope, CoreDispatcher, DispatchError, DispatchResult};
use chrono::{DateTime, Datelike, SecondsFormat};
use psynive_core::{Seed, SeedTemplate};
use serde::Serialize;
use serde_json::{Value, json};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Template {
    format_version: u8,
    kind: &'static str,
    seed: Seed,
    backgrounds: Vec<Background>,
}

#[derive(Serialize)]
struct Background {
    text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    occurred_at: Option<String>,
}

impl CoreDispatcher<'_> {
    pub(in crate::worker::dispatcher) fn export_persona(&self, input: &Value) -> DispatchResult {
        let id = input["personaId"].as_str().expect("validated persona");
        self.with_persona(id, false, |persona| {
            let SeedTemplate { seed, backgrounds } = persona.seed_template(&self.cancel)?;
            let mut documents = Vec::with_capacity(backgrounds.len());
            for background in backgrounds {
                if background.scope != BeliefScope::Global {
                    return Err(DispatchError::internal());
                }
                documents.push(Background {
                    text: background.text,
                    occurred_at: background.occurred_at.map(timestamp).transpose()?,
                });
            }
            let count = documents.len();
            let template = serde_json::to_string(&Template {
                format_version: 1,
                kind: "seed",
                seed,
                backgrounds: documents,
            })?;
            let mut result = json!({"backgroundCount":count, "totalBytes":template.len()});
            result["templateJson"] = Value::String(template);
            Ok(result)
        })
    }
}

fn timestamp(ms: i64) -> DispatchResult<String> {
    // The SDK rejects pre-epoch dates and RFC 3339 requires a four-digit year.
    let date = DateTime::from_timestamp_millis(ms)
        .filter(|date| ms >= 0 && date.year() <= 9999)
        .ok_or_else(|| {
            DispatchError::internal_with_cause("Unrepresentable background timestamp")
        })?;
    Ok(date.to_rfc3339_opts(SecondsFormat::Millis, true))
}

#[test]
fn template_timestamps_are_lossless_or_rejected() {
    assert_eq!(timestamp(0).unwrap(), "1970-01-01T00:00:00.000Z");
    assert_eq!(
        timestamp(253_402_300_799_999).unwrap(),
        "9999-12-31T23:59:59.999Z"
    );
    for ms in [-1, 253_402_300_800_000, i64::MAX] {
        assert!(timestamp(ms).is_err());
    }
}
