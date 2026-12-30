//! Terminal state, partitioned by upstream registration. Unconfirmed prompts
//! contain no text on disk. Only complete pairs and cancellations are polled.
use super::{
    Content, Store, TURN_RETENTION_MS, capture_keys, error, is_digest,
    persona::{LIMIT, Message, staged_deadline, staged_delay},
    remove_and_sync, turn_key,
};
use crate::{
    hook::{CaptureEvent, CaptureKind, Host, PERSONA_CONTEXT_TIMEOUT},
    platform::{self, persona::PersonaSelection},
};
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Path, PathBuf},
};
use uuid::Uuid;

pub struct RemotePrompt {
    pub key: String,
    pub identity: String,
    attempt: Uuid,
    pub deadline: std::time::Instant,
    prompt: Message,
}

impl RemotePrompt {
    pub fn input(&self) -> serde_json::Value {
        serde_json::json!({"turnKey":self.key,"remote":{"attempt":self.attempt,"query":crate::worker::persona_query(self.masked())}})
    }

    pub fn masked(&self) -> &str {
        &self.prompt.text
    }
}

pub(crate) enum Target {
    Default(Uuid),
    Explicit(String),
}

pub(crate) struct Query {
    pub selection: PersonaSelection,
    pub store: std::sync::Arc<Store>,
    pub key: String,
    pub directory: PathBuf,
    pub identity: String,
    pub text: String,
    pub deadline: std::time::Instant,
}

#[derive(Serialize, Deserialize)]
struct Record<T> {
    registration: String,
    key: String,
    state: T,
}

#[derive(Serialize, Deserialize)]
enum Pending {
    Waiting {
        #[serde(default)]
        selection: PersonaSelection,
        attempt: Uuid,
        identity: String,
        directory: String,
        deadline: i64,
    },
    Confirmed {
        directory: String,
        ticket: Uuid,
        prompt: Message,
    },
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Delivery {
    Pair {
        directory: String,
        ticket: Uuid,
        prompt: Message,
        answer: Message,
        started: bool,
        // Local staging metadata never enters a relay request.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        deliver_after: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        work_identity: Option<String>,
    },
    Cancel,
}

fn now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

impl Store {
    /// Configuration only. Do not open either database or start a Worker for status.
    pub fn server_conversation(
        &self,
        directory: &Path,
    ) -> io::Result<Option<platform::persona::Reason>> {
        use platform::persona::Reason;
        let Some(registration) = self.registration.as_deref() else {
            return Ok(None);
        };
        if !platform::persona::directory_enabled(&self.paths.home, directory)? {
            return Ok(Some(Reason::Disabled));
        }
        match platform::persona::remote_selection(
            &self.paths,
            directory,
            &PersonaSelection::Inherit,
        )? {
            PersonaSelection::Explicit(_) => return Ok(Some(Reason::Active)),
            PersonaSelection::Disabled => return Ok(Some(Reason::Disabled)),
            PersonaSelection::Inherit => {}
        }
        match self.read_policy(Some(registration)) {
            Ok(policy) => Ok(Some(if policy.persona_generation.is_some() {
                Reason::Active
            } else {
                Reason::Unselected
            })),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub(super) fn outgoing(&self, key: &str) -> PathBuf {
        self.root.join("persona/outbox").join(format!("{key}.json"))
    }

    fn read_remote<T: serde::de::DeserializeOwned>(
        &self,
        key: &str,
        path: &Path,
    ) -> io::Result<Option<T>> {
        if !is_digest(key) {
            return Err(error("INVALID_PERSONA_KEY"));
        }
        if !path.try_exists()? {
            return Ok(None);
        }
        platform::validate_private_directory(&self.root.join("persona"))?;
        platform::validate_private_directory(path.parent().unwrap())?;
        let record: Record<T> = self.read(path, LIMIT)?;
        if record.key != key || Some(&record.registration) != self.registration.as_ref() {
            return Err(super::RecordError::InvalidPersonaTurn.into());
        }
        Ok(Some(record.state))
    }

    fn write_remote<T: Serialize>(&self, key: &str, path: &Path, state: &T) -> io::Result<()> {
        let registration = self
            .registration
            .clone()
            .ok_or_else(|| error("INVALID_PERSONA_KEY"))?;
        platform::ensure_private_directory(&self.root.join("persona"))?;
        platform::ensure_private_directory(path.parent().unwrap())?;
        self.write(
            path,
            &Record {
                registration,
                key: key.into(),
                state,
            },
        )
    }

    /// Stage before work admission. The Hook holds the masked body until it
    /// has flushed a nonempty context and can present the matching ticket.
    pub fn begin_remote_prompt(
        &self,
        event: &CaptureEvent<'_>,
    ) -> io::Result<Option<RemotePrompt>> {
        self.begin_remote_prompt_with_selection(event, &PersonaSelection::Inherit)
    }

    pub fn begin_remote_prompt_with_selection(
        &self,
        event: &CaptureEvent<'_>,
        selection: &PersonaSelection,
    ) -> io::Result<Option<RemotePrompt>> {
        let (Some(registration), Some(host), CaptureKind::Prompt(record)) =
            (&self.registration, event.direct_host, &event.kind)
        else {
            return Ok(None);
        };
        let Content::User { content } = &record.body else {
            return Ok(None);
        };
        if self
            .remote_target(registration, Path::new(event.directory), selection)?
            .is_none()
        {
            return Ok(None);
        }
        let keys = capture_keys(&self.keys)?;
        let key = keys.digest(&turn_key(host.source(), event.session, &event.turn));
        let identity = keys.session_digest(event.session);
        let prompt = Message {
            occurred_at: now(),
            text: keys.mask(&content.replace('\0', "\u{fffd}")),
        };
        if !prompt.valid() {
            return Ok(None);
        }
        let directory = platform::resolve_directory(Path::new(event.directory))?;
        let attempt = Uuid::new_v4();
        let _lock = self.lock()?;
        if Self::active(&self.paths)? != self.registration || self.marked_persona(&key)? {
            return Ok(None);
        }
        if host == Host::Agy && self.outgoing(&key).try_exists()? {
            // A resumed turn already has its ticket and linked receipt.
            let path = self.outgoing(&key);
            if let Some(mut delivery) = self.read_remote(&key, &path)?
                && let Delivery::Pair {
                    started: false,
                    deliver_after,
                    directory: saved,
                    ..
                } = &mut delivery
                && deliver_after.is_some()
                && *saved == directory
            {
                *deliver_after = staged_deadline(host, now());
                self.write_remote(&key, &path, &delivery)?;
            }
            return Ok(None);
        }
        if self.has_receipt(&key, "persona/receipts")?
            || self.persona_path(&key).try_exists()?
            || self.outgoing(&key).try_exists()?
            || !self
                .normal_turn_receipt(&identity, &key)?
                .deliveries
                .is_empty()
        {
            return Ok(None);
        }
        if host == Host::Agy {
            self.seal_remote_replies(&identity);
        }
        let until = std::time::Instant::now() + PERSONA_CONTEXT_TIMEOUT;
        let deadline = now() + PERSONA_CONTEXT_TIMEOUT.as_millis() as i64;
        self.write_remote(
            &key,
            &self.persona_path(&key),
            &Pending::Waiting {
                selection: selection.clone(),
                attempt,
                identity: identity.clone(),
                directory,
                deadline,
            },
        )?;
        Ok(Some(RemotePrompt {
            key,
            identity,
            attempt,
            deadline: until,
            prompt,
        }))
    }

    // Read the signed attempt on the terminal only. A forwarded request
    // cannot supply its own persona, session, folder, registration or deadline.
    pub(crate) fn remote_query(
        self,
        input: &serde_json::Value,
        session: &str,
        project: &str,
    ) -> io::Result<Option<Query>> {
        let key = input["turnKey"].as_str().expect("validated turn key");
        let Some(remote) = input.get("remote") else {
            return Ok(None);
        };
        if self.registration.is_none() || self.marked_persona(key)? {
            return Ok(None);
        }
        let Some(Pending::Waiting {
            selection,
            attempt,
            identity,
            directory,
            deadline,
        }) = self.read_remote(key, &self.persona_path(key))?
        else {
            return Ok(None);
        };
        if remote["attempt"] != attempt.to_string()
            || capture_keys(&self.keys)?.session_digest(session) != identity
            || platform::resolve_directory(Path::new(project))? != directory
        {
            return Ok(None);
        }
        let remaining = deadline.saturating_sub(now());
        if remaining <= 0 {
            return Ok(None);
        }
        Ok(Some(Query {
            selection,
            store: std::sync::Arc::new(self),
            key: key.into(),
            directory: directory.into(),
            identity,
            text: remote["query"]
                .as_str()
                .expect("validated query")
                .to_owned(),
            deadline: std::time::Instant::now()
                + std::time::Duration::from_millis(remaining as u64).min(PERSONA_CONTEXT_TIMEOUT),
        }))
    }

    /// None closes the attempt on an empty response, timeout or output error.
    pub fn finish_remote_context(
        &self,
        request: RemotePrompt,
        ticket: Option<Uuid>,
    ) -> io::Result<bool> {
        if self.registration.is_none() {
            return Ok(false);
        }
        let key = &request.key;
        let _lock = self.lock()?;
        let Some(Pending::Waiting {
            attempt,
            identity,
            directory,
            ..
        }) = self.read_remote_pending_locked(key)?
        else {
            return Ok(false);
        };
        if request.attempt != attempt || request.identity != identity {
            return Ok(false);
        }
        if let Some(ticket) = ticket
            && Self::active(&self.paths)? == self.registration
            && !self.marked_persona(key)?
            && !self.outgoing(key).try_exists()?
        {
            self.write_remote(
                key,
                &self.persona_path(key),
                &Pending::Confirmed {
                    directory,
                    ticket,
                    prompt: request.prompt,
                },
            )?;
            return Ok(true);
        }
        self.finish_locked(key, "skipped")?;
        Ok(false)
    }

    // Only quarantine under queue.lock, so a replacement cannot be moved by mistake.
    fn read_remote_pending_locked(&self, key: &str) -> io::Result<Option<Pending>> {
        let path = self.persona_path(key);
        match self.read_remote(key, &path) {
            Err(e) if super::invalid_record(&e) => {
                self.quarantine_invalid(
                    &path,
                    "PERSONA_PENDING_INVALID",
                    "An invalid persona turn was set aside in capture/persona/pending.",
                )?;
                Ok(None)
            }
            result => result,
        }
    }

    // The prompt owns queue.lock. A damaged outbox entry must not block it.
    fn seal_remote_replies(&self, identity: &str) {
        let Ok(paths) = self.outbox_files() else {
            return;
        };
        for path in paths {
            let key = path.file_stem().unwrap().to_str().unwrap();
            if let Ok(Some(mut delivery)) = self.read_remote(key, &path)
                && let Delivery::Pair {
                    started: false,
                    deliver_after,
                    work_identity,
                    ..
                } = &mut delivery
                && work_identity.as_deref() == Some(identity)
                && deliver_after.take().is_some()
            {
                let _ = self.write_remote(key, &path, &delivery);
            }
        }
    }

    pub fn stage_remote_stop(&self, event: &CaptureEvent<'_>) -> io::Result<bool> {
        let (Some(_), Some(host), CaptureKind::Stop(record)) =
            (&self.registration, event.direct_host, &event.kind)
        else {
            return Ok(false);
        };
        let keys = capture_keys(&self.keys)?;
        let key = keys.digest(&turn_key(host.source(), event.session, &event.turn));
        let text = match record.as_ref().map(|r| &r.body) {
            Some(Content::Assistant { content }) => keys.mask(&content.replace('\0', "\u{fffd}")),
            _ => String::new(),
        };
        let _lock = self.lock()?;
        if Self::active(&self.paths)? != self.registration {
            return Ok(false);
        }
        let answer = Message {
            occurred_at: now(),
            text,
        };
        let path = self.outgoing(&key);
        let (directory, ticket, prompt, replacing) = match self.read_remote(&key, &path)? {
            Some(Delivery::Pair {
                directory,
                ticket,
                prompt,
                started: false,
                ..
            }) => (directory, ticket, prompt, true),
            Some(Delivery::Pair { started: true, .. } | Delivery::Cancel) => return Ok(true),
            None => match self.read_remote_pending_locked(&key)? {
                Some(Pending::Confirmed {
                    directory,
                    ticket,
                    prompt,
                }) => (directory, ticket, prompt, false),
                Some(Pending::Waiting { .. }) => {
                    self.finish_locked(&key, "skipped")?;
                    return Ok(false);
                }
                None => return Ok(false),
            },
        };
        match platform::resolve_directory(Path::new(event.directory)) {
            Ok(dir) if dir != directory => return Ok(replacing),
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let ready = answer.valid()
            && answer.occurred_at.saturating_sub(prompt.occurred_at) < TURN_RETENTION_MS
            && !self.marked_persona(&key)?
            && self.delivery_enabled(&directory)?;
        if ready {
            self.write_remote(
                &key,
                &path,
                &Delivery::Pair {
                    directory,
                    ticket,
                    prompt,
                    deliver_after: staged_deadline(host, answer.occurred_at),
                    work_identity: (host == Host::Agy).then(|| keys.session_digest(event.session)),
                    answer,
                    started: false,
                },
            )?;
        }
        if !replacing {
            self.finish_locked(&key, "linked")?;
        }
        Ok(ready || replacing)
    }

    // Called under queue.lock. A crashed Hook cannot delay work indefinitely
    // or confirm a turn after the first unlinked work delivery has started.
    pub(super) fn remote_link(&self, key: &str, now: i64) -> io::Result<Option<bool>> {
        if self.registration.is_none() {
            return Ok(Some(false));
        }
        if self.outgoing(key).try_exists()? || self.linked_remote_receipt(key)? {
            return Ok(Some(true));
        }
        match self.read_remote_pending_locked(key)? {
            Some(Pending::Waiting { deadline, .. })
                if now < deadline
                    && deadline.saturating_sub(now)
                        <= PERSONA_CONTEXT_TIMEOUT.as_millis() as i64 =>
            {
                Ok(None)
            }
            Some(Pending::Waiting { .. }) => {
                self.finish_locked(key, "skipped")?;
                Ok(Some(false))
            }
            Some(Pending::Confirmed { .. }) => Ok(Some(true)),
            None => Ok(Some(false)),
        }
    }

    pub(super) fn forget_remote_locked(&self, key: &str) -> io::Result<()> {
        if self.registration.is_none() {
            // An explicit offline interval can include a forget for a pair
            // still held for the registered server. Never rebind that pair.
            if let Some(settings) = crate::WorkerSettings::read(&self.paths)?
                && settings.registration().is_some()
            {
                return Self::upstream(&self.paths, &settings)?.forget_remote_locked(key);
            }
            return Ok(());
        }
        let path = self.outgoing(key);
        if path.try_exists()? {
            // The marker is authoritative even if replacing the pair fails.
            self.finish_locked(key, "forgotten")?;
            return self.write_remote(key, &path, &Delivery::Cancel);
        }
        if self.cancelled_remote(key)? {
            return Ok(());
        }
        // A linked receipt expires before the server's trace. Cancellation
        // by turn key is idempotent, even for a work-only turn.
        platform::ensure_private_directory(&self.root)?;
        self.write_remote(key, &path, &Delivery::Cancel)?;
        self.finish_locked(key, "forgotten")
    }

    // Only pairs and cancellations live in the outbox. A cancellation
    // replaces the pair in place, so leave must also check the file contents.
    pub(super) fn outbox_files(&self) -> io::Result<Vec<PathBuf>> {
        let dir = self.root.join("persona/outbox");
        if self.registration.is_none() || !dir.try_exists()? {
            return Ok(Vec::new());
        }
        platform::validate_private_directory(&dir)?;
        let mut files = Vec::new();
        for item in fs::read_dir(dir)? {
            let path = item?.path();
            if path.extension().is_some_and(|ext| ext == "json")
                && path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .is_some_and(is_digest)
            {
                files.push(path);
            }
        }
        Ok(files)
    }

    pub(super) fn outbox_counts(&self) -> io::Result<(usize, u64, u64)> {
        let (mut pairs, mut bytes, mut cancels) = (0, 0u64, 0);
        for path in self.outbox_files()? {
            let metadata = match fs::symlink_metadata(&path) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                result => result?,
            };
            if !metadata.is_file() {
                return Err(error("CAPTURE_INVALID_RECORD"));
            }
            if self
                .root
                .join("persona/forgotten")
                .join(path.file_name().unwrap())
                .try_exists()?
            {
                cancels += 1;
            } else {
                pairs += 1;
                bytes = bytes.saturating_add(metadata.len());
            }
        }
        Ok((pairs, bytes, cancels))
    }

    #[cfg(test)]
    pub(crate) fn next_remote_key(&self, after: Option<&str>) -> io::Result<Option<String>> {
        Ok(self.next_remote_delivery(after)?.0)
    }

    pub(crate) fn next_remote_delivery(
        &self,
        after: Option<&str>,
    ) -> io::Result<(Option<String>, Option<i64>)> {
        if self.delivery_paused()? {
            return Ok((None, None));
        }
        let current = now();
        let mut earliest: Option<i64> = None;
        // Prefer cancellations within a pass. Rotate past a failed delivery
        // so other turns (including the same session) can make progress.
        let mut next = None;
        let forgotten = self.root.join("persona/forgotten");
        for path in self.outbox_files()? {
            let name = path.file_name().unwrap();
            let key = path.file_stem().unwrap().to_str().unwrap();
            let cancelled = forgotten.join(name).try_exists()?;
            // A failed optimistic read still goes through the locked check
            // for quarantine or cancellation.
            if !cancelled
                && let Ok(Some(Delivery::Pair {
                    started: false,
                    deliver_after: Some(at),
                    ..
                })) = self.read_remote(key, &path)
                && !staged_delay(at, current).is_zero()
                && !self.urgent_turn(key)?
            {
                earliest = Some(earliest.map_or(at, |old| old.min(at)));
                continue;
            }
            let rank = (
                after.is_some_and(|a| key <= a),
                after.is_none() && !cancelled,
                key.to_owned(),
            );
            if next.as_ref().is_none_or(|old| &rank < old) {
                next = Some(rank);
            }
        }
        Ok((next.map(|(_, _, key)| key), earliest))
    }

    // Connect before this transition. Never hold queue.lock across network I/O.
    pub(crate) fn start_remote_delivery(
        &self,
        key: &str,
        registration: &str,
    ) -> io::Result<Option<Delivery>> {
        let lock = self.lock()?;
        self.promote_for_turn_locked(&lock, key)?;
        if self.delivery_paused()?
            || self.registration.as_deref() != Some(registration)
            || Self::active(&self.paths)? != self.registration
        {
            return Ok(None);
        }
        let path = self.outgoing(key);
        let mut delivery = match self.read_remote(key, &path) {
            Ok(Some(delivery)) => delivery,
            Ok(None) => return Ok(None),
            Err(e) if super::invalid_record(&e) => {
                if self.has_receipt(key, "persona/forgotten")? {
                    return Ok(Some(Delivery::Cancel));
                }
                self.quarantine_invalid(
                    &path,
                    "PERSONA_OUTBOX_INVALID",
                    "An invalid persona delivery was set aside in capture outbox.",
                )?;
                return Ok(None);
            }
            Err(e) => return Err(e),
        };
        if self.has_receipt(key, "persona/forgotten")? {
            return Ok(Some(Delivery::Cancel));
        }
        if let Delivery::Pair {
            directory,
            started,
            deliver_after,
            work_identity,
            ..
        } = &mut delivery
            && !*started
        {
            if !self.delivery_enabled(directory)? {
                self.finish_locked(key, "linked")?;
                remove_and_sync(path.parent().unwrap(), &format!("{key}.json"))?;
                return Ok(None);
            }
            if deliver_after.is_some_and(|at| !staged_delay(at, now()).is_zero()) {
                return Ok(None);
            }
            *deliver_after = None;
            *work_identity = None;
            *started = true;
            self.write_remote(key, &path, &delivery)?;
        }
        Ok(Some(delivery))
    }

    pub(crate) fn acknowledge_remote(&self, key: &str, cancel: bool) -> io::Result<()> {
        let _lock = self.lock()?;
        let path = self.outgoing(key);
        // A signed forget remains authoritative even if the pair is unreadable.
        let cancelling = match self.read_remote(key, &path) {
            Ok(None) => return Ok(()),
            Ok(Some(Delivery::Cancel)) => true,
            Ok(Some(Delivery::Pair { .. })) => self.has_receipt(key, "persona/forgotten")?,
            Err(e)
                if super::invalid_record(&e) && self.has_receipt(key, "persona/forgotten")? =>
            {
                true
            }
            Err(e) => return Err(e),
        };
        if cancelling == cancel {
            self.finish_locked(key, if cancel { "forgotten" } else { "linked" })?;
            remove_and_sync(path.parent().unwrap(), &format!("{key}.json"))?;
        }
        Ok(())
    }
}
