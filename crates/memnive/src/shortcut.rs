//! The Dashboard launcher managed by install, uninstall and runtime activation.
use crate::{platform::PlatformPaths, release};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};

#[cfg(any(test, all(unix, not(target_os = "macos"))))]
mod linux;
#[cfg(any(test, target_os = "macos"))]
mod macos;
#[cfg(any(test, windows))]
mod windows;

#[cfg(all(unix, not(target_os = "macos")))]
use linux::native;
#[cfg(target_os = "macos")]
use macos::native;
#[cfg(windows)]
use windows::native;

#[derive(Debug)]
pub struct Shortcut {
    home: PathBuf,
    path: PathBuf,
    #[cfg(all(unix, not(target_os = "macos")))]
    icon: PathBuf,
}

#[derive(Debug, Copy, Clone, Eq, PartialEq, Serialize)]
#[serde(tag = "action", rename_all = "lowercase")]
pub enum Action {
    Create,
    Retain,
    Update,
    Skip { reason: SkipReason },
}

#[derive(Debug, Copy, Clone, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SkipReason {
    DesktopMissing,
    NotOwned,
}

fn metadata(path: &Path) -> io::Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

#[cfg(unix)]
fn read_file(path: &Path) -> io::Result<Option<Vec<u8>>> {
    if metadata(path)?.is_some_and(|m| m.is_file()) {
        return fs::read(path).map(Some);
    }
    Ok(None)
}

fn path_text(path: &Path) -> io::Result<&str> {
    path.to_str().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "Shortcut path must contain valid Unicode.",
        )
    })
}

impl Shortcut {
    pub fn new(home: &Path, env: &BTreeMap<String, String>) -> io::Result<Self> {
        PlatformPaths::validate_home(home)?;
        let home = home.to_owned();
        #[cfg(target_os = "macos")]
        let path = {
            let _ = env;
            home.join("Applications/Memnive.app")
        };
        #[cfg(windows)]
        let path =
            release::local_root(&home, env, "APPDATA", home.join("AppData").join("Roaming"))?
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs")
                .join("Memnive.lnk");
        #[cfg(all(unix, not(target_os = "macos")))]
        let data = release::local_root(&home, env, "XDG_DATA_HOME", home.join(".local/share"))?;
        // memnive-desktop runs as `memnive` so that Wayland finds this file.
        #[cfg(all(unix, not(target_os = "macos")))]
        let path = data.join("applications/memnive.desktop");
        path_text(&path)?;
        Ok(Self {
            home,
            path,
            #[cfg(all(unix, not(target_os = "macos")))]
            icon: data.join("icons/hicolor/256x256/apps/memnive.png"),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn change(&self, action: Action) -> Value {
        let mut change = json!({"kind":"shortcut"});
        if let (Some(change), Value::Object(action)) = (change.as_object_mut(), json!(action)) {
            change.extend(action);
        }
        change["path"] = json!(self.path);
        change
    }

    fn check_parent(&self, path: &Path) -> io::Result<()> {
        release::ancestors(&self.home, path.parent().expect("shortcut has a parent"))
    }

    pub fn plan(&self, desktop: &Path) -> io::Result<Action> {
        if !desktop.is_file() {
            return Ok(Action::Skip {
                reason: SkipReason::DesktopMissing,
            });
        }
        self.check_parent(&self.path)?;
        let exists = metadata(&self.path)?.is_some();
        if exists && !native::owned(self)? {
            return Ok(Action::Skip {
                reason: SkipReason::NotOwned,
            });
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        if !native::can_write_icon(self, exists)? {
            return Ok(Action::Skip {
                reason: SkipReason::NotOwned,
            });
        }
        if !exists {
            Ok(Action::Create)
        } else if native::matches(self, desktop)? {
            Ok(Action::Retain)
        } else {
            Ok(Action::Update)
        }
    }

    pub fn install(&self, desktop: &Path) -> io::Result<Action> {
        let action = self.plan(desktop)?;
        if matches!(action, Action::Create | Action::Update) {
            fs::create_dir_all(self.path.parent().expect("shortcut has a parent"))?;
            native::write(self, desktop, action)?;
        }
        Ok(action)
    }

    pub fn retarget(&self, desktop: &Path) -> io::Result<()> {
        self.check_parent(&self.path)?;
        if !native::owned(self)? {
            return Ok(());
        }
        match self.plan(desktop)? {
            Action::Update => native::write(self, desktop, Action::Update),
            Action::Skip {
                reason: SkipReason::DesktopMissing,
            } => Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("Desktop was not found at {}.", desktop.display()),
            )),
            Action::Skip {
                reason: SkipReason::NotOwned,
            } => Err(io::Error::other(format!(
                "The Dashboard shortcut location is already in use: {}.",
                self.path.display()
            ))),
            Action::Create | Action::Retain => Ok(()),
        }
    }

    pub(crate) fn removals(&self) -> io::Result<Vec<PathBuf>> {
        self.check_parent(&self.path)?;
        if !native::owned(self)? {
            return Ok(Vec::new());
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        if native::matching_icon(self)? {
            return Ok(vec![self.path.clone(), self.icon.clone()]);
        }
        Ok(vec![self.path.clone()])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host_setup::UninstallFiles;

    #[test]
    fn plan_install_and_retarget_an_owned_shortcut() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let shortcut = Shortcut::new(home, &BTreeMap::new()).unwrap();
        let desktop = home.join(release::desktop_executable());
        shortcut.install(&desktop).unwrap();
        assert!(!shortcut.path.exists());
        fs::write(&desktop, b"desktop").unwrap();
        shortcut.plan(&desktop).unwrap();
        assert!(!shortcut.path.parent().unwrap().exists());
        shortcut.retarget(&desktop).unwrap();
        assert!(!shortcut.path.exists());
        shortcut.install(&desktop).unwrap();
        let modified = fs::metadata(&shortcut.path).unwrap().modified().unwrap();
        shortcut.install(&desktop).unwrap();
        assert_eq!(
            fs::metadata(&shortcut.path).unwrap().modified().unwrap(),
            modified
        );

        let updated = home.join("new").join(release::desktop_executable());
        fs::create_dir(updated.parent().unwrap()).unwrap();
        fs::write(&updated, b"new desktop").unwrap();
        assert_eq!(shortcut.plan(&updated).unwrap(), Action::Update);
        assert_eq!(shortcut.install(&updated).unwrap(), Action::Update);
        assert_eq!(shortcut.plan(&updated).unwrap(), Action::Retain);
        #[cfg(target_os = "macos")]
        {
            use std::os::unix::fs::PermissionsExt;
            let launch = shortcut.path.join("Contents/MacOS/launch");
            assert_eq!(
                fs::metadata(&launch).unwrap().permissions().mode() & 0o777,
                0o755
            );
            assert!(
                fs::read_to_string(launch)
                    .unwrap()
                    .contains(updated.to_str().unwrap())
            );
        }

        for purge in [false, true] {
            let plan = UninstallFiles::plan(home, &BTreeMap::new(), purge).unwrap();
            assert!(plan.removals.contains(&shortcut.path));
            #[cfg(all(unix, not(target_os = "macos")))]
            assert!(plan.removals.contains(&shortcut.icon));
        }
        let plan = UninstallFiles::plan(home, &BTreeMap::new(), false).unwrap();
        let mut locked = plan.lock().unwrap();
        locked.stage(&desktop, false).unwrap();
        locked.delete().unwrap();
        assert!(!shortcut.path.exists());
    }

    #[test]
    fn preserve_unmarked_file_even_if_replaced_after_uninstall_preview() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let shortcut = Shortcut::new(home, &BTreeMap::new()).unwrap();
        let desktop = home.join(release::desktop_executable());
        fs::write(&desktop, b"desktop").unwrap();
        shortcut.install(&desktop).unwrap();
        let preview = UninstallFiles::plan(home, &BTreeMap::new(), false).unwrap();
        #[cfg(target_os = "macos")]
        let marker = shortcut.path.join("Contents/Info.plist");
        #[cfg(not(target_os = "macos"))]
        let marker = shortcut.path.clone();
        fs::write(&marker, b"unrelated").unwrap();
        assert_eq!(
            shortcut.install(&desktop).unwrap(),
            Action::Skip {
                reason: SkipReason::NotOwned
            }
        );
        shortcut.retarget(&desktop).unwrap();
        assert_eq!(fs::read(&marker).unwrap(), b"unrelated");
        assert!(
            !UninstallFiles::plan(home, &BTreeMap::new(), true)
                .unwrap()
                .removals
                .contains(&shortcut.path)
        );
        assert!(preview.lock().unwrap().stage(&desktop, false).is_err());
        assert_eq!(fs::read(&marker).unwrap(), b"unrelated");
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn uninstall_leaves_a_changed_icon_and_respects_xdg_data_home() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let data = home.join("custom");
        let env = BTreeMap::from([("XDG_DATA_HOME".into(), data.to_str().unwrap().into())]);
        let shortcut = Shortcut::new(home, &env).unwrap();
        assert_eq!(shortcut.path, data.join("applications/memnive.desktop"));
        let desktop = home.join(release::desktop_executable());
        fs::write(&desktop, b"desktop").unwrap();
        shortcut.install(&desktop).unwrap();
        fs::write(&shortcut.icon, b"changed").unwrap();
        assert_eq!(shortcut.removals().unwrap(), [shortcut.path]);
    }
}
