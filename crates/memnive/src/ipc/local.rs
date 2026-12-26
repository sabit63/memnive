use crate::platform::{PlatformPaths, WorkerLease};
use std::{
    io,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::io::{AsyncRead, AsyncWrite};

/// A local Worker socket path (Unix) or named pipe name (Windows).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalAddress(PathBuf);

/// Where a client reaches the Worker.
pub enum WorkerEndpoint {
    /// The default placement under a home. A missing Worker may be started on demand.
    LocalDefault {
        home: PathBuf,
        address: LocalAddress,
    },
    /// An explicit local address. A missing Worker is never started.
    LocalAddress(LocalAddress),
}

impl WorkerEndpoint {
    /// The default placement under `home`.
    pub fn for_home(home: &Path) -> io::Result<Self> {
        PlatformPaths::for_home(home).map(|paths| Self::for_paths(&paths))
    }

    /// The default placement of an already resolved home. The only place
    /// that turns resolved paths into the address clients connect to.
    pub fn for_paths(paths: &PlatformPaths) -> Self {
        Self::LocalDefault {
            home: paths.home.clone(),
            address: LocalAddress(paths.worker_endpoint.clone()),
        }
    }

    pub fn address(&self) -> &LocalAddress {
        match self {
            Self::LocalDefault { address, .. } | Self::LocalAddress(address) => address,
        }
    }
}

pub trait LocalStream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> LocalStream for T {}

#[cfg(unix)]
pub(crate) type ServerStream = tokio::net::UnixStream;
#[cfg(windows)]
pub(crate) type ServerStream = tokio::net::windows::named_pipe::NamedPipeServer;

/// A listener keeps ownership alive until its socket has been cleaned up.
pub struct LocalListener {
    #[cfg(unix)]
    listener: tokio::net::UnixListener,
    #[cfg(unix)]
    identity: std::fs::Metadata,
    #[cfg(windows)]
    listener: tokio::net::windows::named_pipe::NamedPipeServer,
    lease: Arc<WorkerLease>,
}

impl LocalListener {
    pub async fn bind(lease: Arc<WorkerLease>) -> io::Result<Self> {
        if !lease.is_held() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Worker lease has been released",
            ));
        }
        #[cfg(unix)]
        {
            use std::{
                fs,
                os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt},
            };
            let endpoint = &lease.paths.worker_endpoint;
            match fs::symlink_metadata(endpoint) {
                Ok(meta) => {
                    // SAFETY: getuid has no preconditions.
                    if !meta.file_type().is_socket() || meta.uid() != unsafe { libc::getuid() } {
                        return Err(io::Error::new(
                            io::ErrorKind::PermissionDenied,
                            "refusing to replace a non-owned socket",
                        ));
                    }
                    match tokio::net::UnixStream::connect(endpoint).await {
                        Ok(_) => {
                            return Err(io::Error::new(
                                io::ErrorKind::AddrInUse,
                                "Worker endpoint is already active",
                            ));
                        }
                        Err(e)
                            if e.kind() == io::ErrorKind::ConnectionRefused
                                || e.kind() == io::ErrorKind::NotFound => {}
                        Err(e) => return Err(e),
                    }
                    let current = fs::symlink_metadata(endpoint)?;
                    if current.dev() != meta.dev() || current.ino() != meta.ino() {
                        return Err(io::Error::new(
                            io::ErrorKind::WouldBlock,
                            "Worker endpoint changed",
                        ));
                    }
                    fs::remove_file(endpoint)?;
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
            let listener = tokio::net::UnixListener::bind(endpoint)?;
            let identity = fs::symlink_metadata(endpoint)?;
            let result = Self {
                listener,
                identity,
                lease,
            };
            fs::set_permissions(
                &result.lease.paths.worker_endpoint,
                fs::Permissions::from_mode(0o600),
            )?;
            Ok(result)
        }
        #[cfg(windows)]
        {
            // Mio retains handles for pending IOCP completions after Drop.
            // Give those cancellations time to drain when an embedded host
            // immediately rebinds. Keep FIRST_PIPE_INSTANCE on every attempt:
            // an existing endpoint or a real ACL failure must still be refused.
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(1);
            let listener = loop {
                match pipe(&lease.paths, true) {
                    Ok(listener) => break listener,
                    Err(error)
                        if error.raw_os_error() == Some(5)
                            && tokio::time::Instant::now() < deadline =>
                    {
                        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                    }
                    Err(error) => return Err(error),
                }
            };
            Ok(Self { listener, lease })
        }
    }

    /// Cancellation-safe: a cancelled accept leaves the listener usable.
    pub async fn accept(&mut self) -> io::Result<Box<dyn LocalStream>> {
        Ok(Box::new(self.accept_stream().await?))
    }

    pub(super) async fn accept_stream(&mut self) -> io::Result<ServerStream> {
        #[cfg(unix)]
        {
            Ok(self.listener.accept().await?.0)
        }
        #[cfg(windows)]
        {
            self.listener.connect().await?;
            // Keep an available instance before handing off the connected one.
            let next = pipe(&self.lease.paths, false)?;
            Ok(std::mem::replace(&mut self.listener, next))
        }
    }
}

#[cfg(unix)]
impl Drop for LocalListener {
    fn drop(&mut self) {
        use std::{fs, os::unix::fs::MetadataExt};
        let path = &self.lease.paths.worker_endpoint;
        if let Ok(current) = fs::symlink_metadata(path)
            && current.dev() == self.identity.dev()
            && current.ino() == self.identity.ino()
        {
            let _ = fs::remove_file(path);
        }
    }
}

pub async fn connect(address: &LocalAddress) -> io::Result<Box<dyn LocalStream>> {
    #[cfg(unix)]
    {
        use crate::platform::WorkerAccessDenied;
        let stream = tokio::net::UnixStream::connect(&address.0)
            .await
            .map_err(|error| WorkerAccessDenied::wrap(error, WorkerAccessDenied::Connect))?;
        verify_peer_uid(stream.peer_cred()?.uid())?;
        Ok(Box::new(stream))
    }
    #[cfg(windows)]
    {
        connect_verified(
            address,
            tokio::time::Instant::now() + super::CONNECT_TIMEOUT,
            crate::platform::windows::verify_pipe_owner,
        )
        .await
    }
}

#[cfg(unix)]
fn verify_peer_uid(uid: libc::uid_t) -> io::Result<()> {
    // SAFETY: geteuid has no preconditions.
    if uid != unsafe { libc::geteuid() } {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Worker endpoint is owned by another user",
        ));
    }
    Ok(())
}

#[cfg(all(unix, test))]
#[tokio::test]
async fn checks_the_unix_peer_uid_before_use() {
    let (stream, _peer) = tokio::net::UnixStream::pair().unwrap();
    let uid = stream.peer_cred().unwrap().uid();
    verify_peer_uid(uid).unwrap();
    let error = verify_peer_uid(uid.wrapping_add(1)).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    assert!(crate::platform::WorkerAccessDenied::from_io(&error).is_none());
}

/// Nothing is sent on a pipe that `verify` rejects.
#[cfg(windows)]
async fn connect_verified(
    address: &LocalAddress,
    deadline: tokio::time::Instant,
    verify: impl Fn(&tokio::net::windows::named_pipe::NamedPipeClient) -> io::Result<()>,
) -> io::Result<Box<dyn LocalStream>> {
    use tokio::net::windows::named_pipe::ClientOptions;
    use windows_sys::Win32::Foundation::ERROR_PIPE_BUSY;
    let open = async {
        loop {
            match ClientOptions::new().open(&address.0) {
                Err(error) if error.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) => {
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
                result => break result,
            }
        }
    };
    let stream = tokio::time::timeout_at(deadline, open)
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "Worker pipe is busy"))??;
    verify(&stream)?;
    Ok(Box::new(stream))
}

#[cfg(windows)]
fn pipe(
    paths: &PlatformPaths,
    first: bool,
) -> io::Result<tokio::net::windows::named_pipe::NamedPipeServer> {
    use crate::platform::windows::OwnerSecurity;
    use tokio::net::windows::named_pipe::ServerOptions;
    let security = OwnerSecurity::new(false)?;
    let mut attributes = security.attributes();
    // SAFETY: Windows copies the live descriptor and does not inherit handles.
    unsafe {
        ServerOptions::new()
            .first_pipe_instance(first)
            .reject_remote_clients(true)
            .create_with_security_attributes_raw(
                &paths.worker_endpoint,
                (&mut attributes as *mut windows_sys::Win32::Security::SECURITY_ATTRIBUTES).cast(),
            )
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    #[tokio::test]
    async fn connect_refuses_a_pipe_whose_owner_check_fails() {
        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        let endpoint = WorkerEndpoint::for_home(home.path()).unwrap();
        let lease = Arc::new(WorkerLease::acquire(&paths).unwrap());
        let listener = LocalListener::bind(lease).await.unwrap();
        let checked = AtomicBool::new(false);
        let refused = connect_verified(
            endpoint.address(),
            tokio::time::Instant::now() + crate::ipc::CONNECT_TIMEOUT,
            |_| {
                checked.store(true, Ordering::SeqCst);
                Err(io::Error::new(io::ErrorKind::PermissionDenied, "foreign"))
            },
        )
        .await;
        assert!(checked.load(Ordering::SeqCst));
        assert_eq!(
            refused.err().map(|error| error.kind()),
            Some(io::ErrorKind::PermissionDenied)
        );
        drop(listener);
    }

    #[tokio::test]
    async fn busy_pipe_stops_at_the_connection_deadline() {
        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        let endpoint = WorkerEndpoint::for_home(home.path()).unwrap();
        let lease = Arc::new(WorkerLease::acquire(&paths).unwrap());
        let _listener = LocalListener::bind(lease).await.unwrap();
        let _occupied = connect(endpoint.address()).await.unwrap();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(20);
        let result = connect_verified(endpoint.address(), deadline, |_| Ok(())).await;
        assert_eq!(result.err().unwrap().kind(), io::ErrorKind::TimedOut);
    }

    #[tokio::test]
    async fn connect_accepts_a_pipe_this_user_owns() {
        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        let endpoint = WorkerEndpoint::for_home(home.path()).unwrap();
        let lease = Arc::new(WorkerLease::acquire(&paths).unwrap());
        let mut listener = LocalListener::bind(lease).await.unwrap();
        let accept = tokio::spawn(async move { listener.accept().await.map(drop) });
        let client = connect(endpoint.address()).await.unwrap();
        accept.await.unwrap().unwrap();
        drop(client);
    }
}
