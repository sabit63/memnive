//! ACLs for synthetic Windows fixtures; never used by the product.
use std::{os::windows::ffi::OsStrExt, path::Path, ptr};
use windows_sys::Win32::{
    Foundation::{CloseHandle, LocalFree},
    Security::{
        Authorization::{
            ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
            SDDL_REVISION_1,
        },
        DACL_SECURITY_INFORMATION, GetTokenInformation, OWNER_SECURITY_INFORMATION,
        PROTECTED_DACL_SECURITY_INFORMATION, SECURITY_MAX_SID_SIZE, SetFileSecurityW, TOKEN_QUERY,
        TOKEN_USER, TokenUser,
    },
    System::Threading::{GetCurrentProcess, OpenProcessToken},
};

pub fn user_sid() -> String {
    // An elevated token can create fixtures owned by Administrators. The
    // private DACL must grant access to the token user in every case.
    const SIZE: usize = size_of::<TOKEN_USER>() + SECURITY_MAX_SID_SIZE as usize;
    let mut buffer = [0usize; SIZE.div_ceil(size_of::<usize>())];
    // SAFETY: the aligned buffer holds TOKEN_USER and its SID through conversion.
    // Close the owned token and free the returned SID string after copying.
    unsafe {
        let mut token = ptr::null_mut();
        assert_ne!(
            OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token),
            0
        );
        let mut length = 0;
        let result = GetTokenInformation(
            token,
            TokenUser,
            buffer.as_mut_ptr().cast(),
            SIZE as u32,
            &mut length,
        );
        CloseHandle(token);
        assert_ne!(result, 0);
        let user = &*buffer.as_ptr().cast::<TOKEN_USER>();
        let mut sid = ptr::null_mut();
        assert_ne!(ConvertSidToStringSidW(user.User.Sid, &mut sid), 0);
        let mut length = 0;
        while *sid.add(length) != 0 {
            length += 1;
        }
        let text = String::from_utf16(std::slice::from_raw_parts(sid, length)).unwrap();
        LocalFree(sid.cast());
        text
    }
}

pub fn protect(path: &Path) {
    let user = user_sid();
    let inherit = if path.is_dir() { "OICI" } else { "" };
    set_acl(path, &format!("O:{user}D:P(A;{inherit};FA;;;{user})"));
}

pub fn set_acl(path: &Path, sddl: &str) {
    let name: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let sddl: Vec<u16> = sddl.encode_utf16().chain(Some(0)).collect();
    // SAFETY: both input buffers live throughout the calls; the allocated
    // security descriptor is always freed before checking the setter result.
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
            name.as_ptr(),
            OWNER_SECURITY_INFORMATION
                | DACL_SECURITY_INFORMATION
                | PROTECTED_DACL_SECURITY_INFORMATION,
            descriptor,
        );
        LocalFree(descriptor);
        assert_ne!(result, 0);
    }
}
