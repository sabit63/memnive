//! Hooks publish here without queue.lock, outside the trees replaced by restore.
use super::{RECORD_LIMIT, Record, Store, is_digest, sync_directory};
use crate::{WorkerSettings, hook::Host, platform};
use memnive_protocol::access::PersonaSelection;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io,
    path::{Path, PathBuf},
};
use uuid::Uuid;

const URGENT: &str = "forget-urgent";

#[derive(Serialize, Deserialize)]
pub(super) enum Destination {
    Local,
    Offline(Uuid),
    Online(Uuid),
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct UrgentForget {
    destination: Destination,
    identity: String,
    turn: String,
    directory: String,
    source: String,
    selection: PersonaSelection,
    created_at: i64,
}

// A writer may still be using a temporary file even while we hold queue.lock.
pub(super) fn published_entries(dir: &Path) -> io::Result<Vec<PathBuf>> {
    match platform::validate_private_directory(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        result => result?,
    }
    let mut paths = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry
            .file_name()
            .to_str()
            .is_some_and(|s| s.starts_with(".capture-") && s.ends_with(".tmp"))
        {
            continue;
        }
        paths.push(entry.path());
    }
    Ok(paths)
}

fn published_files(dir: &Path) -> io::Result<(Vec<PathBuf>, u64)> {
    let mut paths = published_entries(dir)?;
    let mut invalid = 0;
    paths.retain(|path| {
        if path.extension().is_some_and(|ext| ext == "invalid") {
            invalid += 1;
            return false;
        }
        path.extension().is_some_and(|ext| ext == "json")
            && path
                .file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|s| Uuid::parse_str(s).is_ok())
    });
    Ok((paths, invalid))
}

impl Store {
    pub(super) fn urgent_destination(&self) -> io::Result<Destination> {
        if let Some(id) = &self.registration {
            return Ok(Destination::Online(id.parse().map_err(io::Error::other)?));
        }
        let settings = WorkerSettings::read(&self.paths)?;
        match settings.as_ref().and_then(WorkerSettings::registration) {
            Some(id) => Ok(Destination::Offline(id.parse().map_err(io::Error::other)?)),
            None => Ok(Destination::Local),
        }
    }

    pub(super) fn publish_urgent(
        &self,
        destination: Destination,
        identity: String,
        turn: String,
        record: &Record,
        selection: &PersonaSelection,
    ) -> io::Result<()> {
        let dir = self.shared.join(URGENT);
        platform::ensure_private_directory(&self.shared)?;
        platform::ensure_private_directory(&dir)?;
        sync_directory(&self.shared)?;
        // Unique names keep promotion from unlinking a concurrent publication.
        let path = dir.join(format!("{}.json", Uuid::new_v4()));
        self.write(
            &path,
            &UrgentForget {
                destination,
                identity,
                turn,
                directory: record.directory.clone(),
                source: record.source.clone(),
                selection: selection.clone(),
                created_at: chrono::Utc::now().timestamp_millis(),
            },
        )
    }

    pub(super) fn urgent_files(&self) -> io::Result<Vec<PathBuf>> {
        Ok(published_files(&self.shared.join(URGENT))?.0)
    }

    pub(super) fn pending_urgent_forgets(&self) -> io::Result<u64> {
        let (files, invalid) = published_files(&self.shared.join(URGENT))?;
        Ok(files.len() as u64 + invalid)
    }

    pub(super) fn urgent_turn(&self, turn: &str) -> io::Result<bool> {
        for path in self.urgent_files()? {
            match self.read::<UrgentForget>(&path, RECORD_LIMIT) {
                Ok(marker) if marker.turn == turn => {
                    // Local persona suppression spans online/offline transitions.
                    // An upstream queue only honors its own registration.
                    let Some(registration) = &self.registration else {
                        return Ok(true);
                    };
                    if matches!(marker.destination, Destination::Online(id) | Destination::Offline(id)
                        if id.to_string() == *registration)
                    {
                        return Ok(true);
                    }
                }
                Ok(_) => (),
                // Promotion publishes the normal markers before unlinking.
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                Err(e) => return Err(e),
            }
        }
        Ok(false)
    }

    pub(super) fn promote_urgent(&self) -> io::Result<()> {
        if !self.urgent_files()?.is_empty() {
            self.promote_urgent_locked(&Self::local(&self.paths)?.lock()?)?;
        }
        Ok(())
    }

    pub(crate) fn promote_urgent_locked(&self, _lock: &File) -> io::Result<()> {
        let mut first_error = None;
        for path in self.urgent_files()? {
            if let Err(error) = self.promote_one(&path) {
                first_error.get_or_insert(error);
            }
        }
        first_error.map_or(Ok(()), Err)
    }

    fn promote_one(&self, path: &Path) -> io::Result<()> {
        // Only quarantine errors in the marker itself. A damaged downstream
        // receipt must leave the signed request available for retry.
        let marker = match self.read::<UrgentForget>(path, RECORD_LIMIT) {
            Ok(marker) if is_digest(&marker.identity) && is_digest(&marker.turn) => marker,
            Err(e) if !super::invalid_record(&e) => return Err(e),
            _ => {
                fs::rename(path, path.with_extension("invalid"))?;
                let _ = crate::worker_logs::append(
                    &self.paths.root.join("logs"),
                    "warning",
                    "URGENT_FORGET_INVALID",
                    "An invalid urgent forget request was set aside in capture/forget-urgent. Review it before uploading.",
                    None,
                );
                return sync_directory(&self.shared.join(URGENT));
            }
        };
        let local = Self::local(&self.paths)?;
        let settings = WorkerSettings::read(&self.paths)?;
        let registered = settings.as_ref().and_then(WorkerSettings::registration);
        // A Hook may publish after a switch committed. Never recreate a
        // departed queue or send its cancellation to a new registration.
        let upstream = match marker.destination {
            Destination::Local => None,
            Destination::Offline(id) | Destination::Online(id) => {
                let remote = Self::for_destination(self.paths.clone(), Some(id.to_string()))?;
                (remote.registration.as_deref() == registered || remote.root.try_exists()?)
                    .then_some(remote)
            }
        };
        // Each destination can make independent progress. Keep the marker
        // until every write and its parent directory syncs have succeeded.
        let mut first_error = None;
        let mut attempt = |result: io::Result<()>| {
            if let Err(error) = result {
                first_error.get_or_insert(error);
            }
        };
        if Host::is_source(&marker.source) {
            attempt(local.forget_persona_locked(
                &marker.turn,
                &marker.directory,
                &marker.selection,
            ));
            if let Some(remote) = &upstream {
                attempt(remote.forget_remote_locked(&marker.turn));
            }
        }
        // Either switch direction can move work after the Hook binds its destination.
        for store in std::iter::once(&local).chain(&upstream) {
            attempt(store.mark_urgent_work(&marker));
            for dir in [&store.root.join("persona"), &store.root] {
                match dir.try_exists() {
                    Ok(true) => attempt(sync_directory(dir)),
                    Ok(false) => (),
                    Err(error) => attempt(Err(error)),
                }
            }
        }
        attempt(sync_directory(&self.paths.root));
        if let Some(error) = first_error {
            return Err(error);
        }
        fs::remove_file(path)?;
        sync_directory(&self.shared.join(URGENT))
    }

    fn mark_urgent_work(&self, marker: &UrgentForget) -> io::Result<()> {
        self.initialize()?;
        // Retrying after a crash must keep any accumulated input and delivery IDs.
        if self
            .existing_mark_locked(&marker.identity, &marker.turn, false)?
            .is_none()
        {
            self.register_forget(&marker.identity, &marker.turn, marker.created_at)?;
        }
        Ok(())
    }
}
