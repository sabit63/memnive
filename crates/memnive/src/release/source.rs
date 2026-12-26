use super::valid_version;
use crate::platform::find_program;
use std::{
    cmp::Ordering,
    env, fs, io,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{process::Command, time::timeout};

/// Resolve releases from the repository recorded by the installer.
#[derive(Debug)]
pub struct ReleaseSource<'a> {
    repository: &'a str,
    local: Option<PathBuf>,
}

#[derive(Clone, Copy)]
pub(super) enum Lookup {
    Explicit,
    Background,
}

impl Lookup {
    fn timeout(self) -> Duration {
        Duration::from_secs(match self {
            Self::Explicit => 30,
            Self::Background => 5,
        })
    }
}

impl<'a> ReleaseSource<'a> {
    /// Select the installed repository or the local fixture in a debug build.
    ///
    /// # Errors
    ///
    /// The debug fixture directory must be an absolute path.
    pub fn new(repository: &'a str) -> Result<Self, &'static str> {
        #[cfg(debug_assertions)]
        let local = env::var_os("MEMNIVE_TEST_RELEASE_SOURCE").map(PathBuf::from);
        #[cfg(debug_assertions)]
        if local
            .as_ref()
            .is_some_and(|directory| !directory.is_absolute())
        {
            return Err("MEMNIVE_TEST_RELEASE_SOURCE must be an absolute path.");
        }
        #[cfg(not(debug_assertions))]
        let local = None;
        Ok(Self { repository, local })
    }

    pub(super) async fn latest(&self, lookup: Lookup) -> Option<String> {
        if let Some(directory) = &self.local {
            let value = fs::read_to_string(directory.join("latest")).ok()?;
            let mut lines = value.lines();
            let version = normalize_version(lines.next()?)?;
            return lines.next().is_none().then(|| version.to_owned());
        }
        let child = gh(lookup)
            .ok()?
            .args([
                "release",
                "view",
                "--repo",
                &format!("github.com/{}", self.repository),
                "--json",
                "tagName",
                "--jq",
                ".tagName",
            ])
            .stdout(Stdio::piped())
            .spawn()
            .ok()?;
        let output = timeout(lookup.timeout(), child.wait_with_output())
            .await
            .ok()?
            .ok()?;
        if !output.status.success() {
            return None;
        }
        version_from_tag(std::str::from_utf8(&output.stdout).ok()?).map(str::to_owned)
    }

    /// Fetch an installer artifact into the given staging directory.
    ///
    /// # Errors
    ///
    /// Returns an error when the artifact cannot be copied or downloaded.
    pub async fn fetch(&self, version: &str, file: &str, stage: &Path) -> io::Result<()> {
        let destination = stage.join(file);
        if let Some(directory) = self.local_release_directory(version) {
            fs::copy(directory.join(file), destination)?;
            return Ok(());
        }
        let status = timeout(
            Lookup::Explicit.timeout(),
            gh(Lookup::Explicit)?
                .args([
                    "release",
                    "download",
                    &format!("v{version}"),
                    "--repo",
                    &format!("github.com/{}", self.repository),
                    "--pattern",
                    file,
                    "--output",
                ])
                .arg(destination)
                .stdout(Stdio::null())
                .status(),
        )
        .await
        .map_err(|_| {
            io::Error::new(
                io::ErrorKind::TimedOut,
                format!("Timed out downloading {file} for release {version}."),
            )
        })??;
        if !status.success() {
            return Err(io::Error::other(format!(
                "Could not download {file} for release {version}."
            )));
        }
        Ok(())
    }

    /// Locate the versioned release assets when using the debug fixture.
    pub fn local_release_directory(&self, version: &str) -> Option<PathBuf> {
        self.local
            .as_ref()
            .map(|root| root.join(format!("v{version}")))
    }
}

fn gh(lookup: Lookup) -> io::Result<Command> {
    let name = if cfg!(windows) { "gh.exe" } else { "gh" };
    let path =
        find_program(&env::var_os("PATH").unwrap_or_default(), &[name]).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "gh is required for memnive update.",
            )
        })?;
    let mut command = Command::new(path);
    command
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    if matches!(lookup, Lookup::Background) {
        command.stderr(Stdio::null());
    }
    Ok(command)
}

/// Remove an optional GitHub tag prefix and validate a release version.
pub fn normalize_version(version: &str) -> Option<&str> {
    let version = version.strip_prefix('v').unwrap_or(version);
    valid_version(version).then_some(version)
}

fn version_from_tag(output: &str) -> Option<&str> {
    let mut lines = output.lines();
    let version = lines.next()?.strip_prefix('v')?;
    (lines.next().is_none() && valid_version(version)).then_some(version)
}

/// Compare the SemVer precedence of two validated release versions.
pub fn compare_versions(left: &str, right: &str) -> Ordering {
    let (left_core, left_pre) = left.split_once('-').unwrap_or((left, ""));
    let (right_core, right_pre) = right.split_once('-').unwrap_or((right, ""));
    compare_identifiers(left_core, right_core).then_with(|| {
        left_pre
            .is_empty()
            .cmp(&right_pre.is_empty())
            .then_with(|| compare_identifiers(left_pre, right_pre))
    })
}

fn compare_identifiers(left: &str, right: &str) -> Ordering {
    let numeric = |id: &str| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit());
    let mut right = right.split('.');
    for left in left.split('.') {
        let Some(right) = right.next() else {
            return Ordering::Greater;
        };
        let order = match (numeric(left), numeric(right)) {
            (true, true) => {
                let left = left.trim_start_matches('0');
                let right = right.trim_start_matches('0');
                left.len().cmp(&right.len()).then_with(|| left.cmp(right))
            }
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            (false, false) => left.cmp(right),
        };
        if order != Ordering::Equal {
            return order;
        }
    }
    if right.next().is_some() {
        Ordering::Less
    } else {
        Ordering::Equal
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_follow_semver_precedence() {
        let sorted = [
            "1.0.0-alpha",
            "1.0.0-alpha.1",
            "1.0.0-alpha.beta",
            "1.0.0-beta",
            "1.0.0-beta.2",
            "1.0.0-beta.11",
            "1.0.0-rc.1",
            "1.0.0",
            "1.2.0",
            "1.10.0",
            "9.0.0",
            "10.0.0",
            "18446744073709551616.0.0",
        ];
        for (i, left) in sorted.iter().enumerate() {
            for (j, right) in sorted.iter().enumerate() {
                assert_eq!(
                    compare_versions(left, right),
                    i.cmp(&j),
                    "{left} vs {right}"
                );
            }
        }
        assert_eq!(normalize_version("v1.2.3-rc.1"), Some("1.2.3-rc.1"));
        assert_eq!(normalize_version("1.2.3"), Some("1.2.3"));
        for invalid in [
            "vv1.2.3",
            "1.2",
            "1.2.3+build",
            "1.2.3\n",
            "1.2.3/other",
            "1.2.3-",
        ] {
            assert_eq!(normalize_version(invalid), None, "{invalid:?}");
        }
    }

    #[test]
    fn latest_tag_requires_one_version_with_a_v_prefix() {
        assert_eq!(version_from_tag("v1.2.3\n"), Some("1.2.3"));
        assert_eq!(version_from_tag("v1.2.3-rc.1\r\n"), Some("1.2.3-rc.1"));
        for tag in [
            "1.2.3",
            "vv1.2.3",
            "",
            "v",
            "v1.2.3/a",
            "v1.2.3\nv2.0.0",
            "v1.2.3\n\n",
            " v1.2.3",
            "v1.2.3 \n",
        ] {
            assert_eq!(version_from_tag(tag), None, "{tag:?}");
        }
    }
}
