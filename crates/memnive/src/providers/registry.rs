//! Private Provider catalog.
mod update;

use crate::{Result, RuntimeError, platform};
use memnive_core::{
    ApiKey, GenerationModel, GeneratorId, HttpEmbedder, HttpEndpoint, HttpGenerator, Stage,
};
use memnive_protocol::contract::operation_input;
use serde_json::{Value, json};
use std::{collections::BTreeSet, io::Read, path::Path};
pub(crate) use update::{Recovery, Update};
use uuid::{Uuid, Variant, Version};

pub(crate) const GENERATION_MODELS: [GenerationModel; 2] =
    [GenerationModel::Gpt6Luna, GenerationModel::ClaudeHaiku55];

/// Only models explicitly supported by this registry may reuse credentials.
pub(crate) fn generation_endpoint(model: GenerationModel) -> Option<&'static str> {
    GENERATION_MODELS.contains(&model).then(|| model.endpoint())
}

/// Whether a partial Provider update changes where credentials are sent.
/// Compare HTTP origins, so a path change or an explicit default port is safe.
pub fn credential_destination_changed(
    current: &Value,
    changes: &serde_json::Map<String, Value>,
) -> bool {
    if let Some(model) = changes.get("model") {
        let endpoint = |name: &Value| {
            GENERATION_MODELS
                .into_iter()
                .find(|model| model.model_id() == name)
                .and_then(generation_endpoint)
        };
        // Only reuse credentials when both destinations are known and equal.
        return endpoint(model).is_none_or(|new| endpoint(&current["model"]) != Some(new));
    }
    let Some(endpoint) = changes.get("endpoint") else {
        return false;
    };
    let origin = |value: &Value| {
        url::Url::parse(value.as_str()?)
            .ok()
            .map(|url| url.origin())
    };
    origin(&current["endpoint"]) != origin(endpoint)
}

pub(crate) struct Registry<'a> {
    path: &'a Path,
}

impl<'a> Registry<'a> {
    pub(crate) fn new(path: &'a Path) -> Self {
        Self { path }
    }

    pub(crate) fn read(&self) -> Result<Value> {
        let mut file = match platform::read_private_file(self.path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(json!({"schemaVersion":1,"revision":0,"providers":[],"tombstones":[]}));
            }
            Err(error) => return Err(error.into()),
        };
        platform::validate_private_directory(self.path.parent().ok_or_else(catalog_error)?)?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        let value = serde_json::from_slice(&bytes).map_err(|_| catalog_error())?;
        Self::validate(&value)?;
        Ok(value)
    }

    fn validate(value: &Value) -> Result<()> {
        let invalid = catalog_error;
        if value.as_object().is_none_or(|document| document.len() != 4)
            || value["schemaVersion"] != 1
            || revision(value).is_none()
        {
            return Err(invalid());
        }
        let mut ids = BTreeSet::new();
        let mut record_ids = BTreeSet::new();
        for entry in value["providers"].as_array().ok_or_else(invalid)? {
            let provider = Provider::from_entry(entry).ok_or_else(invalid)?;
            let id = public_id(&entry["recordId"]).ok_or_else(invalid)?;
            if !ids.insert(provider.id().to_owned())
                || !record_ids.insert(id)
                || entry["createdAt"]
                    .as_str()
                    .is_none_or(|date| chrono::DateTime::parse_from_rfc3339(date).is_err())
            {
                return Err(invalid());
            }
        }
        for id in value["tombstones"].as_array().ok_or_else(invalid)? {
            if !ids.insert(id.as_str().ok_or_else(invalid)?.to_owned()) {
                return Err(invalid());
            }
        }
        Ok(())
    }

    pub(crate) fn get(&self, id: &str) -> Result<Option<Provider>> {
        Ok(Self::lookup(&self.read()?, id))
    }

    pub(crate) fn lookup(document: &Value, id: &str) -> Option<Provider> {
        Self::entries(document)
            .filter(|entry| entry["providerId"] == id)
            .find_map(Provider::from_entry)
    }

    fn entries(document: &Value) -> impl Iterator<Item = &Value> {
        document["providers"].as_array().into_iter().flatten()
    }

    pub(crate) fn sorted_entries(document: &Value) -> Vec<Provider> {
        let mut providers: Vec<_> = Self::entries(document)
            .filter_map(Provider::from_entry)
            .collect();
        providers.sort_unstable_by(|left, right| left.id().cmp(right.id()));
        providers
    }

    pub(crate) fn add(&self, mut document: Value, provider: &Provider) -> Result<()> {
        let mut entry = provider.input.clone();
        entry["recordId"] = json!(Uuid::now_v7());
        entry["createdAt"] = json!(provider.created_at);
        document["providers"]
            .as_array_mut()
            .expect("validated catalog")
            .push(entry);
        self.write(document).map(|_| ())
    }

    pub(crate) fn remove(&self, mut document: Value, id: &str) -> Result<(Value, i64)> {
        let providers = document["providers"]
            .as_array_mut()
            .expect("validated catalog");
        let index = providers
            .iter()
            .position(|entry| entry["providerId"] == id)
            .ok_or_else(catalog_error)?;
        let entry = providers.remove(index);
        document["tombstones"]
            .as_array_mut()
            .expect("validated catalog")
            .push(json!(id));
        let revision = self.write(document)?;
        Ok((entry["recordId"].clone(), revision))
    }

    pub(crate) fn update(&self, mut document: Value, provider: &Provider) -> Result<()> {
        let entry = document["providers"]
            .as_array_mut()
            .expect("validated catalog")
            .iter_mut()
            .find(|entry| entry["providerId"] == provider.id())
            .ok_or_else(catalog_error)?;
        let mut replacement = provider.input.clone();
        replacement["recordId"] = entry["recordId"].take();
        replacement["createdAt"] = entry["createdAt"].take();
        *entry = replacement;
        self.write(document).map(|_| ())
    }

    fn write(&self, mut document: Value) -> Result<i64> {
        let revision = revision(&document)
            .and_then(|n| n.checked_add(1))
            .filter(|n| *n <= platform::config::MAX_REVISION)
            .ok_or_else(catalog_error)?;
        document["revision"] = json!(revision);
        Self::validate(&document)?;
        let mut bytes = serde_json::to_vec_pretty(&document).expect("catalog is JSON");
        bytes.push(b'\n');
        platform::config::write_secure(self.path, &bytes)?;
        Ok(revision)
    }
}

fn revision(document: &Value) -> Option<i64> {
    document["revision"]
        .as_i64()
        .filter(|n| (0..=platform::config::MAX_REVISION).contains(n))
}

fn public_id(value: &Value) -> Option<Uuid> {
    let text = value.as_str()?;
    let id = Uuid::parse_str(text).ok()?;
    (id.get_variant() == Variant::RFC4122
        && id.get_version() == Some(Version::SortRand)
        && id.to_string() == text)
        .then_some(id)
}

fn catalog_error() -> RuntimeError {
    RuntimeError::Internal("PROVIDER_CATALOG_INVALID")
}

#[derive(Clone, PartialEq)]
pub(crate) struct Provider {
    input: Value,
    pub(crate) created_at: String,
}

impl Provider {
    pub(crate) fn new(input: Value, created_at: String) -> Option<Self> {
        if !operation_input("admin.provider.add", &input) {
            return None;
        }
        let provider = Self { input, created_at };
        if provider.kind() == "http_embedding" {
            provider.http_embedder(None, None).ok()?;
        } else {
            generation_endpoint(provider.model()?)?;
        }
        Some(provider)
    }

    fn from_entry(entry: &Value) -> Option<Self> {
        let mut input = entry.as_object()?.clone();
        input.remove("recordId");
        let created_at = input.remove("createdAt")?.as_str()?.to_owned();
        Self::new(Value::Object(input), created_at)
    }

    pub(crate) fn id(&self) -> &str {
        self.input["providerId"]
            .as_str()
            .expect("validated provider ID")
    }

    pub(crate) fn kind(&self) -> &str {
        self.input["kind"]
            .as_str()
            .expect("validated provider kind")
    }

    pub(crate) fn model(&self) -> Option<GenerationModel> {
        let name = self.input["model"].as_str()?;
        GENERATION_MODELS
            .into_iter()
            .find(|model| model.model_id() == name)
    }

    /// The identifier of this Provider's calls in a stage; `None` for an
    /// Embedding Provider.
    pub(crate) fn generator_id(&self, stage: Stage) -> Option<GeneratorId> {
        Some(self.generation_settings()?.generator_id(stage))
    }

    // Inspect model settings without resolving a credential or sending a request.
    pub(crate) fn generation_settings(&self) -> Option<HttpGenerator> {
        Some(HttpGenerator::new(
            self.model()?,
            ApiKey::new("identity-only").expect("nonempty key"),
        ))
    }

    pub(crate) fn credential_reference(&self) -> Option<&Value> {
        self.input.get("credential")
    }

    pub(crate) fn destination_changed(&self, fields: &serde_json::Map<String, Value>) -> bool {
        credential_destination_changed(&self.input, fields)
    }

    pub(crate) fn credential(&self) -> Option<&str> {
        self.input["credential"]["variableName"]
            .as_str()
            .or_else(|| self.model().map(GenerationModel::default_api_key_env))
    }

    pub(crate) fn embedding_endpoint(&self) -> Option<&str> {
        self.input["endpoint"].as_str()
    }

    /// Bind server environment access to the exact endpoint, including its path.
    pub(crate) fn environment_binding(&self) -> Option<(&str, &str)> {
        // A saved key alone does not grant access to a model's implicit default.
        // Explicit references still need protection while a saved key masks them.
        if self.saved_key().is_some() && self.credential_reference().is_none() {
            return None;
        }
        let name = self.credential()?;
        let endpoint = self
            .model()
            .and_then(generation_endpoint)
            .or_else(|| self.embedding_endpoint())
            .expect("validated Provider destination");
        Some((name, endpoint))
    }

    pub(crate) fn saved_key(&self) -> Option<&str> {
        self.input["apiKey"].as_str()
    }

    pub(crate) fn endpoint(
        &self,
        key: Option<ApiKey>,
        timeout_limit: Option<u32>,
    ) -> memnive_core::Result<HttpEndpoint> {
        let timeout = self.input["timeoutSeconds"].as_f64().unwrap_or(30.0) as u32;
        HttpEndpoint::new(
            self.embedding_endpoint().expect("validated endpoint"),
            self.input["modelId"].as_str().expect("validated model"),
            key,
            timeout.min(timeout_limit.unwrap_or(timeout)),
        )
    }

    pub(crate) fn http_embedder(
        &self,
        key: Option<ApiKey>,
        timeout_limit: Option<u32>,
    ) -> memnive_core::Result<HttpEmbedder> {
        HttpEmbedder::new(
            self.endpoint(key, timeout_limit)?,
            self.dimensions(),
            self.input["maxChars"]
                .as_f64()
                .expect("validated chunk size") as u32,
        )
    }

    pub(crate) fn dimensions(&self) -> u32 {
        self.input["dimensions"]
            .as_f64()
            .expect("validated dimensions") as u32
    }

    pub(crate) fn texts_per_call(&self) -> u32 {
        self.input["textsPerCall"].as_f64().unwrap_or(8.0) as u32
    }

    pub(crate) fn min_similarity(&self) -> f64 {
        self.input["minSimilarity"].as_f64().unwrap_or(0.78)
    }

    pub(crate) fn entity_min_similarity(&self) -> Option<f64> {
        self.input["entityMinSimilarity"].as_f64()
    }

    pub(crate) fn summary(&self, observation: Value) -> Value {
        let mut value = self.input.clone();
        let fields = value.as_object_mut().expect("provider object");
        fields.remove("credential");
        fields.remove("apiKey");
        value["createdAt"] = json!(self.created_at);
        value["state"] = json!(match observation["state"].as_str() {
            Some("disabled") => "disabled",
            Some("error") => "degraded",
            _ => "ready",
        });
        value["observation"] = observation;
        value
    }
}

#[cfg(test)]
#[test]
fn generation_credentials_follow_registered_sdk_endpoints() {
    for current in GENERATION_MODELS {
        for next in GENERATION_MODELS {
            let changes = json!({"model":next.model_id()});
            assert_eq!(
                credential_destination_changed(
                    &json!({"model":current.model_id()}),
                    changes.as_object().unwrap()
                ),
                current.endpoint() != next.endpoint()
            );
        }
    }
}

#[cfg(test)]
#[test]
fn unknown_generation_destinations_never_share_credentials() {
    let current = json!({"model":"unknown"});
    let changes = json!({"model":"another-unknown"});
    assert!(credential_destination_changed(
        &current,
        changes.as_object().unwrap()
    ));
}

#[cfg(test)]
#[test]
fn uuid_provider_id_gets_an_independent_record_id() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("private/providers.v1.json");
    let registry = Registry::new(&path);
    let id = Uuid::now_v7().to_string();
    let provider = Provider::new(
        json!({"providerId":id,"kind":"generation","model":"gpt-6-luna"}),
        chrono::Utc::now().to_rfc3339(),
    )
    .unwrap();
    registry.add(registry.read().unwrap(), &provider).unwrap();
    let document = registry.read().unwrap();
    let record = public_id(&document["providers"][0]["recordId"]).unwrap();
    assert_ne!(record.to_string(), id);
    let (removed, _) = registry.remove(document, &id).unwrap();
    assert_eq!(removed, json!(record));
}
