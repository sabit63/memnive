use super::PlatformPaths;
use sha2::{Digest, Sha256};
use std::{
    ffi::OsStr,
    fs, io,
    os::windows::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
    ptr,
    sync::mpsc,
    thread,
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE, LocalFree, WAIT_ABANDONED, WAIT_OBJECT_0, WAIT_TIMEOUT},
    Security::{
        Authorization::{
            ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
            SDDL_REVISION_1,
        },
        DACL_SECURITY_INFORMATION, GetTokenInformation, PROTECTED_DACL_SECURITY_INFORMATION, PSID,
        SECURITY_ATTRIBUTES, SetFileSecurityW, TOKEN_QUERY, TokenUser,
    },
    Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT,
    System::Threading::{
        CreateMutexW, GetCurrentProcess, OpenProcessToken, ReleaseMutex, WaitForSingleObject,
    },
};

fn wide(value: &OsStr) -> io::Result<Vec<u16>> {
    let mut value: Vec<_> = value.encode_wide().collect();
    if value.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "NUL in Windows name",
        ));
    }
    value.push(0);
    Ok(value)
}

pub(super) fn sync_directory(path: &Path) -> io::Result<()> {
    use windows_sys::Win32::{
        Foundation::{
            ERROR_ACCESS_DENIED, ERROR_INVALID_FUNCTION, ERROR_INVALID_HANDLE,
            ERROR_INVALID_PARAMETER, ERROR_NOT_SUPPORTED, ERROR_PRIVILEGE_NOT_HELD,
            ERROR_SHARING_VIOLATION, GENERIC_WRITE, INVALID_HANDLE_VALUE,
        },
        Storage::FileSystem::{
            CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_DELETE, FILE_SHARE_READ,
            FILE_SHARE_WRITE, FlushFileBuffers, OPEN_EXISTING,
        },
    };

    let name = wide(super::long_path(path)?.as_os_str())?;
    // SAFETY: name is NUL terminated and lives through the call. No security
    // attributes or template handle are supplied.
    let raw = unsafe {
        CreateFileW(
            name.as_ptr(),
            GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            ptr::null_mut(),
        )
    };
    let error = if raw == INVALID_HANDLE_VALUE {
        io::Error::last_os_error()
    } else {
        let directory = Handle(raw);
        // SAFETY: directory owns the live handle until the flush returns.
        if unsafe { FlushFileBuffers(directory.0) } != 0 {
            return Ok(());
        }
        io::Error::last_os_error()
    };
    // Some filesystems reject directory flushes even for a writable directory.
    match error.raw_os_error().map(|code| code as u32) {
        Some(
            ERROR_ACCESS_DENIED
            | ERROR_SHARING_VIOLATION
            | ERROR_PRIVILEGE_NOT_HELD
            | ERROR_INVALID_FUNCTION
            | ERROR_NOT_SUPPORTED
            | ERROR_INVALID_HANDLE
            | ERROR_INVALID_PARAMETER,
        ) => Ok(()),
        _ => Err(error),
    }
}

fn name_digest(path: &Path) -> io::Result<String> {
    // Resolve existing ancestors so first setup and later connections use the same name.
    let mut ancestor = path;
    let mut suffix = Vec::new();
    let mut path = loop {
        match fs::canonicalize(ancestor) {
            Ok(path) => break path,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let (Some(parent), Some(name)) = (ancestor.parent(), ancestor.file_name()) else {
                    return Err(error);
                };
                suffix.push(name);
                ancestor = parent;
            }
            Err(error) => return Err(error),
        }
    };
    for name in suffix.into_iter().rev() {
        path.push(name);
    }
    let path = path
        .to_str()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path is not Unicode"))?;
    let digest = Sha256::digest(path.to_lowercase().as_bytes());
    Ok(crate::encoding::hex(&digest[..16]))
}

pub(crate) fn pipe_name(lock: &Path) -> io::Result<PathBuf> {
    Ok(PathBuf::from(format!(
        r"\\.\pipe\memnive-{}",
        name_digest(lock)?
    )))
}

struct Handle(HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: this wrapper owns one non-null handle returned by Win32.
        unsafe {
            CloseHandle(self.0);
        }
    }
}

/// This process token's user SID in an aligned allocation.
struct TokenSid(Vec<usize>);
impl TokenSid {
    /// The token's user.
    fn user() -> io::Result<Self> {
        // SAFETY: the token handle is owned, and the first call sizes the
        // aligned buffer before the second call writes into it.
        unsafe {
            let mut token = ptr::null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return Err(io::Error::last_os_error());
            }
            let token = Handle(token);
            let mut length = 0;
            GetTokenInformation(token.0, TokenUser, ptr::null_mut(), 0, &mut length);
            if (length as usize) < std::mem::size_of::<PSID>() {
                return Err(io::Error::last_os_error());
            }
            let mut buffer = vec![0usize; (length as usize).div_ceil(std::mem::size_of::<usize>())];
            if GetTokenInformation(
                token.0,
                TokenUser,
                buffer.as_mut_ptr().cast(),
                length,
                &mut length,
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(Self(buffer))
        }
    }

    fn sid(&self) -> PSID {
        // SAFETY: TOKEN_USER begins with the SID pointer in the aligned buffer.
        unsafe { *self.0.as_ptr().cast::<PSID>() }
    }
}

/// The owner SID of a kernel object, kept valid by its descriptor.
struct ObjectOwner {
    _descriptor: OwnerSecurity,
    sid: PSID,
}
fn object_owner(handle: HANDLE) -> io::Result<ObjectOwner> {
    use windows_sys::Win32::Security::{
        Authorization::{GetSecurityInfo, SE_KERNEL_OBJECT},
        OWNER_SECURITY_INFORMATION,
    };
    // SAFETY: the handle is live for this call; the owner points into the
    // returned descriptor, which ObjectOwner frees with LocalFree.
    unsafe {
        let mut sid = ptr::null_mut();
        let mut descriptor = ptr::null_mut();
        let status = GetSecurityInfo(
            handle,
            SE_KERNEL_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut sid,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut descriptor,
        );
        if status != 0 {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        let descriptor = OwnerSecurity(descriptor);
        if sid.is_null() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "kernel object has no owner",
            ));
        }
        Ok(ObjectOwner {
            _descriptor: descriptor,
            sid,
        })
    }
}

/// A security descriptor with an explicit owner. Win32 copies it when creating a kernel object.
pub(crate) struct OwnerSecurity(*mut std::ffi::c_void);
impl OwnerSecurity {
    pub(crate) fn new(directory: bool) -> io::Result<Self> {
        Self::with_rights(directory, if directory { "FA" } else { "GA" })
    }

    fn with_rights(directory: bool, rights: &str) -> io::Result<Self> {
        let flags = if directory { "OICI" } else { "" };
        Self::for_user(|sid| format!("O:{sid}D:P(A;{flags};{rights};;;{sid})"))
    }

    fn for_user(sddl: impl FnOnce(&str) -> String) -> io::Result<Self> {
        let user = TokenSid::user()?;
        // SAFETY: every buffer remains alive for its call, and the string SID
        // is freed with LocalFree once it has been copied.
        unsafe {
            let mut sid = ptr::null_mut();
            if ConvertSidToStringSidW(user.sid(), &mut sid) == 0 {
                return Err(io::Error::last_os_error());
            }
            let mut len = 0;
            while *sid.add(len) != 0 {
                len += 1;
            }
            let sid_text = String::from_utf16_lossy(std::slice::from_raw_parts(sid, len));
            LocalFree(sid.cast());
            let descriptor = wide(OsStr::new(&sddl(&sid_text)))?;
            let mut result = ptr::null_mut();
            if ConvertStringSecurityDescriptorToSecurityDescriptorW(
                descriptor.as_ptr(),
                SDDL_REVISION_1,
                &mut result,
                ptr::null_mut(),
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(Self(result))
        }
    }

    pub(crate) fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.0,
            bInheritHandle: 0,
        }
    }
}
impl Drop for OwnerSecurity {
    fn drop(&mut self) {
        // SAFETY: The Win32 security APIs used here return descriptors freed by LocalFree.
        unsafe {
            LocalFree(self.0);
        }
    }
}

pub(crate) fn ensure_private_directory(path: &Path) -> io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::CreateDirectoryW;
    let descriptor = OwnerSecurity::new(true)?;
    let name = wide(super::long_path(path)?.as_os_str())?;
    // Publish the owner-only ACL with the directory. Creating it with inherited
    // permissions first lets concurrent key setup observe an insecure path.
    // SAFETY: the path and descriptor remain alive; Windows copies the ACL.
    if unsafe { CreateDirectoryW(name.as_ptr(), &descriptor.attributes()) } == 0 {
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::AlreadyExists {
            return Err(error);
        }
    }
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "{}: expected a directory without a reparse point",
                path.display()
            ),
        ));
    }
    // SAFETY: the path and descriptor remain valid throughout this call.
    if unsafe {
        SetFileSecurityW(
            name.as_ptr(),
            DACL_SECURITY_INFORMATION
                | PROTECTED_DACL_SECURITY_INFORMATION
                | windows_sys::Win32::Security::OWNER_SECURITY_INFORMATION,
            descriptor.0,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(crate) fn open_private_file(path: &Path, create_new: bool) -> io::Result<fs::File> {
    open_private_file_with_write(path, create_new, create_new)
}

/// Creates an exclusive new file with its owner-only DACL in place at publication.
pub(crate) fn create_private_file(path: &Path) -> io::Result<fs::File> {
    create_file(path, &OwnerSecurity::with_rights(false, "FA")?)
}

#[derive(Clone, Debug, Eq)]
pub(crate) struct FileDacl {
    // ACLs passed to SetSecurityInfo must be DWORD-aligned.
    words: Vec<u32>,
    // Raw ACE records avoid trailing ACL padding differences.
    aces: Vec<Vec<u8>>,
    protected: bool,
}

impl PartialEq for FileDacl {
    fn eq(&self, other: &Self) -> bool {
        self.protected == other.protected && self.aces == other.aces
    }
}

impl FileDacl {
    pub(crate) fn preserved_by(&self, after: &Self) -> bool {
        if self.protected != after.protected {
            return false;
        }
        if self.protected {
            return self.aces == after.aces;
        }
        // Unprotected DACLs recalculate inherited ACEs (INHERITED_ACE = 0x10)
        // from the parent directory. Compare explicit ACEs and protection flag.
        fn explicit(aces: &[Vec<u8>]) -> Vec<&Vec<u8>> {
            aces.iter()
                .filter(|ace| ace.get(1).is_some_and(|flags| flags & 0x10 == 0))
                .collect()
        }
        explicit(&self.aces) == explicit(&after.aces)
    }

    pub(crate) fn read(file: &fs::File) -> io::Result<Option<Self>> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Security::{
            ACE_HEADER,
            Authorization::{GetSecurityInfo, SE_FILE_OBJECT},
            GetAce, GetSecurityDescriptorControl, IsValidAcl, SE_DACL_PROTECTED,
        };
        let mut acl = ptr::null_mut();
        let mut descriptor = ptr::null_mut();
        // SAFETY: file stays open and the returned descriptor owns the ACL.
        let status = unsafe {
            GetSecurityInfo(
                file.as_raw_handle(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                ptr::null_mut(),
                ptr::null_mut(),
                &mut acl,
                ptr::null_mut(),
                &mut descriptor,
            )
        };
        if status != 0 {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        let descriptor = OwnerSecurity(descriptor);
        if acl.is_null() {
            return Ok(None);
        }
        let mut control = 0;
        let mut revision = 0;
        // SAFETY: GetSecurityInfo returned a live descriptor and writable outputs are local.
        if unsafe { GetSecurityDescriptorControl(descriptor.0, &mut control, &mut revision) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: The non-null ACL belongs to descriptor, retained through the copy.
        let (words, aces) = unsafe {
            if IsValidAcl(acl) == 0 {
                return Err(io::Error::other("Invalid settings file DACL."));
            }
            let size = usize::from((*acl).AclSize);
            let mut words = vec![0u32; size.div_ceil(4)];
            ptr::copy_nonoverlapping(acl.cast::<u8>(), words.as_mut_ptr().cast::<u8>(), size);
            let mut aces = Vec::with_capacity(usize::from((*acl).AceCount));
            for index in 0..u32::from((*acl).AceCount) {
                let mut entry = ptr::null_mut();
                if GetAce(acl, index, &mut entry) == 0 || entry.is_null() {
                    return Err(io::Error::last_os_error());
                }
                let ace_size = usize::from((*entry.cast::<ACE_HEADER>()).AceSize);
                aces.push(std::slice::from_raw_parts(entry.cast::<u8>(), ace_size).to_vec());
            }
            (words, aces)
        };
        Ok(Some(Self {
            words,
            aces,
            protected: control & SE_DACL_PROTECTED != 0,
        }))
    }

    pub(super) fn apply(&self, file: &fs::File) -> io::Result<()> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::{
            Foundation::INVALID_HANDLE_VALUE,
            Security::{
                Authorization::{SE_FILE_OBJECT, SetSecurityInfo},
                UNPROTECTED_DACL_SECURITY_INFORMATION,
            },
            Storage::FileSystem::{
                FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, READ_CONTROL, ReOpenFile,
                WRITE_DAC,
            },
        };
        // SAFETY: Reopen the same live temporary file without resolving its name.
        let handle = unsafe {
            ReOpenFile(
                file.as_raw_handle(),
                READ_CONTROL | WRITE_DAC,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                0,
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let handle = Handle(handle);
        let protection = if self.protected {
            PROTECTED_DACL_SECURITY_INFORMATION
        } else {
            UNPROTECTED_DACL_SECURITY_INFORMATION
        };
        // SAFETY: handle remains open and words holds an aligned copy of the validated ACL.
        let status = unsafe {
            SetSecurityInfo(
                handle.0,
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | protection,
                ptr::null_mut(),
                ptr::null_mut(),
                self.words.as_ptr().cast(),
                ptr::null(),
            )
        };
        if status != 0 {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        Ok(())
    }
}

fn create_file(path: &Path, descriptor: &OwnerSecurity) -> io::Result<fs::File> {
    use std::os::windows::io::FromRawHandle;
    use windows_sys::Win32::{
        Foundation::{GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE},
        Storage::FileSystem::{
            CREATE_NEW, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_DELETE, FILE_SHARE_READ,
            FILE_SHARE_WRITE,
        },
    };
    let name = wide(super::long_path(path)?.as_os_str())?;
    // SAFETY: name and security descriptor live through the call; no template handle is used.
    let handle = unsafe {
        CreateFileW(
            name.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            &descriptor.attributes(),
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: CreateFileW returned a new handle and transfers ownership to File.
    Ok(unsafe { fs::File::from_raw_handle(handle) })
}

pub(crate) fn open_private_file_with_write(
    path: &Path,
    create_new: bool,
    write: bool,
) -> io::Result<fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
    let file = fs::OpenOptions::new()
        .read(true)
        .write(write)
        .create_new(create_new)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "{}: expected a regular file without a reparse point",
                path.display()
            ),
        ));
    }
    let descriptor = OwnerSecurity::with_rights(false, "FA")?;
    let path = wide(super::long_path(path)?.as_os_str())?;
    // SAFETY: the path and security descriptor remain valid throughout the call.
    if unsafe {
        SetFileSecurityW(
            path.as_ptr(),
            DACL_SECURITY_INFORMATION
                | PROTECTED_DACL_SECURITY_INFORMATION
                | windows_sys::Win32::Security::OWNER_SECURITY_INFORMATION,
            descriptor.0,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(file)
}

/// The prefix under which this process opens the user's private namespace.
const NAMESPACE_ALIAS: &str = "memnive-user";

/// A private namespace bounded by the current user's SID. Only a token that
/// holds every boundary SID can create it, and its owner-only DACL keeps
/// other users from opening it, so they cannot claim these names first. It
/// is shared by all logon sessions, so a second Worker for the same home
/// cannot start over Remote Desktop or after switching users. It lasts while
/// a handle is open, so this process keeps one for its whole lifetime.
struct UserNamespace {
    _handle: HANDLE,
}
// SAFETY: the handle is never closed, and Win32 lets any thread name objects in it.
unsafe impl Send for UserNamespace {}

fn user_namespace() -> io::Result<()> {
    static NAMESPACE: std::sync::Mutex<Option<UserNamespace>> = std::sync::Mutex::new(None);
    let mut namespace = NAMESPACE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if namespace.is_none() {
        // A process can bind a namespace to one alias only once.
        *namespace = Some(open_user_namespace(NAMESPACE_ALIAS)?);
    }
    Ok(())
}

fn open_user_namespace(alias: &str) -> io::Result<UserNamespace> {
    use windows_sys::Win32::{
        Foundation::{ERROR_ALREADY_EXISTS, ERROR_PATH_NOT_FOUND},
        System::Threading::{
            AddSIDToBoundaryDescriptor, CreateBoundaryDescriptorW, CreatePrivateNamespaceW,
            DeleteBoundaryDescriptor, OpenPrivateNamespaceW,
        },
    };
    let user = TokenSid::user()?;
    let security = OwnerSecurity::new(false)?;
    let boundary_name = wide(OsStr::new("memnive-worker"))?;
    let alias = wide(OsStr::new(alias))?;
    // SAFETY: the boundary descriptor is owned here and deleted after use; the
    // SID, names and attributes stay alive through every call.
    unsafe {
        let mut boundary = CreateBoundaryDescriptorW(boundary_name.as_ptr(), 0);
        if boundary.is_null() {
            return Err(io::Error::last_os_error());
        }
        let opened = (|| {
            if AddSIDToBoundaryDescriptor(&mut boundary, user.sid()) == 0 {
                return Err(io::Error::last_os_error());
            }
            for _ in 0..3 {
                let created =
                    CreatePrivateNamespaceW(&security.attributes(), boundary, alias.as_ptr());
                if !created.is_null() {
                    return Ok(UserNamespace { _handle: created });
                }
                let error = io::Error::last_os_error();
                if error.raw_os_error() != Some(ERROR_ALREADY_EXISTS as i32) {
                    return Err(error);
                }
                let existing = OpenPrivateNamespaceW(boundary, alias.as_ptr());
                if !existing.is_null() {
                    return Ok(UserNamespace { _handle: existing });
                }
                let error = io::Error::last_os_error();
                if error.raw_os_error() != Some(ERROR_PATH_NOT_FOUND as i32) {
                    return Err(error);
                }
                // Its last holder closed it between the two calls; create it again.
            }
            Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Worker namespace changed during acquisition",
            ))
        })();
        DeleteBoundaryDescriptor(boundary);
        opened
    }
}

/// The user namespace name excludes Workers in every session.
fn lease_name(paths: &PlatformPaths) -> io::Result<Vec<u16>> {
    user_namespace()?;
    let digest = name_digest(&paths.worker_lock)?;
    wide(OsStr::new(&format!(
        "{NAMESPACE_ALIAS}\\memnive-worker-{digest}"
    )))
}

/// Opens or creates the named Mutex and takes it without waiting.
fn lock_mutex(name: &[u16], security: &OwnerSecurity) -> io::Result<Handle> {
    // SAFETY: Win32 copies these attributes; the live handle belongs to the
    // calling thread and is never shared as a raw pointer.
    let raw = unsafe { CreateMutexW(&security.attributes(), 0, name.as_ptr()) };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    let mutex = Handle(raw);
    // SAFETY: mutex is a live Mutex handle; zero means nonblocking.
    match unsafe { WaitForSingleObject(mutex.0, 0) } {
        WAIT_OBJECT_0 | WAIT_ABANDONED => Ok(mutex),
        WAIT_TIMEOUT => Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "Worker ownership is already held",
        )),
        _ => Err(io::Error::last_os_error()),
    }
}

fn release_mutex(mutex: &Handle) -> io::Result<()> {
    // SAFETY: the caller acquired this Mutex on the current thread.
    if unsafe { ReleaseMutex(mutex.0) } == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Uses named Mutexes, acquired and released on one thread.
/// It can safely be moved between tasks in a host's multithreaded executor.
pub struct WorkerLease {
    pub(crate) paths: PlatformPaths,
    stop: Option<mpsc::Sender<()>>,
    thread: Option<thread::JoinHandle<io::Result<()>>>,
}
impl WorkerLease {
    pub fn acquire(paths: &PlatformPaths) -> io::Result<Self> {
        paths.prepare_run_directory()?;
        let name = lease_name(paths)?;
        let (ready, startup) = mpsc::sync_channel(0);
        let (stop, stopped) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("memnive-ownership".into())
            .spawn(move || {
                let acquired = (|| {
                    let security = OwnerSecurity::new(false)?;
                    lock_mutex(&name, &security)
                })();
                match acquired {
                    Ok(mutex) => {
                        if ready.send(Ok(())).is_ok() {
                            let _ = stopped.recv();
                        }
                        release_mutex(&mutex)
                    }
                    Err(e) => {
                        let _ = ready.send(Err(e));
                        Ok(())
                    }
                }
            })?;
        match startup.recv() {
            Ok(Ok(())) => Ok(Self {
                paths: paths.clone(),
                stop: Some(stop),
                thread: Some(thread),
            }),
            result => {
                drop(stop);
                let _ = thread.join();
                match result {
                    Ok(Err(e)) => Err(e),
                    _ => Err(io::Error::other("ownership thread stopped during startup")),
                }
            }
        }
    }

    pub fn release(&mut self) -> io::Result<()> {
        self.stop.take();
        if let Some(thread) = self.thread.take() {
            thread
                .join()
                .map_err(|_| io::Error::other("ownership thread panicked"))??;
        }
        Ok(())
    }

    pub(crate) fn is_held(&self) -> bool {
        self.stop.is_some()
    }
}
impl Drop for WorkerLease {
    fn drop(&mut self) {
        let _ = self.release();
    }
}

/// Validation used for secrets never repairs permissions on a read.
pub(crate) fn validate_private_directory(path: &Path) -> io::Result<()> {
    open_validated_private_path(
        path,
        PrivatePath::Directory,
        fs::OpenOptions::new().read(true),
    )
    .map(drop)
}

pub(crate) fn read_private_file(path: &Path) -> io::Result<fs::File> {
    open_validated_private_path(path, PrivatePath::File, fs::OpenOptions::new().read(true))
}

/// Only SQLite may create files with permissions inherited from the data directory.
pub(crate) fn read_private_sqlite_file(path: &Path) -> io::Result<fs::File> {
    open_validated_private_path(path, PrivatePath::Sqlite, fs::OpenOptions::new().read(true))
}

pub(crate) fn append_private_file(path: &Path) -> io::Result<fs::File> {
    match open_validated_private_path(
        path,
        PrivatePath::File,
        fs::OpenOptions::new().read(true).append(true),
    ) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => create_private_file(path),
        result => result,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PrivatePath {
    Directory,
    File,
    Sqlite,
}

fn open_validated_private_path(
    path: &Path,
    kind: PrivatePath,
    options: &mut fs::OpenOptions,
) -> io::Result<fs::File> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows_sys::Win32::{
        Security::{
            Authorization::{GetSecurityInfo, SE_FILE_OBJECT},
            *,
        },
        Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT},
    };
    let invalid = |reason: &str| {
        io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{}: {reason}", path.display()),
        )
    };
    let file = options
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    let meta = file.metadata()?;
    if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(invalid("reparse points are not allowed"));
    }
    let directory = kind == PrivatePath::Directory;
    if directory && !meta.is_dir() {
        return Err(invalid("expected a directory"));
    }
    if !directory && !meta.is_file() {
        return Err(invalid("expected a regular file"));
    }
    let user = TokenSid::user()?;
    // SAFETY: the descriptor and token own their buffers until validation ends. GetAce
    // supplies in-descriptor ACEs; SID lengths are bounded by their ACE sizes.
    let protected = unsafe {
        let mut owner = ptr::null_mut();
        let mut acl = ptr::null_mut();
        let mut descriptor = ptr::null_mut();
        let status = GetSecurityInfo(
            file.as_raw_handle().cast(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            ptr::null_mut(),
            &mut acl,
            ptr::null_mut(),
            &mut descriptor,
        );
        if status != 0 {
            let error = io::Error::from_raw_os_error(status as i32);
            return Err(io::Error::new(
                error.kind(),
                format!("{}: could not read owner and DACL: {error}", path.display()),
            ));
        }
        let descriptor = OwnerSecurity(descriptor);
        let mut control = 0;
        let mut revision = 0;
        if GetSecurityDescriptorControl(descriptor.0, &mut control, &mut revision) == 0 {
            return Err(invalid("could not read security descriptor control flags"));
        }
        let protected = control & SE_DACL_PROTECTED != 0;
        let flags = match (kind, protected) {
            (PrivatePath::Sqlite, false) => INHERITED_ACE,
            (_, false) => return Err(invalid("DACL is not protected")),
            (PrivatePath::Directory, true) => OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE,
            (_, true) => 0,
        };
        if owner.is_null() {
            return Err(invalid("security descriptor has no owner"));
        }
        if directory {
            if EqualSid(owner, user.sid()) == 0 {
                return Err(invalid("owner is not the current user"));
            }
        } else if !is_current_file_owner(owner, user.sid()) {
            return Err(invalid("owner is not the current user or Administrators"));
        }
        verify_private_dacl(acl, user.sid(), flags).map_err(invalid)?;
        protected
    };
    // SQLite creates files with inherited permissions. Only trust those
    // grants directly below a protected, user-owned directory.
    if !protected {
        let parent = path.parent().ok_or_else(|| invalid("missing parent"))?;
        let parent = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        validate_private_directory(parent).map_err(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                invalid("parent disappeared during validation")
            } else {
                error
            }
        })?;
    }
    Ok(file)
}

/// # Safety
/// The ACL must be null or part of a live security descriptor. The token
/// must keep the user SID valid throughout the check.
unsafe fn verify_private_dacl(
    acl: *mut windows_sys::Win32::Security::ACL,
    user: PSID,
    flags: u32,
) -> Result<(), &'static str> {
    use windows_sys::Win32::{
        Security::*, Storage::FileSystem::FILE_ALL_ACCESS,
        System::SystemServices::ACCESS_ALLOWED_ACE_TYPE,
    };
    // SAFETY: GetAce supplies entries from the live ACL. Bound the SID
    // within its entry before passing it to Win32.
    unsafe {
        if acl.is_null() || (*acl).AceCount == 0 {
            return Err("expected a nonempty DACL");
        }
        for index in 0..u32::from((*acl).AceCount) {
            let mut raw = ptr::null_mut();
            if GetAce(acl, index, &mut raw) == 0 {
                return Err("could not read a DACL entry");
            }
            let header = &*raw.cast::<ACE_HEADER>();
            let size = usize::from(header.AceSize);
            if u32::from(header.AceType) != ACCESS_ALLOWED_ACE_TYPE
                || size < size_of::<ACCESS_ALLOWED_ACE>()
            {
                return Err("expected an access-allowed DACL entry");
            }
            let ace = &*raw.cast::<ACCESS_ALLOWED_ACE>();
            if u32::from(header.AceFlags) != flags {
                return Err("DACL entry has incorrect inheritance flags");
            }
            if ace.Mask != FILE_ALL_ACCESS {
                return Err("DACL entry does not grant full access");
            }
            // Bound the SID header and all subauthorities before calling Win32.
            let bytes = std::slice::from_raw_parts(raw.cast::<u8>(), size);
            let tail = &bytes[std::mem::offset_of!(ACCESS_ALLOWED_ACE, SidStart)..];
            if tail.len() < 8 || tail.len() != 8 + 4 * usize::from(tail[1]) {
                return Err("invalid DACL entry SID length");
            }
            let sid = tail.as_ptr().cast_mut().cast();
            if IsValidSid(sid) == 0 || EqualSid(sid, user) == 0 {
                return Err("DACL entry must identify only the current user");
            }
        }
    }
    Ok(())
}

/// Pipe names are machine-wide, so while the Worker is stopped any local user
/// can create its endpoint. Refuse a server another user owns before sending.
pub(crate) fn verify_pipe_owner(pipe: &impl std::os::windows::io::AsRawHandle) -> io::Result<()> {
    let owner = object_owner(pipe.as_raw_handle().cast())?;
    if !is_current_owner(owner.sid)? {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Worker endpoint is owned by another user",
        ));
    }
    Ok(())
}

fn is_current_owner(owner: PSID) -> io::Result<bool> {
    use windows_sys::Win32::Security::EqualSid;
    let user = TokenSid::user()?;
    // SAFETY: owner and user keep their SID buffers alive through EqualSid.
    Ok(unsafe { EqualSid(owner, user.sid()) } != 0)
}

/// Elevated processes may create files owned by Administrators. A later
/// non-elevated process must recognize that SID independently of its token.
///
/// # Safety
/// Both pointers must be valid SIDs for the duration of the comparison.
unsafe fn is_current_file_owner(owner: PSID, user: PSID) -> bool {
    use windows_sys::Win32::Security::{EqualSid, IsWellKnownSid, WinBuiltinAdministratorsSid};
    // SAFETY: the caller keeps both SIDs live.
    unsafe { EqualSid(owner, user) != 0 || IsWellKnownSid(owner, WinBuiltinAdministratorsSid) != 0 }
}

/// Existing parents may be owned by Local System on standard Windows profiles.
///
/// # Safety
/// Both pointers must be valid SIDs for the duration of the comparison.
unsafe fn is_current_parent_owner(owner: PSID, user: PSID) -> bool {
    use windows_sys::Win32::Security::{IsWellKnownSid, WinLocalSystemSid};
    // SAFETY: the caller keeps both SIDs live.
    unsafe { is_current_file_owner(owner, user) || IsWellKnownSid(owner, WinLocalSystemSid) != 0 }
}

/// Follow links once. Check the owner and obtain the final path from that same handle.
pub(crate) fn verify_integration_owner(path: &Path) -> io::Result<(PathBuf, fs::Metadata)> {
    verify_integration_owner_with_system(path, false)
}

/// Verify an existing parent for a new integration path.
pub(crate) fn verify_integration_parent_owner(path: &Path) -> io::Result<(PathBuf, fs::Metadata)> {
    verify_integration_owner_with_system(path, true)
}

fn verify_integration_owner_with_system(
    path: &Path,
    allow_system: bool,
) -> io::Result<(PathBuf, fs::Metadata)> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows_sys::Win32::{
        Security::{
            Authorization::{GetSecurityInfo, SE_FILE_OBJECT},
            OWNER_SECURITY_INFORMATION,
        },
        Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_READ_ATTRIBUTES, READ_CONTROL},
    };
    let file = fs::OpenOptions::new()
        .access_mode(READ_CONTROL | FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    let meta = file.metadata()?;
    if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("integration path is a reparse point: {}", path.display()),
        ));
    }
    let mut owner = ptr::null_mut();
    let mut descriptor = ptr::null_mut();
    // SAFETY: the file handle is open, and owner points into descriptor.
    let status = unsafe {
        GetSecurityInfo(
            file.as_raw_handle().cast(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut descriptor,
        )
    };
    if status != 0 {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    let _descriptor = OwnerSecurity(descriptor);
    let user = TokenSid::user()?;
    // SAFETY: the descriptor and token keep the non-null SIDs live.
    let accepted = !owner.is_null()
        && unsafe {
            if allow_system {
                is_current_parent_owner(owner, user.sid())
            } else {
                is_current_file_owner(owner, user.sid())
            }
        };
    if accepted {
        Ok((history_handle_path(&file)?, meta))
    } else {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("integration path has another owner: {}", path.display()),
        ))
    }
}

/// History can inherit ACLs, but its directory entries must be controlled by trusted writers.
pub(crate) fn verify_history_source_owner(path: &Path) -> io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::*;
    let invalid = || io::Error::new(io::ErrorKind::PermissionDenied, "Unsafe history source");
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    if file.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(invalid());
    }
    verify_history_source_handle(&file)
}
pub(crate) fn verify_history_source_handle(file: &fs::File) -> io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Security::{
        Authorization::{GetSecurityInfo, SE_FILE_OBJECT},
        OWNER_SECURITY_INFORMATION,
    };
    let metadata = file.metadata()?;
    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(unsafe_history());
    }
    let user = TokenSid::user()?;
    // SAFETY: the file owns its handle, and the SID and ACL returned by
    // GetSecurityInfo remain valid until the descriptor is freed below.
    unsafe {
        let mut owner = ptr::null_mut();
        let mut acl = ptr::null_mut();
        let mut descriptor = ptr::null_mut();
        let status = GetSecurityInfo(
            file.as_raw_handle().cast(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            ptr::null_mut(),
            &mut acl,
            ptr::null_mut(),
            &mut descriptor,
        );
        if status != 0 {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        let _descriptor = OwnerSecurity(descriptor);
        verify_history_acl(owner, acl, user.sid())
    }
}

fn unsafe_history() -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, "Unsafe history source")
}

/// # Safety
/// The SIDs and ACL must be null or live security descriptor/token fields.
unsafe fn verify_history_acl(
    owner: PSID,
    acl: *mut windows_sys::Win32::Security::ACL,
    user: PSID,
) -> io::Result<()> {
    use windows_sys::Win32::{
        Foundation::{GENERIC_ALL, GENERIC_WRITE},
        Security::*,
        Storage::FileSystem::*,
        System::SystemServices::{
            ACCESS_ALLOWED_ACE_TYPE, ACCESS_ALLOWED_CALLBACK_ACE_TYPE, ACCESS_DENIED_ACE_TYPE,
            ACCESS_DENIED_CALLBACK_ACE_TYPE, ACCESS_DENIED_CALLBACK_OBJECT_ACE_TYPE,
            ACCESS_DENIED_OBJECT_ACE_TYPE,
        },
    };
    // SAFETY: pointers are kept live by the caller. Check the owner before
    // comparing SIDs and bound all reads in an ACE by its reported size.
    unsafe {
        if owner.is_null() || user.is_null() || acl.is_null() || !is_current_file_owner(owner, user)
        {
            return Err(unsafe_history());
        }
        let writes = FILE_WRITE_DATA
            | FILE_APPEND_DATA
            | FILE_WRITE_EA
            | FILE_WRITE_ATTRIBUTES
            | DELETE
            | FILE_DELETE_CHILD
            | WRITE_DAC
            | WRITE_OWNER
            | GENERIC_WRITE
            | GENERIC_ALL;
        for index in 0..u32::from((*acl).AceCount) {
            let mut raw = ptr::null_mut();
            if GetAce(acl, index, &mut raw) == 0 {
                return Err(unsafe_history());
            }
            let header = &*raw.cast::<ACE_HEADER>();
            if u32::from(header.AceFlags) & INHERIT_ONLY_ACE != 0 {
                // Each descendant is checked against the ACL that actually applies there.
                continue;
            }
            match u32::from(header.AceType) {
                ACCESS_ALLOWED_ACE_TYPE | ACCESS_ALLOWED_CALLBACK_ACE_TYPE => {}
                ACCESS_DENIED_ACE_TYPE
                | ACCESS_DENIED_CALLBACK_ACE_TYPE
                | ACCESS_DENIED_OBJECT_ACE_TYPE
                | ACCESS_DENIED_CALLBACK_OBJECT_ACE_TYPE => continue,
                _ => return Err(unsafe_history()),
            }
            let size = usize::from(header.AceSize);
            if size < size_of::<ACCESS_ALLOWED_ACE>() {
                return Err(unsafe_history());
            }
            if (*raw.cast::<ACCESS_ALLOWED_ACE>()).Mask & writes == 0 {
                continue;
            }
            // A SID has an eight-byte header followed by its 32-bit subauthorities.
            let bytes = std::slice::from_raw_parts(raw.cast::<u8>(), size);
            let tail = &bytes[std::mem::offset_of!(ACCESS_ALLOWED_ACE, SidStart)..];
            if tail.len() < 8 || tail.len() < 8 + 4 * usize::from(tail[1]) {
                return Err(unsafe_history());
            }
            let sid = tail.as_ptr().cast_mut().cast();
            if IsValidSid(sid) == 0 {
                return Err(unsafe_history());
            }
            let untrusted = EqualSid(sid, owner) == 0
                && EqualSid(sid, user) == 0
                && IsWellKnownSid(sid, WinCreatorOwnerRightsSid) == 0
                && IsWellKnownSid(sid, WinLocalSystemSid) == 0
                && IsWellKnownSid(sid, WinBuiltinAdministratorsSid) == 0;
            if untrusted {
                return Err(unsafe_history());
            }
        }
    }
    Ok(())
}

pub(crate) fn history_handle_path(file: &fs::File) -> io::Result<PathBuf> {
    use std::os::windows::{ffi::OsStringExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::GetFinalPathNameByHandleW;
    let mut buffer = vec![0u16; 32768];
    // SAFETY: the file owns the handle and buffer is writable for its length.
    let size = unsafe {
        GetFinalPathNameByHandleW(
            file.as_raw_handle().cast(),
            buffer.as_mut_ptr(),
            buffer.len() as u32,
            0,
        )
    };
    if size == 0 {
        return Err(io::Error::last_os_error());
    }
    if size as usize >= buffer.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Resolved path is too long",
        ));
    }
    Ok(PathBuf::from(std::ffi::OsString::from_wide(
        &buffer[..size as usize],
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_sqlite_files_can_inherit_from_a_protected_directory() {
        let home = tempfile::tempdir().unwrap();
        ensure_private_directory(home.path()).unwrap();
        let path = home.path().join("memory.db");
        fs::write(&path, b"data").unwrap();
        verify_integration_owner(&path).unwrap();
        read_private_sqlite_file(&path).unwrap();
        for result in [read_private_file(&path), append_private_file(&path)] {
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        }
    }

    #[test]
    fn inherited_files_require_a_protected_immediate_parent() {
        let home = tempfile::tempdir().unwrap();
        ensure_private_directory(home.path()).unwrap();
        let parent = home.path().join("inherited");
        fs::create_dir(&parent).unwrap();
        let path = parent.join("memory.db");
        fs::write(&path, b"data").unwrap();
        let error = read_private_sqlite_file(&path).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(
            error.to_string(),
            format!("{}: DACL is not protected", parent.display())
        );
    }

    #[test]
    fn inherited_files_reject_a_parent_writable_by_others() {
        let home = tempfile::tempdir().unwrap();
        ensure_private_directory(home.path()).unwrap();
        let parent = home.path().join("shared");
        ensure_private_directory(&parent).unwrap();
        let user = crate::test_private::user_sid();
        // Everyone can write to the directory, but only the user grant propagates.
        crate::test_private::set_acl(
            &parent,
            &format!("O:{user}D:P(A;OICI;FA;;;{user})(A;;FW;;;WD)"),
        );
        let path = parent.join("memory.db");
        fs::write(&path, b"data").unwrap();
        let error = read_private_sqlite_file(&path).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(
            error
                .to_string()
                .starts_with(&format!("{}:", parent.display()))
        );
    }

    #[test]
    fn sqlite_rejects_inheritable_everyone_access() {
        let home = tempfile::tempdir().unwrap();
        let user = crate::test_private::user_sid();
        crate::test_private::set_acl(
            home.path(),
            &format!("O:{user}D:P(A;OICI;FA;;;{user})(A;OICI;FA;;;WD)"),
        );
        let path = home.path().join("persona.db");
        fs::write(&path, []).unwrap();
        for result in [
            validate_private_directory(home.path()),
            read_private_sqlite_file(&path).map(drop),
        ] {
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        }
    }

    #[test]
    fn private_dacl_rejects_null_empty_deny_and_mixed_inheritance() {
        use windows_sys::Win32::Security::{
            GetSecurityDescriptorDacl, INHERITED_ACE, WinLocalServiceSid,
        };
        let mut user = well_known(WinLocalServiceSid);
        let user = user.as_mut_ptr().cast();
        // SAFETY: the user SID remains live and a null ACL is explicitly allowed as input.
        assert!(unsafe { verify_private_dacl(ptr::null_mut(), user, 0) }.is_err());
        for (sddl, flags, valid) in [
            ("D:P", 0, false),
            ("D:P(D;;FW;;;WD)(A;;FA;;;LS)", 0, false),
            ("D:(A;;FA;;;LS)(A;ID;FA;;;LS)", INHERITED_ACE, false),
            ("D:P(A;;FA;;;LS)(A;ID;FA;;;LS)", 0, false),
            ("D:(A;ID;FA;;;LS)", INHERITED_ACE, true),
            ("D:P(A;;FA;;;LS)", 0, true),
        ] {
            let text = wide(OsStr::new(sddl)).unwrap();
            let mut raw = ptr::null_mut();
            // SAFETY: the descriptor owns the ACL through validation. The
            // terminated input string and test SID live through all calls.
            unsafe {
                assert_ne!(
                    ConvertStringSecurityDescriptorToSecurityDescriptorW(
                        text.as_ptr(),
                        SDDL_REVISION_1,
                        &mut raw,
                        ptr::null_mut()
                    ),
                    0,
                    "{sddl}"
                );
                let descriptor = OwnerSecurity(raw);
                let mut acl = ptr::null_mut();
                let mut present = 0;
                let mut defaulted = 0;
                assert_ne!(
                    GetSecurityDescriptorDacl(descriptor.0, &mut present, &mut acl, &mut defaulted),
                    0
                );
                assert_ne!(present, 0);
                assert!(!acl.is_null());
                assert_eq!(
                    verify_private_dacl(acl, user, flags).is_ok(),
                    valid,
                    "{sddl}"
                );
            }
        }
    }

    #[test]
    fn private_file_rejects_an_additional_full_access_grant() {
        let home = tempfile::tempdir().unwrap();
        ensure_private_directory(home.path()).unwrap();
        let path = home.path().join("memory.db");
        create_private_file(&path).unwrap();
        let user = crate::test_private::user_sid();
        crate::test_private::set_acl(&path, &format!("O:{user}D:P(A;;FA;;;{user})(A;;FA;;;WD)"));
        let error = read_private_file(&path).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(error.to_string().contains("only the current user"));
    }

    #[test]
    fn private_file_validation_reports_the_path_and_expected_type() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("config.json");
        fs::create_dir(&path).unwrap();
        let error = read_private_file(&path).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(
            error
                .to_string()
                .contains(&format!("{}: expected a regular file", path.display()))
        );
    }

    #[test]
    fn worker_names_follow_the_home_across_setup_and_path_spellings() {
        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        let before = name_digest(&paths.worker_lock).unwrap();
        paths.prepare_run_directory().unwrap();
        assert_eq!(name_digest(&paths.worker_lock).unwrap(), before);
        let canonical = fs::canonicalize(home.path()).unwrap();
        for alias in [
            PathBuf::from(home.path().to_str().unwrap().to_uppercase()),
            PathBuf::from(home.path().to_str().unwrap().replace('\\', "/")),
            canonical,
        ] {
            let alias = PlatformPaths::for_home(&alias).unwrap();
            assert_eq!(alias.worker_endpoint, paths.worker_endpoint);
            assert_eq!(name_digest(&alias.worker_lock).unwrap(), before);
        }
        let other = PlatformPaths::for_home(&home.path().join("other-home")).unwrap();
        assert_ne!(other.worker_endpoint, paths.worker_endpoint);
        assert_ne!(name_digest(&other.worker_lock).unwrap(), before);
    }

    fn open_mutex(name: &[u16]) -> Option<Handle> {
        use windows_sys::Win32::System::Threading::{MUTEX_ALL_ACCESS, OpenMutexW};
        // SAFETY: name is NUL-terminated; a non-null result is an owned handle.
        let raw = unsafe { OpenMutexW(MUTEX_ALL_ACCESS, 0, name.as_ptr()) };
        (!raw.is_null()).then(|| Handle(raw))
    }

    fn well_known(kind: windows_sys::Win32::Security::WELL_KNOWN_SID_TYPE) -> [usize; 16] {
        use windows_sys::Win32::Security::CreateWellKnownSid;
        let mut sid = [0usize; 16];
        let mut length = std::mem::size_of_val(&sid) as u32;
        // SAFETY: the buffer is writable and its size is passed in.
        let created = unsafe {
            CreateWellKnownSid(kind, ptr::null_mut(), sid.as_mut_ptr().cast(), &mut length)
        };
        assert_ne!(created, 0);
        sid
    }

    #[test]
    fn worker_lease_holds_the_user_namespace_name() {
        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        let mut lease = WorkerLease::acquire(&paths).unwrap();
        let name = lease_name(&paths).unwrap();
        assert!(String::from_utf16_lossy(&name).starts_with("memnive-user\\memnive-worker-"));
        let mutex = open_mutex(&name).expect("held lease Mutex");
        // SAFETY: mutex is live; this test thread does not own the lease.
        assert_eq!(unsafe { WaitForSingleObject(mutex.0, 0) }, WAIT_TIMEOUT);
        let error = WorkerLease::acquire(&paths).err().unwrap();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        lease.release().unwrap();
        WorkerLease::acquire(&paths).unwrap();
    }

    #[expect(
        clippy::used_underscore_binding,
        reason = "the test closes the namespace handle that the field otherwise keeps open for the process lifetime"
    )]
    #[test]
    fn user_namespace_is_opened_when_it_already_exists() {
        use windows_sys::Win32::System::Threading::ClosePrivateNamespace;
        // This process already holds the namespace, so creating it under a
        // second alias must fall back to opening it, as another process would.
        user_namespace().unwrap();
        let second = open_user_namespace("memnive-user-reopened").unwrap();
        let name =
            |alias: &str| wide(OsStr::new(&format!("{alias}\\memnive-namespace-probe"))).unwrap();
        let security = OwnerSecurity::new(false).unwrap();
        let held = lock_mutex(&name(NAMESPACE_ALIAS), &security).unwrap();
        // Both aliases name the same namespace, so the same Mutex is visible.
        assert!(open_mutex(&name("memnive-user-reopened")).is_some());
        release_mutex(&held).unwrap();
        // SAFETY: second owns the handle that open_user_namespace returned.
        assert_ne!(unsafe { ClosePrivateNamespace(second._handle, 0) }, 0);
    }

    #[test]
    fn worker_lease_ignores_a_squatted_global_name() {
        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        paths.prepare_run_directory().unwrap();
        let digest = name_digest(&paths.worker_lock).unwrap();
        let name =
            |scope: &str| wide(OsStr::new(&format!("{scope}\\memnive-worker-{digest}"))).unwrap();
        let security = OwnerSecurity::new(false).unwrap();
        // Any local user can create and hold this machine-wide name.
        let squatted = lock_mutex(&name("Global"), &security).unwrap();
        WorkerLease::acquire(&paths).unwrap();
        release_mutex(&squatted).unwrap();
    }

    #[test]
    fn owner_security_names_the_user_as_owner() {
        use windows_sys::Win32::Security::{EqualSid, GetSecurityDescriptorOwner};
        let user = TokenSid::user().unwrap();
        for directory in [false, true] {
            let descriptor = OwnerSecurity::new(directory).unwrap();
            let mut owner = ptr::null_mut();
            let mut defaulted = 0;
            // SAFETY: descriptor and user keep their SIDs alive through EqualSid.
            unsafe {
                assert_ne!(
                    GetSecurityDescriptorOwner(descriptor.0, &mut owner, &mut defaulted),
                    0
                );
                // An explicit owner, independent of the token's default owner,
                // which is Administrators for some elevated tokens.
                assert!(!owner.is_null());
                assert_eq!(defaulted, 0);
                assert_ne!(EqualSid(owner, user.sid()), 0);
            }
        }
    }

    #[test]
    fn history_acl_checks_the_owner_and_effective_write_grants() {
        use windows_sys::Win32::Security::{
            GetSecurityDescriptorDacl, GetSecurityDescriptorOwner, WinLocalServiceSid,
        };

        // Use Local Service as the token user so its SID can be written literally in SDDL.
        let mut user = well_known(WinLocalServiceSid);
        for (sddl, valid) in [
            (
                "O:BAD:(A;;FA;;;BA)(A;;FA;;;SY)(A;;FW;;;OW)(A;;FR;;;AU)",
                true,
            ),
            ("O:BAD:(A;;FA;;;BA)", true),
            ("O:BAD:(A;;FW;;;LS)", true),
            ("O:BAD:(A;;FW;;;LS)(A;;FW;;;NS)", false),
            ("O:BAD:(A;;FW;;;AU)", false),
            ("O:BAD:(A;;FW;;;NS)", false),
            ("O:BAD:(A;;GW;;;WD)", false),
            ("O:BAD:(A;OIIO;FW;;;AU)", true),
            ("O:WDD:(A;;FR;;;WD)", false),
            ("D:(A;;FR;;;WD)", false),
        ] {
            let sddl = wide(OsStr::new(sddl)).unwrap();
            let mut raw = ptr::null_mut();
            // SAFETY: Win32 reads the terminated SDDL and returns one owned
            // descriptor. It remains live while the owner and DACL are checked.
            unsafe {
                assert_ne!(
                    ConvertStringSecurityDescriptorToSecurityDescriptorW(
                        sddl.as_ptr(),
                        SDDL_REVISION_1,
                        &mut raw,
                        ptr::null_mut(),
                    ),
                    0
                );
                let descriptor = OwnerSecurity(raw);
                let mut owner = ptr::null_mut();
                let mut acl = ptr::null_mut();
                let mut present = 0;
                let mut defaulted = 0;
                assert_ne!(
                    GetSecurityDescriptorOwner(descriptor.0, &mut owner, &mut defaulted),
                    0
                );
                assert_ne!(
                    GetSecurityDescriptorDacl(descriptor.0, &mut present, &mut acl, &mut defaulted),
                    0
                );
                assert_eq!(
                    verify_history_acl(owner, acl, user.as_mut_ptr().cast()).is_ok(),
                    valid
                );
            }
        }
    }

    #[test]
    fn file_owner_accepts_only_the_user_or_administrators() {
        use windows_sys::Win32::Security::{
            WinBuiltinAdministratorsSid, WinBuiltinUsersSid, WinLocalSystemSid, WinWorldSid,
        };
        let user = TokenSid::user().unwrap();
        let mut administrators = well_known(WinBuiltinAdministratorsSid);
        let mut system = well_known(WinLocalSystemSid);
        let mut users = well_known(WinBuiltinUsersSid);
        let mut everyone = well_known(WinWorldSid);
        // SAFETY: the token and well-known SID buffers live through all comparisons.
        unsafe {
            assert!(is_current_file_owner(user.sid(), user.sid()));
            assert!(is_current_file_owner(
                administrators.as_mut_ptr().cast(),
                user.sid()
            ));
            assert!(!is_current_file_owner(
                system.as_mut_ptr().cast(),
                user.sid()
            ));
            assert!(!is_current_file_owner(
                users.as_mut_ptr().cast(),
                user.sid()
            ));
            assert!(!is_current_file_owner(
                everyone.as_mut_ptr().cast(),
                user.sid()
            ));
        }
    }

    #[test]
    fn parent_owner_also_accepts_local_system() {
        use windows_sys::Win32::Security::{WinBuiltinAdministratorsSid, WinLocalSystemSid};
        let user = TokenSid::user().unwrap();
        let mut system = well_known(WinLocalSystemSid);
        let mut administrators = well_known(WinBuiltinAdministratorsSid);
        // SAFETY: the token and well-known SID buffers live through all comparisons.
        unsafe {
            assert!(is_current_parent_owner(
                system.as_mut_ptr().cast(),
                user.sid()
            ));
            assert!(is_current_parent_owner(
                administrators.as_mut_ptr().cast(),
                user.sid()
            ));
            assert!(is_current_parent_owner(user.sid(), user.sid()));
        }
    }

    #[test]
    fn pipe_owner_must_be_the_current_user() {
        use windows_sys::Win32::Security::{WinBuiltinAdministratorsSid, WinWorldSid};
        let user = TokenSid::user().unwrap();
        assert!(is_current_owner(user.sid()).unwrap());
        let mut administrators = well_known(WinBuiltinAdministratorsSid);
        assert!(!is_current_owner(administrators.as_mut_ptr().cast()).unwrap());
        // No token can make Everyone an owner.
        let mut everyone = well_known(WinWorldSid);
        assert!(!is_current_owner(everyone.as_mut_ptr().cast()).unwrap());
        // A system DLL is owned by TrustedInstaller, never by the test user.
        let system = std::env::var_os("SystemRoot").unwrap();
        let foreign = fs::File::open(Path::new(&system).join("System32/kernel32.dll")).unwrap();
        let error = verify_pipe_owner(&foreign).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    }

    #[tokio::test]
    async fn worker_endpoint_names_the_user_as_owner() {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Security::EqualSid;
        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        let lease = std::sync::Arc::new(WorkerLease::acquire(&paths).unwrap());
        let listener = crate::ipc::LocalListener::bind(lease).await.unwrap();
        let raw = tokio::net::windows::named_pipe::ClientOptions::new()
            .open(&paths.worker_endpoint)
            .unwrap();
        let owner = object_owner(raw.as_raw_handle().cast()).unwrap();
        let user = TokenSid::user().unwrap();
        // SAFETY: owner and user keep their SIDs alive through EqualSid.
        assert_ne!(unsafe { EqualSid(owner.sid, user.sid()) }, 0);
        drop(raw);
        drop(listener);
    }
}
