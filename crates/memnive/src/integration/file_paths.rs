//! Resolve Agent configuration files and atomically replace their contents.
use super::{Error, Result};
use crate::platform::FileState;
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
                    return Ok(fs::canonicalize(parent)
                        .map_err(Error::io)?
                        .join(path.strip_prefix(parent).expect("ancestor")));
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

// Only rollback may recreate a missing link target. Check the entire chain
// against the previously resolved file, including just before publication.
pub(super) fn restore_link_target(
    link: &Path,
    applied: &Path,
    text: &str,
    original: Option<&FileState>,
) -> Result<()> {
    let verify = || {
        let mut path = link.to_owned();
        for _ in 0..40 {
            let target = fs::read_link(&path).map_err(Error::io)?;
            path = path
                .parent()
                .ok_or_else(|| Error::io("invalid integration link"))?
                .join(target);
            match fs::symlink_metadata(&path) {
                Ok(meta) if meta.is_symlink() => continue,
                Err(error)
                    if error.kind() == std::io::ErrorKind::NotFound
                        && new_file_path(&path)? == applied =>
                {
                    return Ok(());
                }
                _ => break,
            }
        }
        Err(Error::io("rollback link target changed"))
    };
    verify()?;
    replace(applied, text, original, verify).map(drop)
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
        (fs::canonicalize(path).map_err(Error::io)?, meta)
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

pub(super) fn replace(
    path: &Path,
    text: &str,
    original: Option<&FileState>,
    verify: impl FnOnce() -> Result<()>,
) -> Result<FileState> {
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
    let mut temp = {
        use std::os::unix::fs::PermissionsExt;
        tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o600))
            .tempfile_in(parent)
            .map_err(Error::io)?
    };
    // Keep the contents private from creation through destination verification.
    #[cfg(windows)]
    let mut temp = tempfile::Builder::new()
        .make_in(parent, crate::platform::windows::create_private_file)
        .map_err(Error::io)?;
    temp.write_all(text.as_bytes()).map_err(Error::io)?;
    verify()?;
    let written = FileState::prepare_replacement(temp.as_file(), original).map_err(Error::io)?;
    temp.persist(crate::platform::long_path(path).map_err(Error::io)?)
        .map_err(Error::io)?;
    Ok(written)
}

#[cfg(all(test, windows))]
#[test]
fn replacement_preserves_the_original_dacl_and_new_files_are_private() {
    use crate::platform::{read_private_file, windows::FileDacl};
    let home = tempfile::tempdir().unwrap();
    let user = crate::test_private::user_sid();
    crate::test_private::set_acl(
        home.path(),
        &format!("O:{user}D:P(A;OICI;FA;;;{user})(A;OICI;FR;;;WD)"),
    );
    let path = home.path().join("config.toml");
    let check_temp = || {
        let temp = fs::read_dir(home.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|file| file != &path)
            .unwrap();
        read_private_file(&temp).unwrap();
        Ok(())
    };
    let original = replace(&path, "first", None, check_temp).unwrap();
    read_private_file(&path).unwrap();
    replace(&path, "new", Some(&original), check_temp).unwrap();
    read_private_file(&path).unwrap();
    assert_eq!(
        fs::read_to_string(resolve(&path, true).unwrap()).unwrap(),
        "new"
    );

    // A distinct custom ACL proves replacement actually copies the original.
    crate::test_private::set_acl(&path, &format!("O:{user}D:P(A;;FA;;;{user})(A;;FR;;;SY)"));
    let dacl = || FileDacl::read(&fs::File::open(&path).unwrap()).unwrap();
    let before = dacl();
    let (_, original) = FileState::read(&path).unwrap().unwrap();
    replace(&path, "custom", Some(&original), check_temp).unwrap();
    assert_eq!(dacl(), before);

    fs::remove_file(&path).unwrap();
    fs::write(&path, "inherited").unwrap();
    let before = dacl();
    let (_, original) = FileState::read(&path).unwrap().unwrap();
    replace(&path, "updated", Some(&original), check_temp).unwrap();
    assert_eq!(dacl(), before);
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
    replace(&target, "new", None, || Ok(())).unwrap();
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

    #[tokio::test]
    async fn rollback_restores_a_created_config_now_linked_to_dotfiles() {
        use crate::integration::{Applied, Change, after_removal, rollback};
        let home = tempfile::tempdir().unwrap();
        let files = files(home.path());
        let locator = "user:.gemini/settings.json";
        let config = files.path(locator).unwrap();
        fs::create_dir_all(config.parent().unwrap()).unwrap();
        let target = home.path().join("dotfiles.json");
        let old = r#"{"mcpServers":{"memnive":{}}}"#;
        fs::write(&target, old).unwrap();
        symlink(&target, &config).unwrap();
        let record = serde_json::json!({"managed":{"mcp":{"locator":locator,"fileExisted":false}}});
        let change = Change {
            component: "mcp".into(),
            locator: locator.into(),
            action: "delete".into(),
            expected: Some(old.into()),
            replacement: after_removal(&record, locator, "{}".into()),
            managed: String::new(),
        };
        assert!(change.replacement.is_none());
        let snapshots = files.read_all(vec![locator.into()]).unwrap();
        let before = &snapshots.targets[locator];
        let path = &before.path;
        let target_after = files
            .write_checked(
                locator,
                before,
                Some(old),
                change.replacement.as_deref(),
                before.state.as_ref(),
            )
            .unwrap();
        assert!(!target.exists());
        let other = home.path().join("other.json");
        fs::remove_file(&config).unwrap();
        symlink(&other, &config).unwrap();
        assert!(restore_link_target(&config, path, old, before.state.as_ref()).is_err());
        assert!(!other.exists());
        fs::remove_file(&config).unwrap();
        symlink("../dotfiles.json", &config).unwrap();
        rollback(
            &files,
            &[Applied {
                index: 0,
                target: target_after,
            }],
            &snapshots,
            &[change],
        )
        .await
        .unwrap();
        assert_eq!(
            fs::read_link(config).unwrap(),
            Path::new("../dotfiles.json")
        );
        assert_eq!(fs::read_to_string(target).unwrap(), old);
    }

    #[test]
    fn replacement_stays_private_until_conflicts_are_checked() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, "secret").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        let (_, state) = FileState::read(&path).unwrap().unwrap();
        fs::remove_file(&path).unwrap();
        let result = replace(&path, "secret", Some(&state), || {
            let staged = fs::read_dir(dir.path()).unwrap().next().unwrap().unwrap();
            assert_eq!(staged.metadata().unwrap().mode() & 0o777, 0o600);
            assert_eq!(fs::read(staged.path()).unwrap(), b"secret");
            Err(Error::io("conflict"))
        });
        assert!(result.is_err());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn apply_and_rollback_reject_retargeted_links_and_identical_replacements() {
        use crate::integration::{Applied, Change, apply, rollback, test_support::claude_task};
        let home = tempfile::tempdir().unwrap();
        let mut task = claude_task(home.path());
        task.operation = "admin.integration.update".into();
        let files = &task.files;
        let locator = "user:.gemini/settings.json";
        let link = files.path(locator).unwrap();
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        let a = home.path().join("a");
        let b = home.path().join("b");
        fs::write(&a, "before").unwrap();
        fs::write(&b, "before").unwrap();
        symlink(&a, &link).unwrap();
        let snapshots = files.read_all(vec![locator.into()]).unwrap();
        let mut changes = vec![Change {
            locator: locator.into(),
            component: "hook".into(),
            action: "update".into(),
            expected: Some("before".into()),
            replacement: Some("after".into()),
            managed: String::new(),
        }];
        let (_sender, signal) = tokio::sync::watch::channel(false);
        fs::remove_file(&link).unwrap();
        symlink(&b, &link).unwrap();
        assert!(
            apply(&task, "id", &mut [], &mut changes, &snapshots, &signal)
                .await
                .is_err()
        );
        assert_eq!(fs::read(&b).unwrap(), b"before");
        fs::remove_file(&link).unwrap();
        symlink(&a, &link).unwrap();
        fs::rename(&a, home.path().join("original")).unwrap();
        fs::write(&a, "before").unwrap();
        assert!(
            apply(&task, "id", &mut [], &mut changes, &snapshots, &signal)
                .await
                .is_err()
        );
        assert_eq!(fs::read(&a).unwrap(), b"before");

        let snapshots = files.read_all(vec![locator.into()]).unwrap();
        files.write(locator, Some("after")).unwrap();
        let applied = [Applied {
            index: 0,
            target: files.snapshot(locator).unwrap().0,
        }];
        fs::rename(&a, home.path().join("published")).unwrap();
        fs::write(&a, "after").unwrap();
        assert!(
            rollback(files, &applied, &snapshots, &changes)
                .await
                .is_err()
        );
        assert_eq!(fs::read(&a).unwrap(), b"after");
    }

    #[test]
    fn checked_write_rejects_changed_contents_and_retargeted_links() {
        let home = tempfile::tempdir().unwrap();
        let files = files(home.path());
        let locator = "user:.codex/config.toml";
        let link = files.path(locator).unwrap();
        fs::create_dir(link.parent().unwrap()).unwrap();
        let a = home.path().join("a");
        let b = home.path().join("b");
        fs::write(&a, "before").unwrap();
        fs::write(&b, "before").unwrap();
        symlink(&a, &link).unwrap();
        let (target, _) = files.snapshot(locator).unwrap();
        fs::write(&a, "edited").unwrap();
        assert!(
            files
                .write_checked(
                    locator,
                    &target,
                    Some("before"),
                    Some("new"),
                    target.state.as_ref()
                )
                .is_err()
        );
        assert_eq!(fs::read_to_string(&a).unwrap(), "edited");
        fs::write(&a, "before").unwrap();
        fs::remove_file(&link).unwrap();
        symlink(&b, &link).unwrap();
        assert!(
            files
                .write_checked(
                    locator,
                    &target,
                    Some("before"),
                    Some("new"),
                    target.state.as_ref()
                )
                .is_err()
        );
        assert_eq!(fs::read_to_string(a).unwrap(), "before");
        assert_eq!(fs::read_to_string(b).unwrap(), "before");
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
