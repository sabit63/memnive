use crate::platform::{PlatformPaths, ensure_private_directory};
use memnive_core::{Cancel, Core, Error};
use serde_json::{Value, json};
use std::{fs, io, path::Path, sync::Arc};

/// The storage opened for the lifetime of the Worker dispatcher.
pub(super) enum Storage {
    Available {
        core: Arc<Core>,
        generation: [u8; 16],
    },
    Unavailable {
        kind: &'static str,
    },
    RestorePending,
}

impl Storage {
    pub(super) fn open(paths: &PlatformPaths) -> Self {
        Self::try_open(paths).unwrap_or_else(|error| Self::Unavailable {
            kind: error_kind(&error),
        })
    }

    fn try_open(paths: &PlatformPaths) -> memnive_core::Result<Self> {
        let data = paths.root.join("data");
        ensure_private_directory(&data)?;
        // A restore may have moved the database aside. Opening it here would
        // create an empty database before the restore can be resumed.
        if restore_pending(&data)? {
            return Ok(Self::RestorePending);
        }

        let core = open_core(&paths.database)?;
        let cancel = Cancel::new();
        // Core's lock makes this Worker the only holder, so every unbatched
        // lease left here belongs to a step that did not finish.
        core.release_unbatched_llm_requests(&cancel)?;

        let mut generation = [0; 16];
        getrandom::fill(&mut generation).map_err(io::Error::other)?;
        Ok(Self::Available {
            core: Arc::new(core),
            generation,
        })
    }

    pub(super) fn unavailable_reason(&self) -> Option<&'static str> {
        match self {
            Self::Available { .. } => None,
            Self::RestorePending => Some("RESTORE_PENDING"),
            Self::Unavailable { kind } => Some(unavailable_reason(kind)),
        }
    }
}

fn restore_pending(data: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(data.join("restore-pending.json")) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

pub(super) fn diagnose_existing(paths: &PlatformPaths) -> Value {
    let data = paths.root.join("data");
    let reason = (|| -> io::Result<_> {
        // Installation itself opens Storage to validate a replacement. Only
        // offline diagnostics must refuse both replacement directories here.
        if paths.replacement_pending()? {
            return Ok(Some("RESTORE_PENDING"));
        }
        crate::platform::validate_private_directory(&data)?;
        if restore_pending(&data)? {
            return Ok(Some("RESTORE_PENDING"));
        }
        let metadata = fs::symlink_metadata(&paths.database)?;
        if metadata.is_file() && metadata.len() == 0 {
            // Opening an empty file with Core would initialize a database.
            return Ok(Some("NOT_CORE_DATABASE"));
        }
        Ok(open_core(&paths.database)
            .err()
            .map(|error| unavailable_reason(error_kind(&error))))
    })();
    match reason {
        Ok(reason) => diagnosis(paths, reason),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let mut result = diagnosis(paths, Some("CAPABILITY_UNAVAILABLE"));
            result["checks"][0]["reason"] = json!("DATABASE_NOT_INITIALIZED");
            result["checks"][0]["remediationCommand"] = json!("memnive install");
            result
        }
        Err(_) => diagnosis(paths, Some("INTERNAL")),
    }
}

pub(super) fn storage_state(reason: Option<&'static str>) -> Value {
    match reason {
        Some(reason) => json!({"state":"unavailable","reason":reason}),
        None => json!({"state":"available"}),
    }
}

pub(super) fn database_size(paths: &PlatformPaths) -> io::Result<Option<u64>> {
    match fs::symlink_metadata(&paths.database) {
        Ok(metadata) => Ok(metadata.is_file().then_some(metadata.len())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub(super) fn database_status(
    paths: &PlatformPaths,
    reason: Option<&'static str>,
    size: Option<u64>,
) -> Value {
    let mut result =
        json!({"storage":storage_state(reason),"pathDisplay":paths.database.to_string_lossy()});
    if let Some(size) = size {
        result["sizeBytes"] = json!(size);
    }
    result
}

pub(super) fn diagnosis(paths: &PlatformPaths, reason: Option<&'static str>) -> Value {
    let database = if reason.is_some() {
        json!({"id":"database","state":"error","reason":"DATABASE_USAGE_UNAVAILABLE"})
    } else {
        json!({"id":"database","state":"pass"})
    };
    let mut result = database_status(paths, reason, database_size(paths).unwrap_or_default());
    result["checks"] = json!([database]);
    result
}

fn unavailable_reason(kind: &str) -> &'static str {
    match kind {
        "InUse" => "IN_USE",
        "SchemaMismatch" => "SCHEMA_MISMATCH",
        "NewerDatabase" => "NEWER_DATABASE",
        "NotCoreDatabase" => "NOT_CORE_DATABASE",
        "StaleWal" => "STALE_WAL",
        "Corrupt" => "CORRUPT",
        "SqliteUnsupported" => "CAPABILITY_UNAVAILABLE",
        _ => "INTERNAL",
    }
}

fn open_core(path: &Path) -> memnive_core::Result<Core> {
    const GRACE: std::time::Duration = std::time::Duration::from_secs(2);
    const STEP: std::time::Duration = std::time::Duration::from_millis(50);
    let deadline = std::time::Instant::now() + GRACE;
    loop {
        match Core::open(path) {
            Err(Error::InUse) if std::time::Instant::now() < deadline => std::thread::sleep(STEP),
            result => return result,
        }
    }
}

pub(super) fn error_kind(error: &Error) -> &'static str {
    match error {
        Error::InUse => "InUse",
        Error::SymbolicLink => "SymbolicLink",
        Error::StaleWal => "StaleWal",
        Error::NotCoreDatabase => "NotCoreDatabase",
        Error::SchemaMismatch => "SchemaMismatch",
        Error::NewerDatabase => "NewerDatabase",
        Error::SqliteUnsupported(_) => "SqliteUnsupported",
        Error::Corrupt(_) => "Corrupt",
        Error::Io(_) => "Io",
        Error::Sqlite(_) => "Sqlite",
        Error::Cancelled => "Cancelled",
        Error::UnknownScope => "UnknownScope",
        Error::ScopeConflict => "ScopeConflict",
        Error::Invalid(_) => "Invalid",
        Error::Conflict => "Conflict",
        Error::InvalidCursor => "InvalidCursor",
        Error::CursorExpired => "CursorExpired",
        Error::KnownAtMismatch => "KnownAtMismatch",
        Error::VectorTargetMismatch => "VectorTargetMismatch",
        Error::DestinationExists => "DestinationExists",
        Error::Analysis(_) => "Analysis",
        _ => "Other",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn storage_home() -> (tempfile::TempDir, PlatformPaths) {
        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        ensure_private_directory(&paths.root).unwrap();
        ensure_private_directory(&paths.root.join("data")).unwrap();
        crate::keys::MemoryKeyStore::for_home(home.path())
            .unwrap()
            .ensure_base_keys()
            .unwrap();
        (home, paths)
    }

    const FOREIGN_DATABASE: &[u8] = b"not a Core database";

    #[tokio::test]
    async fn worker_starts_with_non_core_database_and_preserves_the_file() {
        let (home, paths) = storage_home();
        fs::write(&paths.database, FOREIGN_DATABASE).unwrap();

        let worker = crate::Worker::start_initialized(home.path(), None)
            .await
            .unwrap();
        assert_eq!(worker.status().await.unwrap().state, "ready");
        worker.shutdown().await.unwrap();
        assert_eq!(fs::read(&paths.database).unwrap(), FOREIGN_DATABASE);
    }

    #[test]
    fn storage_reports_and_preserves_a_database_from_a_newer_build() {
        let (_home, paths) = storage_home();
        drop(Core::open(&paths.database).unwrap());
        rusqlite::Connection::open(&paths.database)
            .unwrap()
            .pragma_update(None, "user_version", i32::MAX)
            .unwrap();
        let newer = fs::read(&paths.database).unwrap();

        assert!(matches!(
            Storage::open(&paths),
            Storage::Unavailable {
                kind: "NewerDatabase"
            }
        ));
        assert_eq!(
            diagnose_existing(&paths),
            diagnosis(&paths, Some("NEWER_DATABASE"))
        );
        assert_eq!(fs::read(&paths.database).unwrap(), newer);
    }

    #[test]
    fn offline_diagnosis_never_opens_a_replacement_in_progress() {
        let (_home, paths) = storage_home();
        for dir in [
            paths.bundle_replacement(),
            paths.root.join("replacement.v1"),
        ] {
            ensure_private_directory(&dir).unwrap();
            let journal = dir.join("pending.json");
            fs::write(&journal, b"interrupted").unwrap();
            fs::write(&paths.database, []).unwrap();
            assert_eq!(
                diagnose_existing(&paths),
                diagnosis(&paths, Some("RESTORE_PENDING"))
            );
            assert_eq!(fs::read(&journal).unwrap(), b"interrupted");
            assert_eq!(fs::metadata(&paths.database).unwrap().len(), 0);
            fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn offline_diagnosis_checks_existing_core_storage_and_restore_state() {
        let (_home, paths) = storage_home();
        let missing = diagnose_existing(&paths);
        assert_eq!(missing["checks"][0]["reason"], "DATABASE_NOT_INITIALIZED");
        assert_eq!(
            missing["pathDisplay"],
            paths.database.to_string_lossy().as_ref()
        );
        assert!(missing.get("sizeBytes").is_none());
        assert!(!paths.database.exists());

        drop(Core::open(&paths.database).unwrap());
        let available = diagnose_existing(&paths);
        assert_eq!(available, diagnosis(&paths, None));
        assert_eq!(
            available["sizeBytes"],
            fs::metadata(&paths.database).unwrap().len()
        );
        fs::write(&paths.database, FOREIGN_DATABASE).unwrap();
        assert_eq!(
            diagnose_existing(&paths),
            diagnosis(&paths, Some("NOT_CORE_DATABASE"))
        );
        assert_eq!(fs::read(&paths.database).unwrap(), FOREIGN_DATABASE);

        fs::remove_file(&paths.database).unwrap();
        fs::write(paths.root.join("data/restore-pending.json"), b"{}").unwrap();
        assert_eq!(
            diagnose_existing(&paths),
            diagnosis(&paths, Some("RESTORE_PENDING"))
        );
        assert!(!paths.database.exists());
    }

    #[tokio::test]
    async fn worker_starts_during_restore_without_creating_a_database() {
        let (home, paths) = storage_home();
        fs::write(paths.root.join("data/restore-pending.json"), b"{}").unwrap();

        let worker = crate::Worker::start_initialized(home.path(), None)
            .await
            .unwrap();
        assert_eq!(worker.status().await.unwrap().state, "ready");
        assert!(!paths.database.exists());
        worker.shutdown().await.unwrap();
        assert!(!paths.database.exists());
    }
}
