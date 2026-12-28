use super::{PlatformPaths, WorkerAccessDenied};
#[cfg(any(feature = "cli", test))]
use serde::{Deserialize, Serialize};
#[cfg(any(feature = "cli", test))]
use std::os::unix::fs::PermissionsExt;
use std::{
    fs::{self, DirBuilder, File, Metadata, OpenOptions},
    io,
    os::{
        fd::AsRawFd,
        unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    },
    path::Path,
};

#[cfg(any(feature = "cli", test))]
#[derive(Deserialize, Serialize, PartialEq, Debug)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ProcessIdentity {
    pub(crate) process_id: u32,
    pub(crate) user_id: u32,
    started_at: String,
}

/// Holds an exclusive `flock` on `worker.lock` until the file is closed.
/// Drop releases this lease; an explicit release also reports cleanup failures.
pub struct WorkerLease {
    pub(crate) paths: PlatformPaths,
    file: Option<File>,
}

impl WorkerLease {
    pub fn acquire(paths: &PlatformPaths) -> io::Result<Self> {
        Self::acquire_lock(paths)
            .map_err(|error| WorkerAccessDenied::wrap(error, WorkerAccessDenied::Lock))
    }

    /// Probe once and release immediately. Contention and validation failures
    /// still follow the normal Worker startup path.
    pub fn check_access(paths: &PlatformPaths) -> io::Result<()> {
        match Self::acquire(paths) {
            Err(error) if WorkerAccessDenied::from_io(&error).is_some() => Err(error),
            _ => Ok(()),
        }
    }

    pub(crate) fn acquire_lock(paths: &PlatformPaths) -> io::Result<Self> {
        paths.prepare_run_directory()?;
        for _ in 0..3 {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(&paths.worker_lock)?;
            let opened = file.metadata()?;
            validate(&paths.worker_lock, &opened, 0o600, false)?;
            loop {
                // SAFETY: file owns the live descriptor for the duration of flock.
                if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
                    break;
                }
                let error = io::Error::last_os_error();
                match error.raw_os_error() {
                    Some(libc::EINTR) => continue,
                    Some(code) if code == libc::EWOULDBLOCK || code == libc::EAGAIN => {
                        return Err(io::Error::new(
                            io::ErrorKind::AlreadyExists,
                            "Worker ownership is already held",
                        ));
                    }
                    _ => return Err(error),
                }
            }
            // A releasing Worker may have removed this file after we opened it.
            match fs::symlink_metadata(&paths.worker_lock) {
                Ok(current) if same_file(&opened, &current) => {}
                Ok(_) => continue,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            }
            file.set_len(0)?;
            return Ok(Self {
                paths: paths.clone(),
                file: Some(file),
            });
        }
        Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "Worker ownership changed during acquisition",
        ))
    }

    pub fn release(&mut self) -> io::Result<()> {
        let Some(file) = self.file.take() else {
            return Ok(());
        };
        let opened = file.metadata()?;
        let path = &self.paths.worker_lock;
        let result = match fs::symlink_metadata(path) {
            Ok(current) if same_file(&opened, &current) => fs::remove_file(path),
            Ok(_) => Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Worker ownership file changed",
            )),
            Err(e) => Err(e),
        };
        // Keep the flock until the directory entry has been removed.
        drop(file);
        match result {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        }
    }

    pub(crate) fn is_held(&self) -> bool {
        self.file.is_some()
    }
}

impl Drop for WorkerLease {
    fn drop(&mut self) {
        let _ = self.release();
    }
}

pub(crate) fn ensure_private_directory(path: &Path) -> io::Result<()> {
    match DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    validate_private_directory(path)
}

/// Restore the permissions on an existing settings root before applying setup changes.
#[cfg(any(feature = "cli", test))]
pub fn prepare_existing_settings(home: &Path) -> io::Result<()> {
    // The location record is inside this directory, so repair it before reading.
    prepare_settings_root(&home.join(".memnive"))?;
    prepare_settings_root(&PlatformPaths::for_home(home)?.root)
}

#[cfg(any(feature = "cli", test))]
pub(super) fn prepare_settings_root(root: &Path) -> io::Result<()> {
    let meta = match fs::symlink_metadata(root) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if meta.is_dir() {
        // SAFETY: getuid has no preconditions.
        let uid = unsafe { libc::getuid() };
        if meta.uid() != uid {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "Ask the administrator to change the owner of {} to UID {uid} and set its mode to 700.",
                    root.display()
                ),
            ));
        }
        if meta.mode() & 0o777 != 0o700 {
            let repair_error = |error: io::Error| {
                io::Error::new(
                    error.kind(),
                    format!("{}: could not restore mode 0700: {error}", root.display()),
                )
            };
            let directory = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
                .open(root)
                .map_err(repair_error)?;
            return directory
                .set_permissions(fs::Permissions::from_mode(0o700))
                .map_err(repair_error);
        }
    }
    validate(root, &meta, 0o700, true)
}

pub(crate) fn validate_private_directory(path: &Path) -> io::Result<()> {
    validate(path, &fs::symlink_metadata(path)?, 0o700, true)
}
pub(crate) fn read_private_file(path: &Path) -> io::Result<std::fs::File> {
    open_private_file(path, false)
}

pub(crate) fn open_private_file(path: &Path, create_new: bool) -> io::Result<std::fs::File> {
    open_validated_file(
        path,
        OpenOptions::new()
            .read(true)
            .write(create_new)
            .create_new(create_new),
    )
}

pub(crate) fn append_private_file(path: &Path) -> io::Result<std::fs::File> {
    open_validated_file(path, OpenOptions::new().append(true).create(true))
}

fn open_validated_file(path: &Path, options: &mut OpenOptions) -> io::Result<std::fs::File> {
    let file = options
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    validate(path, &file.metadata()?, 0o600, false)?;
    Ok(file)
}

pub(super) fn validate(path: &Path, meta: &Metadata, mode: u32, directory: bool) -> io::Result<()> {
    // SAFETY: getuid has no preconditions or borrowed pointers.
    let uid = unsafe { libc::getuid() };
    let actual_mode = meta.mode() & 0o777;
    let reason = if directory && !meta.is_dir() {
        "expected a directory".to_owned()
    } else if !directory && !meta.is_file() {
        "expected a regular file".to_owned()
    } else if meta.uid() != uid {
        format!("expected owner UID {uid}, found UID {}", meta.uid())
    } else if actual_mode != mode {
        format!("expected mode {mode:04o}, found {actual_mode:04o}")
    } else {
        return Ok(());
    };
    Err(io::Error::new(
        io::ErrorKind::PermissionDenied,
        format!("{}: {reason}", path.display()),
    ))
}

fn same_file(opened: &Metadata, current: &Metadata) -> bool {
    opened.dev() == current.dev() && opened.ino() == current.ino()
}

#[cfg(all(target_os = "macos", any(feature = "cli", test)))]
pub(crate) fn process_identity(pid: u32) -> io::Result<Option<ProcessIdentity>> {
    process_identity_with_env(pid, &[])
}

/// Reads the start time in the C locale and UTC.
#[cfg(all(target_os = "macos", any(feature = "cli", test)))]
fn process_identity_with_env(
    pid: u32,
    env: &[(&str, &str)],
) -> io::Result<Option<ProcessIdentity>> {
    use std::{
        process::{Command, Stdio},
        time::{Duration, Instant},
    };
    let mut command = Command::new("/bin/ps");
    command
        .args(["-p", &pid.to_string(), "-o", "uid=", "-o", "lstart="])
        .envs(env.iter().copied())
        .env("LC_ALL", "C")
        .env("TZ", "UTC");
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(5);
    while child.try_wait()?.is_none() {
        if Instant::now() >= deadline {
            child.kill()?;
            child.wait()?;
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "process identity timed out",
            ));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let output = child.wait_with_output()?;
    if output.status.code() == Some(1) {
        return Ok(None);
    }
    if !output.status.success() || output.stdout.len() > 4096 {
        return Err(io::Error::other("process identity failed"));
    }
    let line = std::str::from_utf8(&output.stdout)
        .map_err(io::Error::other)?
        .trim();
    let (uid, started) = line
        .split_once(char::is_whitespace)
        .ok_or_else(|| io::Error::other("invalid process identity"))?;
    Ok(Some(ProcessIdentity {
        process_id: pid,
        user_id: uid.parse().map_err(io::Error::other)?,
        started_at: started.trim().to_owned(),
    }))
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn process_identity_is_independent_of_locale_and_time_zone() {
    let pid = std::process::id();
    let identity = process_identity(pid)
        .expect("query current process with /bin/ps")
        .expect("current process");
    for env in [
        [("TZ", "Asia/Tokyo"), ("LC_ALL", "ja_JP.UTF-8")],
        [("TZ", "UTC"), ("LC_ALL", "C")],
    ] {
        assert_eq!(
            process_identity_with_env(pid, &env).unwrap().as_ref(),
            Some(&identity),
            "child environment: {env:?}"
        );
    }
}

#[cfg(all(target_os = "linux", any(feature = "cli", test)))]
pub(crate) fn process_identity(pid: u32) -> io::Result<Option<ProcessIdentity>> {
    fn read(pid: u32) -> io::Result<Option<ProcessIdentity>> {
        let path = std::path::PathBuf::from(format!("/proc/{pid}"));
        let stat = fs::read_to_string(path.join("stat"))?;
        let (state, started) =
            parse_proc_stat(&stat).ok_or_else(|| io::Error::other("invalid proc stat"))?;
        if matches!(state, "Z" | "X") {
            return Ok(None);
        }
        let status = fs::read_to_string(path.join("status"))?;
        let uid = status
            .lines()
            .find_map(|line| line.strip_prefix("Uid:"))
            .and_then(|line| line.split_whitespace().next())
            .ok_or_else(|| io::Error::other("invalid proc owner"))?;
        let check = fs::read_to_string(path.join("stat"))?;
        let (check_state, check_started) = parse_proc_stat(&check)
            .ok_or_else(|| io::Error::new(io::ErrorKind::WouldBlock, "process identity changed"))?;
        if check_started != started {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "process identity changed",
            ));
        }
        if matches!(check_state, "Z" | "X") {
            return Ok(None);
        }
        Ok(Some(ProcessIdentity {
            process_id: pid,
            user_id: uid.parse().map_err(io::Error::other)?,
            started_at: started.to_owned(),
        }))
    }
    match read(pid) {
        Ok(identity) => Ok(identity),
        Err(e) if e.kind() == io::ErrorKind::NotFound || e.raw_os_error() == Some(libc::ESRCH) => {
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

#[cfg(any(test, all(target_os = "linux", feature = "cli")))]
fn parse_proc_stat(stat: &str) -> Option<(&str, &str)> {
    let (_, fields) = stat.rsplit_once(')')?;
    let mut fields = fields.split_whitespace();
    let state = fields.next()?;
    if state.len() != 1 {
        return None;
    }
    let started_at = fields.nth(18)?;
    Some((state, started_at))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};

    fn proc_stat(comm: &str, state: &str) -> String {
        format!("123 ({comm}) {state} 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 9876")
    }

    #[test]
    fn parse_proc_stat_reads_state_and_start_time() {
        for (record, expected) in [
            (proc_stat("worker", "S"), Some(("S", "9876"))),
            (proc_stat("a b) c", "R"), Some(("R", "9876"))),
            (proc_stat("worker", "Z"), Some(("Z", "9876"))),
            ("123 (worker) S 1 2 3".into(), None),
        ] {
            assert_eq!(parse_proc_stat(&record), expected);
        }
    }

    #[test]
    fn private_directory_setup_repairs_the_owned_settings_root_only() {
        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        fs::create_dir(&paths.root).unwrap();
        for mode in [0o755, 0o600] {
            fs::set_permissions(&paths.root, fs::Permissions::from_mode(mode)).unwrap();
            let error = validate_private_directory(&paths.root).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
            assert!(error.to_string().contains(&format!(
                "{}: expected mode 0700, found {mode:04o}",
                paths.root.display()
            )));
            prepare_existing_settings(home.path()).unwrap();
            validate_private_directory(&paths.root).unwrap();
        }
    }

    #[test]
    fn release_preserves_a_replacement_worker_lock() {
        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        let mut first = WorkerLease::acquire(&paths).unwrap();
        fs::remove_file(&paths.worker_lock).unwrap();
        let replacement = WorkerLease::acquire(&paths).unwrap();

        assert_eq!(
            first.release().unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert!(!first.is_held());
        assert!(paths.worker_lock.exists());
        assert_eq!(
            WorkerLease::acquire(&paths).err().unwrap().kind(),
            io::ErrorKind::AlreadyExists
        );
        drop(replacement);
        assert!(!paths.worker_lock.exists());
    }

    #[test]
    fn worker_access_preserves_the_os_denial() {
        for code in [libc::EPERM, libc::EACCES] {
            let error = WorkerAccessDenied::wrap(
                io::Error::from_raw_os_error(code),
                WorkerAccessDenied::Lock,
            );
            assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
            assert!(matches!(WorkerAccessDenied::from_io(&error),
                Some(WorkerAccessDenied::Lock(source)) if source.raw_os_error() == Some(code)));
        }
    }

    #[test]
    fn acquire_rejects_a_worker_lock_with_wrong_mode() {
        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        paths.prepare_run_directory().unwrap();
        fs::write(&paths.worker_lock, b"keep").unwrap();
        fs::set_permissions(&paths.worker_lock, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(
            WorkerLease::acquire(&paths).err().unwrap().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(fs::read(&paths.worker_lock).unwrap(), b"keep");
    }

    #[test]
    fn only_one_concurrent_worker_lease_is_acquired() {
        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        let start = Arc::new(Barrier::new(8));
        let handles = (0..8)
            .map(|_| {
                let paths = paths.clone();
                let start = Arc::clone(&start);
                std::thread::spawn(move || {
                    start.wait();
                    WorkerLease::acquire(&paths)
                })
            })
            .collect::<Vec<_>>();
        let mut leases = Vec::new();
        let mut errors = Vec::new();
        for handle in handles {
            match handle.join().unwrap() {
                Ok(lease) => leases.push(lease),
                Err(error) => errors.push(error),
            }
        }

        assert_eq!(leases.len(), 1);
        assert_eq!(errors.len(), 7);
        assert!(errors.iter().all(|error| matches!(
            error.kind(),
            io::ErrorKind::AlreadyExists | io::ErrorKind::WouldBlock
        )));
        drop(leases);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn process_identity_treats_a_zombie_as_exited() {
        use std::time::{Duration, Instant};

        let mut child = std::process::Command::new("/bin/true").spawn().unwrap();
        let pid = child.id();
        let deadline = Instant::now() + Duration::from_secs(2);
        let zombie = loop {
            if Instant::now() >= deadline {
                break false;
            }
            let stat_path = format!("/proc/{pid}/stat");
            let zombie = fs::read_to_string(stat_path)
                .ok()
                .and_then(|stat| parse_proc_stat(&stat).map(|(state, _)| state == "Z"))
                .unwrap_or(false);
            if zombie {
                break true;
            }
            std::thread::sleep(Duration::from_millis(5));
        };

        let identity = process_identity(pid);
        let status = child.wait();
        assert!(
            zombie,
            "child did not enter zombie state before the deadline"
        );
        assert_eq!(identity.unwrap(), None);
        assert!(status.unwrap().success());
    }
}
