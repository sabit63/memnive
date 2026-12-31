use super::{
    CoreDispatcher, DispatchError, DispatchResult, admin::config_error, conflict, invalid, reason,
};
use crate::{
    canonical::canonical_bytes,
    platform::config::{Config, ProviderSelection},
    providers::registry::{
        GENERATION_MODELS, Provider, Recovery, Registry, Update, generation_endpoint,
    },
    worker::work::{Capability, Work, failure_code},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{SecondsFormat, Utc};
use memnive_core::{ApiKey, Cancel, HttpEmbedder, HttpGenerator};
use serde_json::{Value, json};
use std::sync::Arc;

impl CoreDispatcher<'_> {
    pub(super) fn provider_operation(
        &self,
        method: &str,
        input: &Value,
        remote: bool,
    ) -> DispatchResult {
        if method == "admin.provider.credential.check" {
            if remote {
                return Err(super::denied());
            }
            let name = input["variableName"]
                .as_str()
                .expect("validated credential name");
            return Ok(json!({"state":self.credential_state(name)}));
        }
        let path = self.paths.root.join("providers.v1.json");
        let registry = Registry::new(&path);
        let document = registry.read().map_err(|_| catalog_error())?;
        let config = self.config()?;
        let id = input["providerId"].as_str().unwrap_or_default();

        match method {
            "admin.provider.add" => {
                if Registry::lookup(&document, id).is_some() {
                    return Err(reason(
                        conflict("Provider ID is already registered"),
                        "PROVIDER_EXISTS",
                    ));
                }
                if document["tombstones"]
                    .as_array()
                    .expect("validated tombstones")
                    .iter()
                    .any(|removed| removed == id)
                {
                    return Err(reason(
                        conflict("Provider ID was removed and cannot be reused"),
                        "PROVIDER_REMOVED",
                    ));
                }
                let provider = provider(input.clone(), None, remote)?;
                registry
                    .add(document, &provider)
                    .map_err(|_| catalog_error())?;
                Ok(provider.summary(self.work.observation(&provider, config.revision)))
            }
            "admin.provider.update" => {
                self.update_provider(input, config, document, remote, |catalog, next| {
                    registry.update(catalog, next)
                })
            }
            "admin.provider.list" => self.provider_page(input, &document, &config),
            "admin.provider.credentials" => self.provider_credentials(&document, remote),
            "admin.provider.remove" => {
                if Registry::lookup(&document, id).is_none() {
                    return Err(not_found());
                }
                if Capability::ALL
                    .iter()
                    .any(|capability| capability.selected(&config) == Some(id))
                {
                    return Err(reason(conflict("Provider is selected"), "PROVIDER_IN_USE"));
                }
                let _publish = self.work.publish_config();
                let (id_value, revision) =
                    registry.remove(document, id).map_err(|_| catalog_error())?;
                self.work.lock().clear_health(id);
                Ok(json!({"id":id_value,"status":"removed","revision":revision}))
            }
            "admin.provider.select" => self.select_provider(input, config, &document),
            _ => unreachable!("routed Provider operation"),
        }
    }

    fn provider_page(&self, input: &Value, document: &Value, config: &Config) -> DispatchResult {
        let cursor = input["cursor"]
            .as_str()
            .map(decode_provider_cursor)
            .transpose()?;
        let limit = super::integer::<usize>(&input["limit"])?.unwrap_or(50);
        let entries = Registry::sorted_entries(document);
        let start = cursor.as_deref().map_or(0, |after| {
            entries.partition_point(|provider| provider.id() <= after)
        });
        let remaining = &entries[start..];
        let (page, rest) = remaining.split_at(limit.min(remaining.len()));
        let items: Vec<_> = page
            .iter()
            .map(|provider| provider.summary(self.work.observation(provider, config.revision)))
            .collect();
        let mut result = json!({"items":items,"selection":config.provider_selection});
        if !rest.is_empty()
            && let Some(last) = page.last()
        {
            result["nextCursor"] = json!(URL_SAFE_NO_PAD.encode(last.id()));
        }
        Ok(result)
    }

    fn provider_credentials(&self, document: &Value, remote: bool) -> DispatchResult {
        // Server environment variables are unavailable to peers. Keep the
        // catalog usable without consulting the server's environment.
        let environment_state = |name: &str| {
            if remote {
                "missing"
            } else {
                self.credential_state(name)
            }
        };
        let mut models = Vec::new();
        for model in GENERATION_MODELS {
            let name = model.default_api_key_env();
            let endpoint = generation_endpoint(model).ok_or_else(catalog_error)?;
            models.push(json!({
                "model":model.model_id(),
                "endpoint":endpoint,
                "credential":{"kind":"environment","variableName":name},
                "credentialState":environment_state(name)
            }));
        }
        let providers: Vec<_> = Registry::sorted_entries(document)
            .iter()
            .filter_map(|provider| {
                let name = provider.credential();
                let state = if provider.saved_key().is_some() {
                    "saved"
                } else {
                    environment_state(name?)
                };
                let mut row = json!({"providerId":provider.id(),"credentialState":state});
                if let Some(name) = name {
                    row["credential"] = json!({"kind":"environment","variableName":name});
                }
                Some(row)
            })
            .collect();
        Ok(json!({"generationModels":models,"providers":providers}))
    }

    pub(super) fn update_provider(
        &self,
        input: &Value,
        mut config: Config,
        document: Value,
        remote: bool,
        publish: impl FnOnce(Value, &Provider) -> crate::Result<()>,
    ) -> DispatchResult {
        let id = input["providerId"].as_str().expect("validated provider ID");
        let previous = Registry::lookup(&document, id).ok_or_else(not_found)?;
        if input["kind"] != previous.kind() {
            return Err(invalid("Provider kind cannot be changed"));
        }
        let mut definition = input.clone();
        let fields = definition
            .as_object_mut()
            .expect("validated provider update");
        if let Some(revision) = fields.remove("expectedConfigRevision") {
            if super::integer::<i64>(&revision)? != Some(config.revision) {
                return Err(conflict("Configuration revision changed"));
            }
            // An omitted reference at a new destination means its own default.
            if !fields.contains_key("credential")
                && let Some(reference) = previous.credential_reference()
                && !previous.destination_changed(fields)
            {
                fields.insert("credential".into(), reference.clone());
            }
        }
        let next = provider(definition, Some(&previous), remote)?;
        if previous != next {
            let _write = self.work.lock_writes();
            let prepared = self.prepare_config(&mut config)?;
            self.cancel.check()?;
            let _publish = self.work.publish_config();
            let root = &self.paths.root;
            self.work.set_update_pending(true);
            let mut committed = false;
            let mut result = (|| {
                Update::begin(root, &document, &config).map_err(|_| catalog_error())?;
                publish(document, &next).map_err(|_| catalog_error())?;
                prepared.commit().map_err(config_error)?;
                committed = true;
                Update::finish(root).map_err(|_| catalog_error())
            })();
            // A failed sync can still have published the catalog. Invalidate
            // stale work even if recovery has to wait for storage to return.
            let mut pending = false;
            if result.is_err() {
                match Update::recover(root) {
                    Ok(Recovery::Forward(revision)) if revision == config.revision => {
                        result = Ok(());
                    }
                    // Removal succeeded but syncing the directory failed.
                    Ok(Recovery::None) if committed => result = Ok(()),
                    Ok(_) => {}
                    Err(_) => pending = true,
                }
            }
            let targets = (Capability::Vector.selected(&config) == Some(id)
                && Capability::Vector.matches(&next))
            .then(|| (self.work.target(&previous).id, self.work.target(&next).id));
            {
                let mut state = self.work.lock();
                if let Some((previous, next)) = targets {
                    state.change_vector(Some(previous), Some(next));
                }
                state.clear_health(id);
            }
            self.work.set_update_pending(pending);
            self.work.wake_lanes();
            result?;
        }
        Ok(json!({
            "provider":next.summary(self.work.observation(&next, config.revision)),
            "configRevision":config.revision,
        }))
    }

    fn select_provider(
        &self,
        input: &Value,
        mut config: Config,
        document: &Value,
    ) -> DispatchResult {
        if super::integer::<i64>(&input["expectedConfigRevision"])? != Some(config.revision) {
            return Err(conflict("Configuration revision changed"));
        }
        let selection = ProviderSelection {
            generation: input["generation"].as_str().map(str::to_owned),
            vector: input["vector"].as_str().map(str::to_owned),
        };
        let requested = Config {
            provider_selection: selection.clone(),
            ..Config::default()
        };
        for capability in Capability::ALL {
            if let Some(id) = capability.selected(&requested) {
                let provider = Registry::lookup(document, id).ok_or_else(not_found)?;
                if !capability.matches(&provider) {
                    return Err(invalid("Provider does not support the selected capability"));
                }
            }
        }
        let mut result = json!({
            "previous":config.provider_selection, "selection":selection,
            "configRevision":config.revision, "status":"planned",
        });
        let hash = crate::encoding::sha256_hex(canonical_bytes(&result));
        result["previewPlanHash"] = json!(hash);
        let unchanged = config.provider_selection == selection;
        if input["mode"] == "apply" {
            if input["confirmedPlanHash"] != hash {
                return Err(reason(
                    conflict("Provider selection confirmation changed"),
                    "CONFIRMATION_REQUIRED",
                ));
            }
            if !unchanged {
                let vector_target = |id: Option<&str>| -> DispatchResult<Option<_>> {
                    id.map(|id| {
                        let provider = Registry::lookup(document, id).ok_or_else(not_found)?;
                        if provider.model().is_some() {
                            return Err(invalid("Selected Vector Provider is invalid"));
                        }
                        Ok(self.work.target(&provider).id)
                    })
                    .transpose()
                };
                let previous = vector_target(config.provider_selection.vector.as_deref())?;
                let next = vector_target(selection.vector.as_deref())?;
                config.provider_selection = selection;
                let _write = self.work.lock_writes();
                let prepared = self.prepare_config(&mut config)?;
                self.cancel.check()?;
                {
                    let _publish = self.work.publish_config();
                    prepared.commit().map_err(config_error)?;
                    self.work.lock().change_vector(previous, next);
                }
                self.work.wake_lanes();
                result["configRevision"] = json!(config.revision);
                result["status"] = json!("applied");
            }
        }
        if unchanged {
            result["status"] = json!("already_selected");
        }
        Ok(result)
    }

    fn credential_state(&self, name: &str) -> &'static str {
        if self.work.key(name).is_some() {
            "available"
        } else {
            "missing"
        }
    }

    pub(super) fn prepare_provider_test(
        &self,
        input: &Value,
        transient: &Value,
        remote: bool,
    ) -> DispatchResult<ProviderTest> {
        let path = self.paths.root.join("providers.v1.json");
        let document = Registry::new(&path).read().map_err(|_| catalog_error())?;
        self.config()?;
        let id = input["providerId"].as_str().unwrap_or_default();
        let inline = input.get("configuration");
        let discover_dimensions = inline.is_some_and(|config| {
            config["kind"] == "http_embedding" && config.get("dimensions").is_none()
        });
        let registered = Registry::lookup(&document, id);
        let provider = if let Some(configuration) = inline {
            let mut value = configuration.clone();
            value["providerId"] = json!(id);
            if discover_dimensions {
                // Validate the other settings through the registration path.
                value["dimensions"] = json!(1);
            }
            // A key saved for an AI model is not meant for a Vector endpoint.
            let same_kind = registered.filter(|provider| value["kind"] == provider.kind());
            provider(value, same_kind.as_ref(), remote)?
        } else {
            registered.ok_or_else(not_found)?
        };
        Ok(ProviderTest {
            key: self.work.credential(&provider, transient),
            provider,
            discover_dimensions,
            record_health: inline.is_none() && transient.is_null(),
            work: Arc::clone(&self.work),
        })
    }

    pub(super) fn provider_health(&self) -> Vec<Value> {
        let Ok(config) = self.config() else {
            return Vec::new();
        };
        let path = self.paths.root.join("providers.v1.json");
        let document = Registry::new(&path).read().unwrap_or_default();
        Capability::ALL.into_iter().filter_map(|capability| {
            let id = capability.selected(&config)?;
            let observation = Registry::lookup(&document, id).filter(|provider| capability.matches(provider)).map_or_else(
                || json!({"state":"disabled","failureCode":"UNKNOWN"}),
                |provider| self.work.observation(&provider, config.revision),
            );
            Some(json!({"providerId":id,"capability":capability.name(),"observation":observation}))
        }).collect()
    }

    pub(super) fn vector_state(&self) -> &'static str {
        if self.core().is_err() {
            return "unavailable";
        }
        match self
            .provider_health()
            .iter()
            .find(|health| health["capability"] == "vector")
        {
            Some(health)
                if matches!(
                    health["observation"]["state"].as_str(),
                    Some("disabled" | "error")
                ) =>
            {
                "degraded"
            }
            Some(_) => "ready",
            None => "disabled",
        }
    }
}

pub(in crate::worker) struct ProviderTest {
    provider: Provider,
    key: Result<Option<ApiKey>, &'static str>,
    discover_dimensions: bool,
    record_health: bool,
    work: Arc<Work>,
}

impl ProviderTest {
    pub(in crate::worker) fn run(self, cancel: &Cancel) -> DispatchResult {
        let provider = &self.provider;
        let probe = self
            .key
            .and_then(|key| probe(&self.work, provider, key, cancel));
        cancel.check()?;
        let result = match probe {
            Ok(Some(actual)) if self.discover_dimensions => Ok(Some(actual)),
            Ok(Some(actual)) if actual != provider.dimensions() => Err("DIMENSION_MISMATCH"),
            Ok(_) => Ok(None),
            Err(code) => Err(code),
        };
        if self.record_health {
            self.work.observe(provider, result.map(|_| ()));
        }
        let id = provider.id();
        Ok(match result {
            Ok(Some(actual)) => json!({"providerId":id,"status":"passed","dimensions":actual}),
            Ok(None) => json!({"providerId":id,"status":"passed"}),
            Err(code) => {
                json!({"providerId":id,"status":"failed","diagnostic":{"code":code,"providerKind":provider.kind()}})
            }
        })
    }
}

fn probe(
    work: &Work,
    provider: &Provider,
    key: Option<ApiKey>,
    cancel: &Cancel,
) -> Result<Option<u32>, &'static str> {
    #[cfg(not(test))]
    let _ = work;
    if let Some(model) = provider.model() {
        let key = key.ok_or("CREDENTIAL_MISSING")?;
        #[cfg(test)]
        if let Some(result) = work.generation_probe {
            return result.map(|()| None);
        }
        return HttpGenerator::new(model, key)
            .probe(cancel)
            .map(|()| None)
            .map_err(|error| failure_code(error.kind));
    }
    let endpoint = provider.endpoint(key, None).map_err(|_| "UNKNOWN")?;
    HttpEmbedder::probe(&endpoint, cancel)
        .map(Some)
        .map_err(|error| failure_code(error.kind))
}

fn decode_provider_cursor(cursor: &str) -> DispatchResult<String> {
    URL_SAFE_NO_PAD
        .decode(cursor)
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .filter(|id| !id.is_empty())
        .ok_or_else(|| reason(invalid("Invalid Provider cursor"), "INVALID_CURSOR"))
}

fn provider(
    mut input: Value,
    registered: Option<&Provider>,
    remote: bool,
) -> DispatchResult<Provider> {
    // Only a local administrator can authorize a new HTTP destination.
    // Match the full URL even for anonymous and peer-keyed requests.
    if remote
        && input["kind"] == "http_embedding"
        && registered.and_then(Provider::embedding_endpoint) != input["endpoint"].as_str()
    {
        return Err(super::denied());
    }
    match input.get("apiKey") {
        None => {
            if let Some(previous) = registered
                && let Some(key) = previous.saved_key()
            {
                // Both updates and inline tests must opt in to a key change.
                if previous.destination_changed(input.as_object().expect("validated provider")) {
                    return Err(reason(
                        DispatchError::new(
                            "FAILED_PRECONDITION",
                            -32002,
                            "Replace or remove the saved API key for the new destination",
                        ),
                        "CREDENTIAL_MISSING",
                    ));
                }
                input["apiKey"] = json!(key);
            }
        }
        Some(Value::Null) => {
            input
                .as_object_mut()
                .expect("provider object")
                .remove("apiKey");
        }
        Some(_) => {}
    }
    let created_at = registered.map_or_else(
        || Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true),
        |provider| provider.created_at.clone(),
    );
    let next = Provider::new(input, created_at)
        .ok_or_else(|| invalid("Invalid Provider configuration"))?;
    // Compare the effective configuration after inheritance and model defaults,
    // before resolving credentials, probing, or publishing the catalog.
    if remote
        && let Some(binding) = next.environment_binding()
        && registered.and_then(Provider::environment_binding) != Some(binding)
    {
        return Err(super::denied());
    }
    Ok(next)
}

fn not_found() -> DispatchError {
    DispatchError::new("NOT_FOUND", -32002, "Provider not found")
}

pub(super) fn catalog_error() -> DispatchError {
    DispatchError::new(
        "PROVIDER_UNAVAILABLE",
        -32004,
        "Provider catalog is unavailable",
    )
}
