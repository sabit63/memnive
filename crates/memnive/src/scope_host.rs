//! Resolve canonical project paths and normalized Git remotes.
use crate::error::{DispatchError, DispatchResult};
use memnive_protocol::session;
use serde_json::Value;
use std::{process::Stdio, sync::OnceLock, time::Duration};
use tokio::io::AsyncReadExt;

/// Reserved names belong to the persona SDK even without a known binding.
pub fn is_work_scope(name: &str) -> bool {
    !psynive_core::is_shared_scope_name(name)
}

pub(crate) struct Metadata {
    pub path: Option<String>,
    pub remote: Option<String>,
}
pub(crate) async fn prepare(request: &Value) -> Option<DispatchResult<Metadata>> {
    let input = &request["params"];
    if !session::valid_request(request)
        || request["method"] != "system.hello"
        || request.get("credential").is_some()
        || !session::valid_hello_input(input)
        || input["connectionKind"] != "scoped"
        || (input["client"]["adapterId"].is_null() && input["projectPath"].is_null())
        || crate::hook::Host::is_tool_client(&input["client"])
        || input["client"]["adapterId"]
            .as_str()
            .is_some_and(|id| id.starts_with("personal:") || crate::hook::Host::is_source(id))
    {
        return None;
    }
    let input = input.clone();
    let path = tokio::task::spawn_blocking(move || resolve_input_path(&input)).await;
    let path = match path {
        Ok(Ok(path)) => path,
        Ok(Err(error)) => return Some(Err(error)),
        Err(_) => return Some(Err(DispatchError::internal())),
    };
    let remote = match path.as_deref() {
        Some(path) => read_remote(path).await,
        None => None,
    };
    Some(Ok(Metadata { path, remote }))
}
async fn read_remote(path: &str) -> Option<String> {
    let result = tokio::time::timeout(Duration::from_secs(2), async {
        let mut command = tokio::process::Command::new("git");
        command
            .args(["-C", path, "config", "--get", "remote.origin.url"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        #[cfg(windows)]
        command.creation_flags(0x08000000); // CREATE_NO_WINDOW
        let mut child = command.spawn().ok()?;
        let mut bytes = Vec::new();
        child
            .stdout
            .take()?
            .take(1_048_577)
            .read_to_end(&mut bytes)
            .await
            .ok()?;
        if bytes.len() > 1_048_576 || !child.wait().await.ok()?.success() {
            return None;
        }
        normalize_git_remote(&String::from_utf8_lossy(&bytes))
    })
    .await;
    result.ok().flatten()
}

fn invalid(message: &'static str) -> DispatchError {
    DispatchError::new("INVALID_ARGUMENT", -32602, message)
}
pub(crate) fn resolve_input_path(input: &Value) -> DispatchResult<Option<String>> {
    let kind = input["client"]["kind"].as_str().expect("validated client");
    let supplied = input["projectPath"].as_str();
    if supplied.is_none() && matches!(kind, "hook" | "dashboard") && input.get("scopeId").is_none()
    {
        return Err(invalid(
            "this client must provide a Scope ID or project path",
        ));
    }
    supplied
        .map(|path| {
            std::fs::canonicalize(path)
                .map_err(|_| invalid("project path is unavailable"))
                .and_then(|path| {
                    path.to_str()
                        .map(str::to_owned)
                        .ok_or_else(DispatchError::internal)
                })
        })
        .transpose()
}

pub(crate) fn normalize_git_alias(value: &str) -> Option<String> {
    let value = trim_remote(value)?;
    // The normalized form has no scheme. Preserve an explicit port, since
    // the scheme whose defaults were applied is no longer known.
    if !value.contains("://")
        && let Some((authority, _)) = value.split_once('/')
        && !authority.contains('@')
    {
        let input = format!("memnive://{value}");
        if let Ok(url) = url::Url::parse(&input) {
            return remote_alias(url.host_str()?, url.port(), &url_path(&input, &url), false);
        }
    }
    normalize_git_remote(value)
}

/// Return the canonical alias used by the Worker for a Git remote.
pub fn normalize_git_remote(value: &str) -> Option<String> {
    let remote = trim_remote(value)?;
    static SCP: OnceLock<regex::Regex> = OnceLock::new();
    let scp = SCP.get_or_init(|| regex::Regex::new(r"^(?:[^@\s/:]+@)?([^/\s:]+):(.+)$").unwrap());
    if !remote.contains("://")
        && let Some(parts) = scp.captures(remote)
    {
        return remote_alias(&parts[1], None, &parts[2], true);
    }
    let url = url::Url::parse(remote).ok()?;
    let default = match url.scheme() {
        "http" => 80,
        "https" => 443,
        "ssh" => 22,
        "git" => 9418,
        _ => return None,
    };
    remote_alias(
        url.host_str()?,
        url.port().filter(|port| *port != default),
        &url_path(remote, &url),
        true,
    )
}

/// Returns `remote` without credentials, query or fragment. Returns `None`
/// unless it is an HTTP(S), SSH or Git URL, or an scp-like remote, with a
/// path that has no `..` segment.
pub fn remote_without_credentials(remote: &str) -> Option<String> {
    let valid_path = |path: &str| {
        !path.trim_matches('/').is_empty() && !path.split(['/', '\\']).any(|part| part == "..")
    };
    if remote.chars().any(char::is_control) {
        return None;
    }
    if remote.contains("://") {
        let strip = |remote: &str| {
            let mut url = url::Url::parse(remote).ok()?;
            if !matches!(url.scheme(), "http" | "https" | "ssh" | "git") || !valid_path(url.path())
            {
                return None;
            }
            url.set_username("").ok()?;
            url.set_password(None).ok()?;
            url.set_query(None);
            url.set_fragment(None);
            Some(String::from(url))
        };
        let stripped = strip(remote)?;
        return Some(keep_carets(remote, &stripped, strip));
    }
    // SCP-style remotes can have a user before the host.
    let (authority, path) = remote.split_once(':')?;
    let host = authority.rsplit('@').next()?;
    if host.is_empty() || host.contains(['/', ' ', '\t']) || !valid_path(path) {
        return None;
    }
    Some(format!("{host}:{path}"))
}

/// The path of `url`, parsed from `input`, with each literal `^` kept.
fn url_path(input: &str, url: &url::Url) -> String {
    keep_carets(input, url.path(), |marked| {
        Some(url::Url::parse(marked).ok()?.path().to_owned())
    })
}

// url 2.5.9 percent-encodes `^` in paths, following the URL Standard, but
// saved Git remote keys and the scp-like form keep it. Parsing `input` again
// with each `^` as `!` shows which `%5E` in `encoded` came from a `^`; url
// leaves `!` as is, and it takes no part in drive letters (unlike `|`) or
// dot segments. A `%5E` already in `input` stays.
fn keep_carets(input: &str, encoded: &str, parse: impl FnOnce(&str) -> Option<String>) -> String {
    if !input.contains('^') {
        return encoded.to_owned();
    }
    let Some(marked) = parse(&input.replace('^', "!")) else {
        return encoded.to_owned();
    };
    let mut rest = encoded;
    let mut kept = String::with_capacity(marked.len());
    for ch in marked.chars() {
        if let Some(after) = rest.strip_prefix("%5E").filter(|_| ch == '!') {
            kept.push('^');
            rest = after;
        } else if let Some(after) = rest.strip_prefix(ch) {
            kept.push(ch);
            rest = after;
        } else {
            return encoded.to_owned();
        }
    }
    if rest.is_empty() {
        kept
    } else {
        encoded.to_owned()
    }
}

fn trim_remote(value: &str) -> Option<&str> {
    let value = value.trim_matches(memnive_protocol::access::js_whitespace);
    (!value.is_empty()
        && !value
            .chars()
            .any(|ch| matches!(ch, '\u{0000}'..='\u{001f}' | '\u{007f}'..='\u{009f}')))
    .then_some(value)
}

fn remote_alias(host: &str, port: Option<u16>, path: &str, strip_suffix: bool) -> Option<String> {
    let path = path.replace('\\', "/");
    let path = path
        .split('/')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("/");
    let path = if strip_suffix {
        path.strip_suffix(".git").unwrap_or(&path)
    } else {
        &path
    };
    if host.is_empty() || path.is_empty() || path.split('/').any(|part| part == "..") {
        return None;
    }
    let host = host.to_lowercase();
    Some(match port {
        Some(port) => format!("{host}:{port}/{path}"),
        None => format!("{host}/{path}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn git_remote_normalization_matches_the_existing_cases() {
        let fixture: Value = serde_json::from_str(include_str!(
            "../../../test/fixtures/rust-migration/scoped-hello.json"
        ))
        .unwrap();
        for case in fixture["remotes"].as_array().unwrap() {
            assert_eq!(
                json!(normalize_git_remote(case["input"].as_str().unwrap())),
                case["expected"],
                "{}",
                case["input"]
            );
        }
    }

    #[test]
    fn git_remote_keys_keep_a_caret_and_an_escaped_caret_apart() {
        for (remote, key) in [
            (
                "https://example.com/team^project.git",
                "example.com/team^project",
            ),
            (
                "ssh://git@example.com/team^project.git",
                "example.com/team^project",
            ),
            (
                "git@example.com:team^project.git",
                "example.com/team^project",
            ),
            (
                "https://example.com/team%5Eproject.git",
                "example.com/team%5Eproject",
            ),
            (
                "https://example.com/a!|^%5E{^}.git",
                "example.com/a!|^%5E%7B^%7D",
            ),
            ("https://example.com/a^/../b^.git", "example.com/b^"),
        ] {
            assert_eq!(
                normalize_git_remote(remote).as_deref(),
                Some(key),
                "{remote}"
            );
            let stripped = remote_without_credentials(remote).unwrap();
            assert_eq!(
                normalize_git_alias(&stripped).as_deref(),
                Some(key),
                "{stripped}"
            );
        }
        assert_eq!(
            normalize_git_alias("example.com/team^project").as_deref(),
            Some("example.com/team^project")
        );
        assert_eq!(
            remote_without_credentials("https://user:p^w@example.com/a^b.git?q=^#f").as_deref(),
            Some("https://example.com/a^b.git")
        );
    }
}
