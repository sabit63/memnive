//! A stopped consumer and the shared admission lock protect the final queue check.
use super::{
    Destination, Entry, Policy, RECORD_LIMIT, Store, error, remove_and_sync, sync_directory,
};
use crate::{
    WorkerSettings,
    platform::{self, PlatformPaths},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs,
    io::{self, Write},
};
use uuid::Uuid;

const JOURNAL: &str = "capture-switch.v1.json";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pending {
    pub captures: u64,
    pub forgets: u64,
}

impl Pending {
    pub fn empty(self) -> bool {
        self.captures == 0 && self.forgets == 0
    }
}

pub struct Switch {
    pub pending: Pending,
    first_new: u64,
    turns: HashSet<String>,
    pause: fs::File,
    discard_digest: Option<String>,
    require_empty: bool,
}

impl Drop for Switch {
    fn drop(&mut self) {
        let _ = self.pause.unlock();
    }
}

#[derive(Serialize, Deserialize)]
struct Journal {
    registration: Uuid,
    online: bool,
    leave: bool,
    // Each pair names the original and the staged copy, never the message body.
    copies: Vec<(String, String)>,
}

impl Switch {
    pub fn discard_digest(&self) -> Option<&str> {
        self.discard_digest.as_deref()
    }

    pub fn require_empty(&mut self) {
        self.require_empty = true;
    }
}

impl Journal {
    fn finish(&self, store: &Store) -> io::Result<()> {
        let settings = WorkerSettings::read(&store.paths)?;
        let id = self.registration.to_string();
        let registered = settings.as_ref().and_then(WorkerSettings::registration);
        if registered.is_some_and(|current| current != id) || (registered.is_none() && !self.leave)
        {
            return Err(error("CAPTURE_SWITCH_CONFLICT"));
        }
        let committed = if self.leave {
            registered.is_none()
        } else {
            settings.as_ref().is_some_and(WorkerSettings::is_client) == self.online
        };
        let remote = store.paths.root.join(format!("capture-{id}"));
        let inactive = if self.online == committed {
            &store.shared
        } else {
            &remote
        };
        // Make the observed commit point durable before removing either copy.
        sync_directory(&store.paths.root)?;
        if self.leave && committed {
            if remote.try_exists()? {
                platform::validate_private_directory(&remote)?;
                fs::remove_dir_all(&remote)?;
            }
            remove_and_sync(&store.shared, &format!("policy-{id}.json"))?;
        } else {
            // Going offline ends every incomplete remote prompt. This runs
            // again on journal recovery and leaves the outbox untouched.
            if committed && !self.online {
                let persona = remote.join("persona");
                let pending = persona.join("pending");
                if pending.try_exists()? {
                    platform::validate_private_directory(&remote)?;
                    platform::validate_private_directory(&persona)?;
                    platform::validate_private_directory(&pending)?;
                    let upstream = Store::for_destination(store.paths.clone(), Some(id))?;
                    for key in upstream.persona_keys()? {
                        let key = key?;
                        // Stop may have written the outbox before removing pending.
                        if !upstream.outgoing(&key).try_exists()? {
                            upstream.finish_locked(&key, "offline")?;
                        }
                    }
                    fs::remove_dir_all(pending)?;
                    sync_directory(&persona)?;
                }
            }
            let dir = inactive.join("pending");
            for (original, staged) in &self.copies {
                let name = if committed { original } else { staged };
                if !Store::valid_pending_name(name) {
                    return Err(error("CAPTURE_INVALID_RECORD"));
                }
                match fs::remove_file(dir.join(name)) {
                    Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                    result => result?,
                }
            }
            if !self.copies.is_empty() {
                sync_directory(&dir)?;
            }
        }
        remove_and_sync(&store.paths.root, JOURNAL)
    }
}

impl Store {
    pub fn recover_switch(paths: &PlatformPaths) -> io::Result<()> {
        // Finish both replacement formats before opening the queue. A v2
        // directory keeps normal queue admission closed even after a crash.
        crate::worker::recover_replacement(paths)?;
        let path = paths.root.join(JOURNAL);
        if !path.try_exists()? {
            return Ok(());
        }
        let store = Self::for_home(&paths.home)?;
        let _lock = store.lock()?;
        if path.try_exists()? {
            store.read::<Journal>(&path, u64::MAX - 1)?.finish(&store)?;
        }
        Ok(())
    }

    pub(crate) fn local(paths: &PlatformPaths) -> io::Result<Self> {
        Self::for_destination(paths.clone(), None)
    }

    /// Hooks can ask to forget a turn while an upload holds the Worker stopped.
    /// Sending that turn would keep it upstream.
    pub fn refuse_pending_forgets(paths: &PlatformPaths) -> io::Result<()> {
        if Self::local(paths)?.pending_forgets()? > 0 {
            return Err(io::Error::other(
                "Local forget requests are pending. Retry after the local Worker processes them.",
            ));
        }
        Ok(())
    }

    pub fn upstream(paths: &PlatformPaths, settings: &WorkerSettings) -> io::Result<Self> {
        let id = settings
            .registration()
            .ok_or_else(|| error("CAPTURE_DESTINATION_UNAVAILABLE"))?;
        Self::for_destination(paths.clone(), Some(id.to_owned()))
    }

    pub fn pending(&self) -> io::Result<Pending> {
        self.count_pending(self.pending_forgets()?)
    }

    fn count_pending(&self, forgets: u64) -> io::Result<Pending> {
        Ok(Pending {
            captures: self.pending_counts()?["pendingCount"]
                .as_u64()
                .expect("pending count"),
            forgets,
        })
    }

    fn delivery_lock(&self) -> std::path::PathBuf {
        // Leave can remove the upstream directory while the pause is held.
        self.shared.join(if self.registration.is_some() {
            "delivery-upstream.lock"
        } else {
            "delivery.lock"
        })
    }

    pub fn prepare_switch(&self) -> io::Result<Switch> {
        self.snapshot(false)
    }

    pub fn prepare_leave(&self) -> io::Result<Switch> {
        self.snapshot(true)
    }

    fn discard_digest(&self, turns: &HashSet<String>) -> io::Result<String> {
        use sha2::{Digest, Sha256};
        use std::io::Read;
        let mut hash = Sha256::new();
        // Captures get a fresh sequence and UUID. Forget records can change in place.
        for name in self.pending_since(0)? {
            hash.update(Sha256::digest(name.as_bytes()));
        }
        let mut files = self.outbox_files()?;
        files.sort();
        for path in files {
            let file = platform::read_private_file(&path)?;
            let mut bytes = Vec::new();
            file.take(super::persona::LIMIT + 1)
                .read_to_end(&mut bytes)?;
            if bytes.len() as u64 > super::persona::LIMIT {
                return Err(error("CAPTURE_INVALID_RECORD"));
            }
            // A cancellation may have been marked before the pair could be replaced.
            let marker = self
                .root
                .join("persona/forgotten")
                .join(path.file_name().unwrap());
            hash.update([u8::from(marker.try_exists()?)]);
            hash.update(Sha256::digest(bytes));
        }
        let mut turns: Vec<_> = turns.iter().collect();
        turns.sort_unstable();
        for turn in turns {
            let path = self.forget_path(turn);
            let file = platform::read_private_file(&path)?;
            let mut bytes = Vec::new();
            file.take(RECORD_LIMIT + 1).read_to_end(&mut bytes)?;
            if bytes.len() as u64 > RECORD_LIMIT {
                return Err(error("CAPTURE_INVALID_RECORD"));
            }
            hash.update(Sha256::digest(turn.as_bytes()));
            hash.update(Sha256::digest(bytes));
        }
        Ok(crate::encoding::hex(&hash.finalize()))
    }

    fn snapshot(&self, leave: bool) -> io::Result<Switch> {
        let lock = self.lock()?;
        self.promote_urgent_locked(&lock)?;
        // A killed CLI releases the pause automatically. Hooks and forgets stay live.
        let pause = platform::open_lock_file(&self.delivery_lock())?;
        pause.try_lock().map_err(io::Error::from)?;
        let turns = self.pending_turns()?;
        Ok(Switch {
            pause,
            discard_digest: leave.then(|| self.discard_digest(&turns)).transpose()?,
            require_empty: false,
            pending: self.count_pending(turns.len() as u64 + self.pending_persona_forgets()?)?,
            turns,
            first_new: self.next_sequence(&self.root.join("sequence.json"))?,
        })
    }

    pub(super) fn delivery_paused(&self) -> io::Result<bool> {
        let file = match platform::read_private_file(&self.delivery_lock()) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            other => other?,
        };
        match file.try_lock_shared() {
            Ok(()) => Ok(false),
            Err(fs::TryLockError::WouldBlock) => Ok(true),
            Err(fs::TryLockError::Error(e)) => Err(e),
        }
    }

    fn rebind(&self, target: &Store, name: &str, policy: &Policy) -> io::Result<Option<Entry>> {
        let mut entry: Entry = self.read(&self.root.join("pending").join(name), RECORD_LIMIT)?;
        if entry.version != super::ENTRY_VERSION || Self::pending_name(&entry) != name {
            return Err(error("CAPTURE_INVALID_RECORD"));
        }
        let turn = &entry.prepared.turn;
        // A receipt can belong to an earlier speaker. Entries admitted after
        // the pause have never been attempted, even on a partially saved turn.
        for store in [self, target] {
            let mark = store.forget_path(turn);
            if mark.try_exists()? || mark.with_extension("expired").try_exists()? {
                return Ok(None);
            }
        }
        entry.scope = match &entry.scope {
            Destination::Bound(scope) => {
                let Some(next) = policy
                    .scopes
                    .iter()
                    .find(|next| next.allow_capture && next.scope.name == scope.name)
                else {
                    return Ok(None);
                };
                Destination::Bound(next.scope.clone())
            }
            Destination::AwaitingSettings(previous) => {
                // Until the directory is readable, keep the entry if any eligible
                // destination could be lost by replacing the policy.
                if previous.scopes.iter().filter(|s| s.allow_capture).any(|s| {
                    !policy
                        .scopes
                        .iter()
                        .any(|next| next.allow_capture && next.scope.name == s.scope.name)
                }) {
                    return Ok(None);
                }
                Destination::AwaitingSettings(policy.clone())
            }
        };
        Ok(Some(entry))
    }

    fn pending_since(&self, first_new: u64) -> io::Result<Vec<String>> {
        let mut names = match fs::read_dir(self.root.join("pending")) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            entries => entries?
                .map(|item| item.map(|item| item.file_name().to_string_lossy().into_owned()))
                .collect::<io::Result<Vec<_>>>()?,
        };
        names.retain(|name| Self::pending_sequence(name).is_some_and(|seq| seq >= first_new));
        names.sort();
        Ok(names)
    }

    fn stage(
        &self,
        target: &Store,
        policy: &Policy,
        first_new: u64,
        journal: &mut Journal,
    ) -> io::Result<Vec<Vec<u8>>> {
        let names = self.pending_since(first_new)?;
        let mut entries = Vec::new();
        let sequence = target.root.join("sequence.json");
        if names.is_empty() {
            return Ok(entries);
        }
        let mut seq = target.next_sequence(&sequence)?;
        for name in names {
            let Some(mut entry) = self.rebind(target, &name, policy)? else {
                continue;
            };
            if seq > super::MAX_SEQUENCE {
                return Err(error("CAPTURE_SEQUENCE_EXHAUSTED"));
            }
            entry.sequence = seq;
            let Some(bytes) = target.encoded_entry(&entry)? else {
                continue;
            };
            let staged = Self::pending_name(&entry);
            if target.root.join("pending").join(&staged).try_exists()? {
                return Err(error("CAPTURE_SWITCH_CONFLICT"));
            }
            seq += 1;
            journal.copies.push((name, staged));
            entries.push(bytes);
        }
        if !entries.is_empty() {
            target.write(&sequence, &(seq - 1))?;
        }
        Ok(entries)
    }

    fn commit_switch(&self, next: Option<&WorkerSettings>) -> io::Result<()> {
        // A Hook can publish while we stage the copies under queue.lock.
        if !self.urgent_files()?.is_empty() {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        WorkerSettings::replace(&self.paths, next)
    }

    pub fn change_destination(
        &self,
        old: &WorkerSettings,
        next: Option<&WorkerSettings>,
        snapshot: &Switch,
        discard: bool,
    ) -> io::Result<Pending> {
        let lock = self.lock()?;
        self.promote_urgent_locked(&lock)?;
        if WorkerSettings::read(&self.paths)?.as_ref() != Some(old)
            || self.paths.root.join(JOURNAL).try_exists()?
        {
            return Err(error("CAPTURE_SWITCH_CONFLICT"));
        }
        let online = next.is_some_and(WorkerSettings::is_client);
        let leave = next.is_none();
        let registration = old
            .registration()
            .ok_or_else(|| error("CAPTURE_DESTINATION_UNAVAILABLE"))?;
        if next.is_some_and(|settings| {
            settings.registration() != Some(registration) || settings.is_client() == old.is_client()
        }) || self.registration.as_deref() != (leave || old.is_client()).then_some(registration)
        {
            return Err(error("CAPTURE_SWITCH_CONFLICT"));
        }
        let mut journal = Journal {
            registration: registration.parse().map_err(io::Error::other)?,
            online,
            leave,
            copies: Vec::new(),
        };
        let turns = self.pending_turns()?;
        let mut pending =
            self.count_pending(turns.len() as u64 + self.pending_persona_forgets()?)?;
        if let Some(expected) = &snapshot.discard_digest
            && *expected != self.discard_digest(&turns)?
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        if snapshot.require_empty && !pending.empty() {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        if (online && (!snapshot.pending.empty() || pending.forgets > 0))
            || !turns.is_subset(&snapshot.turns)
            || (leave
                && ((!discard && !pending.empty())
                    || !self.pending_since(snapshot.first_new)?.is_empty()))
        {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                format!(
                    "{} pending captures and {} pending forget requests. Retry the command.",
                    pending.captures, pending.forgets
                ),
            ));
        }
        let target =
            Self::for_destination(self.paths.clone(), online.then(|| registration.to_owned()))?;
        let mut entries = Vec::new();
        if old.is_client() != online {
            target.initialize()?;
            match self.read_policy(target.registration.as_deref()) {
                Ok(policy) => {
                    policy.record_starts(&self.paths, None)?;
                    if !leave {
                        entries = self.stage(&target, &policy, snapshot.first_new, &mut journal)?;
                    }
                }
                Err(_) if !online => (),
                Err(e) => return Err(e),
            }
        }
        if journal.copies.is_empty()
            && !leave
            && (online || !self.root.join("persona/pending").try_exists()?)
        {
            self.commit_switch(next)?;
            return Ok(pending);
        }
        if !entries.is_empty() {
            pending.captures -= entries.len() as u64;
            sync_directory(&target.root)?;
        }
        self.write(&self.paths.root.join(JOURNAL), &journal)?;
        let result = (|| {
            // The durable journal removes incomplete copies on rollback. The
            // target is inactive until every file and its directory are synced.
            if !entries.is_empty() {
                let dir = target.root.join("pending");
                for ((_, name), bytes) in journal.copies.iter().zip(entries) {
                    let mut file =
                        platform::open_private_file(&platform::long_path(&dir.join(name))?, true)?;
                    file.write_all(&bytes)?;
                    file.sync_all()?;
                }
                sync_directory(&dir)?;
            }
            self.commit_switch(next)
        })();
        journal.finish(self)?;
        result.map(|()| pending)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn dropping_switch_releases_pause_even_with_an_inherited_descriptor() {
        let home = tempfile::tempdir().unwrap();
        let store = Store::for_home(home.path()).unwrap();
        let switch = store.prepare_switch().unwrap();
        let _inherited = switch.pause.try_clone().unwrap();
        assert!(store.delivery_paused().unwrap());
        drop(switch);
        assert!(!store.delivery_paused().unwrap());
    }

    #[test]
    fn recovered_offline_switch_rejects_replayed_prompt_hooks() {
        use crate::hook::{Host, capture_event};
        let home = tempfile::tempdir().unwrap();
        let local = Store::for_home(home.path()).unwrap();
        local.keys.ensure_base_keys().unwrap();
        platform::config::select_persona(&local.paths, Some("local"));
        let registration = Uuid::now_v7();
        let settings: WorkerSettings = serde_json::from_value(json!({"schemaVersion":1,
            "upstream":{"registrationId":registration,"token":"a".repeat(64),"host":"localhost","port":1}})).unwrap();
        let upstream = Store::upstream(&local.paths, &settings).unwrap();
        upstream
            .stage_policy(
                &registration.to_string(),
                &Policy {
                    persona_generation: Some(Uuid::new_v4()),
                    scopes: vec![],
                },
            )
            .unwrap();
        WorkerSettings::replace(&local.paths, Some(&settings)).unwrap();
        let input = json!({"cwd":home.path(),"session_id":"chat","turn_id":"open",
            "hook_event_name":"UserPromptSubmit","prompt":"private question"});
        let event = capture_event(Host::ClaudeCode, &input).unwrap().unwrap();
        let request = upstream.begin_remote_prompt(&event).unwrap().unwrap();
        let key = request.key.clone();
        assert!(
            upstream
                .finish_remote_context(request, Some(Uuid::new_v4()))
                .unwrap()
        );
        // The settings commit survived but cleanup did not run.
        let offline = settings.offline();
        WorkerSettings::replace(&local.paths, Some(&offline)).unwrap();
        local
            .write(
                &local.paths.root.join(JOURNAL),
                &Journal {
                    registration,
                    online: false,
                    leave: false,
                    copies: vec![],
                },
            )
            .unwrap();
        Store::recover_switch(&local.paths).unwrap();
        assert!(!upstream.persona_path(&key).exists());
        upstream.cleanup_old_turns(i64::MAX).unwrap();
        assert!(upstream.has_receipt(&key, "persona/forgotten").unwrap());
        assert!(matches!(
            local.stage_persona(&event).unwrap(),
            crate::capture::persona::Action::None
        ));
        local
            .change_destination(
                &offline,
                Some(&settings),
                &local.prepare_switch().unwrap(),
                false,
            )
            .unwrap();
        assert!(upstream.begin_remote_prompt(&event).unwrap().is_none());
    }

    #[test]
    fn recovery_retains_only_the_committed_queue_and_is_repeatable() {
        for online in [true, false] {
            for committed in [true, false] {
                let home = tempfile::tempdir().unwrap();
                let local = Store::for_home(home.path()).unwrap();
                local.keys.ensure_base_keys().unwrap();
                let registration = Uuid::now_v7();
                let settings:WorkerSettings=serde_json::from_value(json!({"schemaVersion":1,"offline":online!=committed,
                    "upstream":{"registrationId":registration,"token":"a".repeat(64),"host":"localhost","port":1}})).unwrap();
                let upstream = Store::upstream(&local.paths, &settings).unwrap();
                let (source, target) = if online {
                    (&local, &upstream)
                } else {
                    (&upstream, &local)
                };
                let name = |sequence: u64| {
                    format!("{}-{sequence:020}-{}.json", "a".repeat(64), Uuid::now_v7())
                };
                let original = name(1);
                let staged = name(2);
                for (store, file) in [(source, &original), (target, &staged)] {
                    store.initialize().unwrap();
                    store
                        .write(&store.root.join("pending").join(file), &json!("body"))
                        .unwrap();
                }
                let journal = Journal {
                    registration,
                    online,
                    leave: false,
                    copies: vec![(original, staged)],
                };
                local
                    .write(&local.paths.root.join(JOURNAL), &journal)
                    .unwrap();
                WorkerSettings::replace(&local.paths, Some(&settings)).unwrap();
                for _ in 0..2 {
                    Store::recover_switch(&local.paths).unwrap();
                    assert_eq!(source.has_pending().unwrap(), !committed);
                    assert_eq!(target.has_pending().unwrap(), committed);
                }
            }
        }
    }
}
