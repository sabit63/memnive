#![cfg(any(test, windows))]

#[cfg(windows)]
pub use registry::{add, contains, remove};

fn matches_directory(entry: &str, directory: &str) -> bool {
    let normalize = |value: &str| {
        value
            .trim()
            .trim_matches('"')
            .trim_end_matches('\\')
            .to_lowercase()
    };
    normalize(entry) == normalize(directory)
}

fn has_entry(path: &str, directory: &str) -> bool {
    path.split(';')
        .any(|entry| matches_directory(entry, directory))
}

fn prepend(path: &str, directory: &str) -> Option<String> {
    if has_entry(path, directory) {
        None
    } else if path.is_empty() {
        Some(directory.to_owned())
    } else {
        Some(format!("{directory};{path}"))
    }
}

fn without(path: &str, directory: &str) -> Option<String> {
    let mut removed = false;
    let entries = path
        .split(';')
        .filter(|entry| {
            let matches = matches_directory(entry, directory);
            removed |= matches;
            !matches
        })
        .collect::<Vec<_>>();
    removed.then(|| entries.join(";"))
}

#[cfg(windows)]
mod registry {
    use super::{has_entry, prepend, without};
    use std::{io, path::Path, ptr};
    use windows_sys::Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA},
        System::Registry::{
            HKEY_CURRENT_USER, REG_EXPAND_SZ, REG_SZ, RRF_NOEXPAND, RRF_RT_REG_EXPAND_SZ,
            RRF_RT_REG_SZ, RegGetValueW, RegSetKeyValueW,
        },
        UI::WindowsAndMessaging::{
            HWND_BROADCAST, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_SETTINGCHANGE,
        },
    };
    use windows_sys::w;

    const RAW: u32 = RRF_NOEXPAND | RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ;

    fn wide(value: &str) -> Vec<u16> {
        value.encode_utf16().chain([0]).collect()
    }

    fn read(subkey: &str, flags: u32) -> io::Result<(String, u32)> {
        let key = wide(subkey);
        let mut data = vec![0u16; 512];
        for _ in 0..3 {
            let mut bytes = std::mem::size_of_val(data.as_slice()) as u32;
            let mut kind = 0;
            // SAFETY: Both names are terminated and the byte count matches the writable buffer.
            let status = unsafe {
                RegGetValueW(
                    HKEY_CURRENT_USER,
                    key.as_ptr(),
                    w!("Path"),
                    flags,
                    &mut kind,
                    data.as_mut_ptr().cast(),
                    &mut bytes,
                )
            };
            match status {
                ERROR_FILE_NOT_FOUND => return Ok((String::new(), REG_EXPAND_SZ)),
                ERROR_MORE_DATA => {
                    data.resize(data.len().max(bytes as usize / 2) * 2, 0);
                    continue;
                }
                0 => (),
                _ => return Err(io::Error::from_raw_os_error(status as i32)),
            }
            if !matches!(kind, REG_SZ | REG_EXPAND_SZ) || !bytes.is_multiple_of(2) {
                return Err(io::Error::from(io::ErrorKind::InvalidData));
            }
            let units = &data[..bytes as usize / 2];
            let end = units.iter().position(|&unit| unit == 0);
            let (path, rest) = units.split_at(end.unwrap_or(units.len()));
            // Writing the value back would lose text after a terminator.
            if flags == RAW && rest.iter().any(|&unit| unit != 0) {
                return Err(io::Error::from(io::ErrorKind::InvalidData));
            }
            let path = String::from_utf16(path)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
            return Ok((path, kind));
        }
        Err(io::Error::from_raw_os_error(ERROR_MORE_DATA as i32))
    }

    fn write(subkey: &str, path: &str, kind: u32) -> io::Result<()> {
        let key = wide(subkey);
        let data = wide(path);
        // SAFETY: Names and data are terminated UTF-16 buffers valid for the call.
        let status = unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                w!("Path"),
                kind,
                data.as_ptr().cast(),
                std::mem::size_of_val(data.as_slice()) as u32,
            )
        };
        if status != 0 {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        if subkey == "Environment" {
            // SAFETY: The message string has static lifetime and the result pointer is optional.
            unsafe {
                SendMessageTimeoutW(
                    HWND_BROADCAST,
                    WM_SETTINGCHANGE,
                    0,
                    w!("Environment") as isize,
                    SMTO_ABORTIFHUNG,
                    5000,
                    ptr::null_mut(),
                );
            }
        }
        Ok(())
    }

    fn entry(directory: &Path) -> io::Result<&str> {
        directory
            .to_str()
            .filter(|s| !s.is_empty() && !s.contains([';', '\0']))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Invalid PATH entry"))
    }

    pub fn add(directory: &Path) -> io::Result<()> {
        add_to("Environment", entry(directory)?)
    }

    fn add_to(subkey: &str, directory: &str) -> io::Result<()> {
        if has_entry(&read(subkey, RRF_RT_REG_SZ)?.0, directory) {
            return Ok(());
        }
        let (path, kind) = read(subkey, RAW)?;
        if let Some(updated) = prepend(&path, directory) {
            write(subkey, &updated, kind)?;
        }
        Ok(())
    }

    pub fn contains(directory: &Path) -> io::Result<bool> {
        Ok(has_entry(&read("Environment", RAW)?.0, entry(directory)?))
    }

    pub fn remove(directory: &Path) -> io::Result<()> {
        remove_from("Environment", entry(directory)?)
    }

    fn remove_from(subkey: &str, directory: &str) -> io::Result<()> {
        let (path, kind) = read(subkey, RAW)?;
        if let Some(updated) = without(&path, directory) {
            write(subkey, &updated, kind)?;
        }
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use windows_sys::Win32::System::Registry::RegDeleteTreeW;

        struct TestKey(String);

        impl Drop for TestKey {
            fn drop(&mut self) {
                let key = wide(&self.0);
                // SAFETY: The terminated subkey names only this test's unique tree.
                unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, key.as_ptr()) };
            }
        }

        #[test]
        fn updates_preserve_type_and_skip_expanded_duplicates() -> io::Result<()> {
            let key = TestKey(format!(r"Software\MemniveTest-{}", uuid::Uuid::new_v4()));
            let dir = r"C:\Memnive\bin";
            add_to(&key.0, dir)?;
            assert_eq!(read(&key.0, RAW)?, (dir.into(), REG_EXPAND_SZ));
            let original = format!(r"%USERPROFILE%\bin;;{}", "x".repeat(600));
            write(&key.0, &original, REG_EXPAND_SZ)?;
            let expanded = std::env::var("USERPROFILE").unwrap() + r"\bin";
            add_to(&key.0, &expanded)?;
            assert_eq!(read(&key.0, RAW)?, (original.clone(), REG_EXPAND_SZ));
            remove_from(&key.0, &expanded)?;
            assert_eq!(read(&key.0, RAW)?, (original.clone(), REG_EXPAND_SZ));
            write(&key.0, &original, REG_SZ)?;
            add_to(&key.0, dir)?;
            assert_eq!(read(&key.0, RAW)?, (format!("{dir};{original}"), REG_SZ));
            remove_from(&key.0, dir)?;
            assert_eq!(read(&key.0, RAW)?, (original, REG_SZ));
            write(&key.0, "C:\\Other\0\0", REG_SZ)?;
            add_to(&key.0, dir)?;
            assert_eq!(read(&key.0, RAW)?.0, format!(r"{dir};C:\Other"));
            write(&key.0, "C:\\Other\0C:\\Hidden", REG_SZ)?;
            assert!(add_to(&key.0, dir).is_err());
            assert!(remove_from(&key.0, r"C:\Other").is_err());
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_other_entries_and_skips_duplicates() {
        let dir = r"C:\Memnive\bin";
        let original = r#";%USERPROFILE%\bin;; "D:\Other" ;"#;
        assert_eq!(prepend(original, dir), Some(format!("{dir};{original}")));
        let duplicates = format!(" c:\\MEMNIVE\\bin\\ ;{original};\"{dir}\"");
        assert_eq!(prepend(&duplicates, dir), None);
        assert_eq!(without(&duplicates, dir).as_deref(), Some(original));
        assert_eq!(without(original, dir), None);
    }

    #[test]
    fn empty_path_and_last_entry() {
        let dir = r"C:\Memnive\bin";
        assert_eq!(prepend("", dir).as_deref(), Some(dir));
        assert_eq!(without(dir, dir).as_deref(), Some(""));
        assert_eq!(without("", dir), None);
    }
}
