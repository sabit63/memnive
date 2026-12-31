//! Fixed-root, opaque-ID transfers shared by HTTP and the Worker adapter.
use crate::platform;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, BufRead, BufReader},
    path::{Path, PathBuf},
};
use uuid::Uuid;
#[derive(Clone)]
pub(crate) struct Store {
    pub root: PathBuf,
}
impl Store {
    pub fn initialize(&self) -> io::Result<()> {
        platform::ensure_private_directory(&self.root)
    }
    pub fn path(&self, id: &str) -> io::Result<PathBuf> {
        if !crate::contract_validation::dashboard::Contract::StageId.valid(&json!(id)) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "STAGE_ID_INVALID",
            ));
        }
        Ok(self.root.join(format!("{id}.stage")))
    }
    fn validated_path(&self, id: &str) -> io::Result<PathBuf> {
        platform::validate_private_directory(&self.root)?;
        self.path(id)
    }
    pub fn open(&self, id: &str) -> io::Result<fs::File> {
        platform::read_private_file(&self.validated_path(id)?)
    }
    pub fn download(&self, id: &str) -> io::Result<Value> {
        let (size, sha256) = fingerprint(&self.open(id)?)?;
        Ok(
            json!({"schemaVersion":1,"kind":"download","stageId":id,"sizeBytes":size,"sha256":sha256}),
        )
    }
    pub(crate) fn export_tempfile(&self, parent: &Path) -> io::Result<tempfile::NamedTempFile> {
        #[cfg(windows)]
        if parent == self.root {
            return tempfile::Builder::new().make_in(
                platform::long_path(parent)?,
                platform::windows::create_private_file,
            );
        }
        tempfile::NamedTempFile::new_in(parent)
    }
    pub fn reserve(&self) -> io::Result<(String, PathBuf)> {
        self.initialize()?;
        let id = Uuid::new_v4().to_string();
        let path = self.path(&id)?;
        Ok((id, path))
    }
    #[cfg(feature = "dashboard-http")]
    pub fn unlink(&self, id: &str) -> io::Result<()> {
        fs::remove_file(self.validated_path(id)?)
    }
    pub fn remove(&self, id: &str) -> io::Result<()> {
        match fs::remove_file(self.validated_path(id)?) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        }
    }
}

/// The stages returned to one running HTTP or Desktop Dashboard.
#[cfg(feature = "dashboard-client")]
pub(crate) struct OwnedStages {
    pub store: Store,
    ids: std::sync::Mutex<std::collections::HashSet<String>>,
}

#[cfg(feature = "dashboard-client")]
impl OwnedStages {
    pub fn new(root: PathBuf) -> Self {
        Self {
            store: Store { root },
            ids: Default::default(),
        }
    }

    pub fn track(&self, id: &str) {
        let mut ids = self.ids.lock().expect("Dashboard stage tracking lock");
        ids.insert(id.to_owned());
    }

    #[cfg(feature = "dashboard-http")]
    pub fn owns(&self, id: &str) -> bool {
        let ids = self.ids.lock().expect("Dashboard stage tracking lock");
        ids.contains(id)
    }

    pub fn forget(&self, id: &str) {
        let mut ids = self.ids.lock().expect("Dashboard stage tracking lock");
        ids.remove(id);
    }

    pub fn close(&self) {
        let ids = std::mem::take(&mut *self.ids.lock().expect("Dashboard stage tracking lock"));
        for id in ids {
            let _ = self.store.remove(&id);
        }
    }
}

#[cfg(feature = "dashboard-client")]
impl Drop for OwnedStages {
    fn drop(&mut self) {
        self.close();
    }
}

/// Measures the bytes actually read, including when the file is empty.
pub(crate) fn fingerprint(file: &fs::File) -> io::Result<(u64, String)> {
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let mut size = 0;
    let mut hash = Sha256::new();
    loop {
        let chunk = reader.fill_buf()?;
        if chunk.is_empty() {
            break;
        }
        let len = chunk.len();
        size += len as u64;
        hash.update(chunk);
        reader.consume(len);
    }
    Ok((size, crate::encoding::hex(&hash.finalize())))
}

/// Startup-only cleanup; recent downloads survive a Worker restart.
pub(crate) fn cleanup_stages(root: &std::path::Path) -> std::io::Result<()> {
    let store = Store {
        root: root.join("run").join("dashboard"),
    };
    let entries = match std::fs::read_dir(&store.root) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    crate::platform::validate_private_directory(&store.root)?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name.as_encoded_bytes().starts_with(b".tmp")
            && entry.file_type().is_ok_and(|kind| kind.is_file())
        {
            let _ = fs::remove_file(entry.path());
            continue;
        }
        let Some(id) = name.to_str().and_then(|s| s.strip_suffix(".stage")) else {
            continue;
        };
        if store.path(id).is_ok()
            && entry.file_type().is_ok_and(|kind| kind.is_file())
            && entry
                .metadata()
                .and_then(|metadata| metadata.modified())
                .ok()
                .and_then(|modified| modified.elapsed().ok())
                .is_some_and(|age| age >= std::time::Duration::from_hours(1))
        {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    Ok(())
}

#[cfg(test)]
mod cleanup_tests {
    use super::*;

    #[cfg(feature = "dashboard-client")]
    #[test]
    fn dashboard_exit_removes_only_its_own_pending_downloads() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("stages");
        let first = OwnedStages::new(root.clone());
        let second = OwnedStages::new(root);
        let new_stage = || {
            let (id, path) = first.store.reserve().unwrap();
            platform::open_private_file(&path, true).unwrap();
            (id, path)
        };
        let (id, pending) = new_stage();
        first.track(&id);
        let (id, other) = new_stage();
        second.track(&id);
        first.close();
        assert!(!pending.exists());
        assert!(other.exists());
        drop(second);
        assert!(!other.exists());
    }

    #[test]
    fn export_temporary_file_is_private_before_writing_and_after_publication() {
        let home = tempfile::tempdir().unwrap();
        let store = Store {
            root: home.path().join("dashboard"),
        };
        let (id, path) = store.reserve().unwrap();
        let temp = store.export_tempfile(&store.root).unwrap();
        platform::read_private_file(temp.path()).unwrap();
        temp.persist_noclobber(platform::long_path(&path).unwrap())
            .unwrap();
        store.open(&id).unwrap();
    }

    #[test]
    fn cleanup_removes_only_old_dashboard_stages() {
        use std::{
            fs,
            time::{Duration, SystemTime},
        };
        let home = tempfile::tempdir().unwrap();
        let paths = crate::platform::PlatformPaths::for_home(home.path()).unwrap();
        paths.prepare_run_directory().unwrap();
        let store = Store {
            root: paths.root.join("run").join("dashboard"),
        };
        store.initialize().unwrap();
        let old = store.path(&Uuid::new_v4().to_string()).unwrap();
        let partial = store.root.join(".tmp-crashed-export");
        let recent = store.path(&Uuid::new_v4().to_string()).unwrap();
        let unrelated = store.root.join("notes.stage");
        let other_version = store.root.join(format!("{}.stage", Uuid::now_v7()));
        let now = SystemTime::now();
        let old_time = now - Duration::from_secs(3601);
        for path in [&old, &recent, &unrelated, &other_version, &partial] {
            let file = crate::platform::open_private_file(path, true).unwrap();
            if path == &recent {
                file.set_times(fs::FileTimes::new().set_modified(now - Duration::from_secs(3500)))
                    .unwrap();
            } else if path != &partial {
                file.set_times(fs::FileTimes::new().set_modified(old_time))
                    .unwrap();
            }
        }
        let directory = store.path(&Uuid::new_v4().to_string()).unwrap();
        fs::create_dir(&directory).unwrap();
        let outside = home.path().join("outside");
        fs::write(&outside, b"keep").unwrap();
        #[cfg(unix)]
        let link = {
            let link = store.path(&Uuid::new_v4().to_string()).unwrap();
            std::os::unix::fs::symlink(&outside, &link).unwrap();
            link
        };
        cleanup_stages(&paths.root).unwrap();
        assert!(!partial.exists(), "a fresh unfinished export remains");
        assert!(!old.exists(), "abandoned export stage remains");
        for path in [&recent, &unrelated, &other_version, &directory, &outside] {
            assert!(path.exists());
        }
        #[cfg(unix)]
        assert!(link.symlink_metadata().unwrap().file_type().is_symlink());
    }
}
