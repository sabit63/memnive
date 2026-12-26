//! Resolve directory grants from Codex or the Memnive-owned directory store.
use crate::providers::codex_app_server::Session;
use memnive_protocol::access::MemoryAccess;
use serde_json::Value;
use std::{collections::BTreeMap, io, path::Path, time::Duration};

#[derive(Debug)]
pub struct InvalidDirectoryGrant;

impl std::fmt::Display for InvalidDirectoryGrant {
    fn fmt(&self, output: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        output.write_str("Invalid directory memory permissions")
    }
}

impl std::error::Error for InvalidDirectoryGrant {}

impl InvalidDirectoryGrant {
    pub fn is_cause(error: &io::Error) -> bool {
        matches!(error.get_ref(), Some(cause) if cause.is::<Self>())
    }
}

pub struct DirectorySettings {
    pub connection: Option<String>,
    pub access: MemoryAccess,
}
pub struct ResolvedDirectory {
    pub matched: String,
    pub enabled: bool,
    pub settings: DirectorySettings,
}

/// Resolve the nearest Memnive-owned grant without consulting host environment.
/// None means uninitialized; an explicitly disabled entry has all-deny access.
pub fn resolve_memnive(home: &Path, project_dir: &Path) -> io::Result<Option<ResolvedDirectory>> {
    let entry =
        crate::platform::directories::DirectoryStore::for_home(home)?.lookup(project_dir)?;
    Ok(entry.map(|entry| ResolvedDirectory {
        matched: entry.path,
        enabled: entry.enabled,
        settings: if entry.enabled {
            DirectorySettings {
                connection: None,
                access: entry.access,
            }
        } else {
            denied()
        },
    }))
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "Invalid Codex memory settings")
}
fn denied() -> DirectorySettings {
    DirectorySettings {
        connection: None,
        access: MemoryAccess {
            read_scopes: vec![],
            write_scopes: vec![],
            write_scope: None,
            capture_scope: None,
        },
    }
}
pub async fn read(
    directory: &Path,
    environment: &BTreeMap<String, String>,
    timeout: Duration,
) -> io::Result<DirectorySettings> {
    Ok(read_effective(directory, environment, timeout)
        .await?
        .settings())
}

/// Personal CLI calls prefer the effective Codex grant, including an explicit Off.
/// A Claude-only initialization also works on machines without the Codex executable.
pub async fn read_for_call(
    home: &Path,
    directory: &Path,
    environment: &BTreeMap<String, String>,
    timeout: Duration,
) -> io::Result<DirectorySettings> {
    call_settings(
        home,
        directory,
        read_effective(directory, environment, timeout).await,
    )
}

fn call_settings(
    home: &Path,
    directory: &Path,
    codex: io::Result<EffectiveSettings>,
) -> io::Result<DirectorySettings> {
    match codex {
        Ok(EffectiveSettings::Missing) => {
            Ok(resolve_memnive(home, directory)?.map_or_else(denied, |entry| entry.settings))
        }
        Ok(settings) => Ok(settings.settings()),
        Err(error) if error.kind() == io::ErrorKind::Other => {
            // The app-server may be unavailable. A known Codex initialization must
            // still use its own settings; a transport error cannot prove it is Off.
            let Some(claude) = resolve_memnive(home, directory)? else {
                return Err(error);
            };
            use crate::platform::directories::{CodexDirectoryStore, directory_key, match_key};
            let key = match_key(directory)?;
            for initialized in CodexDirectoryStore::for_home(home)?.read()? {
                if Path::new(&key).starts_with(directory_key(&initialized)?) {
                    return Err(error);
                }
            }
            Ok(claude.settings)
        }
        Err(error) => Err(error),
    }
}

pub(crate) enum EffectiveSettings {
    Missing,
    Disabled,
    Enabled(DirectorySettings),
}

/// Read only this project's Codex grant, without starting an app-server.
pub(crate) fn read_project(directory: &Path) -> io::Result<EffectiveSettings> {
    let path = directory.join(".codex/config.toml");
    match std::fs::metadata(&path) {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => return Err(invalid()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(EffectiveSettings::Missing);
        }
        Err(error) => return Err(error),
    }
    let content = std::fs::read_to_string(&path)?;
    let document = toml_edit::Document::parse(content.as_str()).map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "Invalid TOML in {}{}",
                path.display(),
                crate::integration::toml::error_location(&content, &error)
            ),
        )
    })?;
    project_settings(&document)
}

pub(crate) fn project_settings(
    document: &toml_edit::Document<&str>,
) -> io::Result<EffectiveSettings> {
    let Some(servers) = document.get("mcp_servers") else {
        return Ok(EffectiveSettings::Missing);
    };
    let Some(entry) = servers.as_table_like().ok_or_else(invalid)?.get("memnive") else {
        return Ok(EffectiveSettings::Missing);
    };
    let entry = entry.clone().into_value().map_err(|_| invalid())?;
    let result = serde_json::json!({"config":{"mcp_servers":{"memnive":grant_value(&entry)}}});
    parse_effective(&result, &BTreeMap::new())
}

fn grant_value(value: &toml_edit::Value) -> Value {
    use toml_edit::Value as Toml;
    match value {
        Toml::String(v) => Value::from(v.value().as_str()),
        Toml::Boolean(v) => Value::from(*v.value()),
        Toml::Integer(v) => Value::from(*v.value()),
        Toml::Array(a) => Value::Array(a.iter().map(grant_value).collect()),
        Toml::InlineTable(t) => Value::Object(
            t.iter()
                .map(|(k, v)| (k.to_owned(), grant_value(v)))
                .collect(),
        ),
        // Neither type is valid for a grant field. Unknown fields are ignored by parse_effective.
        Toml::Float(_) | Toml::Datetime(_) => Value::Null,
    }
}

impl EffectiveSettings {
    fn settings(self) -> DirectorySettings {
        match self {
            Self::Enabled(settings) => settings,
            Self::Missing | Self::Disabled => denied(),
        }
    }
}

pub(crate) async fn read_effective(
    directory: &Path,
    environment: &BTreeMap<String, String>,
    timeout: Duration,
) -> io::Result<EffectiveSettings> {
    let mut session = Session::start(directory, environment, None, timeout)
        .await
        .map_err(|error| {
            io::Error::other(format!(
                "Could not start Codex app-server for {}: {error:?}",
                directory.display()
            ))
        })?;
    let result = session
        .request(
            "config/read",
            &serde_json::json!({"cwd":directory,"includeLayers":false}),
        )
        .await;
    session.close().await;
    let value = result
        .map_err(|error| {
            io::Error::other(format!(
                "Codex config/read failed for {}: {error:?}",
                directory.display()
            ))
        })?
        .ok_or_else(invalid)?;
    parse_effective(&value, environment)
}
pub fn parse(result: &Value, local: &BTreeMap<String, String>) -> io::Result<DirectorySettings> {
    Ok(parse_effective(result, local)?.settings())
}

pub(crate) fn parse_effective(
    result: &Value,
    local: &BTreeMap<String, String>,
) -> io::Result<EffectiveSettings> {
    let config = result["config"].as_object().ok_or_else(invalid)?;
    let Some(servers) = config.get("mcp_servers") else {
        return Ok(EffectiveSettings::Missing);
    };
    let servers = servers.as_object().ok_or_else(invalid)?;
    let Some(entry) = servers.get("memnive") else {
        return Ok(EffectiveSettings::Missing);
    };
    let entry = entry.as_object().ok_or_else(invalid)?;
    let enabled = entry
        .get("enabled")
        .map(|v| v.as_bool().ok_or_else(invalid))
        .transpose()?
        .unwrap_or(true);
    let command = entry
        .get("command")
        .map(|v| v.as_str().ok_or_else(invalid))
        .transpose()?;
    let args = entry
        .get("args")
        .map(|v| v.as_array().ok_or_else(invalid))
        .transpose()?
        .cloned()
        .unwrap_or_default();
    let args = args
        .iter()
        .map(|v| v.as_str().ok_or_else(invalid))
        .collect::<io::Result<Vec<_>>>()?;
    let env = entry
        .get("env")
        .map(|v| v.as_object().ok_or_else(invalid))
        .transpose()?;
    if env.is_some_and(|e| e.values().any(|v| !v.is_string())) {
        return Err(invalid());
    }
    let variables = entry
        .get("env_vars")
        .map(|v| v.as_array().ok_or_else(invalid))
        .transpose()?
        .cloned()
        .unwrap_or_default();
    for variable in &variables {
        if !variable.is_string()
            && !(variable.is_object()
                && variable["name"].is_string()
                && variable["source"].is_string())
        {
            return Err(invalid());
        }
    }
    if !enabled {
        return Ok(EffectiveSettings::Disabled);
    }
    let executable = command
        .and_then(|s| Path::new(s).file_name())
        .and_then(|s| s.to_str());
    if args.first() != Some(&"serve")
        || !(executable == Some("memnive")
            || cfg!(windows) && matches!(executable, Some("memnive.exe" | "memnive.cmd")))
    {
        return Err(invalid());
    }
    let mut values = BTreeMap::new();
    let mut iter = args[1..].iter();
    while let Some(arg) = iter.next() {
        let (key, value) = if let Some((key, value)) = arg.split_once('=') {
            (key, value)
        } else {
            (*arg, *iter.next().ok_or_else(invalid)?)
        };
        if !matches!(
            key,
            "--read-scopes"
                | "--home"
                | "--write-scopes"
                | "--default-scope"
                | "--capture-scope"
                | "--connection"
                | "--session"
        ) || (arg.split_once('=').is_none() && value.starts_with("--"))
        {
            return Err(invalid());
        }
        if key == "--home" && !Path::new(value).is_absolute() {
            return Err(invalid());
        }
        values.insert(key.trim_start_matches("--").to_owned(), value.to_owned());
    }
    let mut environment = BTreeMap::new();
    for variable in variables {
        let name = if let Some(name) = variable.as_str() {
            name
        } else {
            if variable["source"] != "local" {
                return Err(invalid());
            }
            variable["name"].as_str().unwrap()
        };
        if let Some(value) = local.get(name) {
            environment.insert(name.to_owned(), value.clone());
        }
    }
    if let Some(env) = env {
        for (name, value) in env {
            environment.insert(name.to_owned(), value.as_str().unwrap().to_owned());
        }
    }
    let get = |key: &str| {
        values.get(key).or_else(|| {
            environment.get(&format!("MEMNIVE_{}", key.to_uppercase().replace('-', "_")))
        })
    };
    let list = |key: &str| {
        get(key).filter(|s| !s.is_empty()).map_or_default(|s| {
            s.split(',')
                .map(|s| {
                    s.trim_matches(memnive_protocol::access::js_whitespace)
                        .to_owned()
                })
                .collect::<Vec<_>>()
        })
    };
    let writes = list("write-scopes");
    let access = MemoryAccess {
        read_scopes: list("read-scopes"),
        write_scope: get("default-scope")
            .cloned()
            .or_else(|| (writes.len() == 1).then(|| writes[0].clone()))
            .filter(|s| !s.is_empty()),
        write_scopes: writes,
        capture_scope: get("capture-scope").filter(|s| !s.is_empty()).cloned(),
    };
    access
        .validate()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, InvalidDirectoryGrant))?;
    Ok(EffectiveSettings::Enabled(DirectorySettings {
        connection: values.get("connection").cloned(),
        access,
    }))
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::directories::{DirectoryStore, match_key};

    #[test]
    fn project_settings_distinguish_enabled_disabled_and_missing() {
        let temp = tempfile::tempdir().unwrap();
        let directory = temp.path();
        let read = || read_project(directory).unwrap();
        assert!(matches!(read(), EffectiveSettings::Missing));
        let config = directory.join(".codex/config.toml");
        std::fs::create_dir(config.parent().unwrap()).unwrap();
        std::fs::write(&config, "[mcp_servers.other]").unwrap();
        assert!(matches!(read(), EffectiveSettings::Missing));
        for enabled in [true, false] {
            let text = format!(
                r#"[mcp_servers.memnive]
command = "memnive"
enabled = {enabled}
args = ["serve","--read-scopes","notes,notes-log","--write-scopes","notes","--default-scope","notes","--capture-scope","notes-log"]
"#
            );
            std::fs::write(&config, text).unwrap();
            if enabled {
                let EffectiveSettings::Enabled(settings) = read() else {
                    panic!("expected enabled grant")
                };
                assert_eq!(settings.access.capture_scope.as_deref(), Some("notes-log"));
            } else {
                assert!(matches!(read(), EffectiveSettings::Disabled));
            }
        }
        std::fs::write(&config, "# header\r\n\"秘密\" = !SECRET").unwrap();
        let error = read_project(directory).err().unwrap();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert!(error.to_string().contains(&*config.to_string_lossy()));
        assert!(error.to_string().contains("line 2, column 8"), "{error}");
        assert!(!error.to_string().contains("SECRET"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn codex_settings_timeout_uses_the_transport_error_kind() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        let executable = directory.path().join("codex");
        // Reply to initialize, receive config/read and wait until the session deadline.
        std::fs::write(
            &executable,
            r#"#!/bin/sh
read -r initialize
echo '{"id":1,"result":{}}'
read -r initialized
read -r config
echo "$PATH" > config-read-received
read -r next
"#,
        )
        .unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        let environment = [(
            "PATH".into(),
            format!(".:relative:{}:", directory.path().display()),
        )]
        .into();
        let error = read(directory.path(), &environment, Duration::from_secs(1))
            .await
            .err()
            .expect("config/read timed out");
        assert_eq!(
            std::fs::read_to_string(directory.path().join("config-read-received"))
                .unwrap()
                .trim_end(),
            directory.path().to_str().unwrap()
        );
        assert_eq!(error.kind(), io::ErrorKind::Other);
        assert!(error.to_string().contains("config/read"));
        assert!(error.to_string().contains("Timeout"));
        assert!(
            error
                .to_string()
                .contains(&*directory.path().to_string_lossy())
        );
    }

    #[test]
    fn memory_call_uses_one_host_grant_and_respects_explicit_off() {
        let home = tempfile::tempdir().unwrap();
        let child = home.path().join("child");
        std::fs::create_dir(&child).unwrap();
        let claude = MemoryAccess {
            read_scopes: vec!["claude".into()],
            ..Default::default()
        };
        let store = DirectoryStore::for_home(home.path()).unwrap();
        let revision = store.upsert(None, home.path(), true, &claude).unwrap();
        let resolve = |codex| call_settings(home.path(), &child, codex);
        let unavailable = || Err(io::Error::other("Codex is unavailable"));
        assert_eq!(
            resolve(Ok(EffectiveSettings::Missing)).unwrap().access,
            claude
        );
        assert_eq!(resolve(unavailable()).unwrap().access, claude);
        assert_eq!(
            resolve(Ok(EffectiveSettings::Disabled)).unwrap().access,
            denied().access
        );
        assert!(resolve(Err(invalid())).is_err());
        let codex = DirectorySettings {
            connection: Some("named".into()),
            access: MemoryAccess {
                read_scopes: vec!["codex".into()],
                ..Default::default()
            },
        };
        let selected = resolve(Ok(EffectiveSettings::Enabled(codex))).unwrap();
        assert_eq!(selected.connection.as_deref(), Some("named"));
        assert_eq!(selected.access.read_scopes, ["codex"]);
        store
            .upsert(Some(&revision), &child, false, &claude)
            .unwrap();
        assert_eq!(
            resolve(Ok(EffectiveSettings::Missing)).unwrap().access,
            denied().access
        );
        crate::platform::directories::CodexDirectoryStore::for_home(home.path())
            .unwrap()
            .record(home.path())
            .unwrap();
        assert!(resolve(unavailable()).is_err());
    }

    #[test]
    fn resolve_memnive_inherits_nearest_grant_and_disabled_means_all_deny() {
        let home = tempfile::tempdir().unwrap();
        let parent = home.path().join("project");
        let child = parent.join("private");
        let descendant = child.join("nested");
        std::fs::create_dir_all(&descendant).unwrap();
        let access = MemoryAccess {
            read_scopes: vec!["common".into(), "common-log".into()],
            write_scopes: vec!["common".into()],
            write_scope: Some("common".into()),
            capture_scope: Some("common-log".into()),
        };
        let store = DirectoryStore::for_home(home.path()).unwrap();
        let revision = store.upsert(None, &parent, true, &access).unwrap();
        let resolved = resolve_memnive(home.path(), &descendant).unwrap().unwrap();
        assert_eq!(resolved.matched, match_key(&parent).unwrap());
        assert!(resolved.enabled);
        assert_eq!(resolved.settings.access, access);
        assert!(resolved.settings.connection.is_none());
        let revision = store
            .upsert(Some(&revision), &child, false, &access)
            .unwrap();
        for directory in [&child, &descendant] {
            let resolved = resolve_memnive(home.path(), directory).unwrap().unwrap();
            assert_eq!(resolved.matched, match_key(&child).unwrap());
            assert!(!resolved.enabled);
            assert_eq!(resolved.settings.access, denied().access);
            assert!(resolved.settings.connection.is_none());
        }
        // A deeper enabled grant may override a disabled ancestor.
        store
            .upsert(Some(&revision), &descendant, true, &access)
            .unwrap();
        let resolved = resolve_memnive(home.path(), &descendant).unwrap().unwrap();
        assert_eq!(resolved.matched, match_key(&descendant).unwrap());
        assert!(resolved.enabled);
        assert_eq!(resolved.settings.access, access);
    }

    #[test]
    fn resolve_memnive_uninitialized_is_none() {
        let home = tempfile::tempdir().unwrap();
        assert!(resolve_memnive(home.path(), home.path()).unwrap().is_none());
        assert!(!home.path().join(".memnive").exists());
        let project = home.path().join("project");
        std::fs::create_dir(&project).unwrap();
        DirectoryStore::for_home(home.path())
            .unwrap()
            .upsert(None, &project, true, &MemoryAccess::default())
            .unwrap();
        assert!(resolve_memnive(home.path(), home.path()).unwrap().is_none());
    }

    #[test]
    fn resolve_memnive_propagates_invalid_store_errors() {
        let home = tempfile::tempdir().unwrap();
        let store = DirectoryStore::for_home(home.path()).unwrap();
        store
            .upsert(None, home.path(), true, &MemoryAccess::default())
            .unwrap();
        std::fs::write(home.path().join(".memnive/directories.v1.json"), "{}").unwrap();
        assert!(resolve_memnive(home.path(), home.path()).is_err());
    }

    #[test]
    fn scope_list_whitespace_matches_access_validation() {
        let value = serde_json::json!({"config":{"mcp_servers":{"memnive":{
            "command":"memnive","args":["serve","--read-scopes","\u{feff}notes\u{feff},\u{0085}logs"]
        }}}});
        let settings = parse(&value, &BTreeMap::new()).unwrap();
        assert_eq!(settings.access.read_scopes, ["notes", "\u{0085}logs"]);
    }

    #[test]
    fn native_home_option_preserves_launch_grants() {
        let home = std::env::temp_dir().join("memnive-directory-settings");
        let home = home.to_str().unwrap();
        for args in [
            serde_json::json!(["serve", "--home", home, "--read-scopes", "common,logs"]),
            serde_json::json!([
                "serve",
                format!("--home={home}"),
                "--read-scopes=common,logs"
            ]),
        ] {
            let value = serde_json::json!({"config":{"mcp_servers":{"memnive":{
                "command":"memnive", "args":args,
                "env":{"MEMNIVE_WRITE_SCOPES":"common","MEMNIVE_CAPTURE_SCOPE":"logs"}
            }}}});
            let settings = parse(&value, &BTreeMap::new()).unwrap();
            assert_eq!(settings.access.read_scopes, ["common", "logs"]);
            assert_eq!(settings.access.write_scopes, ["common"]);
            assert_eq!(settings.access.write_scope.as_deref(), Some("common"));
            assert_eq!(settings.access.capture_scope.as_deref(), Some("logs"));
        }
        for args in [
            serde_json::json!(["serve", "--home"]),
            serde_json::json!(["serve", "--home", "relative"]),
            serde_json::json!(["serve", "--home="]),
        ] {
            let value = serde_json::json!({"config":{"mcp_servers":{"memnive":{
                "command":"memnive", "args":args
            }}}});
            assert!(parse(&value, &BTreeMap::new()).is_err());
        }
    }
    #[cfg(windows)]
    #[test]
    fn windows_native_commands_preserve_launch_grants() {
        for command in [r"C:\memnive\memnive.exe", r"C:\memnive\memnive.cmd"] {
            let value = serde_json::json!({"config":{"mcp_servers":{"memnive":{
                "command":command,
                "args":["serve","--home",r"C:\synthetic-home","--read-scopes","common"]
            }}}});
            let settings = parse(&value, &BTreeMap::new()).unwrap();
            assert_eq!(settings.access.read_scopes, ["common"]);
            assert!(settings.access.write_scopes.is_empty());
        }
    }
    #[test]
    fn effective_launch_grants_match_fixtures() {
        let fixtures: Value = serde_json::from_str(include_str!(
            "../../../test/fixtures/rust-migration/directory-settings.json"
        ))
        .unwrap();
        let environment = serde_json::from_value(fixtures["local"].clone()).unwrap();
        for case in fixtures["cases"].as_array().unwrap() {
            let actual =
                parse(&case["result"], &environment)
                    .ok()
                    .map_or(Value::Null, |settings| {
                        let mut value = serde_json::json!({"access":settings.access});
                        if let Some(connection) = settings.connection {
                            value["connection"] = serde_json::json!(connection);
                        }
                        value
                    });
            let expected = if cfg!(windows) {
                case.get("windowsExpected").unwrap_or(&case["expected"])
            } else {
                &case["expected"]
            };
            assert_eq!(&actual, expected, "{}", case["name"]);
        }
    }
}
