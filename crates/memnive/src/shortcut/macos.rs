const INFO: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleName</key><string>Memnive</string>
<key>CFBundleDisplayName</key><string>Memnive</string>
<key>CFBundleIdentifier</key><string>dev.memnive.dashboard.shortcut</string>
<key>CFBundleExecutable</key><string>launch</string>
<key>CFBundleIconFile</key><string>memnive</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>MemniveShortcut</key><integer>1</integer>
</dict></plist>
"#;

fn marked(plist: &[u8]) -> bool {
    plist::Value::from_reader(std::io::Cursor::new(plist)).is_ok_and(|value| {
        value
            .as_dictionary()
            .is_some_and(|dict| dict.contains_key("MemniveShortcut"))
    })
}

fn script(desktop: &str, home: &str) -> String {
    let quote = |s: &str| s.replace('\'', "'\\''");
    format!(
        "#!/bin/sh\nexec '{}' --home '{}'\n",
        quote(desktop),
        quote(home)
    )
}

#[cfg(target_os = "macos")]
pub(super) mod native {
    use super::{INFO, marked, script};
    use crate::shortcut::{Action, Shortcut, metadata, path_text, read_file};
    use std::{
        ffi::CString,
        fs, io,
        os::unix::{ffi::OsStrExt, fs::PermissionsExt},
        path::Path,
    };

    const ICON: &[u8] = include_bytes!("../../assets/shortcut/memnive.icns");
    const PLIST: &str = "Contents/Info.plist";
    const SCRIPT: &str = "Contents/MacOS/launch";
    const RESOURCE: &str = "Contents/Resources/memnive.icns";

    fn directory(path: &Path) -> io::Result<bool> {
        Ok(metadata(path)?.is_some_and(|meta| meta.is_dir()))
    }

    pub(in crate::shortcut) fn owned(link: &Shortcut) -> io::Result<bool> {
        Ok(directory(&link.path)?
            && directory(&link.path.join("Contents"))?
            && read_file(&link.path.join(PLIST))?.is_some_and(|plist| marked(&plist)))
    }

    pub(in crate::shortcut) fn matches(link: &Shortcut, desktop: &Path) -> io::Result<bool> {
        let launch = script(path_text(desktop)?, path_text(&link.home)?);
        for (name, bytes) in [
            (PLIST, INFO.as_bytes()),
            (SCRIPT, launch.as_bytes()),
            (RESOURCE, ICON),
        ] {
            let path = link.path.join(name);
            if !directory(path.parent().expect("bundle file has a parent"))?
                || read_file(&path)?.as_deref() != Some(bytes)
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub(in crate::shortcut) fn write(
        link: &Shortcut,
        desktop: &Path,
        action: Action,
    ) -> io::Result<()> {
        let stage = tempfile::tempdir_in(link.path.parent().expect("bundle has a parent"))?;
        fs::create_dir_all(stage.path().join("Contents/MacOS"))?;
        fs::create_dir(stage.path().join("Contents/Resources"))?;
        fs::write(stage.path().join(PLIST), INFO)?;
        fs::write(stage.path().join(RESOURCE), ICON)?;
        let launch = stage.path().join(SCRIPT);
        fs::write(&launch, script(path_text(desktop)?, path_text(&link.home)?))?;
        fs::set_permissions(launch, fs::Permissions::from_mode(0o755))?;
        let flags = if action == Action::Update {
            if !owned(link)? {
                return Err(io::Error::other("Dashboard shortcut ownership changed."));
            }
            libc::RENAME_SWAP
        } else {
            libc::RENAME_EXCL
        };
        let source = CString::new(stage.path().as_os_str().as_bytes())?;
        let dest = CString::new(link.path.as_os_str().as_bytes())?;
        // SAFETY: both paths are live C strings. SWAP atomically exchanges complete bundles.
        if unsafe { libc::renamex_np(source.as_ptr(), dest.as_ptr(), flags) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundle_marker_and_shell_arguments() {
        assert!(marked(INFO.as_bytes()));
        assert!(!marked(
            INFO.replace(
                "<key>MemniveShortcut</key><integer>1</integer>",
                "<!-- <key>MemniveShortcut</key> -->"
            )
            .as_bytes()
        ));
        assert_eq!(
            script("/a b/d'e", "/h$"),
            "#!/bin/sh\nexec '/a b/d'\\''e' --home '/h$'\n"
        );
    }
}
