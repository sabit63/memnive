//! Local-only launch settings. Never pass the host environment or Codex response to MCP.
use super::*;
use crate::{
    capture::Store,
    directory_settings::{self, EffectiveSettings, Input},
    platform::{
        directories::{DirectoryStore, match_key, match_key_allow_missing},
        persona::{self, PersonaSelection},
    },
};
use std::time::Duration;

fn work_access(mut access: MemoryAccess) -> MemoryAccess {
    use crate::scope_host::is_work_scope;
    access.read_scopes.retain(|name| is_work_scope(name));
    access.write_scopes.retain(|name| is_work_scope(name));
    access.write_scope = access.write_scope.filter(|name| is_work_scope(name));
    access.capture_scope = access.capture_scope.filter(|name| is_work_scope(name));
    access
}

pub(super) fn shared(
    home: &Path,
    directory: &Path,
    agent: Agent,
    checks: &mut Vec<Value>,
) -> io::Result<Value> {
    let source = DirectoryStore::for_home(home)?.path();
    let mut result = match directory_settings::resolve_memnive(home, directory) {
        Ok(Some(resolved)) => json!({
            "initialized":true, "enabled":resolved.enabled, "path":resolved.matched,
            "inherited":resolved.matched != match_key(directory)?, "access":work_access(resolved.settings.access)
        }),
        Ok(None) => json!({"initialized":false, "enabled":false, "access":MemoryAccess::default()}),
        Err(error) => {
            checks.push(json!({"id":format!("{}.directory",agent.name()),"state":"error","message":error.to_string(),"path":source}));
            json!({"initialized":null,"state":"invalid","message":error.to_string()})
        }
    };
    result["source"] = json!(source);
    Ok(result)
}

pub(super) async fn populate(
    host: &mut Value,
    files: &integration::Files,
    directory: &Path,
    agent: Agent,
    record: &Value,
) {
    let grant = match agent {
        Agent::Codex => codex(files, directory).await,
        // Claude also reports an existing directory grant without a registration.
        Agent::ClaudeCode => Ok((host["directory"].take(), None)),
        Agent::Gemini | Agent::Agy => shared(
            &files.home,
            directory,
            agent,
            host["checks"].as_array_mut().expect("host checks"),
        )
        .map(|grant| (grant, None)),
    };
    let (mut grant, codex_persona) = grant.unwrap_or_else(|error| {
        let message = directory_settings::tool_error_message(&error);
        let checks = host["checks"].as_array_mut().expect("host checks");
        checks.push(json!({
            "id":format!("{}.directory",agent.name()), "state":"error", "message":message
        }));
        (
            json!({"initialized":null,"state":"unavailable","message":message}),
            None,
        )
    });
    if grant["access"].is_object() {
        let destination = grant["access"]["captureScope"].as_str();
        let disabled = format!("{}.hooks.disabled", agent.name());
        let reason = if !record["managed"]["hook"].is_object() {
            Some("Hook not installed")
        } else if host["checks"]
            .as_array()
            .expect("host checks")
            .iter()
            .any(|check| check["id"] == disabled)
        {
            Some("Hooks disabled")
        } else {
            None
        };
        let enabled = reason.is_none()
            && destination.is_some_and(|name| {
                Store::for_home(&files.home).is_ok_and(|store| store.allows_capture(name))
            });
        if let Some(scope) = destination {
            grant["sources"]["captureEnabled"] = json!({"scope":scope,"permission":"allowCapture"});
        }
        grant["captureEnabled"] = json!(enabled);
        if let Some(reason) = reason {
            grant["captureReason"] = json!(reason);
        }
    }
    grant["persona"] = persona_status(
        files,
        directory,
        agent,
        record,
        codex_persona.as_deref(),
        &grant,
    )
    .unwrap_or_else(|error| json!({"state":"unavailable","message":error.to_string()}));
    host["directory"] = grant;
}

fn persona_status(
    files: &integration::Files,
    directory: &Path,
    agent: Agent,
    record: &Value,
    codex_persona: Option<&str>,
    grant: &Value,
) -> io::Result<Value> {
    let paths = PlatformPaths::for_home(&files.home)?;
    // Codex launches with its own env table. Other hosts inherit the launching shell.
    let (selection, environment) = match agent {
        Agent::Codex => (PersonaSelection::Inherit, codex_persona),
        Agent::ClaudeCode | Agent::Gemini | Agent::Agy => (
            mcp_config::selection(record).map_err(|e| invalid(e.message))?,
            platform::variable(&files.environment, "MEMNIVE_PERSONA"),
        ),
    };
    let pinned = selection != PersonaSelection::Inherit;
    let selection = persona::connection_selection(selection, environment.map(AsRef::as_ref))
        .map_err(invalid)?;
    let status = persona::resolve_with_selection(&paths, directory, &selection)?;
    let origin = match status.source {
        persona::Source::Connection if pinned => {
            json!({"integrationId":record["integrationId"],"file":record["managed"]["mcp"]["path"]})
        }
        persona::Source::Connection if agent == Agent::Codex => grant["sources"]["persona"].clone(),
        persona::Source::Connection => json!({"environment":"MEMNIVE_PERSONA"}),
        persona::Source::Directory | persona::Source::Home => {
            json!({"file":paths.root.join("config.json")})
        }
    };
    let mut report = json!({
        "selected":status.selected, "effective":status.effective(), "reason":status.reason,
        "directoryEnabled":status.directory_enabled(), "source":status.source,
        "personaDirectory":status.directory, "origin":origin
    });
    if let Some(id) = status.selected.as_deref()
        && status.reason != persona::Reason::Remote
        && status.directory_enabled()
        && let Err(error) = persona::check_created(&paths, id)
    {
        report["reason"] = json!("unavailable");
        report["effective"] = Value::Null;
        report["message"] = if error.kind() == io::ErrorKind::NotFound {
            json!("Persona not found or creation incomplete.")
        } else {
            json!(error.to_string())
        };
    }
    Ok(report)
}

async fn codex(
    files: &integration::Files,
    directory: &Path,
) -> io::Result<(Value, Option<String>)> {
    let config =
        directory_settings::read_config(directory, &files.environment, Duration::from_secs(15))
            .await?;
    let (mut grant, persona) = codex_grant(&config, &files.environment, directory)?;
    if grant["path"].is_null() && directory_settings::has_codex_project(&files.home, directory)? {
        grant["initialized"] = json!(true);
        grant["message"] = json!(
            "Codex is not reading this project's .codex/config.toml. Trust this project in Codex and check that the file is inside the Git root."
        );
    }
    Ok((grant, persona))
}

fn codex_grant(
    config: &Value,
    environment: &BTreeMap<String, String>,
    directory: &Path,
) -> io::Result<(Value, Option<String>)> {
    let origin = |field: &str| &config["origins"][format!("mcp_servers.memnive.{field}")]["name"];
    let file = |field: &str| {
        let layer = origin(field);
        if let Some(folder) = layer["dotCodexFolder"].as_str() {
            json!(Path::new(folder).join("config.toml"))
        } else {
            layer["file"].clone()
        }
    };
    let mut sources = json!({});
    let settings = directory_settings::parse_with_sources(config, environment, |key, input| {
        let field = match key {
            "read-scopes" => "readScopes",
            "write-scopes" => "writeScopes",
            "default-scope" => "writeScope",
            "capture-scope" => "captureScope",
            _ => return,
        };
        let variable = format!("MEMNIVE_{}", key.to_uppercase().replace('-', "_"));
        sources[field] = match input {
            Input::Argument(i) => {
                json!({"file":file(&format!("args.{i}")), "argument":format!("--{key}")})
            }
            Input::Environment => json!({"file":file(&format!("env.{variable}")), "env":variable}),
            Input::Forwarded(i) => {
                let key = format!("env_vars.{i}");
                let path = file(&key);
                json!({"file":if path.is_null(){file(&format!("{key}.name"))}else{path},"env_vars":variable})
            }
        };
    })?;
    let persona = config["config"]["mcp_servers"]["memnive"]["env"]["MEMNIVE_PERSONA"].as_str();
    if persona.is_some() {
        sources["persona"] = json!({"file":file("env.MEMNIVE_PERSONA"),"env":"MEMNIVE_PERSONA"});
    }
    let enabled = matches!(settings, EffectiveSettings::Enabled(_));
    let access = match settings {
        EffectiveSettings::Enabled(settings) => work_access(settings.access),
        _ => MemoryAccess::default(),
    };
    if access.write_scope.is_some() && sources["writeScope"].is_null() {
        sources["writeScope"] = json!({"derivedFrom":"writeScopes"});
    }
    let key = if enabled { "args.0" } else { "enabled" };
    let path = origin(key)["dotCodexFolder"]
        .as_str()
        .and_then(|folder| Path::new(folder).parent());
    let inherited = path
        .map(|p| inherited_from(p, directory, match_key_allow_missing))
        .transpose()?
        .unwrap_or(false);
    let grant = json!({
        "initialized":path.is_some(), "enabled":enabled, "access":access, "path":path,
        "inherited":inherited,
        "source":file(key), "sources":sources
    });
    Ok((grant, persona.map(str::to_owned)))
}

fn inherited_from(
    parent: &Path,
    directory: &Path,
    key: impl Fn(&Path) -> io::Result<String>,
) -> io::Result<bool> {
    Ok(key(parent)? != key(directory)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::directories::normalize_windows_match_key;

    #[test]
    fn codex_inheritance_compares_windows_match_keys() {
        let key = |p: &Path| Ok(normalize_windows_match_key(p.to_str().unwrap()));
        let origin = Path::new(r"\\?\C:\Work\Repo");
        assert!(!inherited_from(origin, Path::new(r"c:\work\repo"), key).unwrap());
        assert!(inherited_from(origin, Path::new(r"c:\work\repo\src"), key).unwrap());
    }
}
