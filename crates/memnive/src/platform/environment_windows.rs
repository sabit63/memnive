#[cfg(not(test))]
use windows_sys::Win32::{
    Foundation::ERROR_MORE_DATA,
    System::Registry::{HKEY, HKEY_CURRENT_USER},
};
use windows_sys::{
    Wdk::System::SystemServices::RtlGetVersion,
    Win32::System::{
        Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RRF_SUBKEY_WOW6464KEY, RegGetValueW},
        SystemInformation::{ComputerNameDnsHostname, GetComputerNameExW, OSVERSIONINFOW},
    },
    core::w,
};

pub(crate) const OS: &str = "Windows";

pub(crate) fn machine_id() -> Option<Vec<u8>> {
    let mut data = [0u16; 256];
    let mut bytes = std::mem::size_of_val(&data) as u32;
    // SAFETY: both names are terminated and bytes describes the writable buffer.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!("SOFTWARE\\Microsoft\\Cryptography"),
            w!("MachineGuid"),
            RRF_RT_REG_SZ | RRF_SUBKEY_WOW6464KEY,
            std::ptr::null_mut(),
            data.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    if status != 0 {
        return None;
    }
    let guid = String::from_utf16(data.split(|&c| c == 0).next()?).ok()?;
    Some(guid.trim().to_ascii_lowercase().into_bytes())
}

#[cfg(not(test))]
pub(crate) fn variable(name: &str) -> Option<String> {
    let name = name.encode_utf16().chain([0]).collect::<Vec<_>>();
    registry_variable(HKEY_CURRENT_USER, w!("Environment"), name.as_ptr()).or_else(|| {
        registry_variable(
            HKEY_LOCAL_MACHINE,
            w!("SYSTEM\\CurrentControlSet\\Control\\Session Manager\\Environment"),
            name.as_ptr(),
        )
    })
}

#[cfg(not(test))]
fn registry_variable(root: HKEY, subkey: *const u16, name: *const u16) -> Option<String> {
    const MAX_ATTEMPTS: usize = 3;
    for _ in 0..MAX_ATTEMPTS {
        let mut bytes = 0u32;
        // SAFETY: both registry names are terminated UTF-16 strings; the null data pointer asks for the required size.
        let status = unsafe {
            RegGetValueW(
                root,
                subkey,
                name,
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut bytes,
            )
        };
        if status != 0 || bytes == 0 {
            return None;
        }
        let mut data = vec![0u16; bytes.div_ceil(2) as usize];
        let mut actual_bytes = bytes;
        // SAFETY: data is writable for actual_bytes bytes and names remain valid for this call.
        let status = unsafe {
            RegGetValueW(
                root,
                subkey,
                name,
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                data.as_mut_ptr().cast(),
                &mut actual_bytes,
            )
        };
        if status == ERROR_MORE_DATA {
            continue;
        }
        if status != 0 {
            return None;
        }
        let value = String::from_utf16(data.split(|&unit| unit == 0).next()?).ok()?;
        return (!value.is_empty()).then_some(value);
    }
    None
}

pub(crate) fn hostname() -> Option<String> {
    let mut data = [0u16; 256];
    let mut len = data.len() as u32;
    // SAFETY: len is the capacity in UTF-16 code units.
    (unsafe { GetComputerNameExW(ComputerNameDnsHostname, data.as_mut_ptr(), &mut len) } != 0)
        .then(|| String::from_utf16(&data[..len as usize]).ok())?
}

pub(crate) fn version() -> Option<String> {
    let mut info = OSVERSIONINFOW {
        dwOSVersionInfoSize: std::mem::size_of::<OSVERSIONINFOW>() as u32,
        ..Default::default()
    };
    // SAFETY: the initialized structure advertises its exact size.
    (unsafe { RtlGetVersion(&mut info) } == 0).then(|| {
        format!(
            "{}.{}.{}",
            info.dwMajorVersion, info.dwMinorVersion, info.dwBuildNumber
        )
    })
}
