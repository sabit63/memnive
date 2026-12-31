use memnive::{
    Worker, ipc,
    platform::{PlatformPaths, WorkerLease},
};
use std::time::Duration;

fn home() -> tempfile::TempDir {
    #[cfg(unix)]
    {
        tempfile::Builder::new()
            .prefix("mn-idle-")
            .tempdir_in("/tmp")
            .unwrap()
    }
    #[cfg(windows)]
    {
        tempfile::tempdir().unwrap()
    }
}
#[tokio::test]
async fn idle_excludes_listener_reservations_but_includes_raw_and_embedded_clients() {
    let home = home();
    crate::worker_fixture::initialize_worker_home(home.path());
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    let mut worker = Worker::start_initialized(home.path(), Some(Duration::from_millis(200)))
        .await
        .unwrap();
    worker.listen().await.unwrap();
    let endpoint = ipc::WorkerEndpoint::for_home(home.path()).unwrap();
    let raw = ipc::connect(endpoint.address()).await.unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(350), worker.wait_until_stopped())
            .await
            .is_err()
    );
    drop(raw);
    assert!(
        tokio::time::timeout(Duration::from_millis(80), worker.wait_until_stopped())
            .await
            .is_err()
    );
    let embedded = worker.connect().await.unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(350), worker.wait_until_stopped())
            .await
            .is_err()
    );
    drop(embedded);
    tokio::time::timeout(Duration::from_secs(5), worker.wait_until_stopped())
        .await
        .unwrap();
    assert!(worker.connect().await.is_err());
    worker.shutdown().await.unwrap();
    let lease = WorkerLease::acquire(&paths).unwrap();
    drop(lease);
    Worker::start_initialized(home.path(), None)
        .await
        .unwrap()
        .shutdown()
        .await
        .unwrap();
}
#[tokio::test]
async fn zero_idle_timeout_stops_once_and_explicit_lifetime_stays_running() {
    let home = home();
    crate::worker_fixture::initialize_worker_home(home.path());
    let worker = Worker::start_initialized(home.path(), Some(Duration::ZERO))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), worker.wait_until_stopped())
        .await
        .unwrap();
    worker.wait_until_stopped().await;
    worker.shutdown().await.unwrap();
    let worker = Worker::start_initialized(home.path(), None).await.unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(100), worker.wait_until_stopped())
            .await
            .is_err()
    );
    worker.shutdown().await.unwrap();
}

#[cfg(feature = "dashboard-http")]
#[tokio::test]
async fn idle_dashboard_holds_even_a_replacement_worker_until_it_closes() {
    use memnive::dashboard::{DashboardOptions, DashboardServer};
    use tokio::time::timeout;

    let home = home();
    crate::worker_fixture::initialize_worker_home(home.path());
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    let idle = Duration::from_millis(500);
    let mut first = Worker::start_initialized(home.path(), Some(idle))
        .await
        .unwrap();
    first.listen().await.unwrap();
    let reconnect = Duration::from_millis(100);
    let mut dashboard = DashboardServer::connect_worker_with_interval(
        DashboardOptions::default(),
        paths,
        reconnect,
    )
    .await
    .unwrap();
    assert!(timeout(idle * 2, first.wait_until_stopped()).await.is_err());
    first.shutdown().await.unwrap();

    let mut replacement = Worker::start_initialized(home.path(), Some(idle))
        .await
        .unwrap();
    replacement.listen().await.unwrap();
    // Keep the replacement alive through several Dashboard reconnect attempts.
    let client = replacement.connect().await.unwrap();
    tokio::time::sleep(reconnect * 3).await;
    drop(client);
    assert!(
        timeout(idle * 2, replacement.wait_until_stopped())
            .await
            .is_err()
    );
    dashboard.shutdown().await.unwrap();
    timeout(Duration::from_secs(5), replacement.wait_until_stopped())
        .await
        .unwrap();
    replacement.shutdown().await.unwrap();
}
