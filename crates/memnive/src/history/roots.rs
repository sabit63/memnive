use super::InvalidEnvironment;
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

pub(crate) fn default_root(
    source: &str,
    home: &Path,
    variable: impl FnOnce(&str) -> Option<OsString>,
) -> Result<PathBuf, InvalidEnvironment> {
    let (name, base, folder) = match source {
        "codex" => ("CODEX_HOME", ".codex", "sessions"),
        "claude-code" => ("CLAUDE_CONFIG_DIR", ".claude", "projects"),
        "agy" => return Ok(home.join(".gemini").join("antigravity-cli")),
        _ => unreachable!("unknown history source {source}"),
    };
    let path = if let Some(value) = variable(name).filter(|value| !value.is_empty()) {
        value.into_string().map_err(|_| {
            InvalidEnvironment::for_variable(name)
                .expect("history environment variables require UTF-8")
        })?
    } else {
        base.into()
    };
    Ok(home.join(path).join(folder))
}
