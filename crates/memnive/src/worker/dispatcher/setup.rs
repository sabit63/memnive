//! Prepare Agent integration work and apply configuration changes.
use super::{
    CoreDispatcher, DispatchError, DispatchResult, admin::config_error, conflict, invalid,
};
use crate::{
    integration,
    platform::config::{self, Config},
};
use memnive_protocol::contract::operation_output;
use serde_json::{Value, json};
use std::path::PathBuf;
use uuid::Uuid;

pub(in crate::worker) struct IntegrationRequest {
    method: String,
    id: Uuid,
    input: Value,
    files: integration::Files,
    catalog: PathBuf,
}

impl IntegrationRequest {
    pub(in crate::worker) async fn run(
        self,
        signal: tokio::sync::watch::Receiver<bool>,
    ) -> DispatchResult {
        let (records, catalog_before) = integration::catalog::snapshot(&self.catalog)?;
        let outcome = integration::run(
            integration::Input {
                operation: self.method.clone(),
                request: self.id,
                input: self.input,
                records,
                catalog_before,
                catalog: self.catalog,
                files: self.files,
                now: chrono::Utc::now().timestamp_millis(),
            },
            signal,
        )
        .await;
        if outcome.reply["ok"] == true && !operation_output(&self.method, &outcome.reply["value"]) {
            return Err(DispatchError::internal());
        }
        Ok(outcome.reply)
    }
}

impl CoreDispatcher<'_> {
    pub(super) fn prepare_integration(
        &self,
        method: &str,
        input: &Value,
        request_id: &Value,
    ) -> DispatchResult<IntegrationRequest> {
        Ok(IntegrationRequest {
            method: method.into(),
            id: request_id
                .as_str()
                .expect("validated request ID")
                .parse()
                .map_err(|_| DispatchError::internal())?,
            input: input.clone(),
            files: integration::Files {
                home: self.paths.home.clone(),
                environment: self.process_environment()?,
            },
            catalog: self.paths.root.join("integrations.v1.json"),
        })
    }

    pub(super) fn write_config(&self, method: &str, input: &Value) -> DispatchResult {
        let path = self.paths.root.join("config.json");
        let existing = config::read_optional(&path).map_err(config_error)?;
        let mut next = existing.clone().unwrap_or_default();
        let before = next.value();
        let cache_was_enabled = next.query_vector_cache_enabled();
        if method == "admin.config.init" {
            let patch = &input["configPatch"];
            if let Some(revision) = patch.get("revision")
                && super::integer::<i64>(revision)? != Some(next.revision)
            {
                return Err(conflict("Configuration revision changed"));
            }
            if let Some(interval) = patch.get("personaFullContextInterval") {
                next.persona_full_context_interval = super::integer(interval)?;
            }
            if let Some(hours) = patch.get("waitHours") {
                next.wait_hours = super::integer(hours)?;
            }
            if let Some(concurrency) = patch.get("generationConcurrency") {
                // The schema admits integral numbers such as 2.0, within 1 to 8.
                next.generation_concurrency = super::integer(concurrency)?;
            }
            if let Some(enabled) = patch.get("queryVectorCache") {
                next.query_vector_cache =
                    Some(enabled.as_bool().expect("validated queryVectorCache"));
            }
            for field in ["scopePermissions", "providerSelection"] {
                if let Some(value) = patch.get(field) {
                    let mut candidate = next.value();
                    candidate[field] = value.clone();
                    // Check canonical defaults, including omitted false permissions.
                    let parsed = config::parse(&path, &candidate).map_err(config_error)?;
                    if parsed.scope_permissions != next.scope_permissions
                        || parsed.provider_selection != next.provider_selection
                    {
                        return Err(invalid(
                            "Use Scope update and Provider select to change permissions or selected Providers",
                        ));
                    }
                }
            }
        } else {
            // Scope permissions and Vector targets are managed by their own operations.
            let defaults = Config::default();
            next.wait_hours = defaults.wait_hours;
            next.persona_full_context_interval = defaults.persona_full_context_interval;
            next.generation_concurrency = defaults.generation_concurrency;
            next.query_vector_cache = defaults.query_vector_cache;
        }
        let mut changes = vec![json!({"kind":"config","action":if existing.is_none() {
            "create"
        } else if before != next.value() {
            "update"
        } else {
            "retain"
        }})];
        let mut status = "unchanged";
        if input["dryRun"] == true {
            status = "planned";
        } else if existing.is_none() || before != next.value() {
            let prepared = self.prepare_config(&mut next)?;
            let _publish = self.work.publish_config();
            self.cancel.check()?;
            prepared.commit().map_err(config_error)?;
            if cache_was_enabled
                && !next.query_vector_cache_enabled()
                && let Ok(core) = self.core()
            {
                core.clear_query_vectors();
            }
            status = "applied";
        }
        changes.extend(
            input["integrationIds"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|id| json!({"kind":"integration","targetId":id,"action":"retain"})),
        );
        Ok(json!({"status":status,"configRevision":next.revision,"changes":changes}))
    }
}

#[cfg(test)]
#[path = "setup_tests.rs"]
mod tests;
