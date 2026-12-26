//! Derive relative paths from the allowed tree, never from the manifest.
use super::{CONFIG, DATABASE, INVENTORY, LINKS};
use crate::{
    capture,
    platform::{self, persona},
};
use std::{collections::BTreeSet, fs, io, path::Path};
use uuid::Uuid;

const QUEUE: &str = "capture/persona";
const LINKING: &str = "capture/persona-linking";
pub(super) const FORGETTING: &str = "capture/persona/forgetting";
const QUEUES: [&str; 6] = [
    "capture/persona/pending",
    "capture/persona/receipts",
    "capture/persona/forgotten",
    FORGETTING,
    "capture/persona/outbox",
    LINKING,
];

#[derive(Default)]
pub(super) struct Layout {
    pub ids: Vec<String>,
    pub files: BTreeSet<String>,
    pub dirs: BTreeSet<String>,
    pub absent: Vec<String>,
}

#[derive(Debug)]
pub(super) struct Incomplete(pub(super) String);

impl std::fmt::Display for Incomplete {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Persona '{}' is incomplete. Resume creation or run memnive persona recover --discard-incomplete --persona {}.",
            self.0, self.0
        )
    }
}

impl std::error::Error for Incomplete {}

pub(super) use crate::platform::present;

fn names(path: &Path) -> io::Result<BTreeSet<String>> {
    platform::validate_private_directory(path)?;
    fs::read_dir(path)?
        .map(|entry| {
            entry?
                .file_name()
                .into_string()
                .map_err(|name| persona::unexpected(None, &name))
        })
        .collect()
}

fn uuid(name: &str) -> bool {
    Uuid::parse_str(name).is_ok_and(|id| id.to_string() == name)
}

fn record(dir: &str, name: &str) -> bool {
    let Some(stem) = name.strip_suffix(".json") else {
        return matches!(dir, "capture/persona/pending" | "capture/persona/outbox")
            && name
                .strip_suffix(".invalid")
                .is_some_and(capture::is_digest);
    };
    match dir {
        LINKING => stem
            .split_at_checked(36)
            .is_some_and(|(scope, rest)| uuid(scope) && rest.strip_prefix('-').is_some_and(uuid)),
        FORGETTING => uuid(stem),
        _ => capture::is_digest(stem),
    }
}

impl Layout {
    fn directory(&mut self, root: &Path, name: &str) -> io::Result<bool> {
        let path = root.join(name);
        if !present(&path)? {
            self.absent.push(name.into());
            return Ok(false);
        }
        platform::validate_private_directory(&path)?;
        self.dirs.insert(name.into());
        Ok(true)
    }

    pub(super) fn scan(root: &Path, live_locked: bool) -> io::Result<Self> {
        let mut layout = Self::default();
        layout.files.extend([DATABASE.into(), CONFIG.into()]);
        if layout.directory(root, "personas")? {
            for id in names(&root.join("personas"))? {
                if !persona::valid_id(&id)
                    || !fs::symlink_metadata(root.join("personas").join(&id))?.is_dir()
                {
                    return Err(persona::unexpected(None, id.as_ref()));
                }
                let dir = format!("personas/{id}");
                if persona::inspect_creation(&root.join(&dir), live_locked)?
                    .is_none_or(|state| !state.complete)
                {
                    return Err(io::Error::new(io::ErrorKind::InvalidData, Incomplete(id)));
                }
                layout.files.insert(format!("{dir}/persona.db"));
                layout
                    .files
                    .insert(format!("{dir}/{}", persona::CREATION_FILE));
                layout.dirs.insert(dir);
                layout.ids.push(id);
            }
        }
        platform::validate_private_directory(&root.join("capture"))?;
        layout.dirs.insert("capture".into());
        if present(&root.join(LINKS))? {
            layout.files.insert(LINKS.into());
        } else {
            for suffix in ["-wal", "-shm", "-journal"] {
                if present(&root.join(format!("{LINKS}{suffix}")))? {
                    return Err(persona::unexpected(
                        None,
                        Path::new(&format!("{LINKS}{suffix}")).file_name().unwrap(),
                    ));
                }
            }
            layout.absent.push(LINKS.into());
        }
        if layout.directory(root, QUEUE)? {
            for name in names(&root.join(QUEUE))? {
                if !QUEUES.contains(&format!("{QUEUE}/{name}").as_str()) {
                    return Err(persona::unexpected(None, name.as_ref()));
                }
            }
        }
        for dir in QUEUES {
            if layout.directory(root, dir)? {
                for name in names(&root.join(dir))? {
                    if !record(dir, &name) {
                        return Err(persona::unexpected(None, name.as_ref()));
                    }
                    layout.files.insert(format!("{dir}/{name}"));
                }
            }
        }
        Ok(layout)
    }

    // The live home has unrelated files. Staged and published trees are closed.
    pub(super) fn check_tree(&self, root: &Path, published: bool) -> io::Result<()> {
        for dir in std::iter::once("").chain(self.dirs.iter().map(String::as_str)) {
            for name in names(&root.join(dir))? {
                if dir.is_empty() && published && name == INVENTORY {
                    continue;
                }
                let path = if dir.is_empty() {
                    name
                } else {
                    format!("{dir}/{name}")
                };
                if !self.dirs.contains(&path) && !self.files.contains(&path) {
                    let id = dir.strip_prefix("personas/");
                    return Err(persona::unexpected(
                        id,
                        Path::new(&path).file_name().unwrap(),
                    ));
                }
            }
        }
        for path in &self.files {
            platform::read_private_file(&root.join(path))?;
        }
        Ok(())
    }

    pub(super) fn prepare(&self, root: &Path) -> io::Result<()> {
        for dir in &self.dirs {
            platform::ensure_private_directory(&root.join(dir))?;
        }
        Ok(())
    }
}
