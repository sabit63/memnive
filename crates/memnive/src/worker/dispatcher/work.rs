use super::{
    CoreDispatcher, DispatchError, DispatchResult,
    connection::{Connection, id},
    denied, invalid, not_found, reason, records,
};
use crate::{
    worker::work::{Capability, Kind, SummaryMode},
    worker_logs,
};
use memnive_core::{LlmUsageSummary, Period, ScopeId, Stage, TargetId};
use serde_json::{Value, json};

impl CoreDispatcher<'_> {
    pub(super) fn work_operation(
        &self,
        method: &str,
        input: &Value,
        connection: &Connection,
    ) -> DispatchResult {
        match method {
            "system.work" => {
                let items = self.work_items(input, connection, SummaryMode::Details)?;
                Ok(json!({"items":items}))
            }
            "admin.work.retry" => self.retry_work(input, connection),
            "admin.usage.show" => {
                let scope: ScopeId = id(&input["scopeId"]);
                if !connection.can_read(scope) {
                    return Err(denied());
                }
                let period = usage_period(input)?;
                let items: Vec<_> = self
                    .core()?
                    .llm_usage(scope, period, &self.cancel)?
                    .iter()
                    .map(usage_item)
                    .collect();
                Ok(json!({"items":items}))
            }
            "admin.usage.intervals" => self.usage_intervals(input, connection),
            "admin.worker.logs" => {
                let _logs = self.work.lock_logs();
                let work_scopes = connection
                    .peer
                    .is_some()
                    .then(|| self.work_scopes())
                    .transpose()?
                    .map(|scopes| scopes.into_iter().map(|scope| scope.id).collect::<Vec<_>>());
                worker_logs::read_scoped(&self.paths.root.join("logs"), input, |scope| {
                    connection.can_read(scope)
                        && work_scopes
                            .as_ref()
                            .is_none_or(|scopes| scopes.contains(&scope))
                })
                .map_err(|error| {
                    worker_logs::invalid_cursor(&error).unwrap_or_else(DispatchError::internal)
                })
            }
            _ => unreachable!("routed work operation"),
        }
    }

    fn usage_intervals(&self, input: &Value, connection: &Connection) -> DispatchResult {
        let requested = input.get("scopeId").map(id::<ScopeId>);
        if requested.is_some_and(|scope| !connection.can_read(scope)) {
            return Err(denied());
        }
        let bounds_ms = usage_bounds(input)?;
        let core = self.core()?;
        let scopes = match requested {
            Some(scope) => vec![scope],
            None => self
                .work_scopes()?
                .into_iter()
                .map(|scope| scope.id)
                .filter(|&scope| connection.can_read(scope))
                .collect(),
        };
        let items: Vec<_> = core
            .llm_usage_by_interval(&scopes, &bounds_ms, &self.cancel)?
            .into_iter()
            .map(|row| {
                let mut item = usage_item(&row.summary);
                item["scopeId"] = json!(row.scope_id.to_string());
                item["interval"] = json!(row.interval);
                item["batch"] = json!(row.summary.batch);
                item
            })
            .collect();
        Ok(json!({"items":items}))
    }

    fn retry_work(&self, input: &Value, connection: &Connection) -> DispatchResult {
        let _write = self.work.lock_writes();
        let core = self.core()?;
        let cleared = if input["kind"] == "llm" {
            let scope = id(&input["scopeId"]);
            if !connection.can_read(scope) {
                return Err(denied());
            }
            let stage = Stage::ALL
                .into_iter()
                .find(|stage| input["stage"] == stage.as_str())
                .expect("validated stage");
            let cleared = core.clear_llm_failures(stage, scope, &self.cancel)?;
            self.work
                .lock()
                .clear_blocked_since(|key| *key == (scope, Kind::Llm(stage)));
            cleared
        } else {
            if !connection.global_admin {
                return Err(denied());
            }
            if input["confirmAllScopes"] != true {
                return Err(reason(
                    invalid("Retry clears Vector failures in all Scopes"),
                    "CONFIRMATION_REQUIRED",
                ));
            }
            let encoded = input["targetId"].as_str();
            // Explicit targets remain recoverable even if selection cannot be read.
            let selected = if encoded.is_some() {
                self.config()
                    .ok()
                    .and_then(|config| self.work.selected(Capability::Vector, &config))
            } else {
                self.work
                    .try_selected(Capability::Vector, &self.config()?)
                    .map_err(|_| super::providers::catalog_error())?
            }
            .map(|provider| self.work.target(&provider).id);
            let target = if let Some(encoded) = encoded {
                let mut bytes = [0; 32];
                for (i, byte) in bytes.iter_mut().enumerate() {
                    *byte = u8::from_str_radix(&encoded[i * 2..i * 2 + 2], 16)
                        .map_err(|_| invalid("Invalid Vector target"))?;
                }
                TargetId::from_bytes(bytes)
            } else {
                selected.ok_or_else(|| invalid("No Vector provider is selected"))?
            };
            let cleared = core.clear_vector_failures(target, &self.cancel)?;
            if selected == Some(target) {
                self.work
                    .lock()
                    .clear_blocked_since(|(_, kind)| matches!(kind, Kind::Vector(_)));
            }
            cleared
        };
        Ok(json!({"cleared":count(cleared)}))
    }

    pub(super) fn work_items(
        &self,
        input: &Value,
        connection: &Connection,
        mode: SummaryMode,
    ) -> DispatchResult<Vec<Value>> {
        let filter = input.get("scopeId").map(id::<ScopeId>);
        if filter.is_some_and(|scope| !connection.can_read(scope)) {
            return Err(denied());
        }
        let _summary = self.work.lock_summary();
        let core = self.core()?;
        let mut scopes = core.list_scopes(&self.cancel)?;
        scopes.retain(|scope| crate::scope_host::is_work_scope(&scope.name));
        if filter.is_some_and(|scope| !scopes.iter().any(|item| item.id == scope)) {
            return Err(not_found());
        }
        let scopes: Vec<_> = scopes
            .into_iter()
            .map(|scope| scope.id)
            .filter(|&scope| {
                connection.can_read(scope) && filter.is_none_or(|filter| scope == filter)
            })
            .collect();
        Ok(self
            .work
            .summary(core, &self.cancel, &self.config()?, &scopes, mode)?)
    }
}

pub(super) fn usage_period(input: &Value) -> DispatchResult<Period> {
    input
        .get("period")
        .map(records::exact_period)
        .transpose()
        .map(Option::unwrap_or_default)
}

pub(super) fn usage_bounds(input: &Value) -> DispatchResult<Vec<i64>> {
    // The input contract guarantees whole milliseconds, including fractional trailing zeros.
    let bounds_ms = input["bounds"]
        .as_array()
        .expect("validated bounds")
        .iter()
        .map(|value| crate::api::exact_millis(value).ok_or_else(|| invalid("Invalid usage bound")))
        .collect::<Result<Vec<_>, _>>()?;
    if !bounds_ms.is_sorted_by(|left, right| left < right) {
        return Err(invalid("Usage bounds must be strictly increasing"));
    }
    Ok(bounds_ms)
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

pub(super) fn count(value: u64) -> u64 {
    value.min(crate::platform::config::MAX_REVISION as u64)
}
