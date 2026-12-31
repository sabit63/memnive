//! Read the process environment for commands that need a UTF-8 environment map.
use std::{collections::BTreeMap, ffi::OsString, fmt, io};

/// A variable used by memnive has a value that cannot be represented as UTF-8.
#[derive(Clone, Debug)]
pub struct InvalidEnvironment {
    name: String,
}

impl InvalidEnvironment {
    /// Reason exposed by CLI errors and Worker diagnostics.
    pub const REASON: &'static str = "PROCESS_ENVIRONMENT_INVALID";

    /// Construct the diagnostic for a variable whose value memnive reads as UTF-8.
    pub fn for_variable(name: &str) -> Option<Self> {
        requires_utf8(name).then(|| Self {
            name: name.to_owned(),
        })
    }

    /// The variable name as supplied by the process environment.
    pub fn variable_name(&self) -> &str {
        &self.name
    }
}

impl fmt::Display for InvalidEnvironment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Environment variable {} must contain valid UTF-8.",
            self.name
        )
    }
}

impl std::error::Error for InvalidEnvironment {}

impl From<InvalidEnvironment> for io::Error {
    fn from(error: InvalidEnvironment) -> Self {
        Self::new(io::ErrorKind::InvalidData, error)
    }
}

/// Collect UTF-8 environment entries, reporting a non-UTF-8 value used by memnive.
pub fn read() -> Result<BTreeMap<String, String>, InvalidEnvironment> {
    collect(std::env::vars_os())
}

/// Override a CLI wait only in a debug test subprocess.
#[cfg(feature = "cli")]
#[doc(hidden)]
pub fn internal_test_timeout(name: &str) -> Option<std::time::Duration> {
    if !cfg!(debug_assertions) {
        return None;
    }
    test_timeout_ms(
        std::env::var("NODE_ENV").ok().as_deref(),
        std::env::var(name).ok().as_deref(),
    )
    .map(std::time::Duration::from_millis)
}

#[cfg(feature = "cli")]
fn test_timeout_ms(node_env: Option<&str>, value: Option<&str>) -> Option<u64> {
    if node_env != Some("test") {
        return None;
    }
    value?.parse().ok().filter(|ms| (1..=60_000).contains(ms))
}

pub(crate) fn collect(
    entries: impl IntoIterator<Item = (OsString, OsString)>,
) -> Result<BTreeMap<String, String>, InvalidEnvironment> {
    let mut environment = BTreeMap::new();
    for (name, value) in entries {
        let Ok(name) = name.into_string() else {
            continue;
        };
        match value.into_string() {
            Ok(value) => {
                environment.insert(name, value);
            }
            Err(_) => {
                if let Some(error) = InvalidEnvironment::for_variable(&name) {
                    return Err(error);
                }
            }
        }
    }
    Ok(environment)
}

fn requires_utf8(name: &str) -> bool {
    let named = [
        "CODEX_HOME",
        "CLAUDE_CONFIG_DIR",
        "GEMINI_CLI_HOME",
        "HOME",
        "USERPROFILE",
        "LOCALAPPDATA",
        #[cfg(windows)]
        "APPDATA",
        "PATH",
        "SystemRoot",
        "TEMP",
    ]
    .into_iter()
    .any(|key| {
        if cfg!(windows) {
            name.eq_ignore_ascii_case(key)
        } else {
            name == key
        }
    });
    #[cfg(windows)]
    let name = name.to_ascii_uppercase();
    named || (name.starts_with("XDG_") && name.ends_with("_HOME") && name != "XDG_CACHE_HOME")
}

#[cfg(all(test, unix))]
pub(crate) fn invalid_value() -> OsString {
    use std::os::unix::ffi::OsStringExt;
    OsString::from_vec(b"secret\xff".to_vec())
}

#[cfg(all(test, windows))]
pub(crate) fn invalid_value() -> OsString {
    use std::os::windows::ffi::OsStringExt;
    OsString::from_wide(&"secret".encode_utf16().chain([0xd800]).collect::<Vec<_>>())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "cli")]
    #[test]
    fn timeout_overrides_require_test_mode_and_bounded_milliseconds() {
        for mode in [None, Some("production"), Some("TEST")] {
            assert_eq!(test_timeout_ms(mode, Some("500")), None);
        }
        for value in [None, Some("0"), Some("60001"), Some("-1"), Some("bad")] {
            assert_eq!(test_timeout_ms(Some("test"), value), None);
        }
        for ms in [1, 300, 500, 60_000] {
            assert_eq!(
                test_timeout_ms(Some("test"), Some(&ms.to_string())),
                Some(ms)
            );
        }
    }

    #[test]
    fn invalid_required_values_report_only_the_name() {
        for name in ["CODEX_HOME", "XDG_CUSTOM_HOME"] {
            let error = collect([(name.into(), invalid_value())]).unwrap_err();
            assert_eq!(error.variable_name(), name);
            assert!(error.to_string().contains(name));
            assert!(!error.to_string().contains("secret"));
        }
    }

    #[test]
    fn skips_invalid_unrelated_names_and_values_and_keeps_valid_entries() {
        let environment = collect([
            ("HOME".into(), "/home/me".into()),
            (invalid_value(), "ignored".into()),
            ("OLDPWD".into(), invalid_value()),
            ("XDG_HOME_DIR".into(), invalid_value()),
            ("XDG_CACHE_HOME".into(), invalid_value()),
            ("OTHER_HOME".into(), invalid_value()),
            ("OTHER".into(), "value".into()),
        ])
        .unwrap();
        assert_eq!(
            environment,
            BTreeMap::from([
                ("HOME".into(), "/home/me".into()),
                ("OTHER".into(), "value".into())
            ])
        );
    }

    #[test]
    fn variable_names_follow_platform_case_rules() {
        for name in ["Path", "SYSTEMROOT", "xdg_Mixed_hOmE"] {
            let result = collect([(name.into(), invalid_value())]);
            if cfg!(windows) {
                assert_eq!(result.unwrap_err().variable_name(), name);
            } else {
                assert!(result.unwrap().is_empty());
            }
        }
    }
}
