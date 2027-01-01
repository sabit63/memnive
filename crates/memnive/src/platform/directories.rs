//! Memnive-owned directory grants, independent of host configuration and transport.
use super::{
    PlatformPaths, config, ensure_private_directory, read_private_file, sync_directory,
    validate_private_directory,
};
use memnive_protocol::access::MemoryAccess;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File},
    io::{self, Read},
    path::{Component, Path, PathBuf},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirectoryEntry {
    pub path: String,
    pub enabled: bool,
    pub access: MemoryAccess,
    pub updated_at: String,
}

#[derive(Debug, Default)]
pub struct Snapshot {
    pub revision: Option<String>,
    pub entries: Vec<DirectoryEntry>,
    // Codex-only setup must never create, shadow or change shared work grants.
    pub codex_enabled: BTreeMap<String, bool>,
}

impl Snapshot {
    /// Resolve and validate a grant at the revision reviewed by the caller.
    pub fn lookup(&self, directory: &Path) -> io::Result<Option<&DirectoryEntry>> {
        let key = match_key(directory)?;
        let entry = self.lookup_key(Path::new(&key));
        if let Some(entry) = entry {
            entry.access.validate().map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    crate::directory_settings::InvalidDirectoryGrant,
                )
            })?;
        }
        Ok(entry)
    }

    /// The most recent setup at the nearest path determines the stop boundary.
    pub(super) fn enabled(&self, home: &Path, directory: &Path) -> io::Result<bool> {
        self.enabled_key(home, &match_key(directory)?)
    }

    /// Only signed capture records supply a previously resolved absolute path.
    /// Live lookups still require the directory to exist.
    pub(crate) fn delivery_enabled(&self, home: &Path, directory: &str) -> io::Result<bool> {
        #[cfg(windows)]
        let normalized = normalize_windows_match_key(directory);
        #[cfg(windows)]
        let key = normalized.as_str();
        #[cfg(unix)]
        let key = directory;
        validate_stored_key(key)?;
        if !self.enabled_key(home, key)? {
            return Ok(false);
        }
        // Settings are stored under the match key. On Windows a record's
        // spelling can name the same directory through an 8.3 name or a
        // mapped drive, which the match key does not keep, so the settings
        // are also read by the key of what still exists.
        if cfg!(windows)
            && let Ok(current) = directory_key(Path::new(directory))
            && current != key
            && !self.enabled_key(home, &current)?
        {
            return Ok(false);
        }
        match match_key(Path::new(directory)) {
            // A path that now resolves elsewhere was replaced by a link.
            Ok(current) => {
                Ok(current == key || super::resolve_directory(Path::new(directory))? == directory)
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(true),
            Err(e) => Err(e),
        }
    }

    fn enabled_key(&self, home: &Path, key: &str) -> io::Result<bool> {
        let registered = CodexDirectoryStore::for_home(home)?.read()?;
        // init records the spelling it was given, which can be an 8.3 name
        // or a mapped drive. The keys below are match keys.
        #[cfg(windows)]
        let registered: Vec<_> = registered
            .iter()
            .map(|dir| {
                PathBuf::from(match_key(dir).unwrap_or_else(|_| {
                    normalize_windows_match_key(dir.to_str().expect("validated path"))
                }))
            })
            .collect();
        for path in Path::new(key).ancestors() {
            let codex = path
                .to_str()
                .and_then(|p| self.codex_enabled.get(p))
                .copied();
            if let Some(entry) = self.entries.iter().find(|e| Path::new(&e.path) == path) {
                entry.access.validate().map_err(invalid)?;
                if codex.is_none()
                    && registered.iter().any(|dir| dir == path)
                    && crate::integration::toml::legacy_directory_enabled(path) == Some(false)
                {
                    return Ok(false);
                }
                return Ok(codex.unwrap_or(entry.enabled));
            }
            if let Some(enabled) = codex {
                return Ok(enabled);
            }
            // A managed v0.1.1 project with no readable block is a stop boundary.
            if registered.iter().any(|dir| dir == path) {
                return Ok(
                    crate::integration::toml::legacy_directory_enabled(path).unwrap_or(false)
                );
            }
        }
        Ok(true)
    }

    pub(crate) fn lookup_key(&self, directory: &Path) -> Option<&DirectoryEntry> {
        directory.ancestors().find_map(|ancestor| {
            self.entries
                .iter()
                .find(|entry| Path::new(&entry.path) == ancestor)
        })
    }
}

pub struct DirectoryStore {
    root: PathBuf,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StoreFile {
    schema_version: u32,
    revision: String,
    directories: Vec<EntryRecord>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    codex_enabled: BTreeMap<String, bool>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct EntryRecord {
    path: String,
    enabled: bool,
    read_scopes: Vec<String>,
    write_scopes: Vec<String>,
    // Always present: null denotes no default. The custom deserializer makes
    // omission an error, unlike serde's usual treatment of Option fields.
    #[serde(deserialize_with = "nullable_scope")]
    default_scope: Option<String>,
    #[serde(
        default,
        deserialize_with = "memnive_protocol::access::optional_string",
        skip_serializing_if = "Option::is_none"
    )]
    capture_scope: Option<String>,
    updated_at: String,
}

fn nullable_scope<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    Option::<String>::deserialize(deserializer)
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

impl DirectoryStore {
    pub fn for_home(home: &Path) -> io::Result<Self> {
        Ok(Self {
            root: PlatformPaths::for_home(home)?.root,
        })
    }

    pub fn path(&self) -> PathBuf {
        self.root.join("directories.v1.json")
    }

    pub fn snapshot(&self) -> io::Result<Snapshot> {
        let snapshot = self.inventory()?;
        for entry in &snapshot.entries {
            entry.access.validate().map_err(invalid)?;
        }
        Ok(snapshot)
    }

    /// Read directory metadata for editing. A stored grant must pass validation before use.
    pub fn inventory(&self) -> io::Result<Snapshot> {
        let mut file = match validate_private_directory(&self.root)
            .and_then(|()| read_private_file(&self.path()))
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(Snapshot::default());
            }
            Err(error) => return Err(error),
        };
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        let stored: StoreFile = serde_json::from_slice(&bytes)
            .map_err(|error| invalid(format!("Invalid directory settings: {error}")))?;
        let revision = uuid::Uuid::parse_str(&stored.revision)
            .map_err(|_| invalid("Directory revision must be a UUIDv7"))?;
        if stored.schema_version != 1
            || revision.get_version() != Some(uuid::Version::SortRand)
            || revision.get_variant() != uuid::Variant::RFC4122
        {
            return Err(invalid("Unsupported directory schema or revision"));
        }
        let mut paths = HashSet::new();
        let mut entries = Vec::with_capacity(stored.directories.len());
        for record in stored.directories {
            validate_stored_key(&record.path)?;
            if !paths.insert(record.path.clone()) {
                return Err(invalid("Duplicate directory path"));
            }
            chrono::DateTime::parse_from_rfc3339(&record.updated_at)
                .map_err(|_| invalid("Directory updatedAt must be RFC3339"))?;
            let access = MemoryAccess {
                read_scopes: record.read_scopes,
                write_scopes: record.write_scopes,
                write_scope: record.default_scope,
                capture_scope: record.capture_scope,
            };
            entries.push(DirectoryEntry {
                path: record.path,
                enabled: record.enabled,
                access,
                updated_at: record.updated_at,
            });
        }
        for path in stored.codex_enabled.keys() {
            validate_stored_key(path)?;
        }
        Ok(Snapshot {
            codex_enabled: stored.codex_enabled,
            revision: Some(stored.revision),
            entries,
        })
    }

    /// Compare the revision and replace the file while holding the dedicated lock.
    /// A stale revision returns WouldBlock with DIRECTORY_REVISION_MISMATCH.
    pub fn upsert(
        &self,
        expected_revision: Option<&str>,
        directory: &Path,
        enabled: bool,
        access: &MemoryAccess,
    ) -> io::Result<String> {
        access
            .validate()
            .map_err(|message| io::Error::new(io::ErrorKind::InvalidInput, message))?;
        self.update(expected_revision, directory, enabled, Some(access))
    }

    /// Record a Codex-only init/uninit without copying its work permissions.
    pub fn set_codex_enabled(
        &self,
        expected_revision: Option<&str>,
        directory: &Path,
        enabled: bool,
    ) -> io::Result<String> {
        self.update(expected_revision, directory, enabled, None)
    }

    fn update(
        &self,
        expected_revision: Option<&str>,
        directory: &Path,
        enabled: bool,
        access: Option<&MemoryAccess>,
    ) -> io::Result<String> {
        let path = match_key(directory)?;
        let _lock = self.lock()?;
        let mut snapshot = self.inventory()?;
        if snapshot.revision.as_deref() != expected_revision {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "DIRECTORY_REVISION_MISMATCH",
            ));
        }
        let Some(access) = access else {
            snapshot.codex_enabled.insert(path, enabled);
            return self.save(snapshot);
        };
        snapshot.codex_enabled.remove(&path);
        let entry = DirectoryEntry {
            path: path.clone(),
            enabled,
            access: access.clone(),
            updated_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        };
        if let Some(existing) = snapshot.entries.iter_mut().find(|entry| entry.path == path) {
            *existing = entry;
        } else {
            snapshot.entries.push(entry);
        }
        self.save(snapshot)
    }

    /// Undo one reviewed entry without overwriting a concurrent directory update.
    /// None removes an entry that was absent before init/uninit.
    pub fn restore_entry(
        &self,
        expected_revision: Option<&str>,
        directory: &Path,
        previous: Option<&DirectoryEntry>,
        previous_codex: Option<bool>,
    ) -> io::Result<String> {
        let key = match_key(directory)?;
        if let Some(entry) = previous {
            if entry.path != key {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Rollback path mismatch",
                ));
            }
            // Rollback restores the exact previous settings, including a rejected grant.
            chrono::DateTime::parse_from_rfc3339(&entry.updated_at)
                .map_err(|error| invalid(error.to_string()))?;
        }
        let _lock = self.lock()?;
        let mut snapshot = self.inventory()?;
        if snapshot.revision.as_deref() != expected_revision {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "DIRECTORY_REVISION_MISMATCH",
            ));
        }
        if let Some(enabled) = previous_codex {
            snapshot.codex_enabled.insert(key.clone(), enabled);
        } else {
            snapshot.codex_enabled.remove(&key);
        }
        if let Some(index) = snapshot.entries.iter().position(|entry| entry.path == key) {
            if let Some(entry) = previous {
                snapshot.entries[index] = entry.clone();
            } else {
                snapshot.entries.remove(index);
            }
        } else if let Some(entry) = previous {
            snapshot.entries.push(entry.clone());
        }
        self.save(snapshot)
    }

    fn save(&self, snapshot: Snapshot) -> io::Result<String> {
        let revision = uuid::Uuid::now_v7().to_string();
        let stored = StoreFile {
            schema_version: 1,
            revision: revision.clone(),
            codex_enabled: snapshot.codex_enabled,
            directories: snapshot
                .entries
                .into_iter()
                .map(|entry| EntryRecord {
                    path: entry.path,
                    enabled: entry.enabled,
                    read_scopes: entry.access.read_scopes,
                    write_scopes: entry.access.write_scopes,
                    default_scope: entry.access.write_scope,
                    capture_scope: entry.access.capture_scope,
                    updated_at: entry.updated_at,
                })
                .collect(),
        };
        let mut bytes = serde_json::to_vec_pretty(&stored)?;
        bytes.push(b'\n');
        config::write_secure(&self.root.join("directories.v1.json"), &bytes)?;
        Ok(revision)
    }

    /// Return only the nearest matching ancestor, including the directory itself.
    pub fn lookup(&self, directory: &Path) -> io::Result<Option<DirectoryEntry>> {
        Ok(self.inventory()?.lookup(directory)?.cloned())
    }

    fn lock(&self) -> io::Result<File> {
        lock_file(&self.root, "directories.v1.lock")
    }
}

pub(super) fn lock_file(root: &Path, name: &str) -> io::Result<File> {
    ensure_private_directory(root)?;
    let path = root.join(name);
    let file = super::open_lock_file(&path)?;
    file.lock()?;
    Ok(file)
}

/// Private inventory of project settings, including disabled directory blocks.
pub struct CodexDirectoryStore {
    root: PathBuf,
}
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CodexDirectories {
    schema_version: u32,
    directories: Vec<PathBuf>,
}
impl CodexDirectoryStore {
    pub fn for_home(home: &Path) -> io::Result<Self> {
        Ok(Self {
            root: PlatformPaths::for_home(home)?.root,
        })
    }
    pub fn read(&self) -> io::Result<Vec<PathBuf>> {
        let mut file = match validate_private_directory(&self.root)
            .and_then(|()| read_private_file(&self.root.join("codex-directories.v1.json")))
        {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        let stored: CodexDirectories =
            serde_json::from_slice(&bytes).map_err(|e| invalid(e.to_string()))?;
        if stored.schema_version != 1 {
            return Err(invalid("Unsupported Codex directory schema"));
        }
        Self::validate(&stored.directories)?;
        Ok(stored.directories)
    }
    fn validate(directories: &[PathBuf]) -> io::Result<()> {
        let mut unique = HashSet::new();
        for path in directories {
            if !path.is_absolute()
                || path.to_str().is_none_or(|s| s.contains('\0'))
                || !unique.insert(path)
            {
                return Err(invalid("Codex directories must be unique absolute paths"));
            }
        }
        Ok(())
    }
    /// `directory` is the verified directory that init and uninit write to, so
    /// the recorded path is the one they use (canonicalize would give Windows a
    /// `\\?\` form that init never produces).
    pub fn record(&self, directory: &Path) -> io::Result<()> {
        self.record_if_new(directory).map(|_| ())
    }

    pub fn record_if_new(&self, directory: &Path) -> io::Result<bool> {
        Self::validate(&[directory.to_owned()])?;
        if !directory.is_dir() {
            return Err(invalid("Codex directory must be a directory"));
        }
        let _lock = lock_file(&self.root, "codex-directories.v1.lock")?;
        let mut directories = self.read()?;
        if !directories.iter().any(|path| path == directory) {
            directories.push(directory.to_owned());
            self.write(&directories)?;
            return Ok(true);
        }
        Ok(false)
    }
    /// Drop only the given directories from the current inventory, so one
    /// that init recorded meanwhile stays recorded.
    pub fn forget(&self, directories: &[PathBuf]) -> io::Result<()> {
        let _lock = lock_file(&self.root, "codex-directories.v1.lock")?;
        let mut current = self.read()?;
        let before = current.len();
        current.retain(|path| !directories.contains(path));
        if current.len() == before {
            return Ok(());
        }
        self.write(&current)
    }
    fn write(&self, directories: &[PathBuf]) -> io::Result<()> {
        let path = self.root.join("codex-directories.v1.json");
        if directories.is_empty() {
            match fs::remove_file(&path) {
                Ok(()) => (),
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                Err(e) => return Err(e),
            }
            sync_directory(&self.root)?;
        } else {
            let mut bytes = serde_json::to_vec_pretty(&CodexDirectories {
                schema_version: 1,
                directories: directories.to_vec(),
            })?;
            bytes.push(b'\n');
            config::write_secure(&path, &bytes)?;
        }
        Ok(())
    }
}

pub(crate) fn validate_stored_key(key: &str) -> io::Result<()> {
    let path = Path::new(key);
    // Entries may outlive their directories; validate the lexical key without
    // requiring every stored directory to still exist.
    let lexical = path.components().collect::<PathBuf>();
    #[cfg(unix)]
    let normalized = lexical.to_str().map(str::to_owned);
    #[cfg(windows)]
    let normalized = lexical.to_str().map(normalize_windows_match_key);
    if !path.is_absolute()
        || key.contains('\0')
        || path
            .components()
            .any(|component| matches!(component, std::path::Component::ParentDir))
        || normalized.as_deref() != Some(key)
    {
        return Err(invalid("Directory path must be an absolute match key"));
    }
    #[cfg(windows)]
    if normalize_windows_match_key(key) != key {
        return Err(invalid("Directory path must be a normalized match key"));
    }
    Ok(())
}

pub fn match_key(directory: &Path) -> io::Result<String> {
    let real = fs::canonicalize(directory)?;
    if !real.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Directory path must refer to a directory",
        ));
    }
    #[cfg(unix)]
    {
        real.to_str()
            .map(str::to_owned)
            .ok_or_else(|| invalid("Directory path must be UTF-8"))
    }
    #[cfg(windows)]
    {
        windows_long_path(&real).map(|path| normalize_windows_match_key(&path))
    }
}

/// Build the stored key for a path that may have been removed since selection.
pub fn match_key_allow_missing(directory: &Path) -> io::Result<String> {
    let key = directory_key(directory)?;
    validate_stored_key(&key)?;
    Ok(key)
}

pub(crate) fn directory_key(path: &Path) -> io::Result<String> {
    for ancestor in path.ancestors() {
        match match_key(ancestor) {
            Ok(key) => {
                let mut directory = PathBuf::from(key);
                for part in path.strip_prefix(ancestor).expect("ancestor").components() {
                    match part {
                        Component::Normal(name) => directory.push(name),
                        Component::ParentDir => {
                            directory.pop();
                        }
                        _ => {}
                    }
                }
                let key = directory
                    .into_os_string()
                    .into_string()
                    .map_err(|_| io::Error::other("Invalid directory"))?;
                #[cfg(windows)]
                let key = key.to_lowercase();
                return Ok(key);
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) => {}
            Err(error) if error.kind() == io::ErrorKind::InvalidInput && ancestor.is_file() => {}
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::other("No directory ancestor"))
}

// Pure Windows permission-key normalization, also tested on Unix. Conversation
// identity deliberately uses a separate, case-preserving implementation.
#[cfg(any(windows, test))]
pub(crate) fn normalize_windows_match_key(path: &str) -> String {
    let path = path.replace('/', "\\").to_lowercase();
    let mut key = if let Some(rest) = path.strip_prefix(r"\\?\unc\") {
        format!(r"\\{rest}")
    } else {
        path.strip_prefix(r"\\?\").unwrap_or(&path).to_owned()
    };
    if !key.ends_with(":\\") {
        key.truncate(key.trim_end_matches('\\').len());
    }
    key
}

/// `path` with every 8.3 name replaced by its long name. Links are kept.
#[cfg(windows)]
pub(crate) fn windows_long_path(path: &Path) -> io::Result<String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetLongPathNameW;
    let input: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut buffer = vec![0u16; 32768];
    // SAFETY: input is NUL-terminated; buffer is writable for its stated length.
    let size =
        unsafe { GetLongPathNameW(input.as_ptr(), buffer.as_mut_ptr(), buffer.len() as u32) };
    if size == 0 {
        return Err(io::Error::last_os_error());
    }
    if size as usize >= buffer.len() {
        return Err(invalid("Directory path is too long"));
    }
    String::from_utf16(&buffer[..size as usize])
        .map_err(|_| invalid("Directory path must be UTF-8"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::sync::{Arc, Barrier};

    fn access(scope: &str) -> MemoryAccess {
        MemoryAccess {
            read_scopes: vec![scope.into(), format!("{scope}-log")],
            write_scopes: vec![scope.into()],
            write_scope: Some(scope.into()),
            capture_scope: Some(format!("{scope}-log")),
        }
    }

    fn fixture() -> (tempfile::TempDir, DirectoryStore, PathBuf) {
        let home = tempfile::tempdir().unwrap();
        let project = home.path().join("project");
        fs::create_dir(&project).unwrap();
        let store = DirectoryStore::for_home(home.path()).unwrap();
        (home, store, project)
    }

    fn save_bytes(store: &DirectoryStore, bytes: &[u8]) {
        config::write_secure(&store.root.join("directories.v1.json"), bytes).unwrap();
    }

    fn stored_value(store: &DirectoryStore) -> Value {
        serde_json::from_slice(&fs::read(store.root.join("directories.v1.json")).unwrap()).unwrap()
    }

    #[test]
    fn uninitialized_reads_do_not_create_a_store() {
        let (_home, store, project) = fixture();
        let snapshot = store.snapshot().unwrap();
        assert!(snapshot.revision.is_none());
        assert!(snapshot.entries.is_empty());
        assert!(store.lookup(&project).unwrap().is_none());
        assert!(!store.root.exists());
        assert!(DirectoryStore::for_home(Path::new("relative")).is_err());
    }

    #[test]
    fn legacy_codex_stop_survives_shared_directory_registration() {
        let (home, store, project) = fixture();
        let project = PathBuf::from(match_key(&project).unwrap());
        let revision = store.upsert(None, &project, true, &access("work")).unwrap();
        fs::create_dir(project.join(".codex")).unwrap();
        fs::write(project.join(".codex/config.toml"),
            "# memnive:directory:start\n[mcp_servers.memnive]\nenabled = false\n# memnive:directory:end\n").unwrap();
        let enabled = || {
            store
                .snapshot()
                .unwrap()
                .enabled(home.path(), &project)
                .unwrap()
        };
        assert!(enabled());
        CodexDirectoryStore::for_home(home.path())
            .unwrap()
            .record(&project)
            .unwrap();
        assert!(!enabled());
        store
            .set_codex_enabled(Some(&revision), &project, true)
            .unwrap();
        assert!(enabled());
    }

    #[test]
    fn codex_override_requires_a_valid_shared_grant_at_the_same_path() {
        let (home, store, project) = fixture();
        let revision = store
            .upsert(None, &project, false, &access("common"))
            .unwrap();
        store
            .set_codex_enabled(Some(&revision), &project, true)
            .unwrap();
        let mut snapshot = store.inventory().unwrap();
        assert!(snapshot.enabled(home.path(), &project).unwrap());
        snapshot.entries[0].access.capture_scope = Some("unreadable".into());
        assert_eq!(
            snapshot.enabled(home.path(), &project).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn nearest_ancestor_wins_and_descendants_inherit() {
        let (_home, store, project) = fixture();
        let child = project.join("child");
        let descendant = child.join("nested");
        let sibling = project.join("sibling");
        let unrelated = project.with_file_name("project-other");
        fs::create_dir_all(&descendant).unwrap();
        fs::create_dir(&sibling).unwrap();
        fs::create_dir(&unrelated).unwrap();
        let revision = store
            .upsert(None, &project, true, &access("parent"))
            .unwrap();
        let revision = store
            .upsert(Some(&revision), &child, false, &access("child"))
            .unwrap();
        let inherited = store.lookup(&descendant).unwrap().unwrap();
        assert_eq!(inherited.path, match_key(&child).unwrap());
        assert!(!inherited.enabled);
        assert_eq!(inherited.access, access("child"));
        assert_eq!(store.lookup(&child).unwrap(), Some(inherited));
        assert_eq!(
            store.lookup(&sibling).unwrap().unwrap().access,
            access("parent")
        );
        assert_eq!(
            store.lookup(&project).unwrap().unwrap().access,
            access("parent")
        );
        assert!(store.lookup(&unrelated).unwrap().is_none());
        store
            .upsert(Some(&revision), &child, true, &access("replacement"))
            .unwrap();
        assert_eq!(store.snapshot().unwrap().entries.len(), 2);
        assert_eq!(
            store.lookup(&descendant).unwrap().unwrap().access,
            access("replacement")
        );
    }

    #[test]
    fn format_round_trips_with_uuidv7_timestamp_and_required_null_default() {
        let (_home, store, project) = fixture();
        let revision = store
            .upsert(None, &project, true, &MemoryAccess::default())
            .unwrap();
        assert_eq!(
            uuid::Uuid::parse_str(&revision).unwrap().get_version(),
            Some(uuid::Version::SortRand)
        );
        let value = stored_value(&store);
        assert_eq!(value["schemaVersion"], 1);
        assert_eq!(value["revision"], revision);
        assert_eq!(value["directories"][0]["defaultScope"], Value::Null);
        let snapshot = store.snapshot().unwrap();
        assert_eq!(snapshot.revision.as_deref(), Some(revision.as_str()));
        assert_eq!(snapshot.entries[0].access, MemoryAccess::default());
        chrono::DateTime::parse_from_rfc3339(&snapshot.entries[0].updated_at).unwrap();
    }

    #[test]
    fn invalid_files_are_errors_and_cannot_be_overwritten() {
        let (_home, store, project) = fixture();
        store
            .upsert(None, &project, true, &access("common"))
            .unwrap();
        let valid = stored_value(&store);
        let mut cases = Vec::new();
        let mut missing = valid.clone();
        missing["directories"][0]
            .as_object_mut()
            .unwrap()
            .remove("defaultScope");
        cases.push(("missing defaultScope".into(), missing));
        for (pointer, replacement) in [
            ("/schemaVersion", json!(2)),
            ("/revision", json!(uuid::Uuid::new_v4().to_string())),
            ("/directories/0/path", json!("relative")),
            (
                "/directories/0/path",
                json!(format!("{}/../other", match_key(&project).unwrap())),
            ),
            ("/directories/0/readScopes", json!(["common", "common"])),
            ("/directories/0/updatedAt", json!("yesterday")),
        ] {
            let mut value = valid.clone();
            *value.pointer_mut(pointer).unwrap() = replacement;
            cases.push((format!("invalid {pointer}"), value));
        }
        let mut value = valid.clone();
        let entry = value["directories"][0].clone();
        value["directories"].as_array_mut().unwrap().push(entry);
        cases.push(("duplicate path".into(), value));
        for (name, value) in cases {
            let bytes = serde_json::to_vec(&value).unwrap();
            save_bytes(&store, &bytes);
            assert_eq!(
                store.snapshot().unwrap_err().kind(),
                io::ErrorKind::InvalidData,
                "{name}"
            );
            assert!(store.lookup(&project).is_err(), "{name}");
            assert!(
                store
                    .upsert(None, &project, false, &MemoryAccess::default())
                    .is_err(),
                "{name}"
            );
            assert_eq!(
                fs::read(store.root.join("directories.v1.json")).unwrap(),
                bytes,
                "{name}"
            );
        }
        for bytes in [b"{".as_slice(), b"\xff", b"", b"{} trailing"] {
            save_bytes(&store, bytes);
            assert_eq!(
                store.snapshot().unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
        }
        // Reject repeated JSON fields as well as duplicate directory entries.
        let duplicate = serde_json::to_string(&valid).unwrap().replacen(
            "\"schemaVersion\":1",
            "\"schemaVersion\":1,\"schemaVersion\":1",
            1,
        );
        save_bytes(&store, duplicate.as_bytes());
        assert!(store.snapshot().is_err());
    }

    #[test]
    fn revision_mismatch_leaves_bytes_unchanged() {
        let (_home, store, project) = fixture();
        let mismatch = store
            .upsert(Some("stale"), &project, true, &access("common"))
            .unwrap_err();
        assert_eq!(mismatch.kind(), io::ErrorKind::WouldBlock);
        assert_eq!(mismatch.to_string(), "DIRECTORY_REVISION_MISMATCH");
        assert!(!store.root.join("directories.v1.json").exists());
        let revision = store
            .upsert(None, &project, true, &access("common"))
            .unwrap();
        let before = fs::read(store.root.join("directories.v1.json")).unwrap();
        for expected in [None, Some("stale")] {
            let error = store
                .upsert(expected, &project, false, &MemoryAccess::default())
                .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
            assert_eq!(error.to_string(), "DIRECTORY_REVISION_MISMATCH");
            assert_eq!(
                fs::read(store.root.join("directories.v1.json")).unwrap(),
                before
            );
        }
        assert_ne!(
            store
                .upsert(Some(&revision), &project, false, &MemoryAccess::default())
                .unwrap(),
            revision
        );
    }

    #[test]
    fn invalid_access_is_rejected_before_writing() {
        let (_home, store, project) = fixture();
        let invalid = MemoryAccess {
            capture_scope: Some("unreadable".into()),
            ..MemoryAccess::default()
        };
        assert_eq!(
            store
                .upsert(None, &project, true, &invalid)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
        assert!(!store.root.exists());
    }

    #[test]
    fn concurrent_upserts_detect_conflicts_and_preserve_both_directories() {
        let (home, store, first) = fixture();
        let second = home.path().join("second");
        fs::create_dir(&second).unwrap();
        let barrier = Arc::new(Barrier::new(2));
        let handles = [first, second].map(|project| {
            let barrier = Arc::clone(&barrier);
            let home = home.path().to_owned();
            std::thread::spawn(move || {
                let store = DirectoryStore::for_home(&home).unwrap();
                let snapshot = store.snapshot().unwrap();
                barrier.wait();
                match store.upsert(
                    snapshot.revision.as_deref(),
                    &project,
                    true,
                    &access("common"),
                ) {
                    Ok(_) => false,
                    Err(error) => {
                        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
                        assert_eq!(error.to_string(), "DIRECTORY_REVISION_MISMATCH");
                        let current = store.snapshot().unwrap();
                        assert_eq!(current.entries.len(), 1);
                        store
                            .upsert(
                                current.revision.as_deref(),
                                &project,
                                true,
                                &access("common"),
                            )
                            .unwrap();
                        true
                    }
                }
            })
        });
        let conflicts = handles
            .into_iter()
            .map(|handle| usize::from(handle.join().unwrap()))
            .sum::<usize>();
        assert_eq!(conflicts, 1);
        let entries = store.snapshot().unwrap().entries;
        assert_eq!(entries.len(), 2);
        assert_ne!(entries[0].path, entries[1].path);
    }

    #[test]
    fn windows_normalization_folds_case_separators_and_verbatim_prefixes() {
        for (left, right) in [
            (r"C:\Users\Example\Project", "c:/users/example/project/"),
            (r"\\?\C:\Users\Example\Project", r"c:\users\example\project"),
            (r"\\?\UNC\SERVER\Share\Project", r"\\server\share\project\"),
            (r"C:\Ärea\PROJECT", r"c:\ärea\project"),
            (r"\\?\C:\", "c:/"),
        ] {
            assert_eq!(
                normalize_windows_match_key(left),
                normalize_windows_match_key(right)
            );
        }
        assert_eq!(normalize_windows_match_key("C:/"), r"c:\");
        assert_eq!(
            normalize_windows_match_key(r"\\?\UNC\Server\Share\"),
            r"\\server\share"
        );
    }

    #[cfg(unix)]
    #[test]
    fn unix_permissions_and_symlink_match_keys() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let (home, store, project) = fixture();
        let alias = home.path().join("alias");
        symlink(&project, &alias).unwrap();
        assert_eq!(match_key(&alias).unwrap(), match_key(&project).unwrap());
        let revision = store.upsert(None, &alias, true, &access("common")).unwrap();
        assert_eq!(
            store.lookup(&project).unwrap().unwrap().path,
            match_key(&project).unwrap()
        );
        store
            .upsert(Some(&revision), &project, false, &MemoryAccess::default())
            .unwrap();
        assert_eq!(store.snapshot().unwrap().entries.len(), 1);
        assert_eq!(
            fs::metadata(&store.root).unwrap().permissions().mode() & 0o777,
            0o700
        );
        for name in ["directories.v1.json", "directories.v1.lock"] {
            assert_eq!(
                fs::metadata(store.root.join(name))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
        assert_eq!(fs::read_dir(&store.root).unwrap().count(), 2);
    }

    #[cfg(unix)]
    #[test]
    fn replacing_a_saved_directory_with_an_enabled_symlink_never_grants_delivery() {
        let (home, store, project) = fixture();
        let key = match_key(&project).unwrap();
        let target = home.path().join("enabled");
        fs::create_dir(&target).unwrap();
        let revision = store
            .upsert(None, &target, true, &access("common"))
            .unwrap();
        let enabled = store.snapshot().unwrap();
        store
            .upsert(Some(&revision), &project, false, &MemoryAccess::default())
            .unwrap();
        fs::rename(&project, home.path().join("moved")).unwrap();
        assert!(enabled.delivery_enabled(home.path(), &key).unwrap());
        std::os::unix::fs::symlink(&target, &project).unwrap();
        let disabled = store.snapshot().unwrap();
        assert!(disabled.enabled(home.path(), &project).unwrap());
        assert!(!disabled.delivery_enabled(home.path(), &key).unwrap());
        assert!(!enabled.delivery_enabled(home.path(), &key).unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn unix_match_key_preserves_canonical_case() {
        let (_home, _store, project) = fixture();
        let mixed = project.join("MixedCase");
        fs::create_dir(&mixed).unwrap();
        let key = match_key(&mixed).unwrap();
        assert!(key.ends_with("/MixedCase"));
        assert_eq!(key, fs::canonicalize(&mixed).unwrap().to_str().unwrap());
    }

    #[cfg(windows)]
    #[test]
    fn windows_differently_cased_paths_match_disabled_entries() {
        let (_home, store, project) = fixture();
        store
            .upsert(None, &project, false, &access("common"))
            .unwrap();
        let upper = PathBuf::from(project.to_str().unwrap().to_uppercase());
        assert_eq!(match_key(&upper).unwrap(), match_key(&project).unwrap());
        assert!(!store.lookup(&upper).unwrap().unwrap().enabled);
    }

    #[cfg(windows)]
    #[test]
    fn windows_short_names_resolve_to_the_same_permission_key() {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::GetShortPathNameW;
        let (_home, store, project) = fixture();
        let long = project.join("Long Directory Name");
        fs::create_dir(&long).unwrap();
        let input: Vec<u16> = long.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut buffer = vec![0u16; 32768];
        // SAFETY: input is NUL-terminated and buffer has the stated capacity.
        let size =
            unsafe { GetShortPathNameW(input.as_ptr(), buffer.as_mut_ptr(), buffer.len() as u32) };
        assert!(size > 0 && (size as usize) < buffer.len());
        let short = PathBuf::from(String::from_utf16(&buffer[..size as usize]).unwrap());
        assert_eq!(match_key(&short).unwrap(), match_key(&long).unwrap());
        store.upsert(None, &long, false, &access("common")).unwrap();
        assert!(!store.lookup(&short).unwrap().unwrap().enabled);
    }

    #[cfg(windows)]
    #[test]
    fn windows_junctions_resolve_to_the_target_permission_key() {
        let (_home, store, project) = fixture();
        let target = project.join("target");
        let child = target.join("child");
        fs::create_dir_all(&child).unwrap();
        let link = project.join("link");
        // A junction needs no privilege, unlike a directory symlink.
        let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap());
        let made = std::process::Command::new(system.join("System32").join("cmd.exe"))
            .args(["/d", "/c", "mklink", "/J"])
            .arg(&link)
            .arg(&target)
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        assert_eq!(match_key(&link).unwrap(), match_key(&target).unwrap());
        store
            .upsert(None, &target, false, &access("common"))
            .unwrap();
        // The entry applies through the junction, and to what lies below it.
        assert!(!store.lookup(&link).unwrap().unwrap().enabled);
        assert!(!store.lookup(&link.join("child")).unwrap().unwrap().enabled);
    }

    #[test]
    fn restore_entry_preserves_previous_contents_or_removes_new_entry() {
        let (_home, store, project) = fixture();
        let first = store.upsert(None, &project, false, &access("old")).unwrap();
        let previous = store.snapshot().unwrap().entries[0].clone();
        let second = store
            .upsert(Some(&first), &project, true, &access("new"))
            .unwrap();
        let restored = store
            .restore_entry(Some(&second), &project, Some(&previous), None)
            .unwrap();
        assert_eq!(store.snapshot().unwrap().entries, vec![previous]);
        let child = project.join("child");
        fs::create_dir(&child).unwrap();
        let changed = store
            .upsert(Some(&restored), &child, true, &access("new"))
            .unwrap();
        store
            .restore_entry(Some(&changed), &child, None, None)
            .unwrap();
        assert_eq!(store.snapshot().unwrap().entries.len(), 1);
        assert!(!store.lookup(&child).unwrap().unwrap().enabled);
    }

    #[test]
    fn restore_entry_rejects_stale_revision_and_mismatched_path() {
        let (_home, store, project) = fixture();
        let first = store.upsert(None, &project, true, &access("old")).unwrap();
        let before = store.snapshot().unwrap().entries[0].clone();
        let second = store
            .upsert(Some(&first), &project, false, &access("new"))
            .unwrap();
        let error = store
            .restore_entry(Some(&first), &project, None, None)
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        assert_eq!(store.snapshot().unwrap().revision, Some(second.clone()));
        let child = project.join("child");
        fs::create_dir(&child).unwrap();
        assert!(
            store
                .restore_entry(Some(&second), &child, Some(&before), None)
                .is_err()
        );
        assert!(!store.lookup(&project).unwrap().unwrap().enabled);
    }

    #[cfg(windows)]
    #[test]
    fn windows_stored_keys_accept_drive_and_unc_roots() {
        for key in [r"c:\", r"\\server\share", r"\\server\share\project"] {
            validate_stored_key(key).unwrap();
        }
        for key in [r"C:\Project", r"c:/project", r"\\?\c:\project"] {
            assert!(validate_stored_key(key).is_err());
        }
    }
}

#[cfg(test)]
mod codex_tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn inventory_records_unique_directories_and_removes_successes() {
        let home = tempfile::tempdir().unwrap();
        let store = CodexDirectoryStore::for_home(home.path()).unwrap();
        assert!(store.read().unwrap().is_empty());
        assert!(!store.root.exists());
        let a = home.path().join("a");
        let b = home.path().join("b");
        fs::create_dir(&a).unwrap();
        fs::create_dir(&b).unwrap();
        assert!(store.record(Path::new("relative")).is_err());
        std::thread::scope(|threads| {
            for directory in [&a, &b, &a] {
                let store = &store;
                threads.spawn(move || store.record(directory).unwrap());
            }
        });
        let mut paths = store.read().unwrap();
        paths.sort();
        assert_eq!(paths, vec![a.clone(), b.clone()]);
        store.forget(std::slice::from_ref(&a)).unwrap();
        assert_eq!(store.read().unwrap(), vec![b.clone()]);
        store.forget(&[home.path().join("unrecorded")]).unwrap();
        assert_eq!(store.read().unwrap(), vec![b.clone()]);
        store.forget(&[b]).unwrap();
        assert!(!store.root.join("codex-directories.v1.json").exists());
    }
    #[test]
    fn inventory_rejects_invalid_documents_without_overwriting() {
        let home = tempfile::tempdir().unwrap();
        let store = CodexDirectoryStore::for_home(home.path()).unwrap();
        store.record(home.path()).unwrap();
        let path = store.root.join("codex-directories.v1.json");
        for value in [
            json!({"schemaVersion":2,"directories":[]}),
            json!({"schemaVersion":1,"directories":["relative"]}),
            json!({"schemaVersion":1,"directories":[home.path(),home.path()]}),
            json!({"schemaVersion":1,"directories":[],"unknown":true}),
            json!({"schemaVersion":1}),
        ] {
            let bytes = serde_json::to_vec(&value).unwrap();
            config::write_secure(&path, &bytes).unwrap();
            assert!(store.read().is_err(), "{value}");
            assert!(store.record(home.path()).is_err());
            assert!(store.forget(&[home.path().to_owned()]).is_err());
            assert_eq!(fs::read(&path).unwrap(), bytes);
        }
    }
}
