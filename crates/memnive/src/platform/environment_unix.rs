pub(crate) fn hostname() -> Option<String> {
    let mut bytes = [0; 256];
    // SAFETY: the buffer is writable for its supplied length.
    (unsafe { libc::gethostname(bytes.as_mut_ptr().cast(), bytes.len()) } == 0).then(|| {
        std::ffi::CStr::from_bytes_until_nul(&bytes)
            .ok()?
            .to_str()
            .ok()
            .map(str::to_owned)
    })?
}

#[cfg(target_os = "macos")]
pub(crate) const OS: &str = "macOS";
#[cfg(target_os = "macos")]
pub(crate) fn machine_id() -> Option<Vec<u8>> {
    let mut bytes = [0; 16];
    let timeout = libc::timespec {
        tv_sec: 1,
        tv_nsec: 0,
    };
    // SAFETY: gethostuuid writes a 16-byte UUID and only reads the timeout.
    (unsafe { libc::gethostuuid(bytes.as_mut_ptr(), &timeout) } == 0).then(|| bytes.to_vec())
}

#[cfg(target_os = "macos")]
pub(crate) fn version() -> Option<String> {
    let mut bytes = [0; 256];
    let mut len = bytes.len();
    // SAFETY: the name is terminated, and the output length matches the buffer.
    let status = unsafe {
        libc::sysctlbyname(
            c"kern.osproductversion".as_ptr(),
            bytes.as_mut_ptr().cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    (status == 0).then(|| {
        std::ffi::CStr::from_bytes_until_nul(&bytes)
            .ok()?
            .to_str()
            .ok()
            .map(str::to_owned)
    })?
}

#[cfg(target_os = "linux")]
pub(crate) const OS: &str = "Linux";
#[cfg(target_os = "linux")]
pub(crate) fn machine_id() -> Option<Vec<u8>> {
    ["/etc/machine-id", "/var/lib/dbus/machine-id"]
        .iter()
        .find_map(|path| {
            let text = std::fs::read_to_string(path).ok()?;
            let id = text.trim();
            (id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()))
                .then(|| id.as_bytes().to_ascii_lowercase())
        })
}

#[cfg(target_os = "linux")]
pub(crate) fn version() -> Option<String> {
    if let Ok(release) = std::fs::read_to_string("/etc/os-release")
        && let Some(version) = release
            .lines()
            .find_map(|line| line.strip_prefix("VERSION_ID="))
        && !version.trim().trim_matches(['"', '\'']).is_empty()
    {
        return Some(version.trim().trim_matches(['"', '\'']).to_owned());
    }
    let mut name = std::mem::MaybeUninit::uninit();
    // SAFETY: name points to writable storage for a utsname.
    if unsafe { libc::uname(name.as_mut_ptr()) } != 0 {
        return None;
    }
    // SAFETY: uname succeeded and initialized name.
    let name = unsafe { name.assume_init() };
    // SAFETY: uname NUL-terminates release, and name lives through the copy.
    let release = unsafe { std::ffi::CStr::from_ptr(name.release.as_ptr()) };
    release.to_str().ok().map(str::to_owned)
}
