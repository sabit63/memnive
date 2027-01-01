//! Explicit CLI setup actions. Hosts embedding the library never run these implicitly.
#[doc(hidden)]
pub use crate::integration::{agent::Agent, mcp_config};
#[cfg(unix)]
pub use crate::platform::unix::prepare_existing_settings;
use crate::{
    integration::{
        self,
        toml::{self, END, START, directory_block},
    },
    keys::{FINGERPRINT_KEY, MemoryKeyStore, REDACTION_KEY},
    platform::{self, FileState, PlatformPaths},
};
use memnive_protocol::access::MemoryAccess;
use serde_json::{Value, json};
#[cfg(any(windows, test))]
#[path = "uninstall_handoff.rs"]
pub mod uninstall_handoff;
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

fn cargo_command(path: &std::ffi::OsStr) -> io::Result<std::process::Command> {
    let path = platform::absolute_path_entries(path);
    let cargo = format!("cargo{}", std::env::consts::EXE_SUFFIX);
    let program = platform::find_program(&path, &[&cargo])
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Cargo not found in PATH"))?;
    let mut command = std::process::Command::new(program);
    command.env("PATH", path);
    Ok(command)
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

#[derive(Debug)]
pub struct InvalidConfiguration {
    pub file: PathBuf,
    pub issues: Vec<Value>,
}
impl std::fmt::Display for InvalidConfiguration {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "The configuration file is invalid; no values were changed."
        )
    }
}
impl std::error::Error for InvalidConfiguration {}
fn configuration_error(error: platform::config::Error) -> io::Error {
    match error {
        platform::config::Error::Invalid { file, issues } => io::Error::new(
            io::ErrorKind::InvalidData,
            InvalidConfiguration { file, issues },
        ),
        platform::config::Error::Io(error) => error,
    }
}
#[derive(Debug)]
pub struct ProtectionKeyUnavailable;
impl std::fmt::Display for ProtectionKeyUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Existing database keys are unavailable; restore them before installing."
        )
    }
}
impl std::error::Error for ProtectionKeyUnavailable {}
#[derive(Debug)]
pub struct NotInitialized;
impl std::fmt::Display for NotInitialized {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Memnive has not been initialized. Run memnive install first."
        )
    }
}
impl std::error::Error for NotInitialized {}
/// Whether setup has created the protection keys required by the Worker.
pub fn initialized(home: &Path) -> io::Result<bool> {
    MemoryKeyStore::for_home(home)?.base_keys_present()
}
pub fn directory(path: &Path) -> io::Result<PathBuf> {
    crate::platform::directory(&json!(path))
        .map(PathBuf::from)
        .map_err(|_| invalid("The working directory could not be verified."))
}

/// Initialize configuration and new-installation secrets, retaining existing bytes.
pub fn bootstrap(home: &Path) -> io::Result<Value> {
    let paths = PlatformPaths::for_home(home)?;
    let file = paths.root.join("config.json");
    platform::config::read_optional(&file).map_err(configuration_error)?;
    let existing_db = match fs::symlink_metadata(&paths.database) {
        Ok(meta) if meta.is_file() && !meta.file_type().is_symlink() => true,
        Ok(_) => return Err(invalid("Database must be a regular file.")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => false,
        Err(e) => return Err(e),
    };
    let keys = MemoryKeyStore::for_home(home)?;
    let had_keys = keys.base_keys_present()?;
    if existing_db {
        for name in [REDACTION_KEY, FINGERPRINT_KEY] {
            if keys.read(name)?.is_none() {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    ProtectionKeyUnavailable,
                ));
            }
        }
    } else if !had_keys {
        keys.ensure_base_keys()?;
    }
    let (created, config) = platform::config::initialize(&file).map_err(configuration_error)?;
    Ok(
        json!({"status":if created || !had_keys {"applied"} else {"unchanged"},"configRevision":config.revision,"changes":[{"kind":"config","action":if created {"create"}else{"retain"}}]}),
    )
}

pub mod claude_code;
mod diagnostics;
mod directory_status;
pub use diagnostics::host_status;

fn directory_block_edit_error(error: &integration::Error) -> io::Error {
    invalid(format!(
        "{} {} ({}, {})",
        error.message,
        error.details["remediation"].as_str().unwrap_or_default(),
        error.reason,
        error.details["locator"].as_str().unwrap_or_default(),
    ))
}

/// Render the TS-compatible owned block without replacing unrelated settings.
pub fn render_memory_settings(
    content: &str,
    enabled: bool,
    access: &MemoryAccess,
) -> io::Result<String> {
    let (old_block, before) = match directory_block(content)? {
        Some((span, document)) => (Some(span), document),
        None => (None, toml::parse(content).map_err(|e| invalid(e.message))?),
    };
    access.validate().map_err(invalid)?;
    if old_block.is_none() && toml::has_path(before.as_item(), &["mcp_servers", "memnive"]) {
        return Err(invalid(
            "This file has unmanaged MCP settings; edit mcp_servers.memnive manually or remove that entry before init.",
        ));
    }
    let args = json!([
        "serve",
        "--read-scopes",
        access.read_scopes.join(","),
        "--write-scopes",
        access.write_scopes.join(","),
        "--default-scope",
        access.write_scope.as_deref().unwrap_or(""),
        "--capture-scope",
        access.capture_scope.as_deref().unwrap_or(""),
    ]);
    let newline = if content
        .split_once('\n')
        .is_some_and(|(line, _)| line.ends_with('\r'))
    {
        "\r\n"
    } else {
        "\n"
    };
    let block = format!(
        "{START}{newline}[mcp_servers.memnive]{newline}command = \"memnive\"{newline}enabled = {enabled}{newline}args = {args}{newline}{END}"
    );
    let (result, start) = if let Some(span) = &old_block {
        (
            format!("{}{block}{}", &content[..span.start], &content[span.end..]),
            span.start,
        )
    } else if content.is_empty() {
        (format!("{block}{newline}"), 0)
    } else {
        let ending = if content.ends_with('\n') { newline } else { "" };
        (
            format!("{content}{newline}{block}{ending}"),
            content.len() + newline.len(),
        )
    };
    let updated = toml::parse_edit(
        &result,
        "The existing mcp_servers configuration prevents adding [mcp_servers.memnive]. Rewrite mcp_servers as TOML tables such as [mcp_servers.other], then retry init.",
        "Rewrite mcp_servers as TOML tables.",
    )
    .map_err(|e| invalid(e.message))?;
    toml::check_block_replacement(
        &before,
        old_block.unwrap_or(0..0),
        &updated,
        start..start + block.len(),
        ".codex/config.toml",
    )
    .map_err(|error| directory_block_edit_error(&error))?;
    Ok(result)
}
fn regular(path: &Path) -> io::Result<Option<String>> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && !meta.file_type().is_symlink() => {
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                if meta.file_attributes() & 0x400 != 0 {
                    return Err(invalid("Expected a regular file."));
                }
            }
            fs::read_to_string(path).map(Some)
        }
        Ok(_) => Err(invalid("Expected a regular settings file.")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn settings_snapshot(path: &Path) -> io::Result<Option<(String, FileState)>> {
    FileState::read(path)?
        .map(|(bytes, state)| {
            let text = String::from_utf8(bytes).map_err(|e| invalid(e.to_string()))?;
            Ok((text, state))
        })
        .transpose()
}

fn stage_memory_settings(path: &Path, content: &str) -> io::Result<tempfile::NamedTempFile> {
    let builder = &mut tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o600));
    }
    let mut temporary = builder.tempfile_in(platform::long_path(path.parent().unwrap())?)?;
    #[cfg(windows)]
    platform::open_private_file(temporary.path(), false)?;
    temporary.write_all(content.as_bytes())?;
    Ok(temporary)
}

pub struct MemorySettings {
    pub path: PathBuf,
    pub configured: bool,
    before: Option<String>,
    original: Option<FileState>,
    written: std::sync::OnceLock<FileState>,
}
impl MemorySettings {
    /// Check ownership before the CLI can create a Scope.
    pub fn prepare(directory: &Path) -> io::Result<Self> {
        crate::release::real_directory(directory)?;
        let folder = directory.join(".codex");
        match crate::release::real_directory(&folder) {
            Ok(()) => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e),
        }
        let path = folder.join("config.toml");
        let (before, original) = settings_snapshot(&path)?.unzip();
        let denied = MemoryAccess {
            read_scopes: vec![],
            write_scopes: vec![],
            write_scope: None,
            capture_scope: None,
        };
        render_memory_settings(before.as_deref().unwrap_or(""), false, &denied)?;
        let configured = directory_block(before.as_deref().unwrap_or(""))?.is_some();
        Ok(Self {
            path,
            configured,
            before,
            original,
            written: Default::default(),
        })
    }
    pub fn write(&self, enabled: bool, access: &MemoryAccess) -> io::Result<()> {
        let content =
            render_memory_settings(self.before.as_deref().unwrap_or(""), enabled, access)?;
        let folder = self.path.parent().unwrap();
        if !folder.exists() {
            let builder = &mut fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o777);
            }
            builder.create(folder)?;
        }
        let state = self.replace_if_current(
            self.before.as_deref(),
            self.original.as_ref(),
            Some(&content),
        )?;
        self.written
            .set(state.expect("written settings file"))
            .map_err(|_| invalid("Settings already written."))
    }

    pub fn restore(&self, enabled: bool, access: &MemoryAccess) -> io::Result<()> {
        let written =
            render_memory_settings(self.before.as_deref().unwrap_or(""), enabled, access)?;
        let state = self
            .written
            .get()
            .ok_or_else(|| invalid("Settings were not written."))?;
        self.replace_if_current(Some(&written), Some(state), self.before.as_deref())
            .map(drop)
    }

    fn replace_if_current(
        &self,
        expected: Option<&str>,
        state: Option<&FileState>,
        content: Option<&str>,
    ) -> io::Result<Option<FileState>> {
        crate::release::real_directory(self.path.parent().expect("settings directory"))?;
        let verify = || {
            let (current, actual) = settings_snapshot(&self.path)?.unzip();
            if current.as_deref() == expected && actual.as_ref() == state {
                Ok(())
            } else {
                Err(invalid(
                    "MCP settings changed during review; run init/uninit again.",
                ))
            }
        };
        verify()?;
        let replacement = if let Some(content) = content {
            let temporary = stage_memory_settings(&self.path, content)?;
            verify()?;
            let replacement =
                FileState::prepare_replacement(temporary.as_file(), self.original.as_ref())?;
            temporary
                .persist(crate::platform::long_path(&self.path)?)
                .map_err(|e| e.error)?;
            Some(replacement)
        } else {
            fs::remove_file(&self.path)?;
            None
        };
        let (current, actual) = settings_snapshot(&self.path)?.unzip();
        if current.as_deref() != content || actual != replacement {
            return Err(io::Error::other("MCP settings could not be verified."));
        }
        Ok(replacement)
    }
}
fn codex_directory_settings(directory: &Path) -> io::Result<Option<(String, FileState)>> {
    for path in [directory.to_owned(), directory.join(".codex")] {
        match crate::release::real_directory(&path) {
            Ok(()) => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        }
    }
    // init recorded the verified directory. If it no longer resolves to
    // itself, an ancestor was replaced by a link into some other directory.
    if self::directory(directory)? != directory {
        return Err(invalid(
            "The recorded directory now resolves to another location.",
        ));
    }
    settings_snapshot(&directory.join(".codex/config.toml"))
}

/// Remove only the directory block, preserving unrelated Codex settings.
pub fn remove_memory_settings(directory: &Path) -> io::Result<()> {
    let Some(snapshot) = codex_directory_settings(directory)? else {
        return Ok(());
    };
    let (before, original) = &snapshot;
    let Some((span, document)) = directory_block(before)? else {
        return Ok(());
    };
    let prefix = &before[..span.start];
    let suffix = &before[span.end..];
    // Strip the separator added before the block. An unterminated end marker
    // indicates that the separator terminated the user's last line.
    let prefix = prefix
        .strip_suffix("\r\n")
        .or_else(|| prefix.strip_suffix('\n'))
        .filter(|original| suffix.is_empty() || original.ends_with('\n'))
        .unwrap_or(prefix);
    let suffix = suffix
        .strip_prefix("\r\n")
        .or_else(|| suffix.strip_prefix('\n'))
        .unwrap_or(suffix);
    let content = format!("{prefix}{suffix}");
    let path = directory.join(".codex/config.toml");
    let retained = toml::parse(&content).map_err(|e| invalid(e.message))?;
    toml::check_block_edit(&document, span, &retained, &path.to_string_lossy())
        .map_err(|error| directory_block_edit_error(&error))?;
    let temporary = stage_memory_settings(&path, &content)?;
    if codex_directory_settings(directory)?.as_ref() != Some(&snapshot) {
        return Err(invalid(
            "MCP settings changed during removal; retry uninstall.",
        ));
    }
    if content.is_empty() {
        fs::remove_file(&path)?;
    } else {
        FileState::prepare_replacement(temporary.as_file(), Some(original))?;
        temporary
            .persist(crate::platform::long_path(&path)?)
            .map_err(|e| e.error)?;
    }
    Ok(())
}

pub fn integrations(home: &Path) -> io::Result<Vec<Value>> {
    let paths = PlatformPaths::for_home(home)?;
    crate::integration::catalog::read(&paths.root.join("integrations.v1.json"))
        .map_err(|error| invalid(error.message))
}

fn stored_settings(paths: &PlatformPaths, name: &str) -> io::Result<Value> {
    let file = match platform::read_private_file(&paths.root.join(name)) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Value::Null),
        Err(e) => return Err(e),
    };
    platform::validate_private_directory(&paths.root)?;
    Ok(serde_json::from_reader(file)?)
}

/// Older releases reject the key itself, even if its entries are false.
pub fn has_work_boundary_setting(paths: &PlatformPaths) -> io::Result<bool> {
    Ok(stored_settings(paths, "config.json")?
        .get("personaWorkBoundary")
        .is_some())
}

/// Inspect persisted creation data without opening a live persona or migrating
/// its database. A receipt can predate the database during an interrupted import.
pub fn has_learning_direction_data(paths: &PlatformPaths) -> io::Result<bool> {
    let root = paths.root.join("personas");
    match platform::validate_private_directory(&root) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        result => result?,
    }
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if entry.file_type()?.is_file() {
            continue;
        }
        let dir = entry.path();
        let Some(receipt) = platform::persona::inspect_creation(&dir, false)? else {
            continue;
        };
        if receipt.instance_id.is_some() {
            return Ok(true);
        }
        if !dir.join("persona.db").try_exists()? {
            continue;
        }
        match psynive_core::SharedPersona::inspect_seed(&dir) {
            Ok(seed) if seed.learning_direction.is_some() => return Ok(true),
            Ok(_) | Err(psynive_core::Error::SeedMissing) => {}
            Err(_) => {
                return Err(io::Error::other(
                    "Cannot verify persona seed compatibility for rollback.",
                ));
            }
        }
    }
    Ok(false)
}

/// Inspect the stored keys because v0.1.1 rejects even empty or null new fields.
pub fn downgrade_blocker(paths: &PlatformPaths) -> io::Result<Option<&'static str>> {
    let config = stored_settings(paths, "config.json")?;
    if ["personaId", "personaLearning", "personaEmbedding"]
        .iter()
        .any(|key| config.get(key).is_some())
    {
        return Ok(Some(
            "Run memnive persona off, then memnive persona learning off <ID> and memnive persona embedding off <ID> for each affected persona. If personaId, personaLearning or personaEmbedding remain, run memnive worker stop, back up config.json and remove those fields.",
        ));
    }
    if config["scopePermissions"]
        .as_object()
        .is_some_and(|scopes| {
            scopes
                .values()
                .any(|scope| scope.get("captureEpoch").is_some())
        })
    {
        return Ok(Some(
            "Run memnive worker stop, back up config.json and remove captureEpoch from scopePermissions.",
        ));
    }
    if stored_settings(paths, "directories.v1.json")?
        .get("codexEnabled")
        .is_some()
    {
        return Ok(Some(
            "Run memnive worker stop, back up directories.v1.json and remove the codexEnabled field. Keep the directories entries and Codex project settings.",
        ));
    }
    if let Ok(records) = integrations(&paths.home) {
        for record in records {
            if record.get("personaSelection").is_some() {
                return Ok(Some(
                    "For each record with personaSelection in integrations.v1.json, run memnive connect remove <agent> before downgrading and memnive install --agent <agent> afterwards.",
                ));
            }
            let managed = &record["managed"];
            if record["adapterId"] == "gemini" && managed.get("hook").is_some() {
                return Ok(Some(
                    "The Gemini hook is unsupported. Run memnive connect update gemini --remove-component hook before downgrading.",
                ));
            }
            if managed["skills"]["files"].as_object().is_some_and(|files| {
                files
                    .keys()
                    .any(|path| path.starts_with("memnive-create-persona/references/"))
            }) {
                return Ok(Some(
                    "For each integration with memnive-create-persona references, run memnive connect update <agent> --remove-component skills before downgrading and add the skills again afterwards.",
                ));
            }
        }
    }
    Ok(None)
}

/// Resolve a managed file for CLI display without reading its contents.
pub fn integration_path(home: &Path, locator: &str) -> io::Result<PathBuf> {
    crate::integration::Files {
        home: home.into(),
        environment: crate::process_environment::read()?,
    }
    .path(locator)
    .map_err(|error| invalid(error.message))
}
/// Check every recorded target against the CLI environment before requesting a mutation.
pub fn integration_recorded_path_error(
    home: &Path,
    record: &Value,
    environment: &BTreeMap<String, String>,
) -> Option<Value> {
    let files = crate::integration::Files {
        home: home.into(),
        environment: environment.clone(),
    };
    crate::integration::check_recorded_paths(&files, record)
        .err()
        .map(|error| error.envelope(uuid::Uuid::now_v7()))
}

/// Plan an integration operation as a dry run, without starting a Worker or
/// creating local storage. Changes carry the absolute path of their file.
pub async fn integration_plan(
    paths: &PlatformPaths,
    operation: &str,
    mut input: Value,
    environment: &BTreeMap<String, String>,
) -> io::Result<Value> {
    input["dryRun"] = json!(true);
    let files = crate::integration::Files {
        home: paths.home.clone(),
        environment: environment.clone(),
    };
    let catalog = paths.root.join("integrations.v1.json");
    let mut reply = run_integration(files.clone(), &catalog, operation, input).await?;
    if reply["ok"] == true
        && let Some(changes) = reply
            .pointer_mut("/value/changePlan/changes")
            .and_then(Value::as_array_mut)
    {
        for change in changes {
            let locator = change["locator"].as_str().unwrap();
            change["path"] = if locator == "claude-mcp:user:memnive" {
                json!(locator)
            } else {
                json!(
                    files
                        .path(locator)
                        .map_err(|error| invalid(error.message))?
                )
            };
        }
    }
    Ok(reply)
}

async fn run_integration(
    files: integration::Files,
    catalog: &Path,
    operation: &str,
    input: Value,
) -> io::Result<Value> {
    let (records, catalog_before) =
        integration::catalog::snapshot(catalog).map_err(|error| invalid(error.message))?;
    let (_sender, signal) = tokio::sync::watch::channel(false);
    let reply = integration::run(
        integration::Input {
            operation: operation.into(),
            request: uuid::Uuid::now_v7(),
            input,
            records,
            catalog_before,
            catalog: catalog.into(),
            files,
            now: 0,
        },
        signal,
    )
    .await;
    Ok(reply)
}

/// Files identified by installer ownership, fixed before confirmation.
pub struct UninstallFiles {
    pub root: PathBuf,
    pub removals: Vec<PathBuf>,
    pub user_path: Option<PathBuf>,
    pub codex_directories: Vec<PathBuf>,
    pub retained: Vec<String>,
    home: PathBuf,
    owned: Vec<PathBuf>,
    shortcut: (crate::shortcut::Shortcut, Vec<PathBuf>),
    shim_before: Option<String>,
    receipt_before: Option<String>,
    cargo_receipts: Option<(String, String, Vec<&'static str>)>,
    integrations_before: Vec<Value>,
    location_before: Option<String>,
    directory_before: Option<platform::DirectorySnapshot>,
    runtime: crate::release::Paths,
}

/// Owns the same recoverable installer lock as runtime changes.
pub struct LockedUninstall<'a> {
    plan: &'a UninstallFiles,
    _lock: platform::WorkerLease,
    moved: Vec<(PathBuf, PathBuf)>,
}

fn cargo_install(home: &Path) -> io::Result<Option<(String, String, Vec<&'static str>)>> {
    let root = home.join(".cargo");
    let mut packages = Vec::new();
    for package in ["memnive", "memnive-desktop"] {
        let binary = format!("{package}{}", std::env::consts::EXE_SUFFIX);
        match fs::symlink_metadata(root.join("bin").join(&binary)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
            Ok(meta) if meta.is_file() && !meta.file_type().is_symlink() => {
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    if meta.file_attributes() & 0x400 != 0 {
                        return Err(invalid(
                            "Cargo-installed binary must not be a reparse point.",
                        ));
                    }
                }
            }
            Ok(_) => return Err(invalid("Cargo-installed binary must be a regular file.")),
        }
        packages.push(package);
    }
    if packages.is_empty() {
        return Ok(None);
    }
    crate::release::ancestors(home, &root.join("bin"))?;
    let missing = || invalid("Cargo installation ownership could not be verified.");
    let toml = regular(&root.join(".crates.toml"))?.ok_or_else(missing)?;
    let json = regular(&root.join(".crates2.json"))?.ok_or_else(missing)?;
    let receipt: Value = serde_json::from_str(&json).map_err(|_| missing())?;
    for package in &packages {
        let binary = format!("{package}{}", std::env::consts::EXE_SUFFIX);
        if !receipt["installs"].as_object().is_some_and(|installs| {
            installs.iter().any(|(name, install)| {
                name.starts_with(&format!("{package} "))
                    && install["bins"]
                        .as_array()
                        .is_some_and(|bins| bins.iter().any(|bin| bin.as_str() == Some(&binary)))
            })
        }) {
            return Err(missing());
        }
    }
    Ok(Some((toml, json, packages)))
}

impl UninstallFiles {
    pub fn plan(home: &Path, env: &BTreeMap<String, String>, purge: bool) -> io::Result<Self> {
        let paths = PlatformPaths::for_home(home)?;
        let location_before = paths.location_snapshot()?;
        let root = paths.root;
        let directory_before = platform::DirectorySnapshot::capture(&root)?;
        let runtime = crate::release::Paths::new(home, env)?;
        let native = runtime.uninstall_files()?;
        #[cfg(windows)]
        let user_path = runtime
            .shim
            .parent()
            .filter(|dir| {
                // Installing with an explicit home leaves the user's PATH alone too.
                native.is_some()
                    && !crate::release::explicit_home()
                    && !matches!(crate::user_path::contains(dir), Ok(false))
            })
            .map(Path::to_owned);
        #[cfg(not(windows))]
        let user_path = None;
        let receipt_before = regular(&runtime.receipt)?;
        let (mut owned, shim_before) = if let Some(native) = native {
            let crate::release::CommandFile::File(text) = native.command;
            (native.files, Some(text))
        } else {
            match fs::symlink_metadata(&runtime.shim) {
                Ok(_) => {
                    return Err(invalid(
                        "Refusing to remove a memnive command not owned by this installation.",
                    ));
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                Err(e) => return Err(e),
            }
            (Vec::new(), None)
        };
        for path in &owned {
            crate::release::ancestors(home, path.parent().unwrap())?;
        }
        let shortcut = crate::shortcut::Shortcut::new(home, env)?;
        let shortcut_files = shortcut.removals()?;
        owned.extend_from_slice(&shortcut_files);
        let mut removals = owned.clone();
        let cargo_receipts = cargo_install(home)?;
        if let Some((_, _, packages)) = &cargo_receipts {
            for package in packages {
                removals.push(
                    home.join(".cargo/bin")
                        .join(format!("{package}{}", std::env::consts::EXE_SUFFIX)),
                );
            }
        }
        let mut retained = vec![
            "local source checkout".into(),
            "Agent configuration outside Memnive-owned blocks".into(),
        ];
        if purge {
            removals.push(root.clone());
        } else {
            retained.push(root.display().to_string());
        }
        let mut codex_directories = Vec::new();
        for directory in platform::directories::CodexDirectoryStore::for_home(home)?.read()? {
            // A project that can no longer be read safely (say, its .codex was
            // replaced by a link) must not block uninstall. It stays listed, so
            // the removal reports it and keeps it recorded.
            if codex_directory_settings(&directory).map_or(true, |text| {
                text.is_some_and(|(text, _)| {
                    directory_block(&text).map_or(true, |span| span.is_some())
                })
            }) {
                codex_directories.push(directory);
            }
        }
        Ok(Self {
            root,
            removals,
            user_path,
            codex_directories,
            retained,
            home: home.to_owned(),
            owned,
            shortcut: (shortcut, shortcut_files),
            shim_before,
            receipt_before,
            cargo_receipts,
            integrations_before: integrations(home)?,
            location_before,
            directory_before,
            runtime,
        })
    }
    /// The owned Dashboard shortcut files among the removals.
    pub fn shortcut_files(&self) -> &[PathBuf] {
        &self.shortcut.1
    }
    /// Only a reviewed removal containing the current executable needs handoff.
    pub fn contains_executable(&self, executable: &Path) -> bool {
        #[cfg(windows)]
        let executable = fs::canonicalize(executable).unwrap_or_else(|_| executable.to_owned());
        self.removals.iter().any(|path| {
            #[cfg(windows)]
            let path = fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
            executable.starts_with(path)
        })
    }
    pub fn review_sha256(&self) -> String {
        crate::encoding::sha256_hex(crate::canonical::canonical_bytes(&json!({
            "root":self.root,"directory":self.directory_before,"location":self.location_before,"removals":self.removals,"userPath":self.user_path,"retained":self.retained,"codexDirectories":self.codex_directories,
            "receipt":self.receipt_before,"shim":self.shim_before,"cargo":self.cargo_receipts,"integrations":self.integrations_before
        })))
    }
    pub fn same_location(&self, other: &Self) -> bool {
        self.root == other.root
            && self.location_before == other.location_before
            && self.directory_before == other.directory_before
    }

    // After staging, keys and the database have moved, so for_home cannot
    // validate a separate location. Check the pinned directory directly.
    pub fn verified_root(&self) -> io::Result<&Path> {
        if self.directory_before.is_some()
            && platform::DirectorySnapshot::capture(&self.root)? != self.directory_before
        {
            return Err(invalid("The data directory changed during review."));
        }
        Ok(self
            .directory_before
            .as_ref()
            .map_or(&self.root, |dir| &dir.path))
    }

    pub fn confirmed_paths(&self) -> io::Result<PlatformPaths> {
        let paths = PlatformPaths::for_home(&self.home)?;
        if paths.root != self.root || paths.location_snapshot()? != self.location_before {
            return Err(invalid("The data directory changed during review."));
        }
        self.verified_root()?;
        Ok(paths)
    }

    pub fn verify_worker(&self, lease: &platform::WorkerLease) -> io::Result<()> {
        if lease.paths.root != self.root {
            return Err(invalid(
                "The Worker lease belongs to another data directory.",
            ));
        }
        self.confirmed_paths().map(drop)
    }

    pub fn purge_location(&self, paths: &PlatformPaths) -> io::Result<()> {
        paths.purge_location(self.location_before.as_deref())
    }

    /// Acquire before changing Agent settings, stopping the Worker, or deleting files.
    pub fn lock(&self) -> io::Result<LockedUninstall<'_>> {
        let lock = self.runtime.lock()?;
        if platform::DirectorySnapshot::capture(&self.root)? != self.directory_before {
            return Err(invalid("The data directory changed during review."));
        }
        Ok(LockedUninstall {
            plan: self,
            _lock: lock,
            moved: Vec::new(),
        })
    }
    fn check_removal(&self, executable: &Path) -> io::Result<()> {
        if cfg!(windows) && self.contains_executable(executable) {
            return Err(invalid(
                "Uninstall must hand off before removing its running executable.",
            ));
        }
        for path in &self.owned {
            crate::release::ancestors(&self.home, path.parent().unwrap())?;
        }
        if self.shortcut.0.removals()? != self.shortcut.1 {
            return Err(invalid(
                "Dashboard shortcut ownership changed during review.",
            ));
        }
        if regular(&self.runtime.receipt)? != self.receipt_before {
            return Err(invalid("Install receipt changed during review."));
        }
        if cargo_install(&self.home)? != self.cargo_receipts {
            return Err(invalid("Cargo installation changed during review."));
        }
        if self.owned.contains(&self.runtime.shim)
            && regular(&self.runtime.shim)? != self.shim_before
        {
            return Err(invalid("Command ownership changed during review."));
        }
        Ok(())
    }
}

impl LockedUninstall<'_> {
    /// Release the installer lock before removing its empty runtime directories.
    pub fn remove_empty_runtime_dirs(self) {
        let data = &self.plan.runtime.data;
        drop(self);
        let _ = fs::remove_dir(data.join("run"));
        let _ = fs::remove_dir(data);
    }

    /// Move the reviewed targets aside before changing any agent settings.
    /// The caller holds the stopped Worker's lease through deletion.
    pub fn stage(&mut self, executable: &Path, purge: bool) -> io::Result<()> {
        self.plan.check_removal(executable)?;
        if self.plan.owned.contains(&self.plan.runtime.versions) {
            self.plan.runtime.check_data_root(&self.plan.root)?;
        }
        self.plan.confirmed_paths()?;
        let mut targets = self.plan.owned.clone();
        // The lease can create a previously absent root. Never stage data
        // that did not have a directory identity at confirmation.
        if purge && let Some(directory) = &self.plan.directory_before {
            let root = &directory.path;
            for (directory, keep) in [(root.clone(), "run"), (root.join("run"), "worker.lock")] {
                crate::release::real_directory(&directory)?;
                for entry in fs::read_dir(&directory)? {
                    let entry = entry?;
                    if entry.file_name() != keep {
                        targets.push(entry.path());
                    }
                }
            }
        }
        self.plan.confirmed_paths()?;
        for source in targets {
            let destination = source.with_file_name(format!(
                "{}.remove-{}",
                source.file_name().unwrap().to_string_lossy(),
                uuid::Uuid::new_v4()
            ));
            match fs::rename(&source, &destination) {
                Ok(()) => self.moved.push((source, destination)),
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                Err(e) => {
                    let message = format!(
                        "Could not move {} aside: {e}. Close agent sessions that use Memnive and retry uninstall.",
                        source.display()
                    );
                    return Err(match self.restore() {
                        Ok(()) => io::Error::new(e.kind(), message),
                        Err(restore_error) => {
                            io::Error::new(e.kind(), format!("{message} {restore_error}"))
                        }
                    });
                }
            }
        }
        Ok(())
    }

    fn restore(&mut self) -> io::Result<()> {
        restore_moved(&mut self.moved)
    }

    /// Run a single cleanup against the CLI environment and the current inventory.
    pub async fn remove_integration(
        &self,
        environment: &BTreeMap<String, String>,
        id: &Value,
        component: Option<&str>,
    ) -> io::Result<Value> {
        let files = integration::Files {
            home: self.plan.home.clone(),
            environment: environment.clone(),
        };
        let original = self.plan.verified_root()?.join("integrations.v1.json");
        let catalog = self
            .moved
            .iter()
            .find(|(source, _)| source == &original)
            .map_or(&original, |(_, destination)| destination);
        let (operation, input) = match component {
            Some(name) => (
                "admin.integration.update",
                json!({"integrationId":id, "action":"remove", "component":name}),
            ),
            None => ("admin.integration.remove", json!({"integrationId":id})),
        };
        run_integration(files, catalog, operation, input).await
    }

    pub fn delete(&mut self) -> io::Result<()> {
        if let Some((_, _, packages)) = &self.plan.cargo_receipts {
            let root = self.plan.home.join(".cargo");
            let result = packages.iter().rev().try_for_each(|package| {
                let retry = format!(
                    "cargo uninstall --root \"{}\" --bin {package} {package}",
                    root.display()
                );
                let output = cargo_command(&std::env::var_os("PATH").unwrap_or_default())
                    .and_then(|mut command| {
                        command
                            .args(["uninstall", "--offline", "--root"])
                            .arg(&root)
                            .args(["--bin", package, package])
                            .output()
                    })
                    .map_err(|e| {
                        io::Error::other(format!("Could not run Cargo: {e}. Retry with {retry}."))
                    })?;
                if !output.status.success() {
                    return Err(io::Error::other(format!(
                        "Cargo uninstall failed: {}. Retry with {retry}.",
                        String::from_utf8_lossy(&output.stderr).trim()
                    )));
                }
                Ok(())
            });
            if let Err(error) = result {
                return Err(match self.restore() {
                    Ok(()) => error,
                    Err(restore_error) => {
                        io::Error::new(error.kind(), format!("{error} {restore_error}"))
                    }
                });
            }
        }
        self.plan.verified_root()?;
        for (source, destination) in &self.moved {
            if source == &self.plan.runtime.versions {
                crate::release::check_runtime_removal(destination, &self.plan.root)?;
            }
        }
        let mut first_error = None;
        self.moved
            .retain(|(_, destination)| match remove_path(destination) {
                Ok(()) => false,
                Err(error) => {
                    first_error.get_or_insert(error);
                    true
                }
            });
        if let Some(error) = first_error {
            let paths = self
                .moved
                .iter()
                .map(|(_, destination)| destination.to_string_lossy())
                .collect::<Vec<_>>()
                .join(", ");
            return Err(io::Error::new(
                error.kind(),
                format!("Could not remove {paths}. First error: {error}"),
            ));
        }
        Ok(())
    }
}

fn restore_moved(moved: &mut Vec<(PathBuf, PathBuf)>) -> io::Result<()> {
    let mut remaining = Vec::new();
    let mut first_error = None;
    for (source, destination) in std::mem::take(moved).into_iter().rev() {
        if let Err(error) = fs::rename(&destination, &source) {
            first_error.get_or_insert(error);
            remaining.push((source, destination));
        }
    }
    remaining.reverse();
    *moved = remaining;
    if let Some(error) = first_error {
        let paths = moved
            .iter()
            .map(|(_, destination)| destination.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        Err(io::Error::new(
            error.kind(),
            format!("Could not restore {paths}. First error: {error}"),
        ))
    } else {
        Ok(())
    }
}
fn remove_path(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() && !m.file_type().is_symlink() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// Capture the authenticated Worker's lifetime before requesting its shutdown.
/// A reused PID must never be mistaken for the process whose final writes we await.
pub struct WorkerExit {
    #[cfg(unix)]
    identity: Option<platform::unix::ProcessIdentity>,
    #[cfg(windows)]
    handle: windows_sys::Win32::Foundation::HANDLE,
}
impl WorkerExit {
    pub fn capture(pid: u32) -> io::Result<Self> {
        if pid == 0 || pid == std::process::id() {
            return Err(invalid("Invalid Worker process identity."));
        }
        #[cfg(unix)]
        {
            let identity = platform::unix::process_identity(pid)?;
            if identity.as_ref().is_some_and(|id| {
                // SAFETY: geteuid only reads the process's effective user identity.
                id.user_id != unsafe { libc::geteuid() }
            }) {
                return Err(invalid("Worker belongs to another user."));
            }
            Ok(Self { identity })
        }
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE};
            // SAFETY: no termination rights are requested; this owns the resulting handle.
            let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
            if handle.is_null() {
                let error = io::Error::last_os_error();
                if error.raw_os_error() != Some(87) {
                    return Err(error);
                }
            }
            Ok(Self { handle })
        }
    }
    pub fn exited(&self) -> io::Result<bool> {
        #[cfg(unix)]
        {
            match &self.identity {
                None => Ok(true),
                Some(identity) => Ok(platform::unix::process_identity(identity.process_id)?
                    .as_ref()
                    != Some(identity)),
            }
        }
        #[cfg(windows)]
        {
            use windows_sys::Win32::{
                Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT},
                System::Threading::WaitForSingleObject,
            };
            if self.handle.is_null() {
                return Ok(true);
            }
            // SAFETY: capture owns a process handle until Drop closes it.
            match unsafe { WaitForSingleObject(self.handle, 0) } {
                WAIT_OBJECT_0 => Ok(true),
                WAIT_TIMEOUT => Ok(false),
                _ => Err(io::Error::last_os_error()),
            }
        }
    }
}
#[cfg(windows)]
impl Drop for WorkerExit {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: capture owns this handle and closes it exactly once.
            unsafe {
                windows_sys::Win32::Foundation::CloseHandle(self.handle);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn integration_plan_preserves_removal_without_a_change_plan() {
        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        platform::ensure_private_directory(&paths.root).unwrap();
        let installed = run_integration(
            integration::Files {
                home: paths.home.clone(),
                environment: BTreeMap::new(),
            },
            &paths.root.join("integrations.v1.json"),
            "admin.integration.add",
            json!({"adapterId":"gemini","components":["mcp"]}),
        )
        .await
        .unwrap();
        assert_eq!(installed["ok"], true, "{installed}");
        let id = &installed["value"]["integrationId"];
        let reply = integration_plan(
            &paths,
            "admin.integration.remove",
            json!({"integrationId":id}),
            &BTreeMap::new(),
        )
        .await
        .unwrap();
        assert_eq!(reply["ok"], true, "{reply}");
        assert_eq!(
            reply["value"],
            json!({"integrationId":id,"status":"planned"})
        );
    }

    const MARKERS_IN_INSTRUCTIONS: &str = "developer_instructions = \"\"\"\r\n# memnive:directory:start\r\nkeep this\r\n# memnive:directory:end\r\n\"\"\"\n";

    #[test]
    fn purge_rejects_another_lease_and_changed_location_after_confirmation() {
        let home = tempfile::tempdir().unwrap();
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let separate = |target: &Path| {
            let (paths, _) = PlatformPaths::for_install(home.path(), Some(target)).unwrap();
            platform::ensure_private_directory(&paths.root).unwrap();
            fs::create_dir_all(paths.root.join("keys")).unwrap();
            fs::create_dir_all(paths.database.parent().unwrap()).unwrap();
            fs::write(&paths.database, []).unwrap();
            paths
        };
        let a = separate(first.path());
        let b = separate(second.path());
        a.save_location().unwrap();
        let plan = UninstallFiles::plan(home.path(), &BTreeMap::new(), true).unwrap();
        let lease = platform::WorkerLease::acquire(&b).unwrap();
        assert!(plan.verify_worker(&lease).is_err());
        let location = home.path().join(".memnive/location.v1.json");
        let mut bytes = fs::read(&location).unwrap();
        bytes.push(b' ');
        fs::write(&location, &bytes).unwrap();
        assert!(plan.confirmed_paths().is_err());
        assert!(plan.purge_location(&a).is_err());
        assert_eq!(fs::read(location).unwrap(), bytes);
        b.save_location().unwrap();
        assert!(plan.confirmed_paths().is_err());
        assert!(plan.purge_location(&a).is_err());
        assert_eq!(PlatformPaths::for_home(home.path()).unwrap().root, b.root);
        assert!(a.database.exists());
        assert!(b.database.exists());
    }

    #[cfg(unix)]
    #[test]
    fn purge_rejects_retargeted_ancestor_and_replaced_directory() {
        use std::os::unix::fs::symlink;
        let home = tempfile::tempdir().unwrap();
        let a = home.path().join("a");
        let b = home.path().join("b");
        let alias = home.path().join("link");
        for parent in [&a, &b] {
            fs::create_dir(parent).unwrap();
            let data = PlatformPaths::for_home(parent).unwrap();
            platform::ensure_private_directory(&data.root).unwrap();
            fs::create_dir(data.root.join("keys")).unwrap();
            fs::create_dir(data.database.parent().unwrap()).unwrap();
            fs::write(&data.database, b"keep").unwrap();
        }
        symlink(&a, &alias).unwrap();
        let (paths, _) = PlatformPaths::for_install(home.path(), Some(&alias)).unwrap();
        paths.save_location().unwrap();
        let plan = UninstallFiles::plan(home.path(), &BTreeMap::new(), true).unwrap();
        let mut locked = plan.lock().unwrap();
        let lease = platform::WorkerLease::acquire(&paths).unwrap();
        fs::remove_file(&alias).unwrap();
        symlink(&b, &alias).unwrap();
        assert_eq!(paths.location_snapshot().unwrap(), plan.location_before);
        assert!(plan.confirmed_paths().is_err());
        assert!(plan.verify_worker(&lease).is_err());
        assert!(locked.stage(Path::new("unused"), true).is_err());
        assert_ne!(
            plan.review_sha256(),
            UninstallFiles::plan(home.path(), &BTreeMap::new(), true)
                .unwrap()
                .review_sha256()
        );
        fs::remove_file(&alias).unwrap();
        symlink(&a, &alias).unwrap();
        drop(lease);
        fs::rename(a.join(".memnive"), a.join("old")).unwrap();
        fs::rename(b.join(".memnive"), a.join(".memnive")).unwrap();
        assert!(plan.confirmed_paths().is_err());
        assert_eq!(fs::read(paths.database).unwrap(), b"keep");
    }

    #[test]
    fn cargo_searches_and_passes_only_absolute_path_entries() {
        let temp = tempfile::tempdir().unwrap();
        let program = temp
            .path()
            .join(format!("cargo{}", std::env::consts::EXE_SUFFIX));
        fs::copy(std::env::current_exe().unwrap(), &program).unwrap();
        let paths = std::env::join_paths([Path::new("."), Path::new(""), temp.path()]).unwrap();
        let command = cargo_command(&paths).unwrap();
        assert_eq!(command.get_program(), program.as_os_str());
        assert_eq!(
            command.get_envs().find(|(k, _)| *k == "PATH").unwrap().1,
            Some(temp.path().as_os_str())
        );
        assert!(cargo_command(".".as_ref()).is_err());
    }

    #[test]
    fn restore_moved_keeps_only_failed_moves_and_restores_the_others() {
        let directory = tempfile::tempdir().unwrap();
        let mut moved = Vec::new();
        for name in ["first", "middle", "last"] {
            let source = directory.path().join(name);
            let destination = directory.path().join(format!("{name}.remove-test"));
            fs::write(&source, name).unwrap();
            fs::rename(&source, &destination).unwrap();
            moved.push((source, destination));
        }
        fs::remove_file(&moved[1].1).unwrap();
        let missing_destination = moved[1].1.clone();

        let error = restore_moved(&mut moved).unwrap_err();

        assert!(directory.path().join("first").exists());
        assert!(!directory.path().join("middle").exists());
        assert!(directory.path().join("last").exists());
        assert_eq!(
            moved,
            [(directory.path().join("middle"), missing_destination.clone())]
        );
        assert!(
            error
                .to_string()
                .contains(&missing_destination.display().to_string())
        );
    }

    #[cfg(unix)]
    #[test]
    fn private_codex_settings_are_private_before_writing_and_after_replacement() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("config.toml");
        fs::write(&path, "secret = true").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let empty = stage_memory_settings(&path, "").unwrap();
        assert_eq!(mode(empty.path()), 0o600);
        fs::remove_file(&path).unwrap();
        let staged = stage_memory_settings(&path, "secret = false").unwrap();
        assert_eq!(mode(staged.path()), 0o600);
        staged.persist(&path).unwrap();
        assert_eq!(mode(&path), 0o600);
    }

    #[cfg(unix)]
    #[test]
    fn settings_reject_identical_text_in_a_replacement_file() {
        let home = tempfile::tempdir().unwrap();
        fs::create_dir(home.path().join(".codex")).unwrap();
        let path = home.path().join(".codex/config.toml");
        fs::write(&path, "secret = true").unwrap();
        let plan = MemorySettings::prepare(home.path()).unwrap();
        fs::rename(&path, path.with_extension("old")).unwrap();
        fs::write(&path, "secret = true").unwrap();
        assert!(plan.write(true, &MemoryAccess::default()).is_err());
        assert_eq!(fs::read_to_string(path).unwrap(), "secret = true");
    }

    #[cfg(unix)]
    #[test]
    fn codex_project_settings_preserve_existing_mode_on_write_and_removal() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        let directory = fs::canonicalize(temp.path()).unwrap();
        fs::create_dir(directory.join(".codex")).unwrap();
        let path = directory.join(".codex/config.toml");
        let original = "model = \"retained\"\n";
        fs::write(&path, original).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        for enabled in [true, false, true] {
            MemorySettings::prepare(&directory)
                .unwrap()
                .write(enabled, &MemoryAccess::default())
                .unwrap();
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o640
            );
        }
        remove_memory_settings(&directory).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o640
        );
    }

    #[cfg(unix)]
    #[test]
    fn codex_project_settings_are_private_on_creation() {
        use std::os::unix::fs::PermissionsExt;

        const UMASK_ENV: &str = "MEMNIVE_TEST_PUBLIC_MODES_UMASK";
        if let Some(mask) = std::env::var_os(UMASK_ENV) {
            let mask = u32::from_str_radix(mask.to_str().unwrap(), 8).unwrap();
            struct RestoreUmask(libc::mode_t);
            impl Drop for RestoreUmask {
                fn drop(&mut self) {
                    // SAFETY: Restore the mask captured from this isolated test process.
                    unsafe { libc::umask(self.0) };
                }
            }
            let process_mask = libc::mode_t::try_from(mask).unwrap();
            // SAFETY: This subprocess runs only this test and restores the original mask below.
            let old_mask = unsafe { libc::umask(process_mask) };
            let _restore_umask = RestoreUmask(old_mask);

            let directory = tempfile::tempdir().unwrap();
            let settings = MemorySettings::prepare(directory.path()).unwrap();
            settings.write(true, &MemoryAccess::default()).unwrap();
            let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(
                (mode(&settings.path), mode(settings.path.parent().unwrap())),
                (0o600 & !mask, 0o777 & !mask)
            );
            return;
        }

        for mask in [0o022, 0o077] {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "host_setup::tests::codex_project_settings_are_private_on_creation",
                ])
                .env(UMASK_ENV, format!("{mask:o}"))
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "umask {mask:o} subprocess failed:\n{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }

    #[test]
    fn codex_settings_preserve_bytes_through_enable_disable_and_removal() {
        let temp = tempfile::tempdir().unwrap();
        let dir = fs::canonicalize(temp.path()).unwrap();
        fs::create_dir(dir.join(".codex")).unwrap();
        let path = dir.join(".codex/config.toml");
        for original in [
            "# user  \r\n\r\n",
            "# user\r\nmodel = 'm'  ",
            "# user  \n\n",
        ] {
            fs::write(&path, original).unwrap();
            for enabled in [true, false] {
                MemorySettings::prepare(&dir)
                    .unwrap()
                    .write(enabled, &MemoryAccess::default())
                    .unwrap();
                let edited = fs::read_to_string(&path).unwrap();
                assert!(edited.starts_with(original));
                assert!(edited.contains(&format!("enabled = {enabled}")));
                if original.contains("\r\n") {
                    assert!(!edited.replace("\r\n", "").contains('\n'));
                }
            }
            remove_memory_settings(&dir).unwrap();
            assert_eq!(fs::read(&path).unwrap(), original.as_bytes());
        }
    }

    #[test]
    fn render_directory_settings_ignores_markers_inside_strings() {
        let access = MemoryAccess::default();
        let managed = render_memory_settings("", true, &access).unwrap();
        let result = render_memory_settings(MARKERS_IN_INSTRUCTIONS, true, &access).unwrap();
        assert_eq!(
            result,
            format!(
                "{MARKERS_IN_INSTRUCTIONS}\r\n{}",
                managed.replace('\n', "\r\n")
            )
        );
        let parsed = crate::integration::toml::parse(&result).unwrap();
        assert!(crate::integration::toml::has_path(
            parsed.as_item(),
            &["mcp_servers", "memnive"],
        ));
    }

    #[test]
    fn remove_directory_settings_ignores_markers_inside_strings() {
        let temporary = tempfile::tempdir().unwrap();
        let directory = fs::canonicalize(temporary.path()).unwrap();
        fs::create_dir(directory.join(".codex")).unwrap();
        let path = directory.join(".codex/config.toml");
        fs::write(&path, MARKERS_IN_INSTRUCTIONS).unwrap();
        remove_memory_settings(&directory).unwrap();
        assert_eq!(fs::read(&path).unwrap(), MARKERS_IN_INSTRUCTIONS.as_bytes());
        assert!(!MemorySettings::prepare(&directory).unwrap().configured);

        let store = platform::directories::CodexDirectoryStore::for_home(&directory).unwrap();
        store.record(&directory).unwrap();
        let plan = UninstallFiles::plan(&directory, &BTreeMap::new(), false).unwrap();
        assert!(plan.codex_directories.is_empty());
    }

    #[test]
    fn update_and_remove_directory_settings_use_only_real_markers() {
        let temporary = tempfile::tempdir().unwrap();
        let directory = fs::canonicalize(temporary.path()).unwrap();
        fs::create_dir(directory.join(".codex")).unwrap();
        let path = directory.join(".codex/config.toml");
        let access = MemoryAccess::default();
        let before = render_memory_settings("", false, &access).unwrap();
        let after = before.replace("enabled = false", "enabled = true");
        fs::write(
            &path,
            format!("{MARKERS_IN_INSTRUCTIONS}{}", before.replace('\n', "\r\n")),
        )
        .unwrap();
        let settings = MemorySettings::prepare(&directory).unwrap();
        assert!(settings.configured);
        settings.write(true, &access).unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            format!("{MARKERS_IN_INSTRUCTIONS}{}", after.replace('\n', "\r\n")),
        );
        remove_memory_settings(&directory).unwrap();
        assert_eq!(fs::read(&path).unwrap(), MARKERS_IN_INSTRUCTIONS.as_bytes());
    }

    const STARTUP_TIMEOUT: &str = "  startup_timeout_sec = 30.0 # keep\r\n";

    #[test]
    fn update_directory_settings_preserves_mcp_settings_after_end_marker() {
        let prefix = "[mcp_servers.github]\ncommand = 'npx'\n";
        let block = render_memory_settings(prefix, true, &MemoryAccess::default()).unwrap();
        let original = format!("{block}{STARTUP_TIMEOUT}");
        let access = MemoryAccess {
            read_scopes: vec!["team".into()],
            ..MemoryAccess::default()
        };
        let updated = render_memory_settings(&original, true, &access).unwrap();
        let expected = render_memory_settings(prefix, true, &access).unwrap();
        assert_ne!(block, expected);
        assert_eq!(updated, format!("{expected}{STARTUP_TIMEOUT}"));
        let parsed = toml::parse(&updated).unwrap();
        let memnive = &parsed.as_item()["mcp_servers"]["memnive"];
        assert_eq!(memnive["enabled"].as_bool(), Some(true));
        assert_eq!(
            memnive["startup_timeout_sec"].as_float().map(f64::to_bits),
            Some(30.0_f64.to_bits()),
        );
    }

    #[test]
    fn update_directory_settings_rejects_reparented_settings() {
        let access = MemoryAccess::default();
        let block = render_memory_settings("[mcp_servers.github]\n", true, &access).unwrap();
        let block = block.replacen(END, &format!("[tui]\n{END}"), 1);
        let text = format!("{block}fullscreen = true\n");
        let error = render_memory_settings(&text, false, &access).unwrap_err();
        assert!(
            error.to_string().contains("into their own table"),
            "{error}"
        );
    }

    #[test]
    fn remove_directory_settings_rejects_reparented_settings() {
        let temporary = tempfile::tempdir().unwrap();
        let directory = fs::canonicalize(temporary.path()).unwrap();
        fs::create_dir(directory.join(".codex")).unwrap();
        let path = directory.join(".codex/config.toml");
        let access = MemoryAccess::default();
        let block = render_memory_settings("[mcp_servers.github]\n", true, &access).unwrap();
        for suffix in ["env = { MODE = 'local' }\n", STARTUP_TIMEOUT] {
            let text = format!("{block}{suffix}");
            fs::write(&path, &text).unwrap();
            let error = remove_memory_settings(&directory).unwrap_err();
            assert!(
                error.to_string().contains("into their own table"),
                "{error}"
            );
            assert_eq!(fs::read(&path).unwrap(), text.as_bytes());
        }
    }

    #[test]
    fn uninstall_review_lists_only_recorded_blocks_and_hashes_the_directories() {
        let home = tempfile::tempdir().unwrap();
        let store = platform::directories::CodexDirectoryStore::for_home(home.path()).unwrap();
        // init records verified directories, which have no links in them.
        let root = fs::canonicalize(home.path()).unwrap();
        let plan = || UninstallFiles::plan(home.path(), &BTreeMap::new(), false).unwrap();
        let before = plan();
        let a = root.join("a");
        let b = root.join("b");
        for directory in [&a, &b] {
            fs::create_dir(directory).unwrap();
            store.record(directory).unwrap();
        }
        MemorySettings::prepare(&a)
            .unwrap()
            .write(false, &MemoryAccess::default())
            .unwrap();
        let reviewed = plan();
        assert_eq!(reviewed.codex_directories, vec![a.clone()]);
        assert_ne!(reviewed.review_sha256(), before.review_sha256());
        fs::remove_dir(&b).unwrap();
        assert_eq!(plan().review_sha256(), reviewed.review_sha256());
        remove_memory_settings(&a).unwrap();
        assert!(plan().codex_directories.is_empty());
    }
    #[test]
    fn remove_directory_settings_keeps_unrelated_text_and_deletes_empty_files() {
        let temporary = tempfile::tempdir().unwrap();
        let directory = fs::canonicalize(temporary.path()).unwrap();
        remove_memory_settings(&directory.join("missing")).unwrap();
        remove_memory_settings(&directory).unwrap();
        fs::create_dir(directory.join(".codex")).unwrap();
        let path = directory.join(".codex/config.toml");
        remove_memory_settings(&directory).unwrap();
        for (before, after) in [
            ("model = \"keep\"\n", ""),
            ("model = \"keep\"\n", "\n\n[other]\nenabled = true\n"),
            ("", "\n[other]\nenabled = true\n"),
            ("model = \"keep\"\n", " \n \t\n[other]\nenabled = true\n"),
            (" \n", "\n\t\n"),
            ("", ""),
        ] {
            let block = render_memory_settings(before, false, &MemoryAccess::default()).unwrap();
            fs::write(&path, format!("{block}{after}")).unwrap();
            remove_memory_settings(&directory).unwrap();
            let retained = format!("{before}{after}");
            assert_eq!(
                regular(&path).unwrap(),
                (!retained.is_empty()).then_some(retained)
            );
        }
        fs::write(&path, "model = \"untouched\"\n").unwrap();
        remove_memory_settings(&directory).unwrap();
        assert_eq!(regular(&path).unwrap().unwrap(), "model = \"untouched\"\n");
    }
    #[test]
    fn remove_directory_settings_rejects_malformed_markers_and_invalid_result() {
        let temporary = tempfile::tempdir().unwrap();
        let directory = fs::canonicalize(temporary.path()).unwrap();
        fs::create_dir(directory.join(".codex")).unwrap();
        let path = directory.join(".codex/config.toml");
        for text in [
            format!("{START}\n"),
            format!("{END}\n"),
            format!("{END}\n{START}\n"),
            format!("{START}\n{START}\n{END}\n"),
            format!("{START}\n{END}\n{END}\n"),
            format!("[broken\n{START}\n{END}\n"),
        ] {
            fs::write(&path, &text).unwrap();
            assert!(remove_memory_settings(&directory).is_err(), "{text}");
            assert_eq!(fs::read_to_string(&path).unwrap(), text);
        }
    }
    #[cfg(unix)]
    #[test]
    fn remove_directory_settings_refuses_symlink_targets() {
        use std::os::unix::fs::symlink;
        let temporary = tempfile::tempdir().unwrap();
        let directory = fs::canonicalize(temporary.path()).unwrap();
        let outside = tempfile::tempdir().unwrap();
        let outside = fs::canonicalize(outside.path()).unwrap();
        let target = outside.join("config.toml");
        let block = render_memory_settings("", true, &MemoryAccess::default()).unwrap();
        fs::write(&target, &block).unwrap();
        symlink(&outside, directory.join(".codex")).unwrap();
        assert!(remove_memory_settings(&directory).is_err());
        fs::remove_file(directory.join(".codex")).unwrap();
        fs::create_dir(directory.join(".codex")).unwrap();
        symlink(&target, directory.join(".codex/config.toml")).unwrap();
        assert!(remove_memory_settings(&directory).is_err());
        assert_eq!(fs::read_to_string(&target).unwrap(), block);
        let alias = directory.join("alias");
        symlink(&outside, &alias).unwrap();
        assert!(remove_memory_settings(&alias).is_err());
        // The recorded project is /parent/project. Replacing /parent with a
        // link must not lead the removal into another project's settings.
        let parent = directory.join("parent");
        let other = outside.join("other");
        fs::create_dir_all(other.join("project/.codex")).unwrap();
        let other_config = other.join("project/.codex/config.toml");
        fs::write(&other_config, &block).unwrap();
        symlink(&other, &parent).unwrap();
        assert!(remove_memory_settings(&parent.join("project")).is_err());
        assert_eq!(fs::read_to_string(&other_config).unwrap(), block);
    }
}
