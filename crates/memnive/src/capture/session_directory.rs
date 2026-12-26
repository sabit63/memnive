use super::{Store, invalid_record};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, io};

const DOMAIN: &str = "capture-session-directory-v1";
const FILE: &str = "session-directories.json";
const VERSION: u8 = 1;
const SESSION_LIMIT: usize = 256;
const FILE_LIMIT: u64 = 256 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Directories {
    version: u8,
    next: u64,
    sessions: BTreeMap<String, Entry>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    directory: String,
    started_at: i64,
    touched: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub struct SessionDirectory {
    pub directory: String,
    pub started_at: i64,
}

impl Store {
    #[cfg(feature = "mcp")]
    pub(crate) fn has_session_directories(&self) -> io::Result<bool> {
        self.shared.join(FILE).try_exists()
    }

    pub fn record_session_directory(
        &self,
        source: &str,
        session: &str,
        directory: &str,
        now: i64,
    ) -> io::Result<()> {
        let _lock = self.lock()?;
        let key = self.session_digest(DOMAIN, source, session)?;
        let path = self.shared.join(FILE);
        let mut state = match self.read::<Directories>(&path, FILE_LIMIT) {
            Ok(state) if state.version == VERSION => state,
            Err(e) if e.kind() != io::ErrorKind::NotFound && !invalid_record(&e) => return Err(e),
            _ => Directories {
                version: VERSION,
                next: 0,
                sessions: BTreeMap::new(),
            },
        };
        let started_at = match state.sessions.get(&key) {
            Some(entry) if entry.directory == directory => return Ok(()),
            Some(entry) => entry.started_at,
            None => now,
        };
        state.sessions.insert(
            key.clone(),
            Entry {
                directory: directory.to_owned(),
                started_at,
                touched: state.next,
            },
        );
        state.next = state.next.saturating_add(1);
        // Reserve space for the signed envelope and trailing newline.
        while state.sessions.len() > SESSION_LIMIT
            || serde_json::to_vec(&state)?.len() + 128 > FILE_LIMIT as usize
        {
            let oldest = state
                .sessions
                .iter()
                .filter(|(session, _)| *session != &key)
                .min_by_key(|(_, entry)| entry.touched)
                .map(|(session, _)| session.clone());
            let Some(oldest) = oldest else {
                return Err(super::RecordError::FileTooLarge.into());
            };
            state.sessions.remove(&oldest);
        }
        self.write(&path, &state)
    }

    pub fn session_directory(
        &self,
        source: &str,
        session: &str,
    ) -> io::Result<Option<SessionDirectory>> {
        let mut state = match self.read::<Directories>(&self.shared.join(FILE), FILE_LIMIT) {
            Ok(state) if state.version == VERSION => state,
            Ok(_) => return Err(super::RecordError::InvalidFile.into()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let key = self.session_digest(DOMAIN, source, session)?;
        Ok(state.sessions.remove(&key).map(|entry| SessionDirectory {
            directory: entry.directory,
            started_at: entry.started_at,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::{super::Store, Directories, FILE, FILE_LIMIT, SessionDirectory, VERSION};
    use std::fs;

    #[test]
    fn session_directory_is_scoped_and_unchanged_records_are_not_rewritten() {
        let home = tempfile::tempdir().unwrap();
        let store = Store::for_home(home.path()).unwrap();
        let path = store.root.join("session-directories.json");
        assert_eq!(store.session_directory("agy", "one").unwrap(), None);
        assert!(!path.exists());
        store.keys.ensure_base_keys().unwrap();
        store
            .record_session_directory("agy", "one", "/first", 100)
            .unwrap();
        assert_eq!(
            store.session_directory("agy", "one").unwrap(),
            Some(SessionDirectory {
                directory: "/first".into(),
                started_at: 100
            })
        );
        assert_eq!(store.session_directory("other", "one").unwrap(), None);
        assert_eq!(store.session_directory("agy", "two").unwrap(), None);
        let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(old)
            .unwrap();
        store
            .record_session_directory("agy", "one", "/first", 200)
            .unwrap();
        assert_eq!(fs::metadata(path).unwrap().modified().unwrap(), old);
        store
            .record_session_directory("agy", "one", "/second", 300)
            .unwrap();
        assert_eq!(
            store.session_directory("agy", "one").unwrap(),
            Some(SessionDirectory {
                directory: "/second".into(),
                started_at: 100
            })
        );
    }

    #[test]
    fn session_directory_evicts_the_oldest_conversation() {
        let home = tempfile::tempdir().unwrap();
        let store = Store::for_home(home.path()).unwrap();
        store.keys.ensure_base_keys().unwrap();
        for id in 0..=256 {
            store
                .record_session_directory("agy", &id.to_string(), "/project", 1)
                .unwrap();
        }
        assert_eq!(store.session_directory("agy", "0").unwrap(), None);
        for id in ["1", "256"] {
            assert_eq!(
                store
                    .session_directory("agy", id)
                    .unwrap()
                    .map(|entry| entry.directory),
                Some("/project".into())
            );
        }
    }

    #[test]
    fn session_directory_evicts_oldest_until_the_file_fits() {
        let home = tempfile::tempdir().unwrap();
        let store = Store::for_home(home.path()).unwrap();
        store.keys.ensure_base_keys().unwrap();
        let old = "a".repeat(140_000);
        let new = "b".repeat(140_000);
        store
            .record_session_directory("agy", "old", &old, 1)
            .unwrap();
        store
            .record_session_directory("agy", "new", &new, 1)
            .unwrap();
        assert_eq!(store.session_directory("agy", "old").unwrap(), None);
        assert_eq!(
            store
                .session_directory("agy", "new")
                .unwrap()
                .map(|entry| entry.directory),
            Some(new)
        );
    }

    #[test]
    fn oversized_session_directory_keeps_existing_records() {
        let home = tempfile::tempdir().unwrap();
        let store = Store::for_home(home.path()).unwrap();
        store.keys.ensure_base_keys().unwrap();
        store
            .record_session_directory("agy", "existing", "/project", 1)
            .unwrap();
        let oversized = "x".repeat(FILE_LIMIT as usize);
        assert!(
            store
                .record_session_directory("agy", "oversized", &oversized, 1)
                .is_err()
        );
        assert_eq!(
            store
                .session_directory("agy", "existing")
                .unwrap()
                .map(|entry| entry.directory),
            Some("/project".into())
        );
    }

    #[test]
    fn session_directory_rejects_a_different_version() {
        let home = tempfile::tempdir().unwrap();
        let store = Store::for_home(home.path()).unwrap();
        store.keys.ensure_base_keys().unwrap();
        store
            .record_session_directory("agy", "one", "/project", 1)
            .unwrap();
        let path = store.root.join(FILE);
        let mut state: Directories = store.read(&path, FILE_LIMIT).unwrap();
        state.version = VERSION + 1;
        store.write(&path, &state).unwrap();
        assert!(store.session_directory("agy", "one").is_err());
    }
}
