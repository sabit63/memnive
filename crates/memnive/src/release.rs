//! Native release verification, immutable runtime slots, and recoverable command publication.
#[cfg(any(windows, test))]
mod powershell;
#[cfg(windows)]
pub use powershell::spawn_powershell_file;
mod source;
pub mod update_check;
pub use source::{ReleaseSource, compare_versions, normalize_version};

use crate::platform::{PlatformPaths, WorkerLease};
use crate::process_environment::InvalidEnvironment;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::process::Command;

pub const MANIFEST: &str = "memnive-binary-manifest.v2.json";
const MARKER: &str = "# MEMNIVE:INSTALLER-SHIM:v2";
const LOCAL_INSTALL: &str = "local-install.v1.json";
const MAX_BINARY: u64 = 512 * 1024 * 1024;
pub fn desktop_executable() -> &'static str {
    if cfg!(windows) {
        "memnive-desktop.exe"
    } else {
        "memnive-desktop"
    }
}
fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
fn invalid_installer_path(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}
pub(crate) fn real_directory(path: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)
        .map_err(|error| io::Error::new(error.kind(), format!("{}: {error}", path.display())))?;
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return Err(invalid_installer_path(format!(
            "Settings directory must be a real directory: {}",
            path.display()
        )));
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return Err(invalid_installer_path(format!(
                "Settings directory must not be a reparse point: {}",
                path.display()
            )));
        }
    }
    Ok(())
}
pub(crate) fn ancestors(home: &Path, path: &Path) -> io::Result<()> {
    let mut current = home.to_path_buf();
    real_directory(home)?;
    for component in path
        .strip_prefix(home)
        .map_err(|_| {
            invalid_installer_path(format!("Installer path escapes home: {}", path.display()))
        })?
        .components()
    {
        current.push(component);
        match real_directory(&current) {
            Ok(()) => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e),
        }
    }
    Ok(())
}
pub(crate) fn local_root(
    home: &Path,
    env: &BTreeMap<String, String>,
    key: &str,
    fallback: PathBuf,
) -> io::Result<PathBuf> {
    let path = env
        .get(key)
        .filter(|s| !s.is_empty())
        .map_or(fallback, PathBuf::from);
    if !path.is_absolute()
        || !path.starts_with(home)
        || path == home
        || path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(invalid_installer_path(format!(
            "{key} must stay within the user home: {}",
            path.display()
        )));
    }
    Ok(path)
}

/// Whether this CLI invocation explicitly selected its installation home.
pub fn explicit_home() -> bool {
    std::env::args_os()
        .skip(1)
        .take_while(|arg| arg != "--")
        .any(|arg| arg == "--home" || arg.as_encoded_bytes().starts_with(b"--home="))
}

/// Read the release locations used on this platform for the default home.
pub fn installer_environment() -> Result<BTreeMap<String, String>, InvalidEnvironment> {
    if explicit_home() {
        return Ok(BTreeMap::new());
    }
    #[cfg(unix)]
    let keys = ["XDG_DATA_HOME", "XDG_BIN_HOME"];
    #[cfg(windows)]
    let keys = ["LOCALAPPDATA", "APPDATA"];
    crate::process_environment::collect(
        keys.into_iter()
            .filter_map(|key| std::env::var_os(key).map(|value| (key.into(), value))),
    )
}

fn installer_directories(
    home: &Path,
    env: &BTreeMap<String, String>,
) -> io::Result<(PathBuf, PathBuf)> {
    #[cfg(unix)]
    let (data, bin) = (
        local_root(home, env, "XDG_DATA_HOME", home.join(".local/share"))?.join("memnive"),
        local_root(home, env, "XDG_BIN_HOME", home.join(".local/bin"))?,
    );
    #[cfg(windows)]
    let (data, bin) = {
        let data = local_root(
            home,
            env,
            "LOCALAPPDATA",
            home.join("AppData").join("Local"),
        )?
        .join("Memnive");
        let bin = data.join("bin");
        (data, bin)
    };
    for path in [&data, &bin] {
        ancestors(home, path)?;
    }
    Ok((data, bin))
}
fn hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}
/// Check the repository format shared by release packaging and runtime receipts.
pub fn valid_repository(repository: &str) -> bool {
    repository.split_once('/').is_some_and(|(owner, name)| {
        [owner, name].into_iter().all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
        })
    })
}
/// Check a release version without its tag's `v` prefix.
pub fn valid_version(version: &str) -> bool {
    static VERSION: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"^[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?$")
            .expect("release version pattern must compile")
    });
    VERSION.is_match(version)
}
pub fn target() -> String {
    format!(
        "{}-{}",
        if cfg!(target_os = "macos") {
            "darwin"
        } else if cfg!(windows) {
            "win32"
        } else {
            "linux"
        },
        if cfg!(target_arch = "aarch64") {
            "arm64"
        } else {
            "x64"
        }
    )
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Artifact {
    pub target: String,
    pub path: String,
    pub sha256: String,
    pub size: u64,
    pub minimum_os: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub desktop: Option<DesktopArtifact>,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DesktopArtifact {
    pub path: String,
    pub sha256: String,
    pub size: u64,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Manifest {
    pub schema_version: u32,
    pub format: String,
    pub version: String,
    pub git_tag: String,
    pub commit_sha: String,
    pub created_at: String,
    pub preview: bool,
    pub artifacts: Vec<Artifact>,
    pub notices_sha256: String,
}
fn validate_manifest(m: &Manifest) -> io::Result<()> {
    let targets = ["darwin-arm64", "linux-arm64", "linux-x64", "win32-x64"];
    if m.schema_version != 2
        || m.format != "memnive-rust-binary"
        || !valid_version(&m.version)
        || m.git_tag != format!("v{}", m.version)
        || !hex(&m.commit_sha, 40)
        || chrono::DateTime::parse_from_rfc3339(&m.created_at).is_err()
        || !hex(&m.notices_sha256, 64)
        || m.artifacts.is_empty()
    {
        return Err(invalid("Release manifest failed validation."));
    }
    let mut seen = std::collections::BTreeSet::new();
    for a in &m.artifacts {
        if !targets.contains(&a.target.as_str())
            || !seen.insert(&a.target)
            || a.path
                != format!(
                    "memnive-{}-{}{}",
                    m.version,
                    a.target,
                    if a.target.starts_with("win32") {
                        ".exe"
                    } else {
                        ""
                    }
                )
            || !hex(&a.sha256, 64)
            || a.size == 0
            || a.size > MAX_BINARY
            || a.minimum_os.is_empty()
            || a.minimum_os.len() > 256
        {
            return Err(invalid("Release artifact failed validation."));
        }
        if let Some(desktop) = &a.desktop
            && (desktop.path
                != format!(
                    "memnive-desktop-{}-{}{}",
                    m.version,
                    a.target,
                    if a.target.starts_with("win32") {
                        ".exe"
                    } else {
                        ""
                    }
                )
                || !hex(&desktop.sha256, 64)
                || desktop.size == 0
                || desktop.size > MAX_BINARY)
        {
            return Err(invalid("Desktop release artifact failed validation."));
        }
    }
    Ok(())
}
fn regular_bytes(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    let file = open_regular(path, limit)?;
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(invalid("Release file is too large."));
    }
    Ok(bytes)
}
fn open_regular(path: &Path, limit: u64) -> io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x00200000);
    }
    let file = options.open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.file_type().is_symlink() || meta.len() > limit {
        return Err(invalid("Release file must be a bounded regular file."));
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return Err(invalid("Release file must not be a reparse point."));
        }
    }
    Ok(file)
}
fn installed_digest(path: &Path) -> io::Result<(u64, String)> {
    let file = open_regular(path, MAX_BINARY)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if file.metadata()?.permissions().mode() & 0o100 == 0 {
            return Err(invalid(
                "Installed executable is missing execute permission.",
            ));
        }
    }
    binary_digest(file)
}
fn binary_digest(file: fs::File) -> io::Result<(u64, String)> {
    let mut file = file.take(MAX_BINARY + 1);
    let mut digest = Sha256::new();
    let mut total = 0u64;
    let mut bytes = [0; 64 * 1024];
    loop {
        let count = file.read(&mut bytes)?;
        if count == 0 {
            break;
        }
        total += count as u64;
        digest.update(&bytes[..count]);
    }
    if total > MAX_BINARY {
        return Err(invalid("Release executable is too large."));
    }
    Ok((total, crate::encoding::hex(&digest.finalize())))
}
fn optional(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match regular_bytes(path, 256 * 1024) {
        Ok(b) => Ok(Some(b)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}
fn sha(bytes: &[u8]) -> String {
    crate::encoding::sha256_hex(bytes)
}
fn directories(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)?;
    Ok(())
}
fn atomic(path: &Path, bytes: &[u8], executable: bool) -> io::Result<()> {
    #[cfg(windows)]
    let _ = executable;
    let parent = path
        .parent()
        .ok_or_else(|| invalid("Missing parent directory."))?;
    let temp = parent.join(format!(".memnive-runtime-{}.tmp", uuid::Uuid::new_v4()));
    let result = (|| {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(if executable { 0o700 } else { 0o600 });
        }
        let mut file = options.open(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, path)?;
        #[cfg(unix)]
        fs::File::open(parent)?.sync_all()?;
        Ok(())
    })();
    let _ = fs::remove_file(&temp);
    result
}
async fn output(command: &mut Command) -> io::Result<std::process::Output> {
    command.stdin(Stdio::null()).kill_on_drop(true);
    tokio::time::timeout(Duration::from_secs(30), command.output())
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "Release verification timed out."))?
}
pub struct Verified {
    pub manifest: Manifest,
    pub id: String,
    pub binary: PathBuf,
}
pub fn verify(directory: &Path) -> io::Result<Verified> {
    let bytes = regular_bytes(&directory.join(MANIFEST), 128 * 1024)?;
    let manifest: Manifest =
        serde_json::from_slice(&bytes).map_err(|_| invalid("Release manifest is invalid."))?;
    validate_manifest(&manifest)?;
    let target = target();
    let artifact = manifest
        .artifacts
        .iter()
        .find(|a| a.target == target)
        .ok_or_else(|| invalid("This release does not support this platform."))?;
    let binary = directory.join(&artifact.path);
    let (size, digest) = binary_digest(open_regular(&binary, MAX_BINARY)?)?;
    if size != artifact.size || digest != artifact.sha256 {
        return Err(invalid("Release executable checksum failed."));
    }
    if let Some(desktop) = &artifact.desktop {
        let (size, digest) = open_regular(&directory.join(&desktop.path), MAX_BINARY)
            .and_then(binary_digest)
            .map_err(|error| {
                if error.kind() == io::ErrorKind::NotFound {
                    invalid("Desktop executable is missing.")
                } else {
                    error
                }
            })?;
        if size != desktop.size || digest != desktop.sha256 {
            return Err(invalid("Desktop executable checksum failed."));
        }
    }
    let notices = regular_bytes(
        &directory.join("third-party-notices.json"),
        16 * 1024 * 1024,
    )?;
    if sha(&notices) != manifest.notices_sha256 {
        return Err(invalid("Release notices checksum failed."));
    }
    Ok(Verified {
        manifest,
        id: sha(&bytes),
        binary,
    })
}
pub async fn probe(binary: &Path, version: &str) -> io::Result<()> {
    let v = output(Command::new(binary).arg("--version")).await?;
    if !v.status.success() || String::from_utf8_lossy(&v.stdout).trim() != version {
        return Err(invalid("Release executable version failed validation."));
    }
    let p = output(Command::new(binary).arg("__probe")).await?;
    let value: Value = serde_json::from_slice(&p.stdout)
        .map_err(|_| invalid("Release executable probe failed."))?;
    if !p.status.success()
        || value["dashboardHttp"] != true
        || value["dashboardAssets"]
            .as_array()
            .is_none_or(|a| a.len() < 4)
    {
        return Err(invalid(
            "Release executable is missing product capabilities.",
        ));
    }
    Ok(())
}
#[derive(Clone)]
pub struct Paths {
    pub home: PathBuf,
    pub data: PathBuf,
    pub shim: PathBuf,
    pub versions: PathBuf,
    pub receipt: PathBuf,
    pub journal: PathBuf,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(
    tag = "kind",
    content = "value",
    rename_all = "camelCase",
    deny_unknown_fields
)]
pub enum CommandFile {
    File(String),
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Slot {
    pub release_id: String,
    pub version: String,
    pub command: CommandFile,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Receipt {
    pub schema_version: u32,
    pub target: String,
    pub repository: String,
    pub runtime: PathBuf,
    pub shim: PathBuf,
    pub current: Slot,
    pub previous: Option<Slot>,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Journal {
    pub schema_version: u32,
    pub before: Option<Receipt>,
    pub command_before: Option<CommandFile>,
    pub after: Receipt,
    pub was_running: bool,
}
impl Journal {
    pub fn restore_slot(&self) -> Option<&Slot> {
        self.before
            .as_ref()
            .map(|r| &r.current)
            .or(self.after.previous.as_ref())
    }
}

impl Paths {
    pub fn new(home: &Path, environment: &BTreeMap<String, String>) -> io::Result<Self> {
        PlatformPaths::validate_home(home)?;
        let (data, bin) = installer_directories(home, environment)?;
        let shim = bin.join(if cfg!(windows) {
            "memnive.cmd"
        } else {
            "memnive"
        });
        Ok(Self {
            home: home.into(),
            versions: data.join("runtime-rust"),
            receipt: data.join("install-receipt.v2.json"),
            journal: data.join("runtime-update.v2.json"),
            data,
            shim,
        })
    }
    fn check_paths(&self) -> io::Result<()> {
        for path in [&self.data, &self.versions, self.shim.parent().unwrap()] {
            ancestors(&self.home, path)?;
        }
        Ok(())
    }
    pub fn load(&self) -> io::Result<Option<Receipt>> {
        self.check_paths()?;
        optional(&self.receipt)?
            .map(|bytes| {
                let receipt: Receipt = serde_json::from_slice(&bytes)
                    .map_err(|_| invalid("Runtime receipt is invalid."))?;
                self.validate_receipt(&receipt)?;
                Ok(receipt)
            })
            .transpose()
    }
    // Older installers strictly decode both the receipt and its journal.
    // Key checkout paths by immutable slot ID so rollback needs no metadata edits.
    fn read_local_installs(&self) -> io::Result<BTreeMap<String, PathBuf>> {
        self.check_paths()?;
        let Some(bytes) = optional(&self.data.join(LOCAL_INSTALL))? else {
            return Ok(BTreeMap::new());
        };
        let installs: BTreeMap<String, PathBuf> = serde_json::from_slice(&bytes)
            .map_err(|_| invalid("Local install records are invalid."))?;
        if installs
            .iter()
            .any(|(id, path)| !hex(id, 64) || !path.is_absolute())
        {
            return Err(invalid(
                "Local install records require slot IDs and absolute paths.",
            ));
        }
        Ok(installs)
    }

    // Only quarantine under the installer lease. A concurrent install may have
    // replaced the invalid file since the first, unlocked lookup.
    fn local_installs(&self) -> io::Result<BTreeMap<String, PathBuf>> {
        match self.read_local_installs() {
            Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                let path = self.data.join(LOCAL_INSTALL);
                if !path.symlink_metadata()?.is_file() {
                    return Err(error);
                }
                let backup = format!("{LOCAL_INSTALL}.{}.corrupt", uuid::Uuid::new_v4());
                fs::rename(path, self.data.join(backup))?;
                Ok(BTreeMap::new())
            }
            result => result,
        }
    }

    pub fn local_checkout(&self, slot: &Slot) -> io::Result<Option<PathBuf>> {
        let mut installs = match self.read_local_installs() {
            Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                let _lease = self.lock()?;
                self.local_installs()?
            }
            result => result?,
        };
        Ok(installs.remove(&slot.release_id))
    }

    /// Record the installation source under the installer lease.
    pub fn record_checkout(&self, slot: &Slot, checkout: Option<&Path>) -> io::Result<()> {
        let mut installs = self.local_installs()?;
        if let Some(path) = checkout {
            if !path.is_absolute() || path.to_str().is_none() || !hex(&slot.release_id, 64) {
                return Err(invalid(
                    "A local install requires a slot ID and an absolute checkout path.",
                ));
            }
            installs.insert(slot.release_id.clone(), path.to_owned());
        } else if installs.remove(&slot.release_id).is_none() {
            return Ok(());
        }
        self.save_local_installs(&installs)
    }

    fn save_local_installs(&self, installs: &BTreeMap<String, PathBuf>) -> io::Result<()> {
        let path = self.data.join(LOCAL_INSTALL);
        if installs.is_empty() {
            return fs::remove_file(path);
        }
        atomic(&path, &serde_json::to_vec(installs)?, false)
    }

    fn clean_local_installs(&self) -> io::Result<()> {
        let mut installs = self.local_installs()?;
        let count = installs.len();
        installs.retain(|id, _| self.versions.join(id).is_dir());
        if count != installs.len() {
            self.save_local_installs(&installs)?;
        }
        Ok(())
    }

    /// Create a private temporary directory for the downloaded installer.
    #[cfg(feature = "cli")]
    pub fn update_stage() -> io::Result<tempfile::TempDir> {
        let mut builder = tempfile::Builder::new();
        builder.prefix("memnive-update-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o700));
        }
        let stage = builder.tempdir()?;
        #[cfg(windows)]
        crate::platform::ensure_private_directory(stage.path())?;
        Ok(stage)
    }
    fn validate_slot(&self, s: &Slot) -> io::Result<()> {
        if !hex(&s.release_id, 64)
            || s.command != self.command(&s.release_id)?
            || s.version.is_empty()
        {
            return Err(invalid("Runtime slot ownership failed validation."));
        }
        Ok(())
    }
    fn validate_receipt(&self, r: &Receipt) -> io::Result<()> {
        if r.schema_version != 2
            || r.target != target()
            || r.runtime != self.versions
            || r.shim != self.shim
        {
            return Err(invalid("Runtime receipt paths failed validation."));
        }
        if !valid_repository(&r.repository) {
            return Err(invalid("Runtime receipt repository is invalid."));
        }
        self.validate_slot(&r.current)?;
        if let Some(p) = &r.previous {
            self.validate_slot(p)?;
        }
        Ok(())
    }
    pub fn snapshot(&self) -> io::Result<Option<CommandFile>> {
        match regular_bytes(&self.shim, 64 * 1024) {
            Ok(bytes) => Ok(Some(CommandFile::File(
                String::from_utf8(bytes).map_err(|_| invalid("Command must be UTF-8."))?,
            ))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }
    pub fn assert_command(&self, receipt: &Option<Receipt>) -> io::Result<Option<Slot>> {
        let command = self.snapshot()?;
        if let Some(receipt) = receipt {
            if command.as_ref() != Some(&receipt.current.command) {
                return Err(invalid("Installed command ownership changed."));
            }
            return Ok(Some(receipt.current.clone()));
        }
        if command.is_some() {
            return Err(invalid("Installed command has no runtime receipt."));
        }
        Ok(None)
    }
    pub fn command(&self, id: &str) -> io::Result<CommandFile> {
        let executable = self.slot_executable(id)?;
        let path = executable
            .to_str()
            .ok_or_else(|| invalid("Runtime path must be UTF-8."))?;
        if path.chars().any(|c| matches!(c, '\n' | '\r' | '\0')) {
            return Err(invalid("Runtime path contains a control character."));
        }
        let text = if cfg!(windows) {
            if path.contains(['%', '"']) {
                return Err(invalid(
                    "Runtime path cannot be represented in a Windows command.",
                ));
            }
            format!(
                "@echo off\r\nsetlocal DisableDelayedExpansion\r\nREM {MARKER}\r\n\"{path}\" %*\r\n"
            )
        } else {
            format!(
                "#!/bin/sh\n{MARKER}\nexec '{}' \"$@\"\n",
                path.replace('\'', "'\\''")
            )
        };
        Ok(CommandFile::File(text))
    }
    fn slot_executable(&self, id: &str) -> io::Result<PathBuf> {
        if !hex(id, 64) {
            return Err(invalid("Invalid release identity."));
        }
        Ok(self.versions.join(id).join(if cfg!(windows) {
            "memnive.exe"
        } else {
            "memnive"
        }))
    }
    pub fn executable(&self, id: &str) -> io::Result<PathBuf> {
        let executable = self.slot_executable(id)?;
        ancestors(&self.home, executable.parent().unwrap())?;
        Ok(executable)
    }
    pub async fn stage(&self, release: &Path) -> io::Result<Slot> {
        let verified = verify(release)?;
        self.stage_verified(release, verified)
            .await?
            .ok_or_else(|| invalid("Release changed during staging."))
    }

    /// Returns `None` if the source no longer matches the release the user reviewed.
    pub async fn stage_reviewed(
        &self,
        release: &Path,
        reviewed_id: &str,
    ) -> io::Result<Option<Slot>> {
        let verified = verify(release)?;
        if verified.id != reviewed_id {
            return Ok(None);
        }
        self.stage_verified(release, verified).await
    }

    async fn stage_verified(&self, release: &Path, verified: Verified) -> io::Result<Option<Slot>> {
        self.check_paths()?;
        directories(&self.versions)?;
        let destination = self.versions.join(&verified.id);
        let slot = Slot {
            command: self.command(&verified.id)?,
            release_id: verified.id,
            version: verified.manifest.version.clone(),
        };
        if self.verify_slot(&slot).is_err() {
            let stage = tempfile::Builder::new()
                .prefix(".incoming-")
                .tempdir_in(&self.versions)?;
            for file in [MANIFEST, "third-party-notices.json"] {
                atomic(
                    &stage.path().join(file),
                    &regular_bytes(&release.join(file), 16 * 1024 * 1024)?,
                    false,
                )?;
            }
            let artifact = verified
                .manifest
                .artifacts
                .iter()
                .find(|a| a.target == target())
                .unwrap();
            let mut binaries = vec![(&artifact.path, verified.binary.clone())];
            if let Some(desktop) = &artifact.desktop {
                binaries.push((&desktop.path, release.join(&desktop.path)));
            }
            for (name, source) in binaries {
                let staged_binary = stage.path().join(name);
                let source = open_regular(&source, MAX_BINARY)?;
                let mut options = fs::OpenOptions::new();
                options.write(true).create_new(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    options.mode(0o700);
                }
                let mut copied = options.open(&staged_binary)?;
                io::copy(&mut source.take(MAX_BINARY + 1), &mut copied)?;
                copied.sync_all()?;
                drop(copied);
            }
            // Recheck staged bytes: the source directory is not trusted after verification.
            let staged = verify(stage.path())?;
            if staged.id != slot.release_id {
                return Ok(None);
            }
            probe(&stage.path().join(&artifact.path), &slot.version).await?;
            fs::rename(
                stage.path().join(&artifact.path),
                stage.path().join(if cfg!(windows) {
                    "memnive.exe"
                } else {
                    "memnive"
                }),
            )?;
            if let Some(desktop) = &artifact.desktop {
                fs::rename(
                    stage.path().join(&desktop.path),
                    stage.path().join(desktop_executable()),
                )?;
            }
            match fs::symlink_metadata(&destination) {
                Ok(meta) if meta.is_file() => fs::remove_file(&destination)?,
                Ok(_) => self.remove_runtime_directory(&destination)?,
                Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                Err(error) => return Err(error),
            }
            fs::rename(stage.path(), &destination)?;
            #[cfg(unix)]
            fs::File::open(&self.versions)?.sync_all()?;
        } else {
            probe(&self.executable(&slot.release_id)?, &slot.version).await?;
        }
        Ok(Some(slot))
    }
    /// Probe a previously reviewed slot only after rechecking it under the installer lock.
    pub async fn probe_slot(&self, slot: &Slot) -> io::Result<()> {
        probe(&self.verified_executable(slot)?, &slot.version).await
    }

    /// Recheck the reviewed slot immediately before executing its binary.
    pub fn verified_executable(&self, slot: &Slot) -> io::Result<PathBuf> {
        self.verify_slot(slot)?;
        self.executable(&slot.release_id)
    }
    pub fn verify_slot(&self, slot: &Slot) -> io::Result<()> {
        self.validate_slot(slot)?;
        let id = &slot.release_id;
        let folder = self.versions.join(id);
        ancestors(&self.home, &folder)?;
        let bytes = regular_bytes(&folder.join(MANIFEST), 128 * 1024)?;
        let manifest: Manifest = serde_json::from_slice(&bytes)
            .map_err(|_| invalid("Installed release manifest is invalid."))?;
        validate_manifest(&manifest)?;
        let a = manifest
            .artifacts
            .iter()
            .find(|a| a.target == target())
            .ok_or_else(|| invalid("Installed target is invalid."))?;
        let (size, digest) = installed_digest(&self.executable(id)?)?;
        if sha(&bytes) != *id
            || manifest.version != slot.version
            || digest != a.sha256
            || size != a.size
            || sha(&regular_bytes(
                &folder.join("third-party-notices.json"),
                16 * 1024 * 1024,
            )?) != manifest.notices_sha256
        {
            return Err(invalid("Installed release integrity failed."));
        }
        if let Some(desktop) = &a.desktop {
            let (size, digest) = installed_digest(&folder.join(desktop_executable()))?;
            if size != desktop.size || digest != desktop.sha256 {
                return Err(invalid("Installed Desktop integrity failed."));
            }
        }
        Ok(())
    }
    /// Remove abandoned installer files, keeping the active and rollback slots.
    /// The caller holds the installer lease until cleanup completes.
    pub fn clean_install(&self, receipt: &Receipt) {
        if let Err(error) = self.clean_directory(&self.versions, |name, kind| {
            kind.is_dir() && name.starts_with(".incoming-")
                || hex(name, 64)
                    && name != receipt.current.release_id
                    && receipt
                        .previous
                        .as_ref()
                        .is_none_or(|slot| slot.release_id != name)
        }) {
            eprintln!(
                "Warning: could not clean up {}: {error}",
                self.versions.display()
            );
        }
        if let Err(error) = self.clean_local_installs() {
            eprintln!("Warning: could not clean up local install records: {error}");
        }
        for dir in [&self.data, self.shim.parent().unwrap()] {
            if let Err(error) = self.clean_directory(dir, |name, kind| {
                kind.is_file()
                    && name
                        .strip_prefix(".memnive-runtime-")
                        .and_then(|s| s.strip_suffix(".tmp"))
                        .is_some_and(|s| {
                            uuid::Uuid::parse_str(s)
                                .is_ok_and(|id| id.get_version_num() == 4 && id.to_string() == s)
                        })
            }) {
                eprintln!("Warning: could not clean up {}: {error}", dir.display());
            }
        }
    }
    // Resolve the current location under the installer lock, even if the
    // location record or an ancestor link changed since the initial review.
    fn remove_runtime_directory(&self, path: &Path) -> io::Result<()> {
        real_directory(path)?;
        check_runtime_removal(path, &PlatformPaths::for_home(&self.home)?.root)?;
        fs::remove_dir_all(path)
    }

    fn clean_directory(
        &self,
        dir: &Path,
        remove: impl Fn(&str, fs::FileType) -> bool,
    ) -> io::Result<()> {
        ancestors(&self.home, dir)?;
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        };
        for entry in entries {
            let entry = entry?;
            let kind = entry.file_type()?;
            if entry
                .file_name()
                .to_str()
                .is_some_and(|name| remove(name, kind))
            {
                let path = entry.path();
                let result = if kind.is_dir() {
                    self.remove_runtime_directory(&path)
                } else if kind.is_file() {
                    fs::remove_file(&path)
                } else {
                    continue;
                };
                if let Err(error) = result {
                    eprintln!("Warning: could not remove {}: {error}", path.display());
                }
            }
        }
        Ok(())
    }
    pub fn pending(&self) -> io::Result<Option<Journal>> {
        let journal_error =
            |e: io::Error| io::Error::new(e.kind(), format!("{}: {e}", self.journal.display()));
        optional(&self.journal)
            .map_err(journal_error)?
            .map(|b| {
                let j: Journal = serde_json::from_slice(&b)
                    .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
                if j.schema_version != 2 {
                    return Err(invalid("Runtime recovery version is invalid."));
                }
                self.validate_receipt(&j.after)?;
                if let Some(r) = &j.before {
                    self.validate_receipt(r)?;
                }
                let expected = j.restore_slot().map(|slot| &slot.command);
                if expected != j.command_before.as_ref() {
                    return Err(invalid("Runtime recovery ownership is invalid."));
                }
                Ok(j)
            })
            .transpose()
            .map_err(journal_error)
    }
    pub fn begin(&self, journal: &Journal) -> io::Result<()> {
        if self.pending()?.is_some() {
            return Err(invalid(
                "Runtime update is incomplete; run update --recover.",
            ));
        }
        atomic(&self.journal, &serde_json::to_vec(journal)?, false)
    }
    fn publish_command(&self, command: Option<&CommandFile>) -> io::Result<()> {
        self.check_paths()?;
        directories(self.shim.parent().unwrap())?;
        match command {
            Some(CommandFile::File(text)) => atomic(&self.shim, text.as_bytes(), true),
            None => {
                if self.shim.exists() {
                    fs::remove_file(&self.shim)?;
                }
                Ok(())
            }
        }
    }
    pub fn activate(
        &self,
        j: &Journal,
        fault: &mut dyn FnMut(&str) -> io::Result<()>,
    ) -> io::Result<()> {
        if self.snapshot()? != j.command_before {
            return Err(invalid("Command changed during update."));
        }
        self.begin(j)?;
        self.publish(j, fault)
    }
    /// Publish only the same journal that was persisted before Worker shutdown.
    pub fn publish(
        &self,
        j: &Journal,
        fault: &mut dyn FnMut(&str) -> io::Result<()>,
    ) -> io::Result<()> {
        let pending = self
            .pending()?
            .ok_or_else(|| invalid("Missing runtime recovery journal."))?;
        if serde_json::to_value(&pending)? != serde_json::to_value(j)? {
            return Err(invalid("Runtime recovery journal changed during shutdown."));
        }
        if self.snapshot()? != j.command_before {
            return Err(invalid("Command changed during shutdown."));
        }
        fault("after_journal")?;
        self.publish_command(Some(&j.after.current.command))?;
        fault("after_command")?;
        atomic(&self.receipt, &serde_json::to_vec(&j.after)?, false)?;
        fault("after_receipt")?;
        Ok(())
    }
    /// Check the command and target before recovery can change Worker state.
    pub fn verify_restore(&self, j: &Journal) -> io::Result<()> {
        let current = self.snapshot()?;
        if current != j.command_before && current.as_ref() != Some(&j.after.current.command) {
            return Err(invalid("Command ownership changed during recovery."));
        }
        let target = j.restore_slot();
        if target.map(|slot| &slot.command) != j.command_before.as_ref() {
            return Err(invalid("Runtime recovery ownership is invalid."));
        }
        if let Some(slot) = target {
            self.verify_slot(slot)?;
        }
        Ok(())
    }
    /// Recheck after Worker shutdown before publishing the prior command and receipt.
    pub fn restore(&self, j: &Journal) -> io::Result<()> {
        self.verify_restore(j)?;
        self.publish_command(j.command_before.as_ref())?;
        match &j.before {
            Some(r) => atomic(&self.receipt, &serde_json::to_vec(r)?, false)?,
            None => {
                if self.receipt.exists() {
                    fs::remove_file(&self.receipt)?;
                }
            }
        }
        Ok(())
    }
    pub fn finish(&self) -> io::Result<()> {
        fs::remove_file(&self.journal)
    }
    pub fn status(&self) -> io::Result<Value> {
        Ok(
            json!({"receipt":self.load()?,"recoveryRequired":self.pending()?.is_some(),"command":self.shim,"preservedData":PlatformPaths::for_home(&self.home)?.root}),
        )
    }
    pub fn lock(&self) -> io::Result<WorkerLease> {
        self.check_paths()?;
        directories(&self.data)?;
        let p = PlatformPaths {
            home: self.home.clone(),
            root: self.data.clone(),
            database: PathBuf::new(),
            worker_lock: self.data.join("run/runtime-installer.lock"),
            worker_endpoint: self.data.join("run/runtime-installer.sock"),
        };
        #[cfg(windows)]
        let lease = WorkerLease::acquire(&p);
        #[cfg(unix)]
        let lease = WorkerLease::acquire_lock(&p).map_err(|error| {
            use std::os::unix::fs::MetadataExt;

            if error.kind() == io::ErrorKind::PermissionDenied {
                // SAFETY: getuid has no preconditions or borrowed pointers.
                let uid = unsafe { libc::getuid() };
                for path in [&p.root, &p.root.join("run")] {
                    let Ok(metadata) = fs::symlink_metadata(path) else {
                        break;
                    };
                    if !metadata.is_dir() || metadata.uid() != uid {
                        break;
                    }
                    if metadata.mode() & 0o777 != 0o700 {
                        let path = path.display();
                        return io::Error::new(
                            io::ErrorKind::PermissionDenied,
                            format!("{path} must have mode 700. Run: chmod 700 {path}"),
                        );
                    }
                }
            }
            error
        });
        lease
    }
    pub fn check_data_root(&self, root: &Path) -> io::Result<()> {
        check_runtime_removal(&self.versions, root)
    }
    pub fn uninstall_files(&self) -> io::Result<Option<NativeUninstall>> {
        let Some(r) = self.load()? else {
            return Ok(None);
        };
        if self.pending()?.is_some() {
            return Err(invalid(
                "Recover the interrupted runtime update before uninstalling.",
            ));
        }
        let command = self
            .snapshot()?
            .ok_or_else(|| invalid("Installed command is missing."))?;
        if command != r.current.command {
            return Err(invalid("Installed command ownership changed."));
        }
        let mut files = vec![
            self.versions.clone(),
            self.receipt.clone(),
            self.shim.clone(),
        ];
        let local = self.data.join(LOCAL_INSTALL);
        if optional(&local)?.is_some() {
            files.push(local);
        }
        Ok(Some(NativeUninstall { files, command }))
    }
}

pub(crate) fn check_runtime_removal(runtime: &Path, root: &Path) -> io::Result<()> {
    use crate::platform::directories::directory_key;

    if root.starts_with(runtime)
        || Path::new(&directory_key(root)?).starts_with(directory_key(runtime)?)
    {
        return Err(invalid(&format!(
            "Choose a --data-home outside {}. Uninstall deletes that directory.",
            runtime.display()
        )));
    }
    Ok(())
}

pub struct NativeUninstall {
    pub files: Vec<PathBuf>,
    pub command: CommandFile,
}
#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn installer_lock_denial_is_not_worker_access_denied() {
        use std::os::unix::fs::PermissionsExt;

        // SAFETY: geteuid has no preconditions. Root can bypass file permissions.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let home = tempfile::tempdir().unwrap();
        let paths = paths(home.path());
        drop(paths.lock().unwrap());
        let lock = paths.data.join("run/runtime-installer.lock");
        fs::write(&lock, b"").unwrap();
        fs::set_permissions(lock, fs::Permissions::from_mode(0o400)).unwrap();
        let error = paths.lock().err().expect("read-only installer lock");
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(crate::platform::WorkerAccessDenied::from_io(&error).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn lock_reports_how_to_fix_data_and_run_directory_modes() {
        use std::os::unix::fs::PermissionsExt;

        let home = tempfile::tempdir().unwrap();
        let paths = paths(home.path());
        let run = paths.data.join("run");
        directories(&run).unwrap();
        for path in [&paths.data, &run] {
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
            let error = paths.lock().err().expect("lock must reject mode 0755");
            assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
            assert_eq!(
                error.to_string(),
                format!(
                    "{} must have mode 700. Run: chmod 700 {}",
                    path.display(),
                    path.display()
                )
            );
            assert_eq!(
                fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o755
            );
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn probe_accepts_additional_dashboard_assets_and_rejects_incomplete_releases() {
        let home = tempfile::tempdir().unwrap();
        let binary = home.path().join("memnive");
        for count in [0, 3, 4, 5] {
            let value = serde_json::json!({
                "dashboardHttp": true,
                "dashboardAssets": vec![serde_json::json!({}); count],
            });
            let script = format!(
                "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 0.1.0; else echo '{value}'; fi\n"
            );
            atomic(&binary, script.as_bytes(), true).unwrap();
            assert_eq!(probe(&binary, "0.1.0").await.is_ok(), count >= 4);
        }
    }
    fn paths(home: &Path) -> Paths {
        Paths::new(home, &BTreeMap::new()).unwrap()
    }
    #[test]
    fn recovery_reports_the_journal_path_and_parse_or_read_error() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(temp.path());
        fs::create_dir_all(paths.journal.parent().unwrap()).unwrap();
        fs::write(&paths.journal, "{").unwrap();
        let error = paths.pending().err().unwrap();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(
            error
                .to_string()
                .contains(&paths.journal.display().to_string())
        );
        fs::write(&paths.journal, vec![0; 256 * 1024 + 1]).unwrap();
        let error = paths.pending().err().unwrap();
        assert!(
            error
                .to_string()
                .contains(&paths.journal.display().to_string())
        );
    }

    fn receipt(paths: &Paths, id: &str) -> Receipt {
        Receipt {
            schema_version: 2,
            target: target(),
            repository: "synthetic/memnive".into(),
            runtime: paths.versions.clone(),
            shim: paths.shim.clone(),
            current: Slot {
                release_id: id.into(),
                version: "0.1.0".into(),
                command: paths.command(id).unwrap(),
            },
            previous: None,
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cleanup_and_repair_protect_data_linked_into_an_old_slot() {
        let home = tempfile::tempdir().unwrap();
        let paths = paths(home.path());
        let _lease = paths.lock().unwrap();
        let installed = installed_receipt(&paths);
        let id = &installed.current.release_id;
        let old = paths.versions.join(id);
        let source = tempfile::tempdir().unwrap();
        for name in [MANIFEST, "third-party-notices.json"] {
            fs::copy(old.join(name), source.path().join(name)).unwrap();
        }
        let binary = paths.executable(id).unwrap();
        fs::copy(
            &binary,
            source.path().join(format!("memnive-0.1.0-{}", target())),
        )
        .unwrap();
        fs::write(&binary, b"corrupt").unwrap();
        let link = home.path().join("storage");
        std::os::unix::fs::symlink(&old, &link).unwrap();
        let (data, _) = PlatformPaths::for_install(home.path(), Some(&link)).unwrap();
        directories(&data.root.join("keys")).unwrap();
        directories(data.database.parent().unwrap()).unwrap();
        fs::write(&data.database, b"keep").unwrap();
        data.save_location().unwrap();
        let error = paths.stage_reviewed(source.path(), id).await.err().unwrap();
        assert!(error.to_string().contains("outside"), "{error}");
        assert_eq!(fs::read(&binary).unwrap(), b"corrupt");
        paths.clean_install(&receipt(&paths, &"1".repeat(64)));
        assert_eq!(fs::read(data.database).unwrap(), b"keep");
    }

    #[test]
    fn installer_cleanup_keeps_current_and_previous_slots() {
        let home = tempfile::tempdir().unwrap();
        let paths = paths(home.path());
        let _lease = paths.lock().unwrap();
        let mut current = receipt(&paths, &"1".repeat(64));
        current.previous = Some(receipt(&paths, &"2".repeat(64)).current);
        for id in [
            "1".repeat(64),
            "2".repeat(64),
            "3".repeat(64),
            ".incoming-test".into(),
        ] {
            directories(&paths.versions.join(id)).unwrap();
        }
        directories(paths.shim.parent().unwrap()).unwrap();
        for dir in [&paths.data, paths.shim.parent().unwrap()] {
            for name in [
                ".runtime-test.tmp",
                ".memnive-runtime-test.tmp",
                ".memnive-runtime-12345678-1234-4234-8234-123456789abc.tmp",
            ] {
                fs::write(dir.join(name), b"").unwrap();
            }
        }

        let checkout = home.path().join("local checkout");
        let previous = current.previous.as_ref().unwrap();
        paths.record_checkout(previous, Some(&checkout)).unwrap();
        for id in ["3".repeat(64), "4".repeat(64)] {
            paths
                .record_checkout(&receipt(&paths, &id).current, Some(&checkout))
                .unwrap();
        }
        paths.clean_install(&current);

        assert_eq!(paths.local_installs().unwrap().len(), 1);
        assert_eq!(paths.local_checkout(previous).unwrap(), Some(checkout));
        assert_eq!(paths.local_checkout(&current.current).unwrap(), None);
        assert_eq!(fs::read_dir(&paths.versions).unwrap().count(), 2);
        assert!(paths.versions.join("1".repeat(64)).is_dir());
        assert!(paths.versions.join("2".repeat(64)).is_dir());
        for dir in [&paths.data, paths.shim.parent().unwrap()] {
            assert!(dir.join(".runtime-test.tmp").exists());
            assert!(dir.join(".memnive-runtime-test.tmp").exists());
            assert!(
                !dir.join(".memnive-runtime-12345678-1234-4234-8234-123456789abc.tmp")
                    .exists()
            );
        }
    }

    #[test]
    fn local_checkout_records_are_absolute_and_follow_the_slot() {
        let home = tempfile::tempdir().unwrap();
        let paths = paths(home.path());
        let lease = paths.lock().unwrap();
        let slot = receipt(&paths, &"1".repeat(64)).current;
        let file = paths.data.join(LOCAL_INSTALL);
        paths.record_checkout(&slot, None).unwrap();
        assert!(!file.exists());
        assert!(
            paths
                .record_checkout(&slot, Some(Path::new("relative")))
                .is_err()
        );
        for name in ["source", "moved"] {
            let checkout = home.path().join(name);
            paths.record_checkout(&slot, Some(&checkout)).unwrap();
            assert_eq!(paths.local_checkout(&slot).unwrap(), Some(checkout));
        }
        paths.record_checkout(&slot, None).unwrap();
        assert!(!file.exists());
        fs::write(
            &file,
            json!({slot.release_id.clone(): "../other"}).to_string(),
        )
        .unwrap();
        drop(lease);
        assert_eq!(paths.local_checkout(&slot).unwrap(), None);
        assert!(!file.exists());
        let backup = fs::read_dir(&paths.data)
            .unwrap()
            .flatten()
            .map(|entry| entry.path())
            .find(|path| path.extension().is_some_and(|ext| ext == "corrupt"))
            .unwrap();
        assert_eq!(
            fs::read_to_string(backup).unwrap(),
            json!({slot.release_id: "../other"}).to_string()
        );
    }

    #[test]
    fn runtime_receipt_requires_a_valid_repository() {
        let home = tempfile::tempdir().unwrap();
        let paths = paths(home.path());
        fs::create_dir_all(&paths.data).unwrap();
        let mut data = serde_json::to_value(receipt(&paths, &"1".repeat(64))).unwrap();
        for repository in [
            Some("synthetic/memnive"),
            Some("synthetic/memnive/extra"),
            None,
        ] {
            if let Some(repository) = repository {
                data["repository"] = json!(repository);
            } else {
                data.as_object_mut().unwrap().remove("repository");
            }
            fs::write(&paths.receipt, serde_json::to_vec(&data).unwrap()).unwrap();
            assert_eq!(
                paths.load().is_ok(),
                repository == Some("synthetic/memnive"),
                "{repository:?}"
            );
        }
    }

    fn installed_receipt(paths: &Paths) -> Receipt {
        let binary = br#"#!/bin/sh
if [ "$1" = --version ]; then echo 0.1.0; else echo '{"dashboardHttp":true,"dashboardAssets":[1,2,3,4]}'; fi
"#;
        let manifest = serde_json::to_vec(&json!({
            "schemaVersion":2, "format":"memnive-rust-binary", "version":"0.1.0",
            "gitTag":"v0.1.0", "commitSha":"1".repeat(40), "createdAt":"2026-01-01T00:00:00Z",
            "preview":false, "noticesSha256":sha(b"{}"), "artifacts":[{
                "target":target(), "path":format!("memnive-0.1.0-{}{}",target(),std::env::consts::EXE_SUFFIX),
                "sha256":sha(binary), "size":binary.len(), "minimumOs":"test"
            }]
        })).unwrap();
        let id = sha(&manifest);
        let dir = paths.versions.join(&id);
        directories(&dir).unwrap();
        atomic(&dir.join(MANIFEST), &manifest, false).unwrap();
        atomic(&dir.join("third-party-notices.json"), b"{}", false).unwrap();
        atomic(&paths.executable(&id).unwrap(), binary, true).unwrap();
        receipt(paths, &id)
    }

    #[test]
    fn recovery_refuses_corrupt_before_slot_even_without_rollback_slot() {
        let home = tempfile::tempdir().unwrap();
        let paths = paths(home.path());
        let _lock = paths.lock().unwrap();
        let first = installed_receipt(&paths);
        let j = Journal {
            schema_version: 2,
            command_before: Some(first.current.command.clone()),
            before: Some(first.clone()),
            after: receipt(&paths, &"2".repeat(64)),
            was_running: false,
        };
        paths.publish_command(j.command_before.as_ref()).unwrap();
        paths.activate(&j, &mut |_| Ok(())).unwrap();
        let executable = paths.executable(&first.current.release_id).unwrap();
        let mut damaged = fs::read(&executable).unwrap();
        damaged[0] ^= 1;
        fs::write(executable, damaged).unwrap();
        assert!(paths.restore(&j).is_err());
        assert!(paths.pending().unwrap().is_some());
        assert_eq!(paths.snapshot().unwrap(), Some(j.after.current.command));
        assert_eq!(
            paths.load().unwrap().unwrap().current.release_id,
            j.after.current.release_id
        );
    }

    #[test]
    fn interrupted_publication_restores_exact_previous_receipt_and_command() {
        for point in ["after_journal", "after_command", "after_receipt"] {
            let home = tempfile::tempdir().unwrap();
            let paths = paths(home.path());
            let _lock = paths.lock().unwrap();
            let first = installed_receipt(&paths);
            let initial = Journal {
                schema_version: 2,
                before: None,
                command_before: None,
                after: first.clone(),
                was_running: false,
            };
            paths.activate(&initial, &mut |_| Ok(())).unwrap();
            paths.finish().unwrap();
            let mut second = receipt(&paths, &"2".repeat(64));
            second.previous = Some(first.current.clone());
            let j = Journal {
                schema_version: 2,
                before: Some(first.clone()),
                command_before: Some(first.current.command.clone()),
                after: second,
                was_running: true,
            };
            assert!(
                paths
                    .activate(&j, &mut |p| if p == point {
                        Err(io::Error::other("injected interruption"))
                    } else {
                        Ok(())
                    })
                    .is_err()
            );
            let recovered = paths.pending().unwrap().unwrap();
            assert!(recovered.was_running);
            paths.restore(&recovered).unwrap();
            paths.finish().unwrap();
            assert_eq!(paths.snapshot().unwrap(), Some(first.current.command));
            assert_eq!(
                paths.load().unwrap().unwrap().current.release_id,
                first.current.release_id
            );
            assert!(
                !paths.status().unwrap()["recoveryRequired"]
                    .as_bool()
                    .unwrap()
            );
        }
    }
    #[test]
    fn first_install_interruption_recovers_to_no_installed_command() {
        let home = tempfile::tempdir().unwrap();
        let paths = paths(home.path());
        let _lock = paths.lock().unwrap();
        let j = Journal {
            schema_version: 2,
            before: None,
            command_before: None,
            after: receipt(&paths, &"1".repeat(64)),
            was_running: false,
        };
        assert!(
            paths
                .activate(&j, &mut |p| if p == "after_receipt" {
                    Err(io::Error::other("injected"))
                } else {
                    Ok(())
                })
                .is_err()
        );
        paths.restore(&paths.pending().unwrap().unwrap()).unwrap();
        paths.finish().unwrap();
        assert!(paths.snapshot().unwrap().is_none());
        assert!(paths.load().unwrap().is_none());
    }
    #[test]
    fn installer_lease_excludes_concurrent_updates() {
        let home = tempfile::tempdir().unwrap();
        let paths = paths(home.path());
        let lock = paths.lock().unwrap();
        assert!(paths.lock().is_err());
        drop(lock);
        paths.lock().unwrap();
    }
    #[test]
    #[ignore = "subprocess helper invoked by exited_installer_releases_ownership_for_recovery"]
    fn crash_after_publication() {
        let home = std::env::var_os("MEMNIVE_RELEASE_CRASH_HOME").unwrap();
        let paths = paths(Path::new(&home));
        let _lock = paths.lock().unwrap();
        let first = paths.load().unwrap().unwrap();
        let mut second = receipt(&paths, &"2".repeat(64));
        second.previous = Some(first.current.clone());
        let journal = Journal {
            schema_version: 2,
            command_before: Some(first.current.command.clone()),
            before: Some(first),
            after: second,
            was_running: false,
        };
        paths.activate(&journal, &mut |_| Ok(())).unwrap();
        // Exit without Drop to leave the persisted journal for recovery.
        std::process::exit(86);
    }
    #[test]
    fn exited_installer_releases_ownership_for_recovery() {
        let home = tempfile::tempdir().unwrap();
        let paths = paths(home.path());
        let lock = paths.lock().unwrap();
        let first = installed_receipt(&paths);
        paths
            .activate(
                &Journal {
                    schema_version: 2,
                    before: None,
                    command_before: None,
                    after: first.clone(),
                    was_running: false,
                },
                &mut |_| Ok(()),
            )
            .unwrap();
        paths.finish().unwrap();
        drop(lock);
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "release::tests::crash_after_publication",
            ])
            .env("MEMNIVE_RELEASE_CRASH_HOME", home.path())
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(86));
        let _lock = paths.lock().unwrap();
        let pending = paths.pending().unwrap().unwrap();
        paths.restore(&pending).unwrap();
        paths.finish().unwrap();
        assert_eq!(paths.snapshot().unwrap(), Some(first.current.command));
        assert_eq!(
            paths.load().unwrap().unwrap().current.release_id,
            first.current.release_id
        );
    }
    #[cfg(unix)]
    #[test]
    fn symlink_paths_and_concurrent_command_edits_fail_closed() {
        let home = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), home.path().join(".local")).unwrap();
        assert!(Paths::new(home.path(), &BTreeMap::new()).is_err());
        fs::remove_file(home.path().join(".local")).unwrap();
        let paths = paths(home.path());
        let _lock = paths.lock().unwrap();
        directories(paths.shim.parent().unwrap()).unwrap();
        fs::write(&paths.shim, b"foreign").unwrap();
        let j = Journal {
            schema_version: 2,
            before: None,
            command_before: None,
            after: receipt(&paths, &"1".repeat(64)),
            was_running: false,
        };
        assert!(paths.activate(&j, &mut |_| Ok(())).is_err());
        assert_eq!(fs::read(&paths.shim).unwrap(), b"foreign");
    }
}
