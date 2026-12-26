use memnive::{
    ipc::{LocalListener, LocalStream, WorkerEndpoint, WorkerIpcClient},
    platform::{PlatformPaths, WorkerLease},
};
use memnive_protocol::frame::{FrameDecoder, MAX_JSON_PAYLOAD_BYTES, encode_frame};
use serde_json::{Value, json};
use std::{io, sync::Arc};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn home() -> tempfile::TempDir {
    #[cfg(unix)]
    {
        tempfile::Builder::new()
            .prefix("mn-client-")
            .tempdir_in("/tmp")
            .unwrap()
    }
    #[cfg(windows)]
    {
        tempfile::tempdir().unwrap()
    }
}
async fn read(peer: &mut dyn LocalStream) -> Value {
    let mut decoder = FrameDecoder::default();
    let mut bytes = [0; 1024];
    loop {
        let count = peer.read(&mut bytes).await.unwrap();
        assert!(count > 0);
        if let Some(message) = decoder.push(&bytes[..count]).unwrap().pop() {
            return message;
        }
    }
}
#[tokio::test]
async fn failed_or_cancelled_exchange_cannot_reuse_a_late_response() {
    for scenario in ["wrong-id", "oversized", "cancelled"] {
        let home = home();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        let lease = Arc::new(WorkerLease::acquire(&paths).unwrap());
        let mut listener = LocalListener::bind(lease).await.unwrap();
        let endpoint = WorkerEndpoint::for_home(home.path()).unwrap();
        let mut client = WorkerIpcClient::connect(&endpoint).await.unwrap();
        let mut peer = listener.accept().await.unwrap();
        let request_id = uuid::Uuid::now_v7().to_string();
        let mut request = Box::pin(client.request("system.hello", json!({}), &request_id));
        let received = tokio::select! { result=&mut request=>panic!("premature response: {result:?}"), request=read(&mut *peer)=>request };
        assert_eq!(received["requestId"], request_id);
        match scenario {
            "wrong-id" => {
                peer.write_all(
                    &encode_frame(&json!({"jsonrpc":"2.0","id":"different","result":{}})).unwrap(),
                )
                .await
                .unwrap();
                assert!(request.await.is_err());
            }
            "oversized" => {
                peer.write_all(&(MAX_JSON_PAYLOAD_BYTES as u32 + 1).to_be_bytes())
                    .await
                    .unwrap();
                assert!(
                    tokio::time::timeout(std::time::Duration::from_secs(5), request)
                        .await
                        .expect("an oversized frame must close the connection promptly")
                        .is_err()
                );
            }
            _ => drop(request),
        }
        assert_eq!(
            client
                .request("session.update", json!({}), &request_id)
                .await
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotConnected
        );
        let mut byte = [0];
        assert_eq!(peer.read(&mut byte).await.unwrap(), 0);
    }
}

#[tokio::test]
async fn explicit_address_serves_hello_and_status() {
    let home = home();
    crate::worker_fixture::initialize_worker_home(home.path());
    let mut worker = memnive::Worker::start_initialized(home.path(), None)
        .await
        .unwrap();
    worker.listen().await.unwrap();
    let default = WorkerEndpoint::for_home(home.path()).unwrap();
    let endpoint = WorkerEndpoint::LocalAddress(default.address().clone());

    let mut client = WorkerIpcClient::connect(&endpoint).await.unwrap();
    let hello = json!({"protocolVersion":1,"connectionKind":"system-read","client":{"kind":"cli"}});
    let reply = client
        .request("system.hello", hello, &uuid::Uuid::now_v7().to_string())
        .await
        .unwrap();
    assert_eq!(reply["result"]["connectionKind"], "system-read", "{reply}");
    let reply = client
        .request(
            "system.status",
            json!({}),
            &uuid::Uuid::now_v7().to_string(),
        )
        .await
        .unwrap();
    assert_eq!(reply["result"]["ok"], true, "{reply}");
    worker.shutdown().await.unwrap();
}

#[cfg(any(feature = "cli", feature = "dashboard-client"))]
#[tokio::test]
async fn missing_explicit_address_returns_without_launching() {
    use memnive::ipc::launcher::{ConnectError, connect_hello_wait};
    use std::{path::Path, time::Duration};

    let home = home();
    crate::worker_fixture::initialize_worker_home(home.path());
    let default = WorkerEndpoint::for_home(home.path()).unwrap();
    let endpoint = WorkerEndpoint::LocalAddress(default.address().clone());
    let hello = json!({"protocolVersion":1,"connectionKind":"system-read","client":{"kind":"cli"}});
    let result = tokio::time::timeout(
        Duration::from_secs(2),
        connect_hello_wait(
            Path::new(env!("CARGO_BIN_EXE_memnive")),
            &endpoint,
            &hello,
            true,
        ),
    )
    .await
    .expect("an explicit address must fail within two seconds");
    let error = result.err().expect("the explicit address has no Worker");
    assert!(
        matches!(&error, ConnectError::Io(io) if matches!(io.kind(), io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused)),
        "{error:?}"
    );
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    let _lease = WorkerLease::acquire(&paths).expect("no Worker should own this home");
}
