use super::*;
use std::cell::Cell;

thread_local! {
    static STOP: Cell<Option<usize>> = const { Cell::new(None) };
    static AFTER_COMMIT: Cell<Option<usize>> = const { Cell::new(None) };
}

pub(in crate::worker::dispatcher::backups::bundle) fn interrupt_after_commit(step: usize) {
    AFTER_COMMIT.set(Some(step));
}

pub(super) fn arm_commit_interrupt() {
    if let Some(step) = AFTER_COMMIT.take() {
        STOP.set(Some(step));
    }
}

pub(super) fn interrupt() -> io::Result<()> {
    if let Some(remaining) = STOP.get() {
        STOP.set(remaining.checked_sub(1));
        if remaining == 0 {
            return Err(io::Error::other("simulated crash"));
        }
    }
    Ok(())
}

fn fixture() -> (tempfile::TempDir, PlatformPaths, Journal) {
    let home = tempfile::tempdir().unwrap();
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    let dir = paths.bundle_replacement();
    let new = dir.join("new");
    for path in [
        &paths.root,
        &paths.root.join("data"),
        &paths.root.join("capture"),
        &dir,
        &new,
        &new.join("capture"),
    ] {
        platform::ensure_private_directory(path).unwrap();
    }
    for target in Target::BASE {
        for (path, contents) in [(target.live(&paths), "old"), (target.path(&new), "new")] {
            if matches!(target, Target::Personas | Target::Queue | Target::Linking) {
                platform::ensure_private_directory(&path).unwrap();
                fs::write(path.join("nonempty"), contents).unwrap();
            } else {
                fs::write(path, contents).unwrap();
            }
        }
    }
    let journal = Journal::prepare(&paths, Uuid::now_v7(), None).unwrap();
    (home, paths, journal)
}

fn check(paths: &PlatformPaths, journal: &Journal, committed: bool) {
    let archive = journal.archive(paths);
    for _ in 0..2 {
        crate::capture::Store::recover_switch(paths).unwrap();
        assert!(!paths.bundle_replacement().exists());
        assert_eq!(archive.exists(), committed);
        for target in Target::BASE {
            let read = |path: PathBuf| {
                let path = if path.is_dir() {
                    path.join("nonempty")
                } else {
                    path
                };
                fs::read_to_string(path).unwrap()
            };
            let actual = read(target.live(paths));
            if !committed {
                assert_eq!(actual, "old");
                continue;
            }
            assert_eq!(read(target.path(&archive)), "old");
            match target {
                Target::Epoch => assert_eq!(
                    serde_json::from_str::<Uuid>(&actual).unwrap(),
                    journal.restore_epoch
                ),
                Target::Identity => assert_eq!(
                    serde_json::from_str::<Uuid>(&actual).unwrap(),
                    journal.database_id.unwrap()
                ),
                _ => assert_eq!(actual, "new"),
            }
        }
    }
}

// Stop after pending.json, each move in each direction, open, and committed.
const COMMIT_STEP: usize = 2 + Target::BASE.len() * 2;

#[test]
fn crash_after_each_journal_rename_validation_and_commit() {
    for step in 0..=COMMIT_STEP {
        let (_home, paths, journal) = fixture();
        STOP.set(Some(step));
        assert!(journal.install(&paths, || Ok(())).is_err(), "step {step}");
        assert_eq!(STOP.get(), None);
        check(&paths, &journal, step == COMMIT_STEP);
    }
}

#[test]
fn recovery_can_crash_after_every_rollback_move_archive_and_cleanup() {
    for committed in [false, true] {
        let (_home, paths, journal) = fixture();
        STOP.set(Some(if committed {
            COMMIT_STEP
        } else {
            COMMIT_STEP - 1
        }));
        assert!(journal.install(&paths, || Ok(())).is_err());
        let moves = if committed { 1 } else { Target::BASE.len() * 2 };
        // Every attempt advances exactly one operation, including the two
        // separate removals of pending.json and the transaction directory.
        for step in 0..moves + 2 {
            STOP.set(Some(0));
            let error = crate::capture::Store::recover_switch(&paths).unwrap_err();
            assert_eq!(error.to_string(), "simulated crash", "step {step}");
        }
        check(&paths, &journal, committed);
    }
}

#[cfg(unix)]
#[test]
fn failed_commit_directory_resync_leaves_the_journal_for_restart() {
    let (_home, paths, journal) = fixture();
    let dir = paths.bundle_replacement();
    let hidden = dir.with_extension("hidden");
    interrupt_after_commit(0);
    let result = journal.install_and_recover(
        &paths,
        || Ok(()),
        |error| {
            assert_eq!(error.log_cause.as_deref(), Some("simulated crash"));
            // Make the retry fail after the marker has already been read.
            fs::rename(&dir, &hidden).unwrap();
        },
    );
    fs::rename(hidden, &dir).unwrap();
    let error = result
        .err()
        .expect("a failed resync leaves the outcome uncertain");
    assert_eq!(error.code, "STORAGE_UNAVAILABLE");
    assert_eq!(error.reason, Some("RESTORE_PENDING"));
    assert!(
        error
            .message
            .contains("bundle restore may already have completed")
    );
    assert!(
        error
            .message
            .contains("Restart the Worker and check whether the restore completed")
    );
    assert!(
        error
            .message
            .contains("Do not repeat the restore unless it was rolled back")
    );
    assert!(!error.retryable);
    assert!(dir.join(PENDING).exists());
    assert!(journal.committed(&paths).unwrap());
    check(&paths, &journal, true);
}

#[test]
fn recovery_only_retires_the_incomplete_journal_seen_at_prepare() {
    for legacy in [false, true] {
        let (_home, paths, journal) = fixture();
        assert!(!journal.retire_incomplete);
        journal.install(&paths, || Ok(())).unwrap();
        if legacy {
            let mut value = serde_json::to_value(&journal).unwrap();
            value.as_object_mut().unwrap().remove("retireIncomplete");
            write_json(&paths.bundle_replacement().join(PENDING), &value).unwrap();
        }
        let incomplete = paths.incomplete_journal();
        platform::ensure_private_directory(incomplete.parent().unwrap()).unwrap();
        fs::write(&incomplete, b"new decision").unwrap();
        recover_locked(&paths).unwrap();
        assert_eq!(fs::read(incomplete).unwrap(), b"new decision");
    }
}

#[test]
fn rollback_keeps_pending_delivery_and_incomplete_persona_journal_with_original_database() {
    let (_home, paths, _) = fixture();
    let incomplete = paths.incomplete_journal();
    platform::ensure_private_directory(incomplete.parent().unwrap()).unwrap();
    fs::write(&incomplete, b"old decision").unwrap();
    let pending = Target::RemoteSave.live(&paths);
    fs::write(&pending, b"pending").unwrap();
    let journal = Journal::prepare(&paths, Uuid::now_v7(), None).unwrap();
    let outcome = journal
        .install_and_recover(
            &paths,
            || -> DispatchResult<()> {
                assert!(!pending.exists());
                assert_eq!(fs::read(&incomplete).unwrap(), b"old decision");
                Err(super::super::invalid("validation failed"))
            },
            |_| panic!("rollback must not report a committed install"),
        )
        .unwrap();
    assert!(matches!(outcome, Outcome::RolledBack(error) if error.message == "validation failed"));
    assert!(!paths.bundle_replacement().exists());
    check(&paths, &journal, false);
    assert_eq!(fs::read(pending).unwrap(), b"pending");
    assert_eq!(fs::read(incomplete).unwrap(), b"old decision");
}

#[test]
fn rollback_handles_recreated_live_paths_before_publication() {
    let (_home, paths, journal) = fixture();
    STOP.set(Some(journal.targets.len()));
    assert!(journal.install(&paths, || Ok(())).is_err());
    let new = paths.bundle_replacement().join("new");
    assert!(Target::Config.path(&new).is_file());
    assert!(Target::Queue.path(&new).is_dir());
    fs::write(Target::Config.live(&paths), b"recreated").unwrap();
    let queue = Target::Queue.live(&paths);
    platform::ensure_private_directory(&queue).unwrap();
    fs::write(queue.join("nonempty"), b"recreated").unwrap();
    recover_replacement(&paths).unwrap();
    check(&paths, &journal, false);
}

#[test]
fn rollback_retires_new_only_directories_and_validation_sidecars() {
    let (_home, paths, _) = fixture();
    let dir = paths.bundle_replacement();
    let new = dir.join("new");
    let sidecar = Target::Database(DatabaseFile::Wal);
    fs::remove_file(sidecar.live(&paths)).unwrap();
    fs::remove_file(sidecar.path(&new)).unwrap();
    fs::remove_dir_all(Target::Personas.live(&paths)).unwrap();
    fs::remove_dir_all(Target::Queue.path(&new)).unwrap();
    let journal = Journal::prepare(&paths, Uuid::now_v7(), Some(Uuid::now_v7())).unwrap();
    let result: DispatchResult<()> = journal.install(&paths, || {
        fs::write(sidecar.live(&paths), "created while opening").unwrap();
        Err(super::super::invalid("validation failed"))
    });
    assert!(result.is_err());
    for _ in 0..2 {
        recover_replacement(&paths).unwrap();
        assert!(!sidecar.live(&paths).exists());
        assert!(!Target::Personas.live(&paths).exists());
        assert_eq!(
            fs::read(Target::Queue.live(&paths).join("nonempty")).unwrap(),
            b"old"
        );
    }
}

#[tokio::test]
async fn worker_recovers_before_opening_a_missing_database() {
    let (home, paths) = super::super::tests::home();
    let data = paths.root.join("data");
    let dir = paths.bundle_replacement();
    let new = dir.join("new");
    for path in [
        &data,
        &paths.root.join("capture"),
        &dir,
        &new,
        &new.join("capture"),
    ] {
        platform::ensure_private_directory(path).unwrap();
    }
    // A fresh open in the gap would create an empty database.
    fs::write(&paths.database, b"original damaged database").unwrap();
    for target in [
        Target::Database(DatabaseFile::Main),
        Target::Config,
        Target::Policy,
    ] {
        fs::write(target.path(&new), b"staged").unwrap();
    }
    let journal = Journal::prepare(&paths, Uuid::now_v7(), None).unwrap();
    STOP.set(Some(1));
    assert!(journal.install(&paths, || Ok(())).is_err());
    assert!(!paths.database.exists());
    for _ in 0..2 {
        let worker = crate::Worker::start_initialized(home.path(), None)
            .await
            .unwrap();
        assert_eq!(
            fs::read(&paths.database).unwrap(),
            b"original damaged database"
        );
        assert!(!dir.exists());
        worker.shutdown().await.unwrap();
    }
}

#[test]
fn malformed_targets_leave_recovery_pending_and_locks_untouched() {
    let (_home, paths, journal) = fixture();
    let dir = paths.bundle_replacement();
    let mut document = serde_json::to_value(journal).unwrap();
    let queue = paths.root.join("capture/queue.lock");
    fs::write(&queue, b"lock").unwrap();
    for target in ["../../capture/queue.lock", "policy"] {
        document["targets"][0]["target"] = target.into();
        write_json(&dir.join(PENDING), &document).unwrap();
        assert!(crate::capture::Store::recover_switch(&paths).is_err());
        assert!(dir.join(PENDING).exists());
        assert_eq!(fs::read(&queue).unwrap(), b"lock");
        assert_eq!(fs::read(&paths.database).unwrap(), b"old");
    }
}
