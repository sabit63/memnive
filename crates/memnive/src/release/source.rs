use super::valid_version;
use reqwest::{Client, StatusCode, Url, header::LOCATION, redirect::Policy};
#[cfg(debug_assertions)]
use std::env;
use std::{
    cmp::Ordering,
    fs, io,
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};

const MAX_ASSET_SIZE: u64 = 16 * 1024 * 1024;

/// Resolve releases from the repository recorded by the installer.
#[derive(Debug)]
pub struct ReleaseSource<'a> {
    repository: &'a str,
    local: Option<PathBuf>,
    #[cfg(test)]
    test_base: Option<Url>,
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
        Ok(Self {
            repository,
            local,
            #[cfg(test)]
            test_base: None,
        })
    }

    pub(super) async fn latest(&self, lookup: Lookup) -> Option<String> {
        if let Some(directory) = &self.local {
            let value = fs::read_to_string(directory.join("latest")).ok()?;
            let mut lines = value.lines();
            let version = normalize_version(lines.next()?)?;
            return lines.next().is_none().then(|| version.to_owned());
        }
        let client = self.client(lookup.timeout(), false).ok()?;
        let response = client
            .head(self.release_url("releases/latest").ok()?)
            .send()
            .await
            .ok()?;
        if response.status() != StatusCode::FOUND {
            return None;
        }
        let location = response.headers().get(LOCATION)?.to_str().ok()?;
        let target = self.release_url(location).ok()?;
        #[cfg(test)]
        let origin = self.test_base.as_ref().map_or_else(
            || "https://github.com".to_owned(),
            |base| base.origin().ascii_serialization(),
        );
        #[cfg(not(test))]
        let origin = "https://github.com".to_owned();
        let expected = format!("{}/{}/releases/tag/", origin, self.repository);
        #[cfg(test)]
        let secure_scheme = target.scheme() == "https"
            || (self
                .test_base
                .as_ref()
                .is_some_and(|base| base.scheme() == "http")
                && target.scheme() == "http");
        #[cfg(not(test))]
        let secure_scheme = target.scheme() == "https";
        if !secure_scheme
            || !target.as_str().starts_with(&expected)
            || target.query().is_some()
            || target.fragment().is_some()
        {
            return None;
        }
        let tag = target.as_str().strip_prefix(&expected)?;
        if tag.contains('/') {
            return None;
        }
        version_from_tag(tag).map(str::to_owned)
    }

    /// Fetch an installer artifact into the given staging directory.
    ///
    /// # Errors
    ///
    /// Returns an error when the artifact cannot be copied or downloaded.
    pub async fn fetch(&self, version: &str, file: &str, stage: &Path) -> io::Result<()> {
        let destination = stage.join(file);
        if let Some(directory) = self.local_release_directory(version) {
            let source = directory.join(file);
            let size = fs::metadata(&source)
                .map_err(|error| download_error(file, version, &error))?
                .len();
            if size > MAX_ASSET_SIZE {
                return Err(download_error(
                    file,
                    version,
                    &io::Error::other("Release asset exceeds the 16 MiB size limit."),
                ));
            }
            fs::copy(source, destination).map_err(|error| download_error(file, version, &error))?;
            return Ok(());
        }
        if !valid_version(version) || Path::new(file).file_name().is_none_or(|name| name != file) {
            return Err(download_error(
                file,
                version,
                &io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Invalid release asset path or version.",
                ),
            ));
        }
        let result = async {
            let client = self
                .client(Duration::from_secs(60), true)
                .map_err(io_error)?;
            let response = client
                .get(
                    self.release_url(&format!("releases/download/v{version}/{file}"))
                        .map_err(io_error)?,
                )
                .send()
                .await
                .map_err(io_error)?
                .error_for_status()
                .map_err(io_error)?;
            if response
                .content_length()
                .is_some_and(|size| size > MAX_ASSET_SIZE)
            {
                return Err(io::Error::other(
                    "Release asset exceeds the 16 MiB size limit.",
                ));
            }
            let mut output = fs::File::create(&destination)?;
            let mut size = 0_u64;
            let mut response = response;
            while let Some(chunk) = response.chunk().await.map_err(io_error)? {
                size = size.saturating_add(chunk.len() as u64);
                if size > MAX_ASSET_SIZE {
                    return Err(io::Error::other(
                        "Release asset exceeds the 16 MiB size limit.",
                    ));
                }
                output.write_all(&chunk)?;
            }
            output.sync_all()?;
            Ok(())
        }
        .await;
        if result.is_err() {
            let _ = fs::remove_file(&destination);
        }
        result.map_err(|error| download_error(file, version, &error))
    }

    fn release_url(&self, path: &str) -> Result<Url, url::ParseError> {
        if let Ok(url) = Url::parse(path) {
            return Ok(url);
        }
        #[cfg(test)]
        if let Some(base) = &self.test_base {
            if path.starts_with('/') {
                return base.join(path);
            }
            return base.join(&format!("{}/{path}", self.repository));
        }
        if path.starts_with('/') {
            return Url::parse(&format!("https://github.com{path}"));
        }
        let path = path.trim_start_matches('/');
        Url::parse(&format!("https://github.com/{}/{path}", self.repository))
    }

    fn client(&self, timeout: Duration, redirects: bool) -> reqwest::Result<Client> {
        #[cfg(test)]
        let local_http = self
            .test_base
            .as_ref()
            .is_some_and(|base| base.host_str() == Some("127.0.0.1"));
        #[cfg(not(test))]
        let local_http = false;
        let policy = if redirects {
            Policy::custom(move |attempt| {
                if attempt.previous().len() >= 10
                    || (attempt.url().scheme() != "https"
                        && !(local_http
                            && attempt.url().scheme() == "http"
                            && attempt.url().host_str() == Some("127.0.0.1")))
                {
                    attempt.error("release redirects must stay on HTTPS and use at most 10 hops")
                } else {
                    attempt.follow()
                }
            })
        } else {
            Policy::none()
        };
        Client::builder()
            .redirect(policy)
            .timeout(timeout)
            .user_agent(concat!("memnive/", env!("CARGO_PKG_VERSION")))
            .build()
    }

    /// Locate the versioned release assets when using the debug fixture.
    pub fn local_release_directory(&self, version: &str) -> Option<PathBuf> {
        self.local
            .as_ref()
            .map(|root| root.join(format!("v{version}")))
    }
}

fn io_error(error: impl std::error::Error + Send + Sync + 'static) -> io::Error {
    io::Error::other(error)
}

fn download_error(file: &str, version: &str, error: &io::Error) -> io::Error {
    let mut causes = Vec::new();
    let mut current: Option<&dyn std::error::Error> = Some(error);
    while let Some(cause) = current {
        causes.push(cause.to_string());
        current = cause.source();
    }
    io::Error::new(
        error.kind(),
        format!(
            "Could not download release asset: {file} for release {version}: {}",
            causes.join(": ")
        ),
    )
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
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    async fn server(responses: Vec<String>) -> Url {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            for response in responses {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = [0; 2048];
                let _ = socket.read(&mut request).await;
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        });
        Url::parse(&format!("http://{address}/")).unwrap()
    }

    fn remote_source(base: Url) -> ReleaseSource<'static> {
        ReleaseSource {
            repository: "synthetic/memnive",
            local: None,
            test_base: Some(base),
        }
    }

    fn response(status: &str, headers: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    #[tokio::test]
    async fn latest_validates_the_redirect_target_and_tag() {
        let base = server(vec![response(
            "302 Found",
            "Location: /synthetic/memnive/releases/tag/v1.2.3\r\n",
            "",
        )])
        .await;
        assert_eq!(
            remote_source(base)
                .latest(Lookup::Explicit)
                .await
                .as_deref(),
            Some("1.2.3")
        );

        for location in [
            "https://example.com/synthetic/memnive/releases/tag/v1.2.3",
            "https://github.com/other/repo/releases/tag/v1.2.3",
            "https://github.com/synthetic/memnive/releases/tag/not-a-version",
        ] {
            let base = server(vec![response(
                "302 Found",
                &format!("Location: {location}\r\n"),
                "",
            )])
            .await;
            assert_eq!(remote_source(base).latest(Lookup::Explicit).await, None);
        }
        for status in ["200 OK", "404 Not Found"] {
            let base = server(vec![response(status, "", "")]).await;
            assert_eq!(remote_source(base).latest(Lookup::Explicit).await, None);
        }
    }

    #[tokio::test]
    async fn fetch_streams_redirected_assets_and_cleans_up_errors() {
        let base = server(vec![
            response("302 Found", "Location: /asset\r\n", ""),
            response("200 OK", "", "release asset"),
        ])
        .await;
        let source = remote_source(base);
        let stage = tempfile::tempdir().unwrap();
        source
            .fetch("1.2.3", "artifact.tar.gz", stage.path())
            .await
            .unwrap();
        assert_eq!(
            fs::read(stage.path().join("artifact.tar.gz")).unwrap(),
            b"release asset"
        );

        let base = server(vec![response("404 Not Found", "", "missing")]).await;
        let source = remote_source(base);
        assert!(
            source
                .fetch("1.2.3", "missing", stage.path())
                .await
                .is_err()
        );
        assert!(!stage.path().join("missing").exists());
    }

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
