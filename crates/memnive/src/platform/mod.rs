//! Local paths and process-lifetime ownership.
pub mod capture_since;
mod commands;
pub(crate) use commands::{command_from_path, set_variable, variable};
pub(crate) mod config;
pub mod directories;
mod location;
#[cfg(feature = "cli")]
pub(crate) use location::DirectorySnapshot;
pub(crate) use location::same_directory;
#[cfg(unix)]
#[path = "environment_unix.rs"]
pub(crate) mod environment;
#[cfg(windows)]
#[path = "environment_windows.rs"]
pub(crate) mod environment;
pub mod persona;

use std::{
    io,
    path::{Path, PathBuf},
};

#[cfg(unix)]
pub(crate) mod unix;
#[cfg(unix)]
pub use unix::WorkerLease;
#[cfg(unix)]
pub(crate) use unix::{
    append_private_file, ensure_private_directory, open_private_file, read_private_file,
    read_private_file as read_private_sqlite_file, validate_private_directory,
};
#[cfg(windows)]
pub(crate) mod windows;
#[cfg(windows)]
pub use windows::WorkerLease;
#[cfg(windows)]
pub(crate) use windows::{
    append_private_file, ensure_private_directory, open_private_file, read_private_file,
    read_private_sqlite_file, validate_private_directory,
};

/// Identity from the handle used for the read, including its access permissions.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct FileState {
    identity: Option<(u64, u64)>,
    #[cfg(unix)]
    permissions: std::fs::Permissions,
    #[cfg(windows)]
    dacl: Option<windows::FileDacl>,
}

impl FileState {
    pub(crate) fn read(path: &Path) -> io::Result<Option<(Vec<u8>, Self)>> {
        use std::io::Read;
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.custom_flags(
                windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT,
            );
        }
        let mut file = match options.open(path) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let state = Self::capture(&file)?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        Ok(Some((bytes, state)))
    }

    /// Only call after verifying that the destination still matches the read.
    pub(crate) fn prepare_replacement(
        file: &std::fs::File,
        original: Option<&Self>,
    ) -> io::Result<Self> {
        #[cfg(unix)]
        if let Some(state) = original {
            file.set_permissions(state.permissions.clone())?;
        }
        #[cfg(windows)]
        if let Some(dacl) = original.and_then(|state| state.dacl.as_ref()) {
            dacl.apply(file)?;
        }
        file.sync_all()?;
        let written = Self::capture(file)?;
        #[cfg(windows)]
        if let Some(before) = original.and_then(|state| state.dacl.as_ref())
            && !written
                .dacl
                .as_ref()
                .is_some_and(|after| before.preserved_by(after))
        {
            return Err(io::Error::other(
                "Could not preserve the settings file DACL. Check the file permissions and parent folder ACL.",
            ));
        }
        Ok(written)
    }

    fn capture(file: &std::fs::File) -> io::Result<Self> {
        let metadata = file.metadata()?;
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
            if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                return Err(io::Error::other(
                    "Settings file must not be a reparse point.",
                ));
            }
        }
        if !metadata.is_file() {
            return Err(io::Error::other("Expected a regular file."));
        }
        Ok(Self {
            identity: file_identity(file)?,
            #[cfg(unix)]
            permissions: metadata.permissions(),
            #[cfg(windows)]
            dacl: windows::FileDacl::read(file)?,
        })
    }
}

#[cfg(unix)]
fn file_identity(file: &std::fs::File) -> io::Result<Option<(u64, u64)>> {
    use std::os::unix::fs::MetadataExt;
    let meta = file.metadata()?;
    Ok(Some((meta.dev(), meta.ino())))
}

#[cfg(windows)]
fn file_identity(file: &std::fs::File) -> io::Result<Option<(u64, u64)>> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: file owns the handle throughout the call and info is writable.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::Unsupported {
            return Ok(None);
        }
        return Err(error);
    }
    let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    Ok((index != 0).then_some((u64::from(info.dwVolumeSerialNumber), index)))
}

/// An OS denial at a local Worker access boundary, carried through io::Error.
#[derive(Debug)]
pub enum WorkerAccessDenied {
    Lock(io::Error),
    Connect(io::Error),
}

impl WorkerAccessDenied {
    pub fn from_io(error: &io::Error) -> Option<&Self> {
        error.get_ref()?.downcast_ref()
    }

    #[cfg(unix)]
    pub(crate) fn wrap(error: io::Error, operation: fn(io::Error) -> Self) -> io::Error {
        // Validation can also return PermissionDenied, without an OS error.
        if error.kind() == io::ErrorKind::PermissionDenied && error.raw_os_error().is_some() {
            io::Error::new(error.kind(), operation(error))
        } else {
            error
        }
    }
}

impl std::fmt::Display for WorkerAccessDenied {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Lock(error) | Self::Connect(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for WorkerAccessDenied {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Lock(error) | Self::Connect(error) => Some(error),
        }
    }
}

pub(crate) fn private_stage(parent: &Path) -> io::Result<tempfile::TempDir> {
    let mut builder = tempfile::Builder::new();
    builder.prefix(".snapshot-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    let dir = builder.tempdir_in(long_path(parent)?)?;
    ensure_private_directory(dir.path())?;
    Ok(dir)
}

pub(crate) fn open_lock_file(path: &Path) -> io::Result<std::fs::File> {
    match open_private_file(path, true) {
        Ok(file) => Ok(file),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            #[cfg(unix)]
            {
                open_private_file(path, false)
            }
            #[cfg(windows)]
            {
                windows::open_private_file_with_write(path, false, true)
            }
        }
        Err(error) => Err(error),
    }
}

/// Persist directory entry changes on platforms that support directory fsync.
pub(crate) fn sync_directory(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    std::fs::File::open(path)?.sync_all()?;
    #[cfg(windows)]
    windows::sync_directory(path)?;
    Ok(())
}

/// A form of `path` that Windows accepts beyond MAX_PATH (260 characters).
///
/// Rust std adds the `\\?\` prefix itself for its own file functions. Direct
/// Win32 calls and tempfile's `persist` (MoveFileExW) do not, so they fail
/// with "path not found" under a deep home. The path is made absolute first,
/// because the prefixed form no longer resolves `.`, `..` or `/`. Elsewhere,
/// and for paths already in the verbatim form, it is unchanged.
pub(crate) fn long_path(path: &Path) -> io::Result<PathBuf> {
    #[cfg(windows)]
    {
        use std::{
            ffi::OsString,
            os::windows::ffi::{OsStrExt, OsStringExt},
            path::{Component, Prefix},
        };
        let absolute = std::path::absolute(path)?;
        let Some(Component::Prefix(prefix)) = absolute.components().next() else {
            return Ok(absolute);
        };
        let wide = absolute.as_os_str().encode_wide().collect::<Vec<_>>();
        let (head, rest): (&str, &[u16]) = match prefix.kind() {
            Prefix::Disk(_) => (r"\\?\", &wide),
            // `\\server\share\...` becomes `\\?\UNC\server\share\...`.
            Prefix::UNC(..) => (r"\\?\UNC\", &wide[2..]),
            // `\\.\C:\...` is still limited to MAX_PATH, so it becomes
            // `\\?\C:\...`, as std's own long-path handling does.
            Prefix::DeviceNS(_) => (r"\\?\", &wide[4..]),
            Prefix::Verbatim(_) | Prefix::VerbatimDisk(_) | Prefix::VerbatimUNC(..) => {
                return Ok(absolute);
            }
        };
        let mut long = head.encode_utf16().collect::<Vec<_>>();
        long.extend_from_slice(rest);
        Ok(PathBuf::from(OsString::from_wide(&long)))
    }
    #[cfg(not(windows))]
    Ok(path.to_path_buf())
}

/// Windows: a child's lookup of a program named without a path skips its
/// working directory, and relative PATH entries are dropped.
///
/// cmd.exe and CreateProcess otherwise look there before PATH. npm's `.cmd`
/// shims, such as `codex.cmd` and `claude.cmd`, start node by bare name, so a
/// child started in a project checkout could run a `node` planted there. Call
/// this after `env_clear` and setting the child's environment.
#[cfg(windows)]
pub(crate) fn skip_working_directory_lookup(command: &mut tokio::process::Command) {
    command.env("NoDefaultCurrentDirectoryInExePath", "1");
    let paths = command
        .as_std()
        .get_envs()
        .find(|(name, _)| name.to_string_lossy().eq_ignore_ascii_case("PATH"))
        .and_then(|(_, value)| value)
        .map(absolute_path_entries);
    if let Some(paths) = paths {
        command.env("PATH", paths);
    }
}

/// Split entries hold no quote (Windows) or separator (elsewhere), so they
/// always join again; Windows quotes an entry containing `;` once more.
pub(crate) fn absolute_path_entries(paths: &std::ffi::OsStr) -> std::ffi::OsString {
    std::env::join_paths(std::env::split_paths(paths).filter(|path| path.is_absolute()))
        .expect("split PATH entries join again")
}

/// Find the first executable in absolute PATH entries, trying each directory's
/// candidate names in order. Relative entries must not resolve in a checkout.
pub fn find_program(paths: &std::ffi::OsStr, candidates: &[&str]) -> Option<PathBuf> {
    std::env::split_paths(paths)
        .filter(|directory| directory.is_absolute())
        .flat_map(|directory| candidates.iter().map(move |name| directory.join(name)))
        .find(|candidate| {
            let Ok(metadata) = std::fs::metadata(candidate) else {
                return false;
            };
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if metadata.permissions().mode() & 0o111 == 0 {
                    return false;
                }
            }
            metadata.is_file()
        })
}

#[derive(Clone, Debug)]
pub struct PlatformPaths {
    pub home: PathBuf,
    pub root: PathBuf,
    pub database: PathBuf,
    pub worker_lock: PathBuf,
    pub worker_endpoint: PathBuf,
}

#[cfg(unix)]
fn socket_path_limit() -> usize {
    // SAFETY: sockaddr_un contains only integer fields and arrays of integers.
    let address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    address.sun_path.len() - 1
}

#[cfg(unix)]
#[derive(Debug)]
pub struct SocketPathTooLong(PathBuf);

#[cfg(unix)]
impl std::fmt::Display for SocketPathTooLong {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Unix socket path {} is {} bytes long (limit {} bytes). Please use a shorter home path.",
            self.0.display(),
            self.0.as_os_str().len(),
            socket_path_limit()
        )
    }
}

#[cfg(unix)]
impl std::error::Error for SocketPathTooLong {}

pub(crate) const V1_REPLACEMENT: &str = "replacement.v1";

pub(crate) fn present(path: &Path) -> io::Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_symlink() => Err(persona::unexpected(
            None,
            path.file_name().unwrap_or_default(),
        )),
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

impl PlatformPaths {
    pub(crate) fn archival_pending(&self) -> io::Result<bool> {
        Ok(present(&self.discard_stage())? || present(&self.incomplete_journal())?)
    }

    pub(crate) fn persona_ids(&self) -> io::Result<Vec<String>> {
        self.persona_ids_with_damage(Err)
    }

    // Only structural damage can be skipped. Failures to read the directory
    // or its metadata must still stop archival.
    pub(crate) fn persona_ids_with_damage(
        &self,
        on_damage: impl Fn(io::Error) -> io::Result<()>,
    ) -> io::Result<Vec<String>> {
        let root = self.root.join("personas");
        match std::fs::symlink_metadata(&root) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => {
                on_damage(io::Error::other("Cannot inspect personas."))?;
                return Ok(Vec::new());
            }
        }
        let mut ids = Vec::new();
        for entry in std::fs::read_dir(root)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_symlink() {
                on_damage(io::Error::other("Cannot inspect a linked persona."))?;
                continue;
            }
            if kind.is_dir() {
                match std::fs::symlink_metadata(entry.path().join("persona.db")) {
                    Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                    result => result?,
                };
                let Some(id) = entry
                    .file_name()
                    .into_string()
                    .ok()
                    .filter(|id| persona::valid_id(id))
                else {
                    on_damage(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("Invalid persona directory name: {}", entry.path().display()),
                    ))?;
                    continue;
                };
                ids.push(id);
            }
        }
        ids.sort();
        Ok(ids)
    }

    pub(crate) fn replacement_pending(&self) -> io::Result<bool> {
        Ok(present(&self.bundle_replacement())? || present(&self.root.join(V1_REPLACEMENT))?)
    }

    pub(crate) fn bundle_replacement(&self) -> PathBuf {
        self.root.join("replacement.v2")
    }

    pub(crate) fn incomplete_journal(&self) -> PathBuf {
        self.root
            .join("discarded-personas/.incomplete-pending.json")
    }

    pub(crate) fn discard_stage(&self) -> PathBuf {
        self.root.join("discarded-personas/.pending")
    }

    pub fn has_personas(&self) -> bool {
        !matches!(self.persona_ids(), Ok(ids) if ids.is_empty())
    }

    pub fn check_serve(&self) -> io::Result<()> {
        // Keep refusing an unreadable inventory, even though any number of
        // local personas can now coexist with a server.
        self.persona_ids().map(drop)
    }

    pub fn validate_home(home: &Path) -> io::Result<()> {
        if !home.is_absolute()
            || home
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "home must be an absolute path without parent traversal",
            ));
        }
        Ok(())
    }

    fn with_root(home: &Path, root: PathBuf) -> io::Result<Self> {
        let worker_lock = root.join("run").join("worker.lock");
        #[cfg(unix)]
        let worker_endpoint = root.join("run/worker.sock");
        #[cfg(unix)]
        if worker_endpoint.as_os_str().len() > socket_path_limit() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                SocketPathTooLong(worker_endpoint),
            ));
        }
        #[cfg(windows)]
        let worker_endpoint = windows::pipe_name(&worker_lock)?;
        Ok(Self {
            home: home.to_path_buf(),
            database: root.join("data").join("memory.sqlite3"),
            root,
            worker_lock,
            worker_endpoint,
        })
    }

    pub(crate) fn prepare_run_directory(&self) -> io::Result<()> {
        ensure_private_directory(&self.root)?;
        ensure_private_directory(&self.root.join("run"))
    }
}

#[cfg(windows)]
pub(crate) use windows::{
    history_handle_path, verify_history_source_handle, verify_history_source_owner,
};

#[cfg(test)]
mod tests {
    #[test]
    fn directory_sync_accepts_a_private_directory_and_reports_missing_paths() {
        use super::{io, sync_directory};
        let temp = tempfile::tempdir().unwrap();
        sync_directory(temp.path()).unwrap();
        assert_eq!(
            sync_directory(&temp.path().join("absent"))
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotFound
        );
    }

    #[test]
    fn persona_ids_match_the_admin_contract_and_config() {
        use serde_json::json;

        for (id, valid) in [
            ("0", true),
            ("a-b_c", true),
            (&"z".repeat(40), true),
            ("", false),
            ("Mira", false),
            ("mIra", false),
            ("-mira", false),
            ("_mira", false),
            (&"a".repeat(41), false),
            ("a/b", false),
            (r"a\b", false),
            ("あ", false),
        ] {
            let input = json!({"personaId":id});
            assert_eq!(super::persona::valid_id(id), valid, "{id:?}");
            assert_eq!(
                memnive_protocol::contract::operation_input("admin.persona.inspect", &input),
                valid,
                "{id:?}"
            );
            for field in [
                "personaId",
                "personaLearning",
                "personaEmbedding",
                "personaWorkBoundary",
            ] {
                let mut settings = json!({"schemaVersion":1,"revision":0});
                settings[field] = if field == "personaId" {
                    json!(id)
                } else {
                    json!({(id):true})
                };
                assert_eq!(
                    super::config::parse(std::path::Path::new("config.json"), &settings).is_ok(),
                    valid,
                    "{field} {id:?}"
                );
            }
        }
    }

    #[test]
    fn persona_archival_pending_rejects_linked_journals_and_checks_both_paths() {
        let home = tempfile::tempdir().unwrap();
        let paths = super::PlatformPaths::for_home(home.path()).unwrap();
        assert!(!paths.archival_pending().unwrap());
        std::fs::create_dir_all(paths.discard_stage()).unwrap();
        assert!(paths.archival_pending().unwrap());
        std::fs::remove_dir(paths.discard_stage()).unwrap();
        std::fs::write(paths.incomplete_journal(), []).unwrap();
        assert!(paths.archival_pending().unwrap());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("missing", paths.discard_stage()).unwrap();
            assert!(paths.archival_pending().is_err());
        }
    }

    #[test]
    fn persona_ids_reject_invalid_database_directories() {
        let home = tempfile::tempdir().unwrap();
        let paths = super::PlatformPaths::for_home(home.path()).unwrap();
        let dir = paths.root.join("personas").join("-invalid");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(paths.root.join("personas/.DS_Store"), []).unwrap();
        assert!(paths.persona_ids().unwrap().is_empty());
        std::fs::write(dir.join("persona.db"), []).unwrap();
        let error = paths.persona_ids().unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
        assert!(error.to_string().contains(&dir.display().to_string()));
        assert!(paths.has_personas());
        assert!(paths.check_serve().is_err());
    }

    #[cfg(unix)]
    #[test]
    fn unix_socket_path_limit_counts_bytes_and_reserves_the_nul() {
        use super::*;
        let limit = socket_path_limit();
        let suffix = "/.memnive/run/worker.sock";
        let home = format!("/é{}", "a".repeat(limit - suffix.len() - "/é".len()));
        let paths = PlatformPaths::for_home(Path::new(&home)).unwrap();
        assert_eq!(paths.worker_endpoint.as_os_str().len(), limit);
        assert!(std::os::unix::net::SocketAddr::from_pathname(paths.worker_endpoint).is_ok());
        let home = format!("{home}x");
        let error = PlatformPaths::for_home(Path::new(&home))
            .unwrap_err()
            .to_string();
        for part in [
            format!("{home}{suffix}"),
            format!("{} bytes", limit + 1),
            format!("limit {limit} bytes"),
            "use a shorter home path".into(),
        ] {
            assert!(error.contains(&part), "{error}");
        }
    }

    #[test]
    fn program_lookup_requires_absolute_entries_and_executable_files_in_order() {
        use std::{fs, path::Path};

        let current = std::env::current_dir().unwrap();
        let root = tempfile::tempdir_in(&current).unwrap();
        let first = root.path().join("first");
        let second = root.path().join("second");
        fs::create_dir_all(first.join("native")).unwrap();
        fs::create_dir(&second).unwrap();
        let shim = first.join("shim");
        let native = second.join("native");
        for path in [&shim, &native] {
            fs::write(path, "").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
            }
        }
        let candidates = ["native", "shim"];
        let paths = std::env::join_paths([first.as_path(), second.as_path()]).unwrap();
        // A directory named native is skipped; the earlier shim still wins.
        assert_eq!(super::find_program(&paths, &candidates), Some(shim.clone()));
        let relative = first.strip_prefix(&current).unwrap();
        let paths = std::env::join_paths([Path::new(""), relative, second.as_path()]).unwrap();
        assert_eq!(
            super::find_program(&paths, &candidates),
            Some(native.clone())
        );
        let paths = std::env::join_paths([relative]).unwrap();
        assert_eq!(super::find_program(&paths, &candidates), None);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&shim, fs::Permissions::from_mode(0o600)).unwrap();
            let paths = std::env::join_paths([first.as_path(), second.as_path()]).unwrap();
            assert_eq!(super::find_program(&paths, &candidates), Some(native));
        }
        fs::remove_dir(first.join("native")).unwrap();
        fs::copy(&shim, first.join("native")).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(first.join("native"), fs::Permissions::from_mode(0o700)).unwrap();
        }
        let paths = std::env::join_paths([first]).unwrap();
        assert_eq!(
            super::find_program(&paths, &candidates),
            Some(root.path().join("first/native"))
        );
    }

    #[test]
    fn path_filter_keeps_only_absolute_entries() {
        use std::path::Path;

        #[cfg(unix)]
        let absolute = [Path::new("/usr/bin"), Path::new("/opt/node/bin")];
        #[cfg(windows)]
        let absolute = [
            Path::new(r"C:\Windows\System32"),
            Path::new(r"C:\Program Files\nodejs"),
        ];
        let paths = std::env::join_paths([
            Path::new("."),
            absolute[0],
            Path::new("bin"),
            Path::new(""),
            absolute[1],
            Path::new("node_modules/.bin"),
            #[cfg(windows)]
            Path::new(r"\foo"),
            #[cfg(windows)]
            Path::new(r"C:foo"),
        ])
        .unwrap();
        assert_eq!(
            super::absolute_path_entries(&paths),
            std::env::join_paths(absolute).unwrap()
        );
        let relative = std::env::join_paths([".", "bin", ""]).unwrap();
        assert!(super::absolute_path_entries(&relative).is_empty());
        #[cfg(windows)]
        assert_eq!(
            super::absolute_path_entries(std::ffi::OsStr::new(r#""C:\a;b";.;C:\Windows\System32"#)),
            std::ffi::OsString::from(r#""C:\a;b";C:\Windows\System32"#)
        );
    }

    #[cfg(windows)]
    #[test]
    fn long_path_prefixes_absolute_windows_paths_once() {
        use super::long_path;
        use std::path::{Path, PathBuf};
        let long = |path: &str| long_path(Path::new(path)).unwrap();
        assert_eq!(long(r"C:\a\..\b/c"), PathBuf::from(r"\\?\C:\b\c"));
        assert_eq!(
            long(r"\\server\share\dir"),
            PathBuf::from(r"\\?\UNC\server\share\dir")
        );
        assert_eq!(long(r"\\?\C:\x"), PathBuf::from(r"\\?\C:\x"));
        assert_eq!(long(r"\\.\C:\x"), PathBuf::from(r"\\?\C:\x"));
        let relative = long("relative");
        assert!(
            relative.as_os_str().to_string_lossy().starts_with(r"\\?\"),
            "{}",
            relative.display()
        );
        assert!(relative.ends_with("relative"));
    }

    #[cfg(windows)]
    #[test]
    fn private_directories_and_files_work_beyond_max_path() {
        let base = tempfile::tempdir().unwrap();
        let deep = base.path().join("d".repeat(120)).join("e".repeat(120));
        std::fs::create_dir_all(&deep).unwrap();
        // CreateDirectoryW stops at 248 characters, other calls at 260.
        let directory = deep.join("private");
        assert!(directory.as_os_str().len() > 260);
        super::ensure_private_directory(&directory).unwrap();
        super::validate_private_directory(&directory).unwrap();
        let file = directory.join("file");
        super::open_private_file(&file, true).unwrap();
        super::read_private_file(&file).unwrap();
    }
}

#[cfg(windows)]
mod windows_directory;

pub(crate) fn directory(value: &serde_json::Value) -> crate::error::DispatchResult<String> {
    let fail = || {
        let mut error = crate::error::DispatchError::new(
            "SCOPE_DENIED",
            -32001,
            "The working directory could not be verified.",
        );
        error.reason = Some("WORKING_DIRECTORY_UNVERIFIED");
        error
    };
    resolve_directory(Path::new(value.as_str().ok_or_else(fail)?)).map_err(|_| fail())
}

pub(crate) fn resolve_directory(path: &Path) -> io::Result<String> {
    if !path.has_root() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    #[cfg(unix)]
    let path = std::fs::canonicalize(path)?;
    #[cfg(windows)]
    let path = windows_directory::resolve(path)?;
    if !std::fs::metadata(&path)?.is_dir() {
        return Err(io::ErrorKind::NotADirectory.into());
    }
    path.into_os_string()
        .into_string()
        .map_err(|_| io::ErrorKind::InvalidData.into())
}

#[cfg(test)]
mod directory_tests {
    #[test]
    fn unverifiable_directory_returns_a_reason_without_entry_guidance() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("file");
        std::fs::write(&file, "").unwrap();
        for input in [
            serde_json::Value::Null,
            serde_json::json!("relative/path"),
            serde_json::json!(root.path().join("missing")),
            serde_json::json!(file),
        ] {
            let error = super::directory(&input).unwrap_err();
            assert_eq!(error.code, "SCOPE_DENIED");
            assert_eq!(error.reason, Some("WORKING_DIRECTORY_UNVERIFIED"));
            assert_eq!(
                error.message,
                "The working directory could not be verified."
            );
        }
        assert!(super::directory(&serde_json::json!(root.path())).is_ok());
    }
}
