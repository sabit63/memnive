//! First Hook capture times and the directory settings that determine their inheritance.
use super::{
    PlatformPaths, config,
    directories::{
        CodexDirectoryStore, DirectoryStore, directory_key, lock_file, validate_stored_key,
    },
    read_private_file,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
};

#[cfg(test)]
thread_local! {
    pub(crate) static INTERRUPT_RESTORE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

const FILE: &str = "capture-since.v1.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum CaptureAgent {
    Codex,
    ClaudeCode,
    Agy,
}

impl CaptureAgent {
    pub(crate) fn source(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::ClaudeCode => "claude-code",
            Self::Agy => "agy",
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Stored {
    schema_version: u32,
    entries: Vec<Entry>,
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    agent: CaptureAgent,
    path: String,
    since: String,
}

#[derive(Default)]
pub(crate) struct CaptureSnapshot {
    pub(crate) shared_settings: super::directories::Snapshot,
    directories: BTreeMap<CaptureAgent, BTreeSet<PathBuf>>,
    entries: BTreeMap<CaptureAgent, BTreeMap<PathBuf, DateTime<Utc>>>,
}

impl CaptureSnapshot {
    pub(crate) fn read(home: &Path, agents: &[CaptureAgent]) -> io::Result<Self> {
        let (paths, _lock) = lock(home)?;
        let (snapshot, _) = Self::load(&paths, agents)?;
        Ok(snapshot)
    }

    fn load_shared(&mut self, home: &Path) -> io::Result<BTreeSet<PathBuf>> {
        self.shared_settings = DirectoryStore::for_home(home)?.inventory()?;
        Ok(self
            .shared_settings
            .entries
            .iter()
            .map(|entry| PathBuf::from(&entry.path))
            .collect())
    }

    fn own(&self, agent: CaptureAgent, key: &Path) -> Option<DateTime<Utc>> {
        self.entries.get(&agent)?.get(key).copied()
    }

    fn effective(&self, agent: CaptureAgent, key: &Path) -> Option<DateTime<Utc>> {
        let configured = self.directories.get(&agent)?;
        let nearest = key.ancestors().find(|path| configured.contains(*path))?;
        self.own(agent, nearest)
    }

    pub(crate) fn is_configured(&self, agent: CaptureAgent, key: &Path) -> bool {
        self.directories
            .get(&agent)
            .is_some_and(|dirs| dirs.contains(key))
    }

    pub(crate) fn inherits_directory(
        &self,
        agent: CaptureAgent,
        root_key: &Path,
        row_key: &Path,
    ) -> bool {
        row_key.starts_with(root_key)
            && !row_key
                .ancestors()
                .take_while(|path| *path != root_key)
                .any(|path| self.is_configured(agent, path))
    }

    pub(crate) fn lookup(
        &self,
        agent: CaptureAgent,
        directory: &Path,
    ) -> io::Result<Option<DateTime<Utc>>> {
        if !self.entries.contains_key(&agent) {
            return Ok(None);
        }
        Ok(self.effective(agent, Path::new(&directory_key(directory)?)))
    }

    fn load(paths: &PlatformPaths, agents: &[CaptureAgent]) -> io::Result<(Self, Vec<Entry>)> {
        let mut snapshot = Self::default();
        let entries = match read_private_file(&paths.root.join(FILE)) {
            Ok(mut file) => {
                let mut bytes = Vec::new();
                file.read_to_end(&mut bytes)?;
                let stored: Stored = serde_json::from_slice(&bytes)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                if stored.schema_version != 1 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "Unsupported capture-since schema",
                    ));
                }
                stored.entries
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e),
        };
        for entry in &entries {
            validate_stored_key(&entry.path)?;
            let since = DateTime::parse_from_rfc3339(&entry.since)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            let starts = snapshot.entries.entry(entry.agent).or_default();
            if starts
                .insert(PathBuf::from(&entry.path), since.to_utc())
                .is_some()
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Duplicate capture-since entry",
                ));
            }
        }
        for &agent in agents {
            let directories = match agent {
                CaptureAgent::Codex => CodexDirectoryStore::for_home(&paths.home)?
                    .read()?
                    .iter()
                    .map(|path| directory_key(path).map(PathBuf::from))
                    .collect::<io::Result<_>>()?,
                CaptureAgent::ClaudeCode | CaptureAgent::Agy => {
                    snapshot.load_shared(&paths.home)?
                }
            };
            snapshot.directories.insert(agent, directories);
        }
        Ok((snapshot, entries))
    }
}

fn lock(home: &Path) -> io::Result<(PlatformPaths, File)> {
    let paths = PlatformPaths::for_home(home)?;
    let lock = lock_file(&paths.root, "capture-since.v1.lock")?;
    Ok((paths, lock))
}

/// Hold the lock from the inheritance decision through publication or rollback.
pub struct CaptureUpdate {
    _lock: File,
    root: PathBuf,
    key: String,
    entries: Vec<Entry>,
    missing: Vec<(CaptureAgent, Option<DateTime<Utc>>)>,
}

impl CaptureUpdate {
    pub fn prepare(home: &Path, agents: &[CaptureAgent], key: &str) -> io::Result<Self> {
        validate_stored_key(key)?;
        let (paths, lock) = lock(home)?;
        let (snapshot, entries) = CaptureSnapshot::load(&paths, agents)?;
        let path = Path::new(key);
        let missing = snapshot
            .directories
            .keys()
            .copied()
            .filter(|&agent| snapshot.own(agent, path).is_none())
            .map(|agent| (agent, snapshot.effective(agent, path)))
            .collect();
        Ok(Self {
            _lock: lock,
            root: paths.root,
            key: key.into(),
            entries,
            missing,
        })
    }

    pub fn record(&self, enabled_since: Option<DateTime<Utc>>) -> io::Result<()> {
        let additions: Vec<_> = self
            .missing
            .iter()
            .filter_map(|&(agent, inherited)| {
                Some(Entry {
                    agent,
                    path: self.key.clone(),
                    since: inherited
                        .or(enabled_since)?
                        .to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true),
                })
            })
            .collect();
        write_additions(&self.root, &self.entries, additions)
    }
}

pub(crate) fn capture_agent(record: &serde_json::Value) -> Option<CaptureAgent> {
    if !record["components"].as_array()?.iter().any(|c| c == "hook") {
        return None;
    }
    match record["adapterId"].as_str()? {
        "codex" => Some(CaptureAgent::Codex),
        "claude-code" => Some(CaptureAgent::ClaudeCode),
        "agy" => Some(CaptureAgent::Agy),
        _ => None,
    }
}

pub fn capture_agents(records: &[serde_json::Value]) -> Vec<CaptureAgent> {
    records
        .iter()
        .filter_map(capture_agent)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// Select directories while holding the same lock as init, then publish all starts together.
pub(crate) fn record_matching(
    home: &Path,
    agents: &[CaptureAgent],
    since: DateTime<Utc>,
    matches: impl Fn(&str) -> bool,
) -> io::Result<()> {
    record_matching_with_undo(home, agents, since, matches, None)
}

pub(crate) fn record_matching_with_undo(
    home: &Path,
    agents: &[CaptureAgent],
    since: DateTime<Utc>,
    matches: impl Fn(&str) -> bool,
    replacement: Option<&Path>,
) -> io::Result<()> {
    use crate::directory_settings::{self, EffectiveSettings};
    if agents.is_empty() {
        return Ok(());
    }
    record_starts(home, agents, since, replacement, |agent| match agent {
        CaptureAgent::ClaudeCode | CaptureAgent::Agy => {
            let inventory = DirectoryStore::for_home(home)?.inventory()?;
            Ok(inventory
                .entries
                .into_iter()
                .filter(|entry| {
                    entry.enabled && entry.access.capture_scope.as_deref().is_some_and(&matches)
                })
                .map(|entry| entry.path)
                .collect())
        }
        CaptureAgent::Codex => {
            let directories = CodexDirectoryStore::for_home(home)?.read()?;
            directories
                .into_iter()
                .filter(|dir| {
                    let Ok(EffectiveSettings::Enabled(settings)) =
                        directory_settings::read_project(dir)
                    else {
                        return false;
                    };
                    settings
                        .access
                        .capture_scope
                        .as_deref()
                        .is_some_and(&matches)
                })
                .map(|dir| directory_key(&dir))
                .collect()
        }
    })
}

fn record_starts(
    home: &Path,
    agents: &[CaptureAgent],
    since: DateTime<Utc>,
    replacement: Option<&Path>,
    keys: impl Fn(CaptureAgent) -> io::Result<Vec<String>>,
) -> io::Result<()> {
    let (paths, _lock) = lock(home)?;
    let (snapshot, entries) = CaptureSnapshot::load(&paths, &[])?;
    let mut additions = Vec::new();
    for &agent in agents {
        let mut keys = keys(agent)?;
        keys.sort_unstable();
        keys.dedup();
        for path in keys {
            validate_stored_key(&path)?;
            if snapshot.own(agent, Path::new(&path)).is_none() {
                additions.push(Entry {
                    agent,
                    path,
                    since: since.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true),
                });
            }
        }
    }
    // The replacement journal is already durable. Save only this operation's
    // additions before publishing them, under the same lock as normal writers.
    if let Some(dir) = replacement
        && !additions.is_empty()
    {
        config::write_secure(&dir.join(FILE), &serde_json::to_vec(&additions)?)?;
    }
    write_additions(&paths.root, &entries, additions)?;
    #[cfg(test)]
    if replacement.is_some() && INTERRUPT_RESTORE.take() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    Ok(())
}

/// Replay is safe after either write. Preserve older starts and independent
/// directory updates made since the replacement released the capture lock.
pub(crate) fn rollback_starts(paths: &PlatformPaths, replacement: &Path) -> io::Result<()> {
    let file = match read_private_file(&replacement.join(FILE)) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        result => result?,
    };
    let additions: BTreeSet<Entry> = serde_json::from_reader(file)?;
    let _lock = lock_file(&paths.root, "capture-since.v1.lock")?;
    let (_, mut entries) = CaptureSnapshot::load(paths, &[])?;
    let count = entries.len();
    entries.retain(|entry| !additions.contains(entry));
    if entries.len() == count {
        return Ok(());
    }
    if entries.is_empty() {
        std::fs::remove_file(paths.root.join(FILE))?;
        return super::sync_directory(&paths.root);
    }
    write_additions(&paths.root, &[], entries)
}

fn write_additions(root: &Path, entries: &[Entry], additions: Vec<Entry>) -> io::Result<()> {
    if additions.is_empty() {
        return Ok(());
    }
    let mut bytes = serde_json::to_vec_pretty(&Stored {
        schema_version: 1,
        entries: entries.iter().cloned().chain(additions).collect(),
    })?;
    bytes.push(b'\n');
    config::write_secure(&root.join(FILE), &bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::directories::match_key;
    use memnive_protocol::access::MemoryAccess;
    use serde_json::json;
    use std::fs;

    #[test]
    fn rollback_removes_only_the_replacements_own_starts_even_on_replay() {
        use CaptureAgent::{ClaudeCode, Codex};
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        let paths = PlatformPaths::for_home(home).unwrap();
        let replacement = crate::platform::private_stage(home).unwrap();
        let key = match_key(home).unwrap();
        let child = directory_key(&home.join("child")).unwrap();
        let now = Utc::now();
        record_starts(home, &[Codex], now, None, |_| Ok(vec![key.clone()])).unwrap();
        record_starts(home, &[Codex], now, Some(replacement.path()), |_| {
            Ok(vec![key.clone(), child.clone()])
        })
        .unwrap();
        record_starts(home, &[ClaudeCode], now, None, |_| Ok(vec![child.clone()])).unwrap();
        for _ in 0..2 {
            rollback_starts(&paths, replacement.path()).unwrap();
            let snapshot = CaptureSnapshot::read(home, &[]).unwrap();
            assert_eq!(snapshot.own(Codex, Path::new(&key)), Some(now));
            assert_eq!(snapshot.own(Codex, Path::new(&child)), None);
            assert_eq!(snapshot.own(ClaudeCode, Path::new(&child)), Some(now));
        }
    }

    #[test]
    fn record_starts_adds_only_missing_own_entries() {
        use CaptureAgent::{ClaudeCode, Codex};
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let old = DateTime::from_timestamp_millis(1234).unwrap();
        let now = DateTime::from_timestamp_millis(5678).unwrap();
        record_starts(home, &[Codex], now, None, |_| Ok(Vec::new())).unwrap();
        assert!(!home.join(".memnive").join(FILE).exists());

        let parent = match_key(home).unwrap();
        let child = directory_key(&home.join("child")).unwrap();
        record_starts(home, &[Codex], old, None, |_| Ok(vec![parent.clone()])).unwrap();
        record_starts(home, &[ClaudeCode], old, None, |_| Ok(vec![child.clone()])).unwrap();
        record_starts(home, &[Codex], now, None, |_| {
            Ok(vec![parent.clone(), child.clone(), child.clone()])
        })
        .unwrap();
        let snapshot = CaptureSnapshot::read(home, &[]).unwrap();
        assert_eq!(snapshot.own(Codex, Path::new(&parent)), Some(old));
        assert_eq!(snapshot.own(Codex, Path::new(&child)), Some(now));
        assert_eq!(snapshot.own(ClaudeCode, Path::new(&child)), Some(old));
    }

    #[test]
    fn nearest_configuration_is_agent_specific_even_after_directories_are_deleted() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let parent = home.join("project");
        let child = parent.join("child");
        let nested = child.join("nested");
        fs::create_dir_all(&nested).unwrap();
        let codex = CodexDirectoryStore::for_home(home).unwrap();
        let shared = DirectoryStore::for_home(home).unwrap();
        let agents = &[
            CaptureAgent::Codex,
            CaptureAgent::ClaudeCode,
            CaptureAgent::Agy,
        ];
        let nine = "2000-01-01T09:00:00Z".parse().unwrap();
        let eleven = "2000-01-01T11:00:00Z".parse().unwrap();
        let key = match_key(&parent).unwrap();
        CaptureUpdate::prepare(home, agents, &key)
            .unwrap()
            .record(Some(nine))
            .unwrap();
        codex.record(&parent).unwrap();
        shared
            .upsert(None, &parent, false, &MemoryAccess::default())
            .unwrap();
        codex.record(&child).unwrap();
        let snapshot = CaptureSnapshot::read(home, agents).unwrap();
        assert_eq!(
            snapshot.lookup(CaptureAgent::Codex, &parent).unwrap(),
            Some(nine)
        );
        assert_eq!(snapshot.lookup(CaptureAgent::Codex, &nested).unwrap(), None);
        assert_eq!(
            snapshot.lookup(CaptureAgent::ClaudeCode, &nested).unwrap(),
            Some(nine)
        );
        CaptureUpdate::prepare(home, &[CaptureAgent::Codex], &match_key(&child).unwrap())
            .unwrap()
            .record(Some(eleven))
            .unwrap();
        fs::remove_dir_all(&parent).unwrap();
        assert_eq!(snapshot.lookup(CaptureAgent::Codex, &nested).unwrap(), None);
        let fresh = CaptureSnapshot::read(home, agents).unwrap();
        assert_eq!(
            fresh.lookup(CaptureAgent::Codex, &nested).unwrap(),
            Some(eleven)
        );
        assert_eq!(
            fresh.lookup(CaptureAgent::ClaudeCode, &nested).unwrap(),
            Some(nine)
        );
        assert_eq!(
            fresh.lookup(CaptureAgent::Agy, &nested).unwrap(),
            Some(nine)
        );
        assert_eq!(fresh.lookup(CaptureAgent::Codex, home).unwrap(), None);
    }

    #[test]
    fn malformed_capture_records_are_invalid_data() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let key = match_key(home).unwrap();
        let record = json!({"agent":"codex","path":key,"since":"2000-01-01T09:00:00Z"});
        let path = PlatformPaths::for_home(home).unwrap().root.join(FILE);
        CaptureUpdate::prepare(home, &[CaptureAgent::Codex], &key)
            .unwrap()
            .record(Some(Utc::now()))
            .unwrap();
        let malformed = |field: &str, value: &str| {
            let mut entry = record.clone();
            entry[field] = json!(value);
            json!({"schemaVersion":1,"entries":[entry]})
        };
        for bytes in [
            vec![],
            serde_json::to_vec(&json!({"schemaVersion":2,"entries":[]})).unwrap(),
            serde_json::to_vec(&json!({"schemaVersion":1,"entries":[record, record]})).unwrap(),
            serde_json::to_vec(&malformed("agent", "gemini")).unwrap(),
            serde_json::to_vec(&malformed("path", "relative")).unwrap(),
            serde_json::to_vec(&malformed("since", "invalid")).unwrap(),
        ] {
            fs::write(&path, bytes).unwrap();
            assert_eq!(
                CaptureSnapshot::read(home, &[CaptureAgent::Codex, CaptureAgent::ClaudeCode])
                    .err()
                    .unwrap()
                    .kind(),
                io::ErrorKind::InvalidData
            );
        }
    }
}
