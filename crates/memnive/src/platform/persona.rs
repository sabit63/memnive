//! Resolve a connection's persona against local settings.
use super::{PlatformPaths, config, directories::DirectoryStore};
pub use memnive_protocol::access::PersonaSelection;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{self, Read},
    path::Path,
};

/// Maximum file size before base64 encoding.
pub const MAX_ICON_BYTES: usize = 3 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct PersonaBinding {
    pub persona_id: String,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Reason {
    Active,
    Unselected,
    Disabled,
    Remote,
}

pub struct Status {
    pub selected: Option<String>,
    pub reason: Reason,
    pub(crate) directory_enabled: bool,
    pub source: Source,
    pub directory: Option<String>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Source {
    Connection,
    Directory,
    Home,
}

impl Status {
    /// Whether the directory permits personas, independent of connection overrides.
    pub fn directory_enabled(&self) -> bool {
        self.directory_enabled
    }

    pub fn effective(&self) -> Option<&str> {
        self.selected
            .as_deref()
            .filter(|_| self.reason == Reason::Active)
    }

    pub(crate) fn binding(self) -> Option<PersonaBinding> {
        self.selected
            .filter(|_| self.reason == Reason::Active)
            .map(|persona_id| PersonaBinding { persona_id })
    }
}

pub(crate) const CREATION_FILE: &str = "creation.v1.json";

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Creation {
    // Older receipts predate instance IDs. A new import always gets a fresh ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) instance_id: Option<uuid::Uuid>,
    pub(crate) input_hash: String,
    pub(crate) background_count: usize,
    pub(crate) complete: bool,
}

pub(crate) fn read_creation(dir: &Path) -> io::Result<Option<Creation>> {
    let file = match super::read_private_file(&dir.join(CREATION_FILE)) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    Ok(Some(serde_json::from_reader(file.take(1024))?))
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct UnexpectedEntry {
    pub persona_id: Option<String>,
    pub entry: String,
}

impl std::fmt::Display for UnexpectedEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(id) = &self.persona_id {
            write!(f, "Persona {id}: ")?;
        }
        write!(f, "Unexpected entry {:?}", self.entry)
    }
}
impl std::error::Error for UnexpectedEntry {}

pub(crate) fn unexpected_entry(error: &io::Error) -> Option<&UnexpectedEntry> {
    error.get_ref()?.downcast_ref()
}

pub(crate) fn unexpected(id: Option<&str>, name: &std::ffi::OsStr) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        UnexpectedEntry {
            persona_id: id.map(str::to_owned),
            entry: name.to_string_lossy().into_owned(),
        },
    )
}

// Only call under queue.lock on the live tree. Published backups are immutable.
pub(crate) fn cleanup_temps(dir: &Path) -> io::Result<()> {
    super::validate_private_directory(dir)?;
    let prefix = format!(".{CREATION_FILE}.");
    let mut removed = false;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some((pid, nonce)) = name
            .to_str()
            .and_then(|s| s.strip_prefix(&prefix))
            .and_then(|s| s.strip_suffix(".tmp"))
            .and_then(|s| s.split_once('.'))
        else {
            continue;
        };
        // Match only the decimal PID and lowercase hex emitted by write_secure.
        if pid.parse::<u32>().is_ok_and(|n| n.to_string() == pid)
            && nonce.len() == 16
            && nonce
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            && entry.file_type()?.is_file()
        {
            fs::remove_file(entry.path())?;
            removed = true;
        }
    }
    if removed {
        super::sync_directory(dir)?;
    }
    Ok(())
}

/// Only a completely empty directory can lack a receipt. Validate sidecars
/// before opening SQLite, including those left by an interrupted import.
pub(crate) fn inspect_creation(dir: &Path, live_locked: bool) -> io::Result<Option<Creation>> {
    let damaged = || io::Error::new(io::ErrorKind::InvalidData, "Invalid persona directory");
    if live_locked {
        cleanup_temps(dir)?;
    } else {
        super::validate_private_directory(dir)?;
    }
    let mut empty = true;
    let mut database = false;
    let mut sidecar = false;
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let unexpected_entry = || {
            unexpected(
                dir.file_name().and_then(|id| id.to_str()),
                &entry.file_name(),
            )
        };
        empty = false;
        if !entry.file_type()?.is_file() {
            return Err(unexpected_entry());
        }
        match entry.file_name().to_str() {
            Some(CREATION_FILE) if entry.metadata()?.len() <= 1024 => continue,
            Some("persona.db") => database = true,
            Some("persona.db-wal" | "persona.db-shm" | "persona.db-journal") => sidecar = true,
            _ => return Err(unexpected_entry()),
        }
        super::read_private_sqlite_file(&entry.path())?;
    }
    if empty {
        return Ok(None);
    }
    let receipt = read_creation(dir)?.ok_or_else(damaged)?;
    if !crate::capture::is_digest(&receipt.input_hash) || (sidecar && !database) {
        return Err(damaged());
    }
    Ok(Some(receipt))
}

/// Check the same private creation receipt as the Worker without opening SQLite.
pub(crate) fn check_created(paths: &PlatformPaths, id: &str) -> io::Result<()> {
    let dir = psynive_core::Home::resolve(Some(&paths.root))
        .and_then(|home| home.persona_dir(id))
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "Invalid persona ID"))?;
    super::validate_private_directory(&paths.root.join("personas"))?;
    super::validate_private_directory(&dir)?;
    if read_creation(&dir)?.is_none_or(|state| !state.complete) {
        return Err(io::ErrorKind::NotFound.into());
    }
    super::read_private_sqlite_file(&dir.join("persona.db"))?;
    Ok(())
}

#[cfg(all(unix, feature = "cli"))]
fn create_template_file(path: &Path) -> io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;

    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    // make_in only takes responsibility for cleanup after this callback succeeds.
    if let Err(error) = file
        .metadata()
        .and_then(|meta| super::unix::validate(path, &meta, 0o600, false))
    {
        let message = format!("Cannot verify owner-only template permissions (0600): {error}");
        if let Err(cleanup) = std::fs::remove_file(path) {
            return Err(io::Error::new(
                error.kind(),
                format!("{message}. Failed to remove {}: {cleanup}", path.display()),
            ));
        }
        return Err(io::Error::new(error.kind(), message));
    }
    Ok(file)
}

/// Publish a private template without replacing any existing directory entry.
#[cfg(feature = "cli")]
pub fn write_template(output: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;

    let output = super::long_path(output)?;
    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    #[cfg(windows)]
    let mut file = tempfile::Builder::new().make_in(parent, super::windows::create_private_file)?;
    #[cfg(unix)]
    let mut file = tempfile::Builder::new().make_in(parent, create_template_file)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist_noclobber(output).map_err(|e| e.error)?;
    Ok(())
}

/// Explicit launch arguments take precedence over MEMNIVE_PERSONA.
#[cfg(feature = "cli")]
pub fn connection_selection(
    selection: PersonaSelection,
    environment: Option<&std::ffi::OsStr>,
) -> Result<PersonaSelection, String> {
    let selection = match (selection, environment) {
        (PersonaSelection::Inherit, Some(value)) if value.is_empty() => PersonaSelection::Disabled,
        (PersonaSelection::Inherit, Some(value)) => PersonaSelection::Explicit(
            value
                .to_str()
                .ok_or("MEMNIVE_PERSONA must be UTF-8")?
                .to_owned(),
        ),
        (selection, _) => selection,
    };
    if let PersonaSelection::Explicit(id) = &selection
        && !valid_id(id)
    {
        return Err("Invalid persona ID".into());
    }
    Ok(selection)
}

/// Persona IDs are also used as unquoted arguments in managed Hook commands.
pub fn valid_id(id: &str) -> bool {
    let mut bytes = id.bytes();
    (1..=40).contains(&id.len())
        && bytes
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
}

/// A server owns its database and personas. Only an online client suspends them.
pub fn remote(paths: &PlatformPaths) -> io::Result<bool> {
    Ok(crate::WorkerSettings::read(paths)?.is_some_and(|s| s.is_client()))
}

pub(crate) fn directory_enabled(home: &Path, directory: &Path) -> io::Result<bool> {
    DirectoryStore::for_home(home)?
        .inventory()?
        .enabled(home, directory)
}

pub fn resolve(paths: &PlatformPaths, directory: &Path) -> io::Result<Status> {
    resolve_with_selection(paths, directory, &PersonaSelection::Inherit)
}

pub fn directory_selections(
    paths: &PlatformPaths,
) -> io::Result<std::collections::BTreeMap<String, Option<String>>> {
    Ok(read_config(paths)?.persona_directories)
}

fn config_error(error: config::Error) -> io::Error {
    match error {
        config::Error::Io(error) => error,
        config::Error::Invalid { .. } => {
            io::Error::new(io::ErrorKind::InvalidData, "Invalid config.json")
        }
    }
}

fn read_config(paths: &PlatformPaths) -> io::Result<config::Config> {
    config::read_optional(&paths.root.join("config.json"))
        .map(Option::unwrap_or_default)
        .map_err(config_error)
}

fn missing_local_persona(paths: &PlatformPaths, id: &str) -> bool {
    check_created(paths, id).is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
}

/// An offline terminal only needs to stop its local Worker on leave if a pin may change.
#[cfg(feature = "cli")]
pub fn has_missing_directory_selections(paths: &PlatformPaths) -> io::Result<bool> {
    Ok(directory_selections(paths)?
        .values()
        .flatten()
        .any(|id| missing_local_persona(paths, id)))
}

/// Recheck under the Worker lease before dropping missing pins on leave.
#[cfg(feature = "cli")]
pub fn remove_missing_directory_selections(
    paths: &PlatformPaths,
    _stopped: &super::WorkerLease,
) -> io::Result<()> {
    let mut config = read_config(paths)?;
    let before = config.persona_directories.len();
    config.persona_directories.retain(|_, id| {
        id.as_deref()
            .is_none_or(|id| !missing_local_persona(paths, id))
    });
    if config.persona_directories.len() != before {
        config.revision += 1;
        config::save(&paths.root.join("config.json"), &config).map_err(config_error)?;
    }
    Ok(())
}

fn directory_selection(
    config: &config::Config,
    directory: &Path,
) -> io::Result<Option<(String, Option<String>)>> {
    if config.persona_directories.is_empty() {
        return Ok(None);
    }
    let key = super::directories::match_key(directory)?;
    Ok(Path::new(&key).ancestors().find_map(|ancestor| {
        let (path, id) = config
            .persona_directories
            .get_key_value(ancestor.to_str()?)?;
        Some((path.clone(), id.clone()))
    }))
}

/// The winning setting, before checking whether it can run on this machine.
/// A missing ID means Off for a connection or directory, unselected at home.
struct ResolvedSelection {
    source: Source,
    directory: Option<String>,
    id: Option<String>,
}

impl ResolvedSelection {
    fn resolve(
        paths: &PlatformPaths,
        directory: &Path,
        selection: &PersonaSelection,
    ) -> io::Result<Self> {
        let (source, directory, id) = match selection {
            PersonaSelection::Explicit(id) => (Source::Connection, None, Some(id.clone())),
            PersonaSelection::Disabled => (Source::Connection, None, None),
            PersonaSelection::Inherit => {
                let config = read_config(paths)?;
                match directory_selection(&config, directory)? {
                    Some((path, id)) => (Source::Directory, Some(path), id),
                    None => (Source::Home, None, config.persona_id),
                }
            }
        };
        Ok(Self {
            source,
            directory,
            id,
        })
    }

    fn local_reason(
        &self,
        paths: &PlatformPaths,
        directory_enabled: bool,
        remote: bool,
    ) -> io::Result<Reason> {
        if remote {
            return Ok(Reason::Remote);
        }
        if !directory_enabled {
            return Ok(Reason::Disabled);
        }
        match (&self.source, self.id.as_deref()) {
            (Source::Home, None) => Ok(Reason::Unselected),
            (_, None) => Ok(Reason::Disabled),
            (Source::Directory, Some(id)) if missing_local_persona(paths, id) => {
                Ok(Reason::Disabled)
            }
            _ if paths.discard_stage().try_exists()? => Err(io::Error::other(ArchivalPending)),
            _ => Ok(Reason::Active),
        }
    }
}

/// Callers gate directory access. Only the server can check its IDs and
/// supply the default when no connection or directory setting applies.
pub(crate) fn remote_selection(
    paths: &PlatformPaths,
    directory: &Path,
    selection: &PersonaSelection,
) -> io::Result<PersonaSelection> {
    let resolved = ResolvedSelection::resolve(paths, directory, selection)?;
    Ok(match resolved.source {
        Source::Home => PersonaSelection::Inherit,
        Source::Connection | Source::Directory => resolved
            .id
            .map_or(PersonaSelection::Disabled, PersonaSelection::Explicit),
    })
}

#[derive(Debug)]
pub(crate) struct ArchivalPending;

impl std::fmt::Display for ArchivalPending {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Persona archival is pending")
    }
}

impl std::error::Error for ArchivalPending {}

/// Resolve a connection override against the home and directory settings.
pub fn resolve_with_selection(
    paths: &PlatformPaths,
    directory: &Path,
    selection: &PersonaSelection,
) -> io::Result<Status> {
    let directory_enabled = directory_enabled(&paths.home, directory)?;
    let remote = remote(paths)?;
    let resolved = ResolvedSelection::resolve(paths, directory, selection)?;
    let reason = resolved.local_reason(paths, directory_enabled, remote)?;
    Ok(Status {
        selected: resolved.id,
        reason,
        directory_enabled,
        source: resolved.source,
        directory: resolved.directory,
    })
}

#[cfg(test)]
mod directory_selection_tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn nearest_directory_selection_overrides_home_and_inherits_parent() {
        let home = tempfile::tempdir().unwrap();
        let project = home.path().join("project");
        let nested = project.join("nested");
        fs::create_dir_all(&nested).unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        let root = super::super::directories::match_key(&project).unwrap();
        let child = super::super::directories::match_key(&nested).unwrap();
        let mut config = config::Config {
            persona_id: Some("home".into()),
            ..Default::default()
        };
        config.persona_directories = BTreeMap::from([(root.clone(), Some("parent".into()))]);
        config::save(&paths.root.join("config.json"), &config).unwrap();
        let status = resolve(&paths, &nested).unwrap();
        assert_eq!(status.selected.as_deref(), Some("parent"));
        assert_eq!(status.effective(), None);
        assert_eq!(status.reason, Reason::Disabled);
        assert_eq!(status.source, Source::Directory);
        assert_eq!(status.directory.as_deref(), Some(root.as_str()));

        config.persona_directories.insert(child.clone(), None);
        config::save(&paths.root.join("config.json"), &config).unwrap();
        let status = resolve(&paths, &nested).unwrap();
        assert_eq!(status.effective(), None);
        assert_eq!(status.reason, Reason::Disabled);
        assert_eq!(status.directory.as_deref(), Some(child.as_str()));
        assert_eq!(
            remote_selection(&paths, &nested, &PersonaSelection::Inherit).unwrap(),
            PersonaSelection::Disabled
        );
    }

    #[test]
    fn explicit_connection_selection_precedes_directory_selection() {
        let home = tempfile::tempdir().unwrap();
        let project = home.path().join("project");
        fs::create_dir(&project).unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        let key = super::super::directories::match_key(&project).unwrap();
        let config = config::Config {
            persona_directories: BTreeMap::from([(key, None)]),
            ..Default::default()
        };
        config::save(&paths.root.join("config.json"), &config).unwrap();
        let status = resolve_with_selection(
            &paths,
            &project,
            &PersonaSelection::Explicit("chosen".into()),
        )
        .unwrap();
        assert_eq!(status.selected.as_deref(), Some("chosen"));
        assert_eq!(status.source, Source::Connection);
        let status = resolve_with_selection(&paths, &project, &PersonaSelection::Disabled).unwrap();
        assert_eq!(status.reason, Reason::Disabled);
        assert_eq!(status.source, Source::Connection);
    }

    #[test]
    fn local_and_remote_use_the_same_override_even_when_a_pin_is_missing_locally() {
        use PersonaSelection::{Disabled, Explicit, Inherit};

        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        let key = super::super::directories::match_key(home.path()).unwrap();
        let config = config::Config {
            persona_id: Some("home".into()),
            persona_directories: BTreeMap::from([(key, Some("server-only".into()))]),
            ..Default::default()
        };
        config::save(&paths.root.join("config.json"), &config).unwrap();

        for (input, source, id, reason, wire) in [
            (
                Inherit,
                Source::Directory,
                Some("server-only"),
                Reason::Disabled,
                Explicit("server-only".into()),
            ),
            (
                Disabled,
                Source::Connection,
                None,
                Reason::Disabled,
                Disabled,
            ),
            (
                Explicit("chosen".into()),
                Source::Connection,
                Some("chosen"),
                Reason::Active,
                Explicit("chosen".into()),
            ),
        ] {
            let local = resolve_with_selection(&paths, home.path(), &input).unwrap();
            assert_eq!(local.source, source);
            assert_eq!(local.selected.as_deref(), id);
            assert_eq!(local.reason, reason);
            assert_eq!(remote_selection(&paths, home.path(), &input).unwrap(), wire);
        }
    }

    #[test]
    fn stopped_directories_disable_personas_and_terminals_resolve_server_ids() {
        let home = tempfile::tempdir().unwrap();
        let project = home.path().join("project");
        fs::create_dir(&project).unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        let key = super::super::directories::match_key(&project).unwrap();
        let config = config::Config {
            persona_id: Some("home".into()),
            persona_directories: BTreeMap::from([(key.clone(), Some("pinned".into()))]),
            ..Default::default()
        };
        config::save(&paths.root.join("config.json"), &config).unwrap();
        let status = resolve(&paths, home.path()).unwrap();
        assert_eq!(status.effective(), Some("home"));
        assert_eq!((status.source, status.directory), (Source::Home, None));

        let directories = DirectoryStore::for_home(home.path()).unwrap();
        let revision = directories
            .upsert(None, &project, false, &Default::default())
            .unwrap();
        let status = resolve(&paths, &project).unwrap();
        assert_eq!(status.effective(), None);
        assert_eq!(status.reason, Reason::Disabled);
        directories
            .upsert(Some(&revision), &project, true, &Default::default())
            .unwrap();
        let status = resolve(&paths, &project).unwrap();
        assert!(status.directory_enabled());
        assert_eq!(status.selected.as_deref(), Some("pinned"));
        assert_eq!(status.effective(), None);

        let terminal = serde_json::from_value(serde_json::json!({"schemaVersion":1,"upstream":{
            "registrationId":uuid::Uuid::now_v7(),"token":"a".repeat(64),"host":"localhost","port":1
        }}))
        .unwrap();
        crate::WorkerSettings::replace(&paths, Some(&terminal)).unwrap();
        let status = resolve(&paths, &project).unwrap();
        assert_eq!(status.selected.as_deref(), Some("pinned"));
        assert_eq!(status.reason, Reason::Remote);
        assert_eq!(status.effective(), None);
        assert_eq!(
            (status.source, status.directory),
            (Source::Directory, Some(key))
        );
        assert_eq!(
            remote_selection(&paths, home.path(), &PersonaSelection::Inherit).unwrap(),
            PersonaSelection::Inherit
        );
    }
}

#[test]
fn persona_creation_cleanup_preserves_published_temps_and_rejects_links() {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join("mira");
    super::ensure_private_directory(&dir).unwrap();
    let name = ".creation.v1.json.12.0123456789abcdef.tmp";
    let path = dir.join(name);
    fs::write(&path, b"private").unwrap();
    let error = inspect_creation(&dir, false).err().unwrap();
    assert_eq!(unexpected_entry(&error).unwrap().entry, name);
    assert!(path.exists());
    assert!(inspect_creation(&dir, true).unwrap().is_none());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("missing", &path).unwrap();
        assert!(inspect_creation(&dir, true).is_err());
        assert!(path.is_symlink());
    }
}
