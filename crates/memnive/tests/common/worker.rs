use memnive::keys::MemoryKeyStore;
use std::path::Path;

pub(super) fn initialize_worker_home(home: &Path) {
    MemoryKeyStore::for_home(home)
        .unwrap()
        .ensure_base_keys()
        .unwrap();
}

pub(super) async fn started_worker(
    idle: Option<std::time::Duration>,
) -> (tempfile::TempDir, memnive::Worker) {
    let home = tempfile::tempdir().unwrap();
    initialize_worker_home(home.path());
    let worker = memnive::Worker::start_initialized(home.path(), idle)
        .await
        .unwrap();
    (home, worker)
}
