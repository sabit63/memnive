use memnive::encoding::sha256_hex;
use memnive::keys::{FINGERPRINT_KEY, MemoryKeyStore, REDACTION_KEY};
use std::sync::{Arc, Barrier};
#[test]
fn keys_are_published_without_overwrite_including_concurrent_setup() {
    let home = tempfile::tempdir().unwrap();
    let store = MemoryKeyStore::for_home(home.path()).unwrap();
    assert!(store.read(FINGERPRINT_KEY).unwrap().is_none());
    let start = Arc::new(Barrier::new(8));
    let threads = (1u8..=8)
        .map(|n| {
            let home = home.path().to_owned();
            let start = start.clone();
            std::thread::spawn(move || {
                start.wait();
                MemoryKeyStore::for_home(home)
                    .unwrap()
                    .create(FINGERPRINT_KEY, &[n; 32])
                    .unwrap()
            })
        })
        .collect::<Vec<_>>();
    assert_eq!(
        threads
            .into_iter()
            .map(|t| usize::from(t.join().unwrap()))
            .sum::<usize>(),
        1
    );
    let first = store.read(FINGERPRINT_KEY).unwrap().unwrap();
    assert!((1..=8).contains(&first[0]));
    assert!(first.iter().all(|b| *b == first[0]));
    store.ensure_base_keys().unwrap();
    assert_eq!(store.read(FINGERPRINT_KEY).unwrap().unwrap(), first);
    assert!(store.read(REDACTION_KEY).unwrap().is_some());
    assert!(!store.create(FINGERPRINT_KEY, &[9; 32]).unwrap());
    assert!(store.read("../../outside").is_err());
    assert!(
        std::fs::read_dir(home.path().join(".memnive/keys"))
            .unwrap()
            .all(|e| e.unwrap().path().extension().unwrap() == "key")
    );
}
#[test]
fn malformed_existing_keys_are_preserved() {
    let home = tempfile::tempdir().unwrap();
    let store = MemoryKeyStore::for_home(home.path()).unwrap();
    store.create(FINGERPRINT_KEY, &[1; 32]).unwrap();
    let file = home
        .path()
        .join(".memnive/keys")
        .join(format!("{}.key", sha256_hex(FINGERPRINT_KEY)));
    std::fs::write(&file, [1; 31]).unwrap();
    assert!(store.read(FINGERPRINT_KEY).is_err());
    assert!(store.create(FINGERPRINT_KEY, &[2; 32]).is_err());
    assert_eq!(std::fs::read(&file).unwrap(), [1; 31]);
}
#[cfg(unix)]
#[test]
fn insecure_key_permissions_and_symlinks_are_rejected_without_repair() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let home = tempfile::tempdir().unwrap();
    let store = MemoryKeyStore::for_home(home.path()).unwrap();
    store.create(FINGERPRINT_KEY, &[1; 32]).unwrap();
    let file = home
        .path()
        .join(".memnive/keys")
        .join(format!("{}.key", sha256_hex(FINGERPRINT_KEY)));
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(store.read(FINGERPRINT_KEY).is_err());
    assert_eq!(
        std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o644
    );
    let target = home.path().join("target");
    std::fs::rename(&file, &target).unwrap();
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600)).unwrap();
    symlink(&target, &file).unwrap();
    assert!(store.read(FINGERPRINT_KEY).is_err());
    assert!(store.create(FINGERPRINT_KEY, &[2; 32]).is_err());
    assert_eq!(std::fs::read(&target).unwrap(), [1; 32]);
}

#[cfg(windows)]
#[test]
fn permissive_windows_key_acl_is_rejected() {
    use std::{os::windows::ffi::OsStrExt, ptr};
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::{
            Authorization::{
                ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
            },
            DACL_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, SetFileSecurityW,
        },
    };
    let home = tempfile::tempdir().unwrap();
    let store = MemoryKeyStore::for_home(home.path()).unwrap();
    store.create(FINGERPRINT_KEY, &[1; 32]).unwrap();
    let path = home
        .path()
        .join(".memnive/keys")
        .join(format!("{}.key", sha256_hex(FINGERPRINT_KEY)));
    let path: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let sddl: Vec<u16> = "D:P(A;;FA;;;WD)".encode_utf16().chain(Some(0)).collect();
    // SAFETY: the descriptor only affects this synthetic key in a private temp
    // directory; buffers stay alive and the LocalAlloc result is always freed.
    unsafe {
        let mut descriptor = ptr::null_mut();
        assert_ne!(
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                ptr::null_mut()
            ),
            0
        );
        let result = SetFileSecurityW(
            path.as_ptr(),
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            descriptor,
        );
        LocalFree(descriptor);
        assert_ne!(result, 0);
    }
    assert!(store.read(FINGERPRINT_KEY).is_err());
    assert!(store.create(FINGERPRINT_KEY, &[2; 32]).is_err());
}
