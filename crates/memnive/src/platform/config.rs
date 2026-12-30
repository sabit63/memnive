//! Worker configuration and atomic publication.
use super::{ensure_private_directory, open_private_file, read_private_file, sync_directory};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::{
    fs,
    io::{self, Write},
    path::Path,
};

use std::{io::Read, path::PathBuf};

pub(crate) const MAX_REVISION: i64 = 9_007_199_254_740_991;
/// The most generation calls the Worker runs at once for extraction.
pub(crate) const MAX_GENERATION_CONCURRENCY: usize = 8;
/// Four calls cut extraction to about a quarter of the serial time while a
/// Provider's rate limit still has room.
const DEFAULT_GENERATION_CONCURRENCY: usize = 4;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ScopePermission {
    #[serde(with = "optional_scope_id", skip_serializing_if = "Option::is_none")]
    pub log_of: Option<memnive_core::ScopeId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capture_epoch: Option<uuid::Uuid>,
    pub allow_capture: bool,
    pub allow_generation: bool,
    pub allow_embedding: bool,
}

mod optional_scope_id {
    use memnive_core::ScopeId;
    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    pub(super) fn serialize<S: Serializer>(
        id: &Option<ScopeId>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.collect_str(&id.expect("absent IDs are omitted"))
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<ScopeId>, D::Error> {
        let text = String::deserialize(deserializer)?;
        if !super::valid_scope_id(&text) {
            return Err(D::Error::custom("invalid Scope ID"));
        }
        text.parse().map(Some).map_err(D::Error::custom)
    }
}

fn valid_scope_id(id: &str) -> bool {
    uuid::Uuid::parse_str(id).is_ok_and(|uuid| {
        uuid.get_version() == Some(uuid::Version::Random)
            && uuid.get_variant() == uuid::Variant::RFC4122
            && uuid.to_string() == id
    })
}

impl ScopePermission {
    pub(crate) fn captures(self) -> bool {
        self.is_log() && self.allow_capture
    }
    pub(crate) fn is_log(self) -> bool {
        self.log_of.is_some()
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProviderSelection {
    pub generation: Option<String>,
    pub vector: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Config {
    pub revision: i64,
    pub wait_hours: Option<u64>,
    pub persona_full_context_interval: Option<u32>,
    pub generation_concurrency: Option<usize>,
    pub query_vector_cache: Option<bool>,
    pub persona_id: Option<String>,
    /// Canonical directory match key to persona ID; None explicitly disables persona.
    pub persona_directories: BTreeMap<String, Option<String>>,
    pub persona_embedding: BTreeMap<String, bool>,
    pub persona_work_boundary: BTreeMap<String, bool>,
    pub persona_learning: BTreeMap<String, bool>,
    pub provider_selection: ProviderSelection,
    pub scope_permissions: BTreeMap<String, ScopePermission>,
}
impl Config {
    /// Never publish an absent or private endpoint of a log pair.
    pub(crate) fn retain_work_permissions(&mut self, scopes: &[memnive_core::Scope]) {
        let work: std::collections::BTreeSet<_> = scopes
            .iter()
            .filter(|s| crate::scope_host::is_work_scope(&s.name))
            .map(|s| s.id.to_string())
            .collect();
        self.scope_permissions.retain(|id, p| {
            work.contains(id) && p.log_of.is_none_or(|main| work.contains(&main.to_string()))
        });
    }

    /// The personas that the home default and the directory selections name.
    pub(crate) fn selected_personas(&self) -> impl Iterator<Item = &String> {
        self.persona_id
            .iter()
            .chain(self.persona_directories.values().flatten())
    }

    pub(crate) fn embeds(&self, id: &str) -> bool {
        self.persona_embedding.get(id) == Some(&true)
    }

    pub(crate) fn work_boundary(&self, id: &str) -> bool {
        self.persona_work_boundary.get(id) == Some(&true)
    }

    pub(crate) fn learns(&self, id: &str) -> bool {
        self.persona_learning.get(id) == Some(&true)
    }

    pub(crate) fn scope_permission(&self, id: memnive_core::ScopeId) -> ScopePermission {
        self.scope_permissions
            .get(&id.to_string())
            .copied()
            .unwrap_or_default()
    }

    pub(crate) fn log_scope_id(
        &self,
        main: memnive_core::ScopeId,
    ) -> Option<memnive_core::ScopeId> {
        self.scope_permissions.iter().find_map(|(id, p)| {
            (p.log_of == Some(main)).then(|| id.parse().expect("validated Scope ID"))
        })
    }

    pub fn plan_wait_hours(&self) -> u64 {
        self.wait_hours.unwrap_or(1)
    }

    pub fn generation_concurrency(&self) -> usize {
        self.generation_concurrency
            .unwrap_or(DEFAULT_GENERATION_CONCURRENCY)
    }

    pub fn query_vector_cache_enabled(&self) -> bool {
        self.query_vector_cache.unwrap_or(true)
    }

    pub fn value(&self) -> Value {
        let mut value = json!({"schemaVersion":1,"revision":self.revision});
        if let Some(interval) = self.persona_full_context_interval {
            value["personaFullContextInterval"] = json!(interval);
        }
        if let Some(hours) = self.wait_hours {
            value["waitHours"] = json!(hours);
        }
        if let Some(concurrency) = self.generation_concurrency {
            value["generationConcurrency"] = json!(concurrency);
        }
        if let Some(enabled) = self.query_vector_cache {
            value["queryVectorCache"] = json!(enabled);
        }
        if let Some(id) = &self.persona_id {
            value["personaId"] = json!(id);
        }
        if !self.persona_directories.is_empty() {
            value["personaDirectories"] = json!(self.persona_directories);
        }
        if !self.persona_embedding.is_empty() {
            value["personaEmbedding"] = json!(self.persona_embedding);
        }
        if !self.persona_work_boundary.is_empty() {
            value["personaWorkBoundary"] = json!(self.persona_work_boundary);
        }
        if !self.persona_learning.is_empty() {
            value["personaLearning"] = json!(self.persona_learning);
        }
        if !self.scope_permissions.is_empty() {
            value["scopePermissions"] = json!(self.scope_permissions);
        }
        if self.provider_selection != ProviderSelection::default() {
            value["providerSelection"] = json!(self.provider_selection);
        }
        value
    }
}
#[derive(Debug)]
pub(crate) enum Error {
    Invalid {
        #[cfg_attr(
            not(feature = "cli"),
            expect(dead_code, reason = "CLI reports the invalid configuration path")
        )]
        file: PathBuf,
        #[cfg_attr(
            not(any(feature = "cli", test)),
            expect(dead_code, reason = "CLI reports invalid configuration fields")
        )]
        issues: Vec<Value>,
    },
    Io(io::Error),
}
impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}
pub(crate) type Result<T> = std::result::Result<T, Error>;
fn issue(code: &str, field: &str) -> Value {
    let remediation = match code {
        "UNKNOWN_KEY" => {
            "Review and remove this unsupported key from the current configuration; no changes were made."
        }
        _ => {
            "Correct this field according to memnive help config and the current configuration schema; no changes were made."
        }
    };
    json!({"code":code,"field":field,"remediation":remediation})
}
fn invalid(path: &Path, issues: Vec<Value>) -> Error {
    Error::Invalid {
        file: path.to_owned(),
        issues,
    }
}
pub(crate) fn parse(path: &Path, value: &Value) -> Result<Config> {
    let Some(object) = value.as_object() else {
        return Err(invalid(path, vec![issue("INVALID_VALUE", "$")]));
    };
    let mut issues = Vec::new();
    if value["schemaVersion"].as_f64() != Some(1.0) {
        issues.push(issue("INVALID_VALUE", "schemaVersion"));
    }
    let revision = value["revision"]
        .as_f64()
        .filter(|n| n.is_finite() && n.fract() == 0.0 && (0.0..=MAX_REVISION as f64).contains(n));
    if revision.is_none() {
        issues.push(issue("INVALID_VALUE", "revision"));
    }
    for key in object.keys().filter(|key| {
        !matches!(
            key.as_str(),
            "schemaVersion"
                | "revision"
                | "waitHours"
                | "personaFullContextInterval"
                | "generationConcurrency"
                | "queryVectorCache"
                | "scopePermissions"
                | "personaId"
                | "personaDirectories"
                | "personaEmbedding"
                | "personaWorkBoundary"
                | "personaLearning"
                | "providerSelection"
        )
    }) {
        issues.push(issue("UNKNOWN_KEY", key));
    }
    let persona_full_context_interval = value
        .get("personaFullContextInterval")
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok());
    if value.get("personaFullContextInterval").is_some() && persona_full_context_interval.is_none()
    {
        issues.push(issue("INVALID_VALUE", "personaFullContextInterval"));
    }
    let wait_hours = value.get("waitHours").and_then(Value::as_u64);
    if value.get("waitHours").is_some() && wait_hours.is_none() {
        issues.push(issue("INVALID_VALUE", "waitHours"));
    }
    let generation_concurrency = value
        .get("generationConcurrency")
        .and_then(Value::as_u64)
        .and_then(|concurrency| usize::try_from(concurrency).ok())
        .filter(|concurrency| (1..=MAX_GENERATION_CONCURRENCY).contains(concurrency));
    if value.get("generationConcurrency").is_some() && generation_concurrency.is_none() {
        issues.push(issue("INVALID_VALUE", "generationConcurrency"));
    }
    let query_vector_cache = value.get("queryVectorCache").and_then(Value::as_bool);
    if value.get("queryVectorCache").is_some() && query_vector_cache.is_none() {
        issues.push(issue("INVALID_VALUE", "queryVectorCache"));
    }
    let scope_permissions = value.get("scopePermissions").map_or_else(
        || Ok(BTreeMap::new()),
        |permissions| {
            serde_json::from_value::<BTreeMap<String, ScopePermission>>(permissions.clone())
        },
    );
    let scope_permissions = match scope_permissions {
        Ok(scopes)
            if {
                let mut paired = std::collections::BTreeSet::new();
                scopes.iter().all(|(id, p)| {
                    valid_scope_id(id)
                        && (p.capture_epoch.is_none() || p.is_log())
                        && p.log_of.is_none_or(|main| {
                            paired.insert(main)
                                && !scopes.get(&main.to_string()).is_some_and(|p| p.is_log())
                        })
                })
            } =>
        {
            scopes
        }
        _ => {
            issues.push(issue("INVALID_VALUE", "scopePermissions"));
            BTreeMap::new()
        }
    };
    let persona_id = value
        .get("personaId")
        .and_then(Value::as_str)
        .filter(|id| super::persona::valid_id(id));
    if value.get("personaId").is_some() && persona_id.is_none() {
        issues.push(issue("INVALID_VALUE", "personaId"));
    }
    let persona_directories = match value.get("personaDirectories") {
        None => BTreeMap::new(),
        Some(map) => {
            match serde_json::from_value::<BTreeMap<String, Option<String>>>(map.clone()) {
                Ok(entries)
                    if entries.iter().all(|(path, id)| {
                        super::directories::validate_stored_key(path).is_ok()
                            && id.as_deref().is_none_or(super::persona::valid_id)
                    }) =>
                {
                    entries
                }
                _ => {
                    issues.push(issue("INVALID_VALUE", "personaDirectories"));
                    BTreeMap::new()
                }
            }
        }
    };
    let mut permissions = |key: &'static str| match value.get(key) {
        None => BTreeMap::new(),
        Some(map) => {
            let parsed = serde_json::from_value::<BTreeMap<String, bool>>(map.clone());
            match parsed {
                Ok(entries) if entries.keys().all(|id| super::persona::valid_id(id)) => entries,
                _ => {
                    issues.push(issue("INVALID_VALUE", key));
                    BTreeMap::new()
                }
            }
        }
    };
    let persona_learning = permissions("personaLearning");
    let persona_embedding = permissions("personaEmbedding");
    let persona_work_boundary = permissions("personaWorkBoundary");
    let provider_selection =
        value
            .get("providerSelection")
            .map_or_else(
                ProviderSelection::default,
                |selection| match serde_json::from_value::<ProviderSelection>(selection.clone()) {
                    Ok(selection)
                        if selection
                            .generation
                            .iter()
                            .chain(&selection.vector)
                            .all(|id| !id.is_empty()) =>
                    {
                        selection
                    }
                    _ => {
                        issues.push(issue("INVALID_VALUE", "providerSelection"));
                        ProviderSelection::default()
                    }
                },
            );
    if !issues.is_empty() {
        return Err(invalid(path, issues));
    }
    Ok(Config {
        revision: revision.unwrap() as i64,
        wait_hours,
        persona_full_context_interval,
        generation_concurrency,
        query_vector_cache,
        persona_id: persona_id.map(str::to_owned),
        persona_directories,
        persona_learning,
        persona_embedding,
        persona_work_boundary,
        provider_selection,
        scope_permissions,
    })
}
pub(crate) fn read_optional(path: &Path) -> Result<Option<Config>> {
    let mut file = match read_private_file(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    let value: Value = serde_json::from_slice(&bytes).map_err(|error| {
        let remediation = format!(
            "Correct the JSON syntax at line {}, column {}.",
            error.line(),
            error.column()
        );
        invalid(
            path,
            vec![json!({"code":"INVALID_JSON", "field":"$", "remediation":remediation})],
        )
    })?;
    parse(path, &value).map(Some)
}
fn directory(path: &Path) -> io::Result<()> {
    if !path.exists()
        && let Some(parent) = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty() && !p.exists())
    {
        directory(parent)?;
    }
    ensure_private_directory(path)
}
fn parent_directory(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

pub(crate) fn write_secure(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = parent_directory(path);
    directory(parent)?;
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("memnive");
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let temporary = parent.join(format!(
        ".{name}.{}.{}.tmp",
        std::process::id(),
        &nonce[..16]
    ));
    let mut file = open_private_file(&temporary, true)?;
    let result = (|| {
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, path)
    })();
    if let Err(error) = result {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    sync_directory(parent)?;
    read_private_file(path)?;
    Ok(())
}
pub(crate) struct PreparedConfig {
    temporary: tempfile::NamedTempFile,
    path: PathBuf,
}

#[cfg(test)]
thread_local! {
    pub(crate) static FAIL_CONFIG_PERSIST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(crate) static FAIL_CONFIG_SYNC: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

impl PreparedConfig {
    pub(crate) fn commit(self) -> Result<()> {
        self.publish()?.sync()
    }

    // Only a failed persist permits compensating a related Core write.
    pub(crate) fn publish(self) -> Result<PublishedConfig> {
        #[cfg(test)]
        if FAIL_CONFIG_PERSIST.take() {
            return Err(io::Error::other("injected config persist failure").into());
        }
        self.temporary
            .persist(&self.path)
            .map_err(|error| error.error)?;
        Ok(PublishedConfig { path: self.path })
    }
}

#[must_use = "sync the directory after publishing config.json"]
pub(crate) struct PublishedConfig {
    path: PathBuf,
}

impl PublishedConfig {
    pub(crate) fn sync(self) -> Result<()> {
        #[cfg(test)]
        if FAIL_CONFIG_SYNC.take() {
            return Err(io::Error::other("injected config directory sync failure").into());
        }
        sync_directory(parent_directory(&self.path))?;
        Ok(())
    }
}

pub(crate) fn prepare_save(path: &Path, config: &Config) -> Result<PreparedConfig> {
    let value = config.value();
    parse(path, &value)?;
    let parent = parent_directory(path);
    directory(parent)?;
    let mut temporary = tempfile::Builder::new()
        .prefix(".config-")
        .suffix(".tmp")
        .tempfile_in(super::long_path(parent)?)?;
    open_private_file(temporary.path(), false)?;
    serde_json::to_writer_pretty(temporary.as_file_mut(), &value).map_err(io::Error::other)?;
    temporary.as_file_mut().write_all(b"\n")?;
    temporary.as_file().sync_all()?;
    Ok(PreparedConfig {
        temporary,
        path: super::long_path(path)?,
    })
}

#[cfg(any(test, feature = "cli"))]
pub(crate) fn save(path: &Path, config: &Config) -> Result<()> {
    prepare_save(path, config)?.commit()
}

#[cfg(feature = "cli")]
pub(crate) fn initialize(path: &Path) -> Result<(bool, Config)> {
    if let Some(config) = read_optional(path)? {
        return Ok((false, config));
    }
    let config = Config::default();
    save(path, &config)?;
    Ok((true, config))
}

#[cfg(test)]
pub(crate) fn select_persona(paths: &super::PlatformPaths, id: Option<&str>) {
    let file = paths.root.join("config.json");
    let mut config = read_optional(&file).unwrap().unwrap_or_default();
    config.persona_id = id.map(str::to_owned);
    config.revision += 1;
    save(&file, &config).unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_persona_settings_do_not_fall_back_to_unselected() {
        let home = tempfile::tempdir().unwrap();
        let file = home.path().join(".memnive/config.json");
        for grants in [json!({"../mira":true}), json!({"mira":"yes"}), Value::Null] {
            for key in ["personaEmbedding", "personaLearning", "personaWorkBoundary"] {
                let value = json!({"schemaVersion":1,"revision":0,(key):grants});
                assert!(parse(&file, &value).is_err());
            }
        }
        for id in [Value::Null, json!("../mira"), json!(""), json!(true)] {
            let value = json!({"schemaVersion":1,"revision":0,"personaId":id});
            assert!(parse(&file, &value).is_err());
        }
        let bytes = b"{\"schemaVersion\":1,\"revision\":0,\"personaId\":\"mira\",\"providerSelection\":{\"generation\":\"\xff\"}}";
        write_secure(&file, bytes).unwrap();
        assert!(read_optional(&file).is_err());
    }

    #[test]
    fn scope_permissions_default_and_round_trip_in_config() {
        let id = memnive_core::ScopeId::from_bytes(*uuid::Uuid::new_v4().as_bytes());
        let path = Path::new("config.json");
        let mut value = json!({"schemaVersion":1,"revision":0});
        let default = ScopePermission::default();
        assert_eq!(parse(path, &value).unwrap().scope_permission(id), default);
        value["scopePermissions"] = json!({id.to_string():{}});
        assert_eq!(parse(path, &value).unwrap().scope_permission(id), default);
        let main = uuid::Uuid::new_v4().to_string();
        value["scopePermissions"][id.to_string()] =
            json!({"logOf":main,"allowCapture":true,"allowEmbedding":true,"allowGeneration":true});
        let config = parse(path, &value).unwrap();
        assert_eq!(config.log_scope_id(main.parse().unwrap()), Some(id));
        assert!(config.scope_permission(id).captures());
        assert_eq!(config.value(), value);
    }
}
