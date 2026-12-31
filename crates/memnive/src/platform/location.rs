//! Only the data root moves. Agent files and the installed runtime use the user home.
use super::{PlatformPaths, directories, read_private_file};
use serde::{Deserialize, Serialize};
use std::{
    io,
    path::{Path, PathBuf},
};

#[cfg(feature = "cli")]
#[derive(Serialize, PartialEq, Eq)]
pub(crate) struct DirectorySnapshot {
    pub(crate) path: PathBuf,
    identity: Option<(u64, u64)>,
}

#[cfg(feature = "cli")]
impl DirectorySnapshot {
    pub(crate) fn capture(root: &Path) -> io::Result<Option<Self>> {
        match crate::release::real_directory(root) {
            Ok(()) => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        }
        let path = root.canonicalize()?;
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;
            options.custom_flags(FILE_FLAG_BACKUP_SEMANTICS);
        }
        let identity = super::file_identity(&options.open(&path)?)?;
        Ok(Some(Self { path, identity }))
    }
}

const LOCATION: &str = ".memnive/location.v1.json";

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Location {
    data_home: PathBuf,
}

pub(crate) fn same_directory(a: &Path, b: &Path) -> bool {
    a == b
        || matches!((directories::match_key(a), directories::match_key(b)), (Ok(a), Ok(b)) if a == b)
}

fn invalid(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

impl Location {
    fn read(home: &Path) -> io::Result<Option<Self>> {
        let file = home.join(LOCATION);
        let repair = |e: io::Error| {
            invalid(format!(
                "Cannot read {} ({e}). Restore this file with dataHome set to the absolute parent of the original .memnive directory.",
                file.display()
            ))
        };
        let reader = match read_private_file(&file) {
            Ok(reader) => reader,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                return Ok(None);
            }
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                return Err(invalid(format!(
                    "Cannot read {} ({e}). Check the owner and permissions of this file and its directory.",
                    file.display()
                )));
            }
            Err(e) => return Err(repair(e)),
        };
        let location: Self = serde_json::from_reader(reader).map_err(|e| repair(e.into()))?;
        PlatformPaths::validate_home(&location.data_home).map_err(repair)?;
        Ok(Some(location))
    }

    fn resolve(&self, home: &Path) -> io::Result<PlatformPaths> {
        let root = self.data_home.join(".memnive");
        let paths = PlatformPaths::with_root(home, root.clone()).map_err(|e| invalid(format!(
            "Cannot use {} from {} ({e}). Reconnect the disk or restore the original location record.",
            root.display(), home.join(LOCATION).display()
        )))?;
        // A database replacement can temporarily move the live files aside.
        if !paths.root.join("keys").is_dir()
            || !(paths.database.is_file()
                || paths.root.join("data/restore-pending.json").is_file()
                || paths.root.join("replacement.v1").is_dir()
                || paths.bundle_replacement().is_dir()
                || crate::WorkerSettings::read(&paths)
                    .is_ok_and(|s| s.is_some_and(|s| s.is_client())))
        {
            return Err(invalid(format!(
                "Expected Memnive data at {} as recorded in {record}. Reconnect the disk or restore the original data there before retrying. Only if that data is gone for good, delete {record} and run memnive install again.",
                paths.root.display(),
                record = home.join(LOCATION).display()
            )));
        }
        Ok(paths)
    }
}

impl PlatformPaths {
    pub fn for_home(home: &Path) -> io::Result<Self> {
        Self::validate_home(home)?;
        match Location::read(home)? {
            Some(location) => location.resolve(home),
            None => Self::with_root(home, home.join(".memnive")),
        }
    }

    #[cfg(feature = "cli")]
    pub fn separate_data(&self) -> bool {
        self.root != self.home.join(".memnive")
    }

    /// Return the planned paths and whether setup needs to publish a new location.
    #[cfg(feature = "cli")]
    pub fn for_install(home: &Path, requested: Option<&Path>) -> io::Result<(Self, bool)> {
        let Some(target) = requested else {
            return Ok((Self::for_home(home)?, false));
        };
        Self::validate_home(home)?;
        Self::validate_home(target)?;
        let local = home.join(".memnive");
        if let Some(location) = Location::read(home)? {
            let paths = location.resolve(home)?;
            if same_directory(paths.data_home(), target) {
                return Ok((paths, false));
            }
            return Err(invalid(format!(
                "Data already lives at {}. To move it, stop services and the Worker, move the directory, then change dataHome in {} manually.",
                paths.root.display(),
                home.join(LOCATION).display()
            )));
        }
        if same_directory(home, target) {
            return Ok((Self::for_home(home)?, false));
        }
        for name in [
            "config.json",
            "keys",
            "data/memory.sqlite3",
            "integrations.v1.json",
        ] {
            if local.join(name).try_exists()? {
                return Err(invalid(format!(
                    "Data already exists at {}. Stop services and the Worker, move the entire directory to {} manually, then retry.",
                    local.display(),
                    target.join(".memnive").display()
                )));
            }
        }
        let mut paths = Self::for_home(target)?;
        if paths.separate_data() {
            return Err(invalid(format!(
                "{} already points elsewhere. Specify the data parent {} directly.",
                target.display(),
                paths.data_home().display()
            )));
        }
        paths.home = home.to_owned();
        Ok((paths, true))
    }

    #[cfg(feature = "cli")]
    pub fn data_home(&self) -> &Path {
        self.root.parent().expect("root is a .memnive directory")
    }

    #[cfg(feature = "cli")]
    pub fn save_location(&self) -> io::Result<()> {
        #[cfg(unix)]
        super::unix::prepare_settings_root(&self.home.join(".memnive"))?;
        let location = Location {
            data_home: self.data_home().to_owned(),
        };
        // Never record a directory that later commands would refuse to use.
        location.resolve(&self.home)?;
        super::config::write_secure(&self.home.join(LOCATION), &serde_json::to_vec(&location)?)
    }

    /// Bind uninstall confirmation to the exact location record, including absence.
    #[cfg(feature = "cli")]
    pub(crate) fn location_snapshot(&self) -> io::Result<Option<String>> {
        use std::io::Read;
        let mut bytes = Vec::new();
        match read_private_file(&self.home.join(LOCATION)) {
            Ok(mut file) => file.read_to_end(&mut bytes)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound && !self.separate_data() => {
                return Ok(None);
            }
            Err(e) => return Err(e),
        };
        let location: Location = serde_json::from_slice(&bytes)?;
        if location.data_home.join(".memnive") != self.root {
            return Err(invalid("The data directory changed during review.".into()));
        }
        Ok(Some(crate::encoding::sha256_hex(bytes)))
    }

    /// Called after the data directory was successfully removed.
    #[cfg(feature = "cli")]
    pub(crate) fn purge_location(&self, confirmed: Option<&str>) -> io::Result<()> {
        use std::fs;

        if self.separate_data() {
            let local = self.home.join(".memnive");
            if self.location_snapshot()?.as_deref() != confirmed {
                return Err(invalid(
                    "The location record changed during uninstall.".into(),
                ));
            }
            fs::remove_file(self.home.join(LOCATION))?;
            // A leftover update check cache does not affect a later install.
            for name in ["update-check.v1.json", "update-check.v1.lock"] {
                let _ = fs::remove_file(local.join(name));
            }
            let _ = fs::remove_dir(local);
        }
        Ok(())
    }
}
