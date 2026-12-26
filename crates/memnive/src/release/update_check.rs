//! Best-effort release checks and cached notices for native installations.

use super::{
    Paths, Receipt, ReleaseSource, compare_versions, optional, source::Lookup, valid_version,
};
use crate::platform::{self, config};
use serde::{Deserialize, Serialize};
use std::{
    cmp::Ordering,
    env,
    ffi::OsStr,
    fs::File,
    io,
    path::{Path, PathBuf},
};

const CACHE: &str = "update-check.v1.json";
const RETRY_INTERVAL_MS: i64 = 60 * 60 * 1_000;
const SUCCESS_INTERVAL_MS: i64 = 24 * RETRY_INTERVAL_MS;

#[derive(Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Cache {
    last_attempt_at: i64,
    last_success_at: Option<i64>,
    latest: Option<String>,
}

impl Cache {
    fn read(path: &Path) -> Option<Self> {
        let cache: Self = serde_json::from_slice(&optional(path).ok()??).ok()?;
        match (&cache.latest, cache.last_success_at) {
            (Some(latest), Some(_)) if valid_version(latest) => Some(cache),
            (None, None) => Some(cache),
            _ => None,
        }
    }

    fn write(&self, path: &Path) -> io::Result<()> {
        config::write_secure(path, &serde_json::to_vec(self)?)
    }
}

fn refresh_due(cache: Option<&Cache>, now: i64) -> bool {
    let Some(cache) = cache else { return true };
    match cache.last_success_at {
        Some(success) if success >= cache.last_attempt_at => {
            now.saturating_sub(success) >= SUCCESS_INTERVAL_MS
        }
        _ => now.saturating_sub(cache.last_attempt_at) >= RETRY_INTERVAL_MS,
    }
}

fn disabled(update: Option<&OsStr>, tracking: Option<&OsStr>) -> bool {
    update == Some(OsStr::new("1"))
        || tracking.is_some_and(|value| !value.is_empty() && value != "0")
}

fn enabled() -> bool {
    !disabled(
        env::var_os("MEMNIVE_NO_UPDATE_CHECK").as_deref(),
        env::var_os("DO_NOT_TRACK").as_deref(),
    )
}

fn installed_receipt(home: &Path) -> Option<Receipt> {
    let environment = super::installer_environment().ok()?;
    Paths::new(home, &environment).ok()?.load().ok()?
}

/// Read a cached update notice for the installed release, if available.
pub fn notice(home: &Path) -> Option<String> {
    if !enabled() {
        return None;
    }
    let latest = Cache::read(&home.join(".memnive").join(CACHE))?.latest?;
    let receipt = installed_receipt(home);
    notice_for(
        &latest,
        receipt.as_ref().map(|r| r.current.version.as_str()),
    )
}

fn notice_for(latest: &str, current: Option<&str>) -> Option<String> {
    let current = current.filter(|version| valid_version(version))?;
    (compare_versions(latest, current) == Ordering::Greater).then(|| {
        format!("Memnive {latest} is available (installed {current}). Run memnive update.")
    })
}

/// Resolve the latest release for an explicit update and cache the result when enabled.
pub async fn latest(home: &Path, source: &ReleaseSource<'_>) -> Option<String> {
    let attempt = enabled()
        .then(|| Attempt::start(home, Lookup::Explicit))
        .flatten();
    resolve(source, Lookup::Explicit, attempt).await
}

/// Check for a release when the installed version's cache is due for a refresh.
pub async fn refresh(home: &Path) {
    if !enabled() {
        return;
    }
    let Some(receipt) = installed_receipt(home) else {
        return;
    };
    let Some(attempt) = Attempt::start(home, Lookup::Background) else {
        return;
    };
    if let Ok(source) = ReleaseSource::new(&receipt.repository) {
        resolve(&source, Lookup::Background, Some(attempt)).await;
    }
}

async fn resolve(
    source: &ReleaseSource<'_>,
    lookup: Lookup,
    attempt: Option<Attempt>,
) -> Option<String> {
    let latest = source.latest(lookup).await?;
    if let Some(attempt) = attempt {
        attempt.succeeded(&latest);
    }
    Some(latest)
}

struct Attempt {
    root: PathBuf,
    started_at: i64,
}

impl Attempt {
    fn start(home: &Path, lookup: Lookup) -> Option<Self> {
        let root = home.join(".memnive");
        platform::ensure_private_directory(&root).ok()?;
        let _lock = lock_cache(&root)?;
        let path = root.join(CACHE);
        let mut cache = Cache::read(&path);
        let started_at = chrono::Utc::now().timestamp_millis();
        if matches!(lookup, Lookup::Background) && !refresh_due(cache.as_ref(), started_at) {
            return None;
        }
        let cache = cache.get_or_insert_default();
        cache.last_attempt_at = started_at;
        cache.write(&path).ok()?;
        Some(Self { root, started_at })
    }

    fn succeeded(self, latest: &str) {
        let Some(_lock) = lock_cache(&self.root) else {
            return;
        };
        let path = self.root.join(CACHE);
        let Some(mut cache) = Cache::read(&path) else {
            return;
        };
        // Another command may have started a newer check during the request.
        if cache.last_attempt_at == self.started_at {
            cache.last_success_at =
                Some(chrono::Utc::now().timestamp_millis().max(self.started_at));
            cache.latest = Some(latest.to_owned());
            let _ = cache.write(&path);
        }
    }
}

fn lock_cache(root: &Path) -> Option<File> {
    // Use a separate lock file so replacing the cache keeps the lock effective.
    let path = root.join("update-check.v1.lock");
    let file = match platform::open_private_file(&path, true) {
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            #[cfg(unix)]
            let existing = platform::read_private_file(&path);
            #[cfg(windows)]
            let existing = platform::windows::open_private_file_with_write(&path, false, true);
            existing
        }
        result => result,
    }
    .ok()?;
    file.try_lock().ok()?;
    Some(file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn refresh_is_due_24_hours_after_success() {
        let success = 10_001;
        let cache = Cache {
            last_attempt_at: success - 1,
            last_success_at: Some(success),
            latest: Some("1.2.3".into()),
        };
        assert!(!refresh_due(Some(&cache), success + 86_399_999));
        assert!(refresh_due(Some(&cache), success + 86_400_000));
    }

    #[test]
    fn refresh_is_due_one_hour_after_an_unsuccessful_attempt() {
        let attempt = 90_000_000;
        for success in [None, Some(10_000)] {
            let cache = Cache {
                last_attempt_at: attempt,
                last_success_at: success,
                latest: success.map(|_| "1.2.3".into()),
            };
            assert!(!refresh_due(Some(&cache), attempt + 3_599_999));
            assert!(refresh_due(Some(&cache), attempt + 3_600_000));
        }
    }

    #[test]
    fn missing_or_corrupt_cache_is_due_immediately() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join(CACHE);
        assert!(refresh_due(Cache::read(&path).as_ref(), 100));
        for contents in [
            "{broken",
            r#"{"lastAttemptAt":"bad"}"#,
            r#"{"lastAttemptAt":100,"lastSuccessAt":100,"latest":"2.0"}"#,
            r#"{"lastAttemptAt":100,"latest":"2.0.0"}"#,
        ] {
            fs::write(&path, contents).unwrap();
            assert!(refresh_due(Cache::read(&path).as_ref(), 100), "{contents}");
        }
    }

    #[test]
    fn either_opt_out_can_disable_the_check() {
        for (update, tracking, expected) in [
            (None, None, false),
            (Some("1"), None, true),
            (Some("0"), None, false),
            (None, Some("1"), true),
            (None, Some("true"), true),
            (None, Some("0"), false),
            (None, Some(""), false),
        ] {
            assert_eq!(
                disabled(update.map(OsStr::new), tracking.map(OsStr::new)),
                expected,
                "{update:?}, {tracking:?}"
            );
        }
    }

    #[test]
    fn notice_requires_a_newer_version_and_an_installed_release() {
        assert_eq!(
            notice_for("1.10.0", Some("1.9.0")).as_deref(),
            Some("Memnive 1.10.0 is available (installed 1.9.0). Run memnive update.")
        );
        assert_eq!(notice_for("1.10.0", Some("1.10.0")), None);
        assert_eq!(notice_for("1.10.0-rc.1", Some("1.10.0")), None);
        assert_eq!(notice_for("1.10.0", None), None);
    }

    #[test]
    fn a_recent_attempt_prevents_another_background_lookup() {
        let home = tempfile::tempdir().unwrap();
        let attempt = Attempt::start(home.path(), Lookup::Background).unwrap();
        assert!(Attempt::start(home.path(), Lookup::Background).is_none());
        attempt.succeeded("1.2.3");
        let cache = Cache::read(&home.path().join(".memnive").join(CACHE)).unwrap();
        assert_eq!(cache.latest.as_deref(), Some("1.2.3"));
        assert!(Attempt::start(home.path(), Lookup::Background).is_none());
    }
}
