use memnive::{RuntimeError, Worker, platform::PlatformPaths};
use memnive_core::{Cancel, Core};
#[cfg(unix)]
use std::fs;
use std::time::Duration;

#[tokio::test]
async fn worker_owns_its_home_and_database_until_shutdown() {
    let home = tempfile::tempdir().unwrap();
    crate::worker_fixture::initialize_worker_home(home.path());
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    let worker = Worker::start_initialized(home.path(), None).await.unwrap();
    let status = worker.status().await.unwrap();
    assert_eq!(status.state, "ready");
    assert!(paths.database.is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(paths.database.parent().unwrap())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o700);
    }
    assert!(matches!(
        Core::open(&paths.database),
        Err(memnive_core::Error::InUse)
    ));
    assert!(
        matches!(Worker::start_initialized(home.path(), None).await, Err(RuntimeError::Io(error)) if error.kind() == std::io::ErrorKind::AlreadyExists)
    );
    worker.shutdown().await.unwrap();
    assert!(!paths.worker_lock.exists());
    let core = Core::open(&paths.database).unwrap();
    let initial = core.list_scopes(&Cancel::new()).unwrap();
    assert!(initial.is_empty());
    drop(core);

    Worker::start_initialized(home.path(), None)
        .await
        .unwrap()
        .shutdown()
        .await
        .unwrap();
    let core = Core::open(&paths.database).unwrap();
    assert_eq!(core.list_scopes(&Cancel::new()).unwrap(), initial);
}

#[tokio::test]
async fn initialized_worker_requires_protection_keys() {
    let home = tempfile::tempdir().unwrap();
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    assert!(matches!(
        Worker::start_initialized(home.path(), None).await,
        Err(RuntimeError::Internal("DATABASE_NOT_INITIALIZED"))
    ));
    assert!(!paths.database.exists());
    memnive::keys::MemoryKeyStore::for_home(home.path())
        .unwrap()
        .ensure_base_keys()
        .unwrap();
    Worker::start_initialized(home.path(), None)
        .await
        .unwrap()
        .shutdown()
        .await
        .unwrap();
}

#[tokio::test]
async fn drop_and_cancelled_startup_eventually_release_ownership() {
    // A cancelled startup stops before dispatch starts, so ownership
    // returns quickly. The bound only leaves room for a loaded debug run.
    const RELEASE: Duration = Duration::from_secs(10);
    let (home, worker) = crate::worker_fixture::started_worker(None).await;
    drop(worker);
    let deadline = tokio::time::Instant::now() + RELEASE;
    loop {
        match Worker::start_initialized(home.path(), None).await {
            Ok(worker) => {
                worker.shutdown().await.unwrap();
                break;
            }
            Err(RuntimeError::Io(e)) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                assert!(tokio::time::Instant::now() < deadline);
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Err(error) => panic!("{error}"),
        }
    }
    let mut startup = Box::pin(Worker::start_initialized(home.path(), None));
    // Abandon startup on its first poll. Both Pending and a raced Ready value
    // must release ownership when their result/guard is dropped.
    std::future::poll_fn(|context| {
        drop(startup.as_mut().poll(context));
        std::task::Poll::Ready(())
    })
    .await;
    drop(startup);
    tokio::time::timeout(RELEASE, async {
        loop {
            if let Ok(worker) = Worker::start_initialized(home.path(), None).await {
                worker.shutdown().await.unwrap();
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn unreadable_dashboard_stage_directory_does_not_block_startup() {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir().unwrap();
    crate::worker_fixture::initialize_worker_home(home.path());
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    Worker::start_initialized(home.path(), None)
        .await
        .unwrap()
        .shutdown()
        .await
        .unwrap();
    let stages = paths.root.join("run").join("dashboard");
    fs::create_dir_all(&stages).unwrap();
    // Stage cleanup rejects a directory others can read; startup must not.
    fs::set_permissions(&stages, fs::Permissions::from_mode(0o755)).unwrap();
    let worker = Worker::start_initialized(home.path(), None).await.unwrap();
    assert_eq!(worker.status().await.unwrap().state, "ready");
    worker.shutdown().await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn worker_removes_expired_dashboard_stages_before_reporting_ready() {
    use std::{os::unix::fs::DirBuilderExt, time::SystemTime};

    let home = tempfile::tempdir().unwrap();
    crate::worker_fixture::initialize_worker_home(home.path());
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    let stages = paths.root.join("run/dashboard");
    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&stages)
        .unwrap();
    let expired = stages.join(format!("{}.stage", uuid::Uuid::new_v4()));
    let recent = stages.join(format!("{}.stage", uuid::Uuid::new_v4()));
    fs::File::create(&expired)
        .unwrap()
        .set_times(
            fs::FileTimes::new().set_modified(SystemTime::now() - Duration::from_secs(2 * 86_400)),
        )
        .unwrap();
    fs::write(&recent, b"recent export").unwrap();

    let worker = Worker::start_initialized(home.path(), None).await.unwrap();
    assert_eq!(worker.status().await.unwrap().state, "ready");
    assert!(!expired.exists());
    assert_eq!(fs::read(&recent).unwrap(), b"recent export");
    worker.shutdown().await.unwrap();
}
