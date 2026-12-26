//! Usage reads must not open a live persona or resume pending releases.
use super::super::work::{count, usage_bounds, usage_period};
use super::{CoreDispatcher, DispatchError, DispatchResult, SharedPersona};
use psynive_core::LlmUsageSummary;
use serde_json::{Value, json};

impl CoreDispatcher<'_> {
    pub(in crate::worker::dispatcher) fn persona_usage(&self, input: &Value) -> DispatchResult {
        let period = usage_period(input)?;
        self.check_persona_archive()?;
        let dir =
            self.inspection_directory(input["personaId"].as_str().expect("validated persona ID"))?;
        let items: Vec<_> = SharedPersona::inspect_llm_usage(&dir, period, &self.cancel)?
            .iter()
            .map(usage_item)
            .collect();
        Ok(json!({"items":items}))
    }

    pub(in crate::worker::dispatcher) fn persona_usage_intervals(
        &self,
        input: &Value,
    ) -> DispatchResult {
        let bounds = usage_bounds(input)?;
        self.check_persona_archive()?;
        let requested = input["personaId"].as_str();
        let ids = match requested {
            Some(id) => vec![id.to_owned()],
            None => self
                .paths
                .persona_ids()
                .map_err(DispatchError::internal_with_cause)?,
        };
        let mut items = Vec::new();
        let mut unavailable = Vec::new();
        for id in ids {
            self.cancel.check()?;
            let result = self.inspection_directory(&id).and_then(|dir| {
                SharedPersona::inspect_llm_usage_by_interval(&dir, &bounds, &self.cancel)
                    .map_err(DispatchError::from)
            });
            let rows = match result {
                Ok(rows) => rows,
                Err(error) if requested.is_some() => return Err(error),
                // Incomplete personas have no published creation receipt.
                Err(error) if error.code == "NOT_FOUND" => continue,
                Err(error) => {
                    self.cancel.check()?;
                    self.log_error("admin.persona.usage.intervals", &error);
                    unavailable.push(id);
                    continue;
                }
            };
            items.extend(rows.into_iter().map(|row| {
                let mut item = usage_item(&row.summary);
                item["personaId"] = json!(id);
                item["interval"] = json!(row.interval);
                item["batch"] = json!(row.summary.batch);
                item
            }));
        }
        Ok(json!({"items":items,"unavailablePersonaIds":unavailable}))
    }
}

fn usage_item(item: &LlmUsageSummary) -> Value {
    json!({
        "stage":item.stage.as_str(), "modelId":item.model_id, "completed":item.completed,
        "calls":count(item.calls), "durationMs":count(item.duration_ms),
        "inputTokens":count(item.input_tokens), "outputTokens":count(item.output_tokens),
        "cachedInputTokens":count(item.cached_input_tokens),
        "reasoningOutputTokens":count(item.reasoning_output_tokens),
    })
}
