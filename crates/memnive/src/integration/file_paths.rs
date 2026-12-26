//! Resolve Agent configuration files and atomically replace their contents.
use super::{Error, Result};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

fn is_link(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    metadata.file_type().is_symlink()
}

#[cfg(unix)]
fn check_owner(path: &Path, meta: &fs::Metadata) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: geteuid only reads the effective user identity.
    if meta.uid() == unsafe { libc::geteuid() } {
        Ok(())
    } else {
        Err(Error::io(format!(
            "integration path has another owner: {}",
            path.display()
        )))
    }
}

pub(super) fn removable_directory(metadata: &fs::Metadata) -> bool {
    metadata.is_dir() && !is_link(metadata)
}

/// For a new file, every existing parent must resolve to a directory. The
/// closest existing parent also proves this for the path leading to it.
fn new_file_path(path: &Path) -> Result<PathBuf> {
    for parent in path.ancestors().skip(1) {
        match fs::symlink_metadata(parent) {
            Ok(_) => {
                #[cfg(unix)]
                if fs::metadata(parent).map_err(Error::io)?.is_dir() {
                    return Ok(path.to_owned());
                }
                #[cfg(windows)]
                {
                    let (target, meta) =
                        crate::platform::windows::verify_integration_parent_owner(parent)
                            .map_err(Error::io)?;
                    if meta.is_dir() {
                        return Ok(target.join(path.strip_prefix(parent).expect("ancestor")));
                    }
                }
                return Err(Error::io(format!(
                    "integration path ancestor is not a directory: {}",
                    parent.display()
                )));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(Error::io(e)),
        }
    }
    Err(Error::io("missing integration root"))
}

pub(super) fn resolve(path: &Path, allow_link: bool) -> Result<PathBuf> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return new_file_path(path);
        }
        Err(e) => return Err(Error::io(e)),
    };
    if is_link(&meta) && (!allow_link || !meta.file_type().is_symlink()) {
        return Err(Error::io(format!(
            "integration file cannot be a link: {}",
            path.display()
        )));
    }
    #[cfg(windows)]
    let (target, meta) =
        crate::platform::windows::verify_integration_owner(path).map_err(Error::io)?;
    #[cfg(unix)]
    let (target, meta) = if is_link(&meta) {
        let target = fs::canonicalize(path).map_err(Error::io)?;
        let meta = fs::symlink_metadata(&target).map_err(Error::io)?;
        (target, meta)
    } else {
        (path.to_owned(), meta)
    };
    if !meta.is_file() || is_link(&meta) {
        return Err(Error::io(format!(
            "integration target is not a regular file: {}",
            target.display()
        )));
    }
    #[cfg(unix)]
    check_owner(&target, &meta)?;
    Ok(target)
}

pub(super) fn replace(path: &Path, text: &str) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| Error::io("invalid integration path"))?;
    let mut options = fs::DirBuilder::new();
    options.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        options.mode(0o700);
    }
    options.create(parent).map_err(Error::io)?;
    let parent = crate::platform::long_path(parent).map_err(Error::io)?;
    #[cfg(unix)]
    let mut temp = tempfile::NamedTempFile::new_in(parent).map_err(Error::io)?;
    // The replacement keeps the temp file's owner. Name the user explicitly
    // so elevation and token default groups cannot change it.
    #[cfg(windows)]
    let mut temp = tempfile::Builder::new()
        .make_in(parent, crate::platform::windows::create_integration_file)
        .map_err(Error::io)?;
    #[cfg(unix)]
    match fs::metadata(path) {
        Ok(metadata) => temp
            .as_file()
            .set_permissions(metadata.permissions())
            .map_err(Error::io)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(Error::io(e)),
    }
    temp.write_all(text.as_bytes()).map_err(Error::io)?;
    temp.as_file().sync_all().map_err(Error::io)?;
    temp.persist(crate::platform::long_path(path).map_err(Error::io)?)
        .map_err(Error::io)?;
    Ok(())
}

#[cfg(all(test, windows))]
#[test]
fn replacement_inherits_the_directory_acl() {
    use crate::platform::{ensure_private_directory, read_private_file, read_private_sqlite_file};
    let home = tempfile::tempdir().unwrap();
    ensure_private_directory(home.path()).unwrap();
    let path = home.path().join("config.toml");
    crate::platform::open_private_file(&path, true).unwrap();
    replace(&path, "new").unwrap();
    assert_eq!(
        fs::read_to_string(resolve(&path, true).unwrap()).unwrap(),
        "new"
    );
    // This validator requires inherited user-only ACEs for unprotected files.
    read_private_sqlite_file(&path).unwrap();
    assert_eq!(
        read_private_file(&path).unwrap_err().kind(),
        std::io::ErrorKind::PermissionDenied
    );
}

#[cfg(all(test, windows))]
#[test]
fn codex_junction_survives_create_update_and_removal() {
    let home = tempfile::tempdir().unwrap();
    let dots = home.path().join("dotfiles");
    fs::create_dir(&dots).unwrap();
    let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap());
    let link = home.path().join(".codex");
    let made = std::process::Command::new(system.join("System32").join("cmd.exe"))
        .args(["/d", "/c", "mklink", "/J"])
        .arg(&link)
        .arg(&dots)
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
    let files = crate::integration::Files {
        home: home.path().to_owned(),
        environment: Default::default(),
    };
    let locator = "user:.codex/config.toml";
    let target = dots.canonicalize().unwrap().join("config.toml");
    assert_eq!(files.resolve_file(locator).unwrap(), target);
    for contents in ["old", "new"] {
        files.write(locator, Some(contents)).unwrap();
        assert_eq!(files.read(locator).unwrap().as_deref(), Some(contents));
        assert_eq!(fs::read_to_string(&target).unwrap(), contents);
    }
    files.write(locator, None).unwrap();
    assert!(!target.exists());
    assert!(is_link(
        &fs::symlink_metadata(home.path().join(".codex")).unwrap()
    ));
    fs::remove_dir(&dots).unwrap();
    assert!(files.resolve_file(locator).is_err());
}

#[cfg(all(test, windows))]
#[test]
fn linked_configuration_updates_the_owned_target_and_keeps_the_link() {
    use std::os::windows::fs::symlink_file;
    let home = tempfile::tempdir().unwrap();
    let dots = home.path().join("dotfiles");
    fs::create_dir(&dots).unwrap();
    let path = dots.join("config.toml");
    fs::write(&path, "old").unwrap();
    let link = home.path().join("link.toml");
    match symlink_file(&path, &link) {
        Ok(()) => {}
        Err(e)
            if e.raw_os_error()
                == Some(windows_sys::Win32::Foundation::ERROR_PRIVILEGE_NOT_HELD as i32) =>
        {
            return;
        }
        Err(e) => panic!("{e}"),
    }
    assert!(resolve(&link, false).is_err());
    let target = resolve(&link, true).unwrap();
    assert_eq!(target, path.canonicalize().unwrap());
    replace(&target, "new").unwrap();
    assert_eq!(fs::read_to_string(&link).unwrap(), "new");
    assert!(link.is_symlink());
    fs::remove_file(target).unwrap();
    assert!(resolve(&link, true).is_err());
    symlink_file(&link, &path).unwrap();
    assert!(resolve(&link, true).is_err());
    fs::remove_file(&path).unwrap();
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::integration::Files;
    use std::{
        collections::BTreeMap,
        io::Read,
        os::unix::fs::{MetadataExt, PermissionsExt, symlink},
    };

    fn files(home: &Path) -> Files {
        Files {
            home: home.to_owned(),
            environment: BTreeMap::new(),
        }
    }

    #[test]
    fn linked_configuration_replaces_the_target_and_preserves_the_link_and_mode() {
        let home = tempfile::tempdir().unwrap();
        let files = files(home.path());
        let locator = "user:.codex/config.toml";
        let config = files.path(locator).unwrap();
        fs::create_dir(config.parent().unwrap()).unwrap();
        let dots = home.path().join("dotfiles");
        fs::create_dir(&dots).unwrap();
        let target = dots.join("config.toml");
        fs::write(&target, "# user\n").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o640)).unwrap();
        let mut previous = fs::File::open(&target).unwrap();
        let link = Path::new("../dotfiles/config.toml");
        symlink(link, &config).unwrap();

        assert_eq!(
            files.resolve_file(locator).unwrap(),
            target.canonicalize().unwrap()
        );
        assert_eq!(files.read(locator).unwrap().as_deref(), Some("# user\n"));
        files.write(locator, Some("# updated\n")).unwrap();
        assert_eq!(fs::read_link(&config).unwrap(), link);
        assert_eq!(fs::read_to_string(target.clone()).unwrap(), "# updated\n");
        assert_eq!(fs::metadata(target).unwrap().mode() & 0o777, 0o640);
        let mut old = String::new();
        previous.read_to_string(&mut old).unwrap();
        assert_eq!(old, "# user\n");
    }

    #[test]
    fn configuration_refuses_dangling_directory_and_foreign_file_links() {
        let home = tempfile::tempdir().unwrap();
        let files = files(home.path());
        let locator = "user:.codex/config.toml";
        let config = files.path(locator).unwrap();
        fs::create_dir(config.parent().unwrap()).unwrap();
        for target in [home.path().join("missing"), home.path().to_owned()] {
            symlink(&target, &config).unwrap();
            assert!(files.write(locator, Some("unexpected")).is_err());
            assert_eq!(fs::read_link(&config).unwrap(), target);
            fs::remove_file(&config).unwrap();
        }
        let foreign = Path::new("/etc/passwd").canonicalize().unwrap();
        if fs::metadata(&foreign).unwrap().uid() != fs::metadata(home.path()).unwrap().uid() {
            symlink(&foreign, &config).unwrap();
            let error = files.read(locator).unwrap_err();
            assert!(
                error.details["cause"]
                    .as_str()
                    .unwrap()
                    .contains("another owner")
            );
        }
    }

    #[test]
    fn removing_a_skill_keeps_its_linked_directory_and_empty_target() {
        let home = tempfile::tempdir().unwrap();
        let files = files(home.path());
        let locator = "user:.claude/skills/memnive-save/SKILL.md";
        let logical = files.path(locator).unwrap();
        let directory = logical.parent().unwrap();
        fs::create_dir_all(directory.parent().unwrap()).unwrap();
        let target = home.path().join("dotfiles/memnive-save");
        fs::create_dir_all(&target).unwrap();
        symlink(&target, directory).unwrap();
        files.write(locator, Some("skill")).unwrap();
        files.write(locator, None).unwrap();
        assert!(!logical.exists());
        assert!(target.is_dir());
        assert_eq!(fs::read_link(directory).unwrap(), target);
    }

    #[test]
    fn invalid_parent_links_fail_before_any_child_directory_is_created() {
        let home = tempfile::tempdir().unwrap();
        let files = files(home.path());
        let file = home.path().join("file");
        fs::write(&file, "keep").unwrap();
        let link = home.path().join(".gemini");
        let missing = home.path().join("missing");
        for invalid in [&file, &missing] {
            symlink(invalid, &link).unwrap();
            assert!(
                files
                    .write("user:.gemini/config/mcp_config.json", Some("unexpected"))
                    .is_err()
            );
            assert_eq!(fs::read_link(&link).unwrap(), *invalid);
            fs::remove_file(&link).unwrap();
        }
        assert!(!missing.exists());
        assert_eq!(fs::read_to_string(file).unwrap(), "keep");
    }
}
