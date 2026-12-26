use memnive::{
    ipc::{self, LocalListener},
    platform::{PlatformPaths, WorkerLease},
};
use memnive_protocol::frame::{FrameDecoder, MAX_JSON_PAYLOAD_BYTES, encode_frame};
use serde_json::{Value, json};
use std::{
    io::{self, BufRead, Read, Write},
    process::{Child, Command, Stdio},
    sync::{Arc, mpsc},
    time::Duration,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn home() -> tempfile::TempDir {
    // macOS Unix sockets are limited to 104 bytes, including their terminator.
    #[cfg(unix)]
    {
        tempfile::Builder::new()
            .prefix("mn-ipc-")
            .tempdir_in("/tmp")
            .unwrap()
    }
    #[cfg(windows)]
    {
        tempfile::Builder::new()
            .prefix("mn-ipc-")
            .tempdir()
            .unwrap()
    }
}

#[test]
fn frames_handle_fragmentation_boundaries_and_invalid_payloads() {
    let first = json!({"jsonrpc":"2.0","id":1,"params":{"text":"記憶🦀"}});
    let second = json!({"id":2,"result":true});
    let bytes = [
        encode_frame(&first).unwrap(),
        encode_frame(&second).unwrap(),
    ]
    .concat();
    for split in 0..=bytes.len() {
        let mut decoder = FrameDecoder::default();
        let mut values = decoder.push(&bytes[..split]).unwrap();
        values.extend(decoder.push(&bytes[split..]).unwrap());
        decoder.end().unwrap();
        assert_eq!(values, [first.clone(), second.clone()]);
        assert!(decoder.push(&[]).is_err());
    }
    let mut decoder = FrameDecoder::default();
    let values: Vec<_> = bytes
        .iter()
        .flat_map(|byte| decoder.push(&[*byte]).unwrap())
        .collect();
    assert_eq!(values, [first, second]);
    decoder.end().unwrap();
    for payload in [
        b"null".as_slice(),
        b"[]",
        b"123",
        b"{} trailing",
        b"{\"key\":\"\xff\"}",
        b"{",
    ] {
        let bytes = [(payload.len() as u32).to_be_bytes().as_slice(), payload].concat();
        let mut decoder = FrameDecoder::default();
        assert!(decoder.push(&bytes).is_err(), "{payload:?}");
        assert!(decoder.push(&encode_frame(&json!({})).unwrap()).is_err());
    }
    for length in [0, MAX_JSON_PAYLOAD_BYTES + 1, u32::MAX as usize] {
        assert!(
            FrameDecoder::default()
                .push(&(length as u32).to_be_bytes())
                .is_err()
        );
    }
    let max = json!({"v":"x".repeat(MAX_JSON_PAYLOAD_BYTES - 8)});
    let frame = encode_frame(&max).unwrap();
    assert_eq!(frame.len(), MAX_JSON_PAYLOAD_BYTES + 4);
    assert_eq!(FrameDecoder::default().push(&frame).unwrap(), [max]);
    assert!(encode_frame(&json!({"v":"x".repeat(MAX_JSON_PAYLOAD_BYTES)})).is_err());
    assert!(encode_frame(&Value::Null).is_err());
    for bytes in [vec![0], vec![0, 0, 0, 2], vec![0, 0, 0, 2, b'{']] {
        let mut decoder = FrameDecoder::default();
        decoder.push(&bytes).unwrap();
        assert!(decoder.end().is_err());
    }
}

#[test]
fn maximum_memory_content_survives_json_expansion_within_eight_mib() {
    assert_eq!(MAX_JSON_PAYLOAD_BYTES, 8 * 1024 * 1024);
    for content in ["日".repeat(1_048_576), "\0".repeat(1_048_576)] {
        let request = json!({"jsonrpc":"2.0","id":1,"requestId":"018f0000-0000-7000-8000-000000000001","method":"memory.remember","params":{"content":content,"category":"semantic"}});
        let frame = encode_frame(&request).unwrap();
        assert!(frame.len() > 1024 * 1024);
        assert!(frame.len() <= MAX_JSON_PAYLOAD_BYTES + 4);
        assert_eq!(FrameDecoder::default().push(&frame).unwrap(), [request]);
    }
}

#[test]
fn ownership_is_exclusive_and_explicit_release_is_idempotent() {
    let home = home();
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    let mut first = WorkerLease::acquire(&paths).unwrap();
    assert_eq!(
        WorkerLease::acquire(&paths).err().unwrap().kind(),
        io::ErrorKind::AlreadyExists
    );
    first.release().unwrap();
    #[cfg(unix)]
    assert!(!paths.worker_lock.exists());
    let mut second = WorkerLease::acquire(&paths).unwrap();
    first.release().unwrap();
    assert!(WorkerLease::acquire(&paths).is_err());
    second.release().unwrap();
    let third = WorkerLease::acquire(&paths).unwrap();
    drop(third);
    #[cfg(unix)]
    assert!(!paths.worker_lock.exists());
}

#[tokio::test]
async fn local_transport_handles_multiple_clients_and_cleans_up() {
    let home = home();
    let endpoint = ipc::WorkerEndpoint::for_home(home.path()).unwrap();
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    let lease = Arc::new(WorkerLease::acquire(&paths).unwrap());
    let mut server = LocalListener::bind(lease.clone()).await.unwrap();
    assert!(LocalListener::bind(lease.clone()).await.is_err());
    // Failed bind probes may connect to the live Unix socket; drain that probe.
    #[cfg(unix)]
    {
        drop(server.accept().await.unwrap());
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(5), server.accept())
            .await
            .is_err()
    );
    for index in 0..5 {
        let mut client = ipc::connect(endpoint.address()).await.unwrap();
        let mut peer = server.accept().await.unwrap();
        let expected = json!({"id":index,"params":{"text":"🦀"}});
        let encoded = encode_frame(&expected).unwrap();
        for byte in encoded {
            client.write_all(&[byte]).await.unwrap();
        }
        let mut buffer = [0; 7];
        let mut decoder = FrameDecoder::default();
        let mut values = Vec::new();
        while values.is_empty() {
            let count = peer.read(&mut buffer).await.unwrap();
            assert!(count > 0);
            values.extend(decoder.push(&buffer[..count]).unwrap());
        }
        assert_eq!(values, [expected]);
        peer.write_all(&encode_frame(&json!({"ok":true})).unwrap())
            .await
            .unwrap();
        let mut reply = FrameDecoder::default();
        loop {
            let count = client.read(&mut buffer).await.unwrap();
            assert!(count > 0);
            let values = reply.push(&buffer[..count]).unwrap();
            if !values.is_empty() {
                assert_eq!(values, [json!({"ok":true})]);
                break;
            }
        }
    }
    drop(lease);
    assert!(
        WorkerLease::acquire(&paths).is_err(),
        "listener retains the lease"
    );
    drop(server);
    let lease = Arc::new(WorkerLease::acquire(&paths).unwrap());
    let _server = LocalListener::bind(lease).await.unwrap();
}

struct ChildGuard(Child);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn process_crash_releases_ownership_and_stale_endpoint() {
    let home = home();
    let endpoint = ipc::WorkerEndpoint::for_home(home.path()).unwrap();
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    let mut child = ChildGuard(
        Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "ipc::lease_child", "--nocapture"])
            .env("MEMNIVE_TEST_HOME", home.path())
            .env("USERPROFILE", home.path().join("other-profile"))
            .env("USERNAME", "memnive-other-user")
            .env("HOME", home.path().join("other-home"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap(),
    );
    let output = child.0.stdout.take().unwrap();
    let (ready, wait) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        for line in io::BufReader::new(output).lines() {
            if line.unwrap().contains("LEASE_READY") {
                let _ = ready.send(());
                break;
            }
        }
    });
    wait.recv_timeout(Duration::from_secs(10))
        .expect("child should acquire ownership");
    reader.join().unwrap();
    assert_eq!(
        WorkerLease::acquire(&paths).err().unwrap().kind(),
        io::ErrorKind::AlreadyExists
    );
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(5), async {
            let mut client = ipc::connect(endpoint.address()).await.unwrap();
            let frame = encode_frame(&json!({"id":1,"params":{"text":"same home"}})).unwrap();
            client.write_all(&frame).await.unwrap();
            let mut reply = vec![0; frame.len()];
            client.read_exact(&mut reply).await.unwrap();
            assert_eq!(reply, frame);
        })
        .await
        .unwrap();
    });
    child.0.kill().unwrap();
    child.0.wait().unwrap();
    runtime.block_on(async {
        let lease = Arc::new(WorkerLease::acquire(&paths).unwrap());
        let _listener = LocalListener::bind(lease).await.unwrap();
    });
}

/// Child process that holds the Worker lease and listener until stdin closes or the test kills it.
#[test]
#[ignore]
fn lease_child() {
    let home = std::env::var_os("MEMNIVE_TEST_HOME").expect("test home");
    let paths = PlatformPaths::for_home(std::path::Path::new(&home)).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let lease = Arc::new(WorkerLease::acquire(&paths).unwrap());
        let mut listener = LocalListener::bind(lease).await.unwrap();
        let (stop, mut stopped) = tokio::sync::oneshot::channel();
        std::thread::spawn(move || {
            let _ = io::stdin().read(&mut [0]);
            let _ = stop.send(());
        });
        println!("LEASE_READY");
        io::stdout().flush().unwrap();
        let mut peers = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                _ = &mut stopped => break,
                incoming = listener.accept() => {
                    let mut stream = incoming.unwrap();
                    peers.spawn(async move {
                        let mut bytes = [0; 8192];
                        let mut decoder = FrameDecoder::default();
                        loop {
                            let count = stream.read(&mut bytes).await?;
                            if count == 0 { return decoder.end(); }
                            for value in decoder.push(&bytes[..count])? {
                                stream.write_all(&encode_frame(&value)?).await?;
                            }
                        }
                    });
                }
                Some(_) = peers.join_next(), if !peers.is_empty() => {}
            }
        }
        peers.shutdown().await;
    });
}

#[cfg(unix)]
#[test]
fn unsafe_paths_are_preserved_and_unlocked_worker_lock_is_cleared() {
    use std::{
        fs,
        os::unix::fs::{PermissionsExt, symlink},
    };
    let home = home();
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    drop(WorkerLease::acquire(&paths).unwrap());
    let bytes = b"not a valid owner";
    fs::write(&paths.worker_lock, bytes).unwrap();
    fs::set_permissions(&paths.worker_lock, fs::Permissions::from_mode(0o600)).unwrap();
    let mut lease = WorkerLease::acquire(&paths).unwrap();
    assert!(fs::read(&paths.worker_lock).unwrap().is_empty());
    lease.release().unwrap();
    assert!(!paths.worker_lock.exists());
    let target = home.path().join("do-not-touch");
    fs::write(&target, bytes).unwrap();
    symlink(&target, &paths.worker_lock).unwrap();
    assert!(WorkerLease::acquire(&paths).is_err());
    assert_eq!(fs::read_link(&paths.worker_lock).unwrap(), target);
    assert_eq!(fs::read(&target).unwrap(), bytes);
    fs::remove_file(&paths.worker_lock).unwrap();
    fs::set_permissions(paths.root.join("run"), fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        WorkerLease::acquire(&paths).err().unwrap().kind(),
        io::ErrorKind::PermissionDenied
    );
    assert_eq!(
        fs::metadata(paths.root.join("run"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o755
    );
}
