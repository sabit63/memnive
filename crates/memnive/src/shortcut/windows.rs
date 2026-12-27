const DESCRIPTION: &str = "Memnive Dashboard (memnive install)";

fn marked(description: &str) -> bool {
    description == DESCRIPTION
}

#[derive(Debug, Eq, PartialEq)]
struct Link {
    target: String,
    arguments: String,
    icon: String,
    index: i32,
    description: String,
}

impl Link {
    fn new(desktop: &str, home: &str) -> Self {
        // A trailing backslash before the closing quote must be doubled (e.g. C:\).
        let trailing = home.len() - home.trim_end_matches('\\').len();
        Self {
            target: desktop.into(),
            arguments: format!("--home \"{home}{}\"", "\\".repeat(trailing)),
            icon: desktop.into(),
            index: 0,
            description: DESCRIPTION.into(),
        }
    }
}

#[cfg(windows)]
pub(super) mod native {
    use super::{Link, marked};
    use crate::platform::directories::windows_long_path;
    use crate::shortcut::{Action, Shortcut, metadata, path_text};
    use ::windows::{
        Win32::{
            Foundation::{
                E_ACCESSDENIED, RPC_E_CHANGED_MODE, STG_E_ACCESSDENIED, STG_E_LOCKVIOLATION,
                STG_E_SHAREVIOLATION,
            },
            System::Com::{
                CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
                CoUninitialize, IPersistFile, STGM_READ,
            },
            UI::Shell::{IShellLinkW, SLGP_RAWPATH, ShellLink},
        },
        core::{HSTRING, Interface, Result as ComResult},
    };
    use std::{io, path::Path};

    struct Apartment(bool);
    impl Drop for Apartment {
        fn drop(&mut self) {
            if self.0 {
                // SAFETY: matches a successful CoInitializeEx on this thread.
                unsafe { CoUninitialize() };
            }
        }
    }

    fn shell_link() -> ComResult<(Apartment, IShellLinkW, IPersistFile)> {
        // SAFETY: no reserved pointer, in-process ShellLink with no outer object.
        unsafe {
            let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            if hr != RPC_E_CHANGED_MODE {
                hr.ok()?;
            }
            let apartment = Apartment(hr.is_ok());
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
            let file = link.cast()?;
            Ok((apartment, link, file))
        }
    }

    fn string(read: impl FnOnce(&mut [u16]) -> ComResult<()>) -> ComResult<String> {
        let mut buffer = vec![0; 32768];
        read(&mut buffer)?;
        let end = buffer.iter().position(|v| *v == 0).unwrap_or(buffer.len());
        Ok(String::from_utf16_lossy(&buffer[..end]))
    }
    pub(in crate::shortcut) fn owned(link: &Shortcut) -> io::Result<bool> {
        if !metadata(&link.path)?.is_some_and(|m| m.is_file()) {
            return Ok(false);
        }
        let (_apartment, shell, file) = shell_link()?;
        // SAFETY: the file and shell interfaces are live in this apartment.
        unsafe {
            if let Err(error) = file.Load(&HSTRING::from(link.path.as_os_str()), STGM_READ) {
                if matches!(
                    error.code(),
                    E_ACCESSDENIED
                        | STG_E_ACCESSDENIED
                        | STG_E_SHAREVIOLATION
                        | STG_E_LOCKVIOLATION
                ) {
                    return Err(error.into());
                }
                // A file with the .lnk extension need not be a Shell link.
                return Ok(false);
            }
            Ok(marked(&string(|s| shell.GetDescription(s))?))
        }
    }
    pub(in crate::shortcut) fn matches(link: &Shortcut, desktop: &Path) -> io::Result<bool> {
        let (_apartment, shell, file) = shell_link()?;
        // SAFETY: getters receive writable buffers and each output lives through its call.
        let mut stored = unsafe {
            file.Load(&HSTRING::from(link.path.as_os_str()), STGM_READ)?;
            let mut index = 0;
            Link {
                target: string(|s| shell.GetPath(s, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32))?,
                arguments: string(|s| shell.GetArguments(s))?,
                icon: string(|s| shell.GetIconLocation(s, &mut index))?,
                index,
                description: string(|s| shell.GetDescription(s))?,
            }
        };
        let desired = Link::new(path_text(desktop)?, path_text(&link.home)?);
        // The Shell returns the target in its long spelling even when it was
        // stored through an 8.3 name.
        if let (Ok(target), Ok(desktop)) = (
            windows_long_path(Path::new(&stored.target)),
            windows_long_path(desktop),
        ) && target.to_lowercase() == desktop.to_lowercase()
        {
            stored.target.clone_from(&desired.target);
        }
        Ok(stored == desired)
    }
    pub(in crate::shortcut) fn write(
        link: &Shortcut,
        desktop: &Path,
        action: Action,
    ) -> io::Result<()> {
        let desired = Link::new(path_text(desktop)?, path_text(&link.home)?);
        let stage = tempfile::Builder::new()
            .suffix(".lnk")
            .tempfile_in(link.path.parent().expect("shortcut has a parent"))?
            .into_temp_path();
        {
            let (_apartment, shell, file) = shell_link()?;
            // SAFETY: each input is a nul-terminated UTF-16 string valid throughout the call.
            unsafe {
                shell.SetPath(&HSTRING::from(&desired.target))?;
                shell.SetArguments(&HSTRING::from(&desired.arguments))?;
                shell.SetWorkingDirectory(&HSTRING::from(link.home.as_os_str()))?;
                shell.SetIconLocation(&HSTRING::from(&desired.icon), desired.index)?;
                shell.SetDescription(&HSTRING::from(&desired.description))?;
                file.Save(&HSTRING::from(stage.as_os_str()), true)?;
            }
        }
        if action == Action::Update {
            if !owned(link)? {
                return Err(io::Error::other("Dashboard shortcut ownership changed."));
            }
            stage.persist(&link.path)
        } else {
            stage.persist_noclobber(&link.path)
        }
        .map_err(|e| e.error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shell_link_fields_and_ownership() {
        let desktop = r"C:\Program Files\memnive-desktop.exe";
        let expected = Link::new(desktop, r"C:\My Home");
        assert_eq!(expected.target, desktop);
        assert_eq!(expected.icon, desktop);
        assert_eq!(expected.index, 0);
        assert_eq!(expected.arguments, r#"--home "C:\My Home""#);
        assert!(marked(&expected.description));
        assert!(!marked("Memnive Dashboard"));
        assert_ne!(expected, Link::new("different.exe", r"C:\My Home"));
        assert_eq!(Link::new(desktop, r"C:\").arguments, r#"--home "C:\\""#);
    }
}
