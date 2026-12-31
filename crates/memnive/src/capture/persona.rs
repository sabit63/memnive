//! Prompt and Stop hooks share the capture lock and its signed forget markers.
//! The Worker alone moves a completed pair across the SDK commit boundary.
use super::{
    Content, RECEIPT_LIMIT, Signed, Store, capture_keys, error, is_digest,
    persona_links::ForgetIntent, remove_and_sync, turn_key,
};
use crate::{
    hook::{CaptureEvent, CaptureKind, Host},
    platform::{
        self,
        persona::{self, PersonaBinding, PersonaSelection},
    },
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};
use uuid::Uuid;

// Two SDK messages, up to six JSON bytes per scalar, plus metadata and signature.
pub(super) const LIMIT: u64 = 16 * 1024 * 1024;

pub(crate) fn utterance_key(key: &str) -> String {
    format!("u-{}", &key[..38])
}

// Persona ID to (turn key, SHA-256 of the signed file) for discard review.
pub(crate) type PendingTurns = BTreeMap<String, Vec<(String, String)>>;

#[cfg(test)]
thread_local! {
    pub(crate) static PENDING_SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

// Antigravity may resume the same turn after an interim Stop.
const STAGED_REPLY_DELAY_MS: i64 = 60_000;

pub(super) fn staged_deadline(host: Host, at: i64) -> Option<i64> {
    (host == Host::Agy).then(|| at.saturating_add(STAGED_REPLY_DELAY_MS))
}

// A longer wait than the original staging interval indicates a clock rollback.
pub(crate) fn staged_delay(at: i64, now: i64) -> std::time::Duration {
    match at.saturating_sub(now) {
        ms @ 1..=STAGED_REPLY_DELAY_MS => std::time::Duration::from_millis(ms as u64),
        _ => std::time::Duration::ZERO,
    }
}

pub(crate) enum PendingTurn {
    None,
    Ready,
    Started,
}

pub const WAKE_ADAPTER: &str = "personal:persona";

#[derive(Default)]
pub enum Action {
    #[default]
    None,
    Context(ContextRequest),
    Wake,
}

pub struct ContextRequest {
    pub persona_id: String,
    pub key: String,
    pub wake_before_context: bool,
    // Only the Hook that created this exact pending record can confirm output.
    attempt: Option<Uuid>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Message {
    pub text: String,
    pub occurred_at: i64,
}

impl Message {
    pub(crate) fn valid(&self) -> bool {
        self.occurred_at >= 0
            && chrono::DateTime::from_timestamp_millis(self.occurred_at).is_some()
            && !self.text.trim().is_empty()
            && !self.text.contains('\0')
            && self.text.chars().nth(1_048_576).is_none()
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Turn {
    pub key: String,
    pub session: String,
    #[serde(default)]
    pub work_identity: String,
    pub directory: String,
    pub binding: PersonaBinding,
    pub prompt: Message,
    pub reply: Option<Message>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deliver_after: Option<i64>,
    pub started: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_generation: Option<Uuid>,
    #[serde(default)]
    pub context_supplied: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    context_attempt: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http: Option<HttpPair>,
}

// Keep the first admission decision in the signed pair through recovery.
#[derive(Serialize, Deserialize)]
pub(crate) struct HttpPair {
    pub fingerprint: String,
    pub log: Option<HttpLog>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct HttpLog {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_tag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    pub scope: Uuid,
    pub epoch: Option<Uuid>,
    pub environment: Uuid,
    pub time_zone: Option<String>,
}

impl Turn {
    pub(crate) fn pair(
        key: String,
        binding: PersonaBinding,
        generation: Uuid,
        session: String,
        prompt: Message,
        reply: Message,
        context_supplied: bool,
    ) -> Self {
        Self {
            key,
            binding,
            session,
            prompt,
            reply: Some(reply),
            deliver_after: None,
            work_identity: String::new(),
            directory: String::new(),
            started: false,
            remote_generation: Some(generation),
            context_supplied,
            context_attempt: None,
            http: None,
        }
    }
}

pub(crate) enum Admission {
    Pending,
    Committed,
    Forgotten,
    Gone,
    Invalid,
    TooLarge,
}

#[derive(Serialize, Deserialize)]
struct Receipt {
    key: String,
    outcome: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    persona: Option<String>,
}

pub(super) fn binding(
    paths: &platform::PlatformPaths,
    directory: &str,
    selection: &PersonaSelection,
) -> io::Result<Option<PersonaBinding>> {
    Ok(persona::resolve_with_selection(paths, Path::new(directory), selection)?.binding())
}

// A lock-free preview can race with delivery either before the existence
// check or between that check and opening the listed turn.
fn pending_turn_matches(id: &str, turn: io::Result<Option<Turn>>) -> io::Result<bool> {
    match turn {
        Ok(turn) => Ok(turn.is_some_and(|turn| turn.binding.persona_id == id)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

impl Store {
    pub(crate) fn persona_queue(paths: &platform::PlatformPaths) -> io::Result<Option<Self>> {
        if !paths.root.join("capture/persona/pending").try_exists()? {
            return Ok(None);
        }
        let store = Self::for_home(&paths.home)?;
        Ok(store.local_persona()?.then_some(store))
    }

    pub(super) fn local_persona(&self) -> io::Result<bool> {
        Ok(self.registration.is_none()
            && !self.paths.archival_pending()?
            && !persona::remote(&self.paths)?)
    }

    fn pending_personas(&self) -> PathBuf {
        self.root.join("persona/pending")
    }

    pub(super) fn persona_directories(&self) -> [PathBuf; 5] {
        [
            self.pending_personas(),
            self.root.join("persona/receipts"),
            self.root.join("persona/forgotten"),
            self.root.join("persona/forgetting"),
            self.root.join("persona/outbox"),
        ]
    }

    pub(super) fn persona_path(&self, key: &str) -> PathBuf {
        self.pending_personas().join(format!("{key}.json"))
    }

    pub(super) fn read_turn(&self, key: &str) -> io::Result<Option<Turn>> {
        Ok(self.read_turn_record(key)?.map(|(turn, _)| turn))
    }

    fn read_turn_record(&self, key: &str) -> io::Result<Option<(Turn, Vec<u8>)>> {
        if !is_digest(key) {
            return Err(error("INVALID_PERSONA_KEY"));
        }
        let path = self.persona_path(key);
        if !path.try_exists()? {
            return Ok(None);
        }
        platform::validate_private_directory(&self.root.join("persona"))?;
        platform::validate_private_directory(&self.pending_personas())?;
        let bytes = super::read_bytes(platform::read_private_file(&path)?, LIMIT)?;
        let turn: Turn = self.decode_signed(&bytes)?;
        if turn.key != key {
            return Err(super::RecordError::InvalidPersonaTurn.into());
        }
        Ok(Some((turn, bytes)))
    }

    // Scans run under the capture lock. A broken pair must not block unrelated
    // delivery, access, learning or retention.
    pub(super) fn scan_turn(&self, key: &str) -> io::Result<Option<Turn>> {
        match self.read_turn(key) {
            Err(e) if super::invalid_record(&e) => {
                self.quarantine_invalid(
                    &self.persona_path(key),
                    "PERSONA_PENDING_INVALID",
                    "An invalid persona turn was set aside in capture/persona/pending.",
                )?;
                Ok(None)
            }
            result => result,
        }
    }

    pub(super) fn has_receipt(&self, key: &str, directory: &str) -> io::Result<bool> {
        Ok(self.persona_receipt(key, directory)?.is_some())
    }

    pub(super) fn suppressed_persona(&self, key: &str) -> io::Result<Option<String>> {
        Ok(self
            .persona_receipt(key, "persona/forgotten")?
            .and_then(|r| r.persona))
    }

    pub(super) fn cancelled_remote(&self, key: &str) -> io::Result<bool> {
        Ok(self
            .persona_receipt(key, "persona/forgotten")?
            .is_some_and(|r| r.outcome == "forgotten"))
    }

    pub(super) fn linked_remote_receipt(&self, key: &str) -> io::Result<bool> {
        Ok(self
            .persona_receipt(key, "persona/receipts")?
            .is_some_and(|r| r.outcome == "linked"))
    }

    fn persona_receipt(&self, key: &str, directory: &str) -> io::Result<Option<Receipt>> {
        let dir = self.root.join(directory);
        let path = dir.join(format!("{key}.json"));
        if !path.try_exists()? {
            return Ok(None);
        }
        platform::validate_private_directory(&dir)?;
        let receipt: Receipt = self.read(&path, RECEIPT_LIMIT)?;
        if receipt.key != key {
            return Err(error("INVALID_PERSONA_RECEIPT"));
        }
        Ok(Some(receipt))
    }

    pub(super) fn marked_persona(&self, key: &str) -> io::Result<bool> {
        let path = self.forget_path(key);
        Ok(self.urgent_turn(key)?
            || self.has_receipt(key, "persona/forgotten")?
            || self.read_forget(&path)?.is_some()
            || self.read_forget(&path.with_extension("expired"))?.is_some())
    }

    fn remove_turn(&self, key: &str) -> io::Result<()> {
        remove_and_sync(&self.pending_personas(), &format!("{key}.json"))
    }

    /// A Hook can leave a local persona request even when work capture is remote.
    pub fn has_persona_forgets(&self) -> io::Result<bool> {
        Ok(!self.urgent_files()?.is_empty()
            || self.pending_persona_forgets()? > 0
            || self.registration.is_some()
                && Self::local(&self.paths)?.pending_persona_forgets()? > 0)
    }

    pub(super) fn forget_persona_locked(
        &self,
        key: &str,
        directory: &str,
        selection: &PersonaSelection,
    ) -> io::Result<()> {
        self.request_forget_locked(key, Some((directory, selection)))
            .map(drop)
    }

    pub(crate) fn cancel_remote_pair(&self, key: &str) -> io::Result<Option<(Uuid, ForgetIntent)>> {
        let _lock = self.lock()?;
        if self.has_receipt(key, "persona/forgotten")? {
            return Ok(None);
        }
        self.request_forget_locked(key, None)
    }

    fn request_forget_locked(
        &self,
        key: &str,
        directory: Option<(&str, &PersonaSelection)>,
    ) -> io::Result<Option<(Uuid, ForgetIntent)>> {
        // A forget can arrive through a remote destination between local Hooks.
        let turn = self.scan_turn(key)?;
        let saved = match &turn {
            Some(turn) if turn.started => Some(turn.binding.persona_id.clone()),
            _ => self.committed_persona(key)?,
        };
        if let Some(id) = saved {
            let key = key.to_owned();
            if self.unfinished_forgetting()?.iter().any(|(_, intent)| {
                intent.originals.is_empty()
                    && intent
                        .saved
                        .get(&id)
                        .is_some_and(|keys| keys.contains(&key))
            }) {
                return Ok(None);
            }
            // The SDK may have saved the originals without recording the pair yet.
            // Keep the started body for repair until the Worker confirms deletion.
            let intent = ForgetIntent {
                scope: Uuid::nil(),
                originals: Vec::new(),
                pending: [(key.clone(), Some(id.clone()))].into(),
                saved: [(id, vec![key])].into(),
            };
            return Ok(Some((self.begin_forgetting_locked(&intent)?, intent)));
        }
        // Remote mode only suspends the persona. A replay after disconnecting
        // must still respect a forget received before the first prompt.
        if turn.is_none()
            && let Some((directory, selection)) = directory
            && matches!(persona::resolve_with_selection(&self.paths, Path::new(directory), selection),
                Ok(status) if status.selected.is_none() || !status.directory_enabled)
            && !self
                .persona_path(key)
                .with_extension("invalid")
                .try_exists()?
        {
            return Ok(None);
        }
        // Unlike a completion receipt, this decision must outlive capture retention,
        // including a forget that arrived before the first prompt delivery.
        platform::ensure_private_directory(&self.root.join("persona"))?;
        self.finish_locked(key, "forgotten")?;
        Ok(None)
    }

    // A started delivery may have committed before publishing its receipt.
    // The Worker has resolved its SDK inputs before retiring the retry record.
    pub(crate) fn cancel_persona_turns(&self, intent: &mut ForgetIntent) {
        if !intent.pending.is_empty()
            && let Ok(_lock) = self.lock()
        {
            // Keep only failed markers for retry, even if another turn is damaged.
            intent.pending.retain(|key, id| {
                id.as_ref()
                    .and_then(|id| intent.saved.get(id))
                    .is_some_and(|keys| keys.contains(key))
                    || self.finish_locked(key, "forgotten").is_err()
            });
        }
    }

    // Keep replay protection after the entire destination has been retired.
    // Unlike ordinary discard, there is no longer an SDK commit to repair.
    pub(super) fn retire_persona_receipt(&self, key: &str) -> io::Result<()> {
        if !is_digest(key) {
            return Err(error("INVALID_PERSONA_KEY"));
        }
        let dir = self.root.join("persona/forgotten");
        platform::ensure_private_directory(&self.root.join("persona"))?;
        platform::ensure_private_directory(&dir)?;
        self.write(
            &dir.join(format!("{key}.json")),
            &Receipt {
                key: key.into(),
                outcome: "discarded".into(),
                persona: None,
            },
        )
    }

    // The caller checked the signed destination and digest under this same lock.
    pub(crate) fn retire_pending_persona_turn_locked(&self, key: &str) -> io::Result<()> {
        self.retire_persona_receipt(key)?;
        self.remove_turn(key)
    }

    pub(super) fn finish_locked(&self, key: &str, outcome: &str) -> io::Result<()> {
        // These outcomes permanently suppress a replay, even after ordinary
        // delivery receipts expire.
        let dir = self.root.join(
            if matches!(outcome, "forgotten" | "offline" | "discarded") {
                "persona/forgotten"
            } else {
                "persona/receipts"
            },
        );
        platform::ensure_private_directory(&dir)?;
        // A body-free receipt prevents a second pair of hooks from assigning new
        // timestamps to the same SDK dedupe keys after successful cleanup.
        // A started SDK commit may have no published index row yet. Keep
        // its destination when replacing the body, including on replay.
        let persona = if matches!(outcome, "forgotten" | "discarded") && self.registration.is_none()
        {
            match self.scan_turn(key)? {
                Some(turn) if turn.started => Some(turn.binding.persona_id),
                _ => self.suppressed_persona(key)?,
            }
        } else {
            None
        };
        self.write(
            &dir.join(format!("{key}.json")),
            &Receipt {
                key: key.into(),
                outcome: outcome.into(),
                persona,
            },
        )?;
        // A forget may be the first delivery, before pending/ exists.
        if self.persona_path(key).try_exists()? {
            self.remove_turn(key)?;
        }
        if matches!(outcome, "forgotten" | "discarded") {
            let name = format!("{key}.invalid");
            for dir in [self.pending_personas(), self.root.join("persona/outbox")] {
                if dir.join(&name).try_exists()? {
                    remove_and_sync(&dir, &name)?;
                }
            }
        }
        Ok(())
    }

    fn write_turn(&self, turn: &Turn) -> io::Result<bool> {
        let signed = Signed {
            payload: turn,
            mac: self.mac(turn)?,
        };
        if serde_json::to_vec(&signed)?.len() as u64 + 1 > LIMIT {
            self.finish_locked(&turn.key, "record_too_large")?;
            return Ok(false);
        }
        super::persist_json(&self.persona_path(&turn.key), &signed)?;
        Ok(true)
    }

    // Called under queue.lock before publishing a new prompt. A repeated
    // prompt for the same turn is handled separately and cannot seal itself.
    fn seal_replies(&self, work_identity: &str) -> bool {
        let Ok(keys) = self.persona_keys() else {
            return false;
        };
        let mut sealed = false;
        for key in keys.flatten() {
            let Ok(Some(mut turn)) = self.read_turn(&key) else {
                continue;
            };
            if turn.work_identity == work_identity
                && !turn.started
                && turn.reply.is_some()
                && turn.deliver_after.is_some()
            {
                turn.deliver_after = None;
                sealed |= self.write_turn(&turn).unwrap_or(false);
            }
        }
        sealed
    }

    pub fn stage_persona(&self, event: &CaptureEvent<'_>) -> io::Result<Action> {
        self.stage_persona_with_selection(event, &PersonaSelection::Inherit)
    }

    pub fn stage_persona_with_selection(
        &self,
        event: &CaptureEvent<'_>,
        selection: &PersonaSelection,
    ) -> io::Result<Action> {
        let Some(host) = event.direct_host else {
            return Ok(Action::None);
        };
        let prompt = matches!(event.kind, CaptureKind::Prompt(_));
        if *selection == PersonaSelection::Disabled || !self.local_persona()? {
            return Ok(Action::None);
        }
        let initial = if prompt {
            let Some(binding) = binding(&self.paths, event.directory, selection)? else {
                return Ok(Action::None);
            };
            Some(binding)
        } else {
            None
        };
        let keys = capture_keys(&self.keys)?;
        let key = keys.digest(&turn_key(host.source(), event.session, &event.turn));
        if !prompt && !self.persona_path(&key).try_exists()? {
            return Ok(Action::None);
        }
        let content = match &event.kind {
            CaptureKind::Prompt(record) | CaptureKind::Stop(Some(record)) => match &record.body {
                Content::User { content } | Content::Assistant { content } => content.as_str(),
                Content::ForgetTurn => return Ok(Action::None),
            },
            CaptureKind::Stop(None) => "",
            _ => return Ok(Action::None),
        };
        let text = keys.mask(&content.replace('\0', "\u{fffd}"));
        let _lock = self.lock()?;
        if !self.local_persona()?
            || (prompt && binding(&self.paths, event.directory, selection)? != initial)
        {
            return Ok(Action::None);
        }
        if self.marked_persona(&key)? {
            self.forget_persona_locked(&key, event.directory, selection)?;
            return Ok(Action::None);
        }
        if prompt && let PersonaSelection::Explicit(id) = selection {
            persona::check_created(&self.paths, id)?;
        }
        for name in ["persona", "persona/pending"] {
            platform::ensure_private_directory(&self.root.join(name))?;
        }
        if self.has_receipt(&key, "persona/receipts")? {
            self.remove_turn(&key)?;
            return Ok(Action::None);
        }
        // Replaying the same prompt while offline must not create a local turn.
        if prompt
            && let Some(settings) = crate::WorkerSettings::read(&self.paths)?
            && settings.registration().is_some()
            && Self::upstream(&self.paths, &settings)?
                .persona_receipt(&key, "persona/forgotten")?
                .is_some_and(|r| r.outcome == "offline")
        {
            return Ok(Action::None);
        }
        let occurred_at = chrono::Utc::now().timestamp_millis();
        let mut current = self.read_turn(&key)?;
        if let Some(turn) = &mut current {
            if prompt {
                if initial.as_ref() != Some(&turn.binding)
                    || turn.directory != platform::resolve_directory(Path::new(event.directory))?
                {
                    return Ok(Action::None);
                }
                if host == Host::Agy
                    && !turn.started
                    && turn.reply.is_some()
                    && turn.deliver_after.is_some()
                {
                    turn.deliver_after = staged_deadline(host, occurred_at);
                    self.write_turn(turn)?;
                }
                return Ok(Action::Context(ContextRequest {
                    key,
                    persona_id: turn.binding.persona_id.clone(),
                    attempt: None,
                    // A previous attempt may have sealed replies but timed out before hello.
                    wake_before_context: true,
                }));
            }
            let expired =
                occurred_at.saturating_sub(turn.prompt.occurred_at) >= super::TURN_RETENTION_MS;
            if turn.started
                || (turn.reply.is_some()
                    && (expired
                        || self.committed_persona(&key)?.is_some()
                        || self.pending_persona_forget(&key)?))
            {
                return Ok(Action::Wake);
            }
            if expired {
                self.finish_locked(&key, "expired")?;
                return Ok(Action::None);
            }
            match platform::resolve_directory(Path::new(event.directory)) {
                Ok(dir) if dir != turn.directory => return Ok(Action::None),
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        } else if !prompt || self.committed_persona(&key)?.is_some() {
            // A replay after receipt expiry must never target another persona.
            return Ok(Action::None);
        }

        let message = Message { text, occurred_at };
        if !message.valid() {
            if current.as_ref().is_some_and(|turn| turn.reply.is_some()) {
                return Ok(Action::Wake);
            }
            self.finish_locked(
                &key,
                if message.text.trim().is_empty() {
                    "empty"
                } else {
                    "too_large"
                },
            )?;
            return Ok(Action::None);
        }
        let mut wake_before_context = false;
        let attempt = prompt.then(Uuid::new_v4);
        let turn = if let Some(mut turn) = current {
            turn.context_attempt = None;
            turn.reply = Some(message);
            turn.deliver_after = staged_deadline(host, occurred_at);
            turn
        } else {
            let work_identity = keys.session_digest(event.session);
            wake_before_context = host == Host::Agy && self.seal_replies(&work_identity);
            Turn {
                key: key.clone(),
                session: work_identity[..40].into(),
                work_identity,
                directory: platform::resolve_directory(Path::new(event.directory))?,
                binding: initial.expect("prompt binding"),
                prompt: message,
                reply: None,
                deliver_after: None,
                started: false,
                remote_generation: None,
                context_supplied: false,
                context_attempt: attempt,
                http: None,
            }
        };
        if !self.write_turn(&turn)? {
            return Ok(Action::None);
        }
        Ok(if prompt {
            Action::Context(ContextRequest {
                key,
                persona_id: turn.binding.persona_id,
                attempt,
                wake_before_context,
            })
        } else {
            Action::Wake
        })
    }

    /// Called only after the Hook has flushed the response containing the context.
    pub fn confirm_context(&self, request: &ContextRequest) -> io::Result<()> {
        let Some(attempt) = request.attempt else {
            return Ok(());
        };
        let _lock = self.lock()?;
        if let Some(mut turn) = self.read_turn(&request.key)?
            && turn.context_attempt == Some(attempt)
        {
            turn.context_attempt = None;
            turn.context_supplied = true;
            self.write_turn(&turn)?;
        }
        Ok(())
    }

    pub(crate) fn persona_prompt(&self, key: &str, session: &str) -> io::Result<Option<Turn>> {
        if !self.local_persona()? {
            return Ok(None);
        }
        // The pending file is replaced atomically, so a lock-free read sees a complete version.
        let session = capture_keys(&self.keys)?.session_digest(session);
        if self.marked_persona(key)? {
            return Ok(None);
        }
        Ok(self
            .read_turn(key)?
            .filter(|t| t.reply.is_none() && t.session == session[..40]))
    }

    // Work-only forget must repair links without starting a persona delivery.
    pub(crate) fn started_http_pair(&self, key: &str, scope: Uuid) -> io::Result<Option<Turn>> {
        let _lock = self.lock()?;
        // A preview must leave unrelated damaged records in place.
        let turn = match self.read_turn(key) {
            Err(e) if super::invalid_record(&e) => return Ok(None),
            other => other?,
        };
        Ok(turn.filter(|turn| {
            turn.started
                && turn
                    .http
                    .as_ref()
                    .and_then(|http| http.log.as_ref())
                    .is_some_and(|log| log.scope == scope)
        }))
    }

    // A Stop may have completed a pair while the Worker was delivering
    // another one. Count the unmatched prompts and detect any remaining pair.
    pub(crate) fn persona_activity(&self, key: &str) -> io::Result<Option<(String, i64, bool)>> {
        let _lock = self.lock()?;
        let Some(turn) = self.scan_turn(key)? else {
            return Ok(None);
        };
        // Use a fixed local receipt time so an ahead-of-clock prompt cannot
        // restart the quiet period on every scan.
        let modified = fs::metadata(self.persona_path(key))?.modified()?;
        let received = chrono::DateTime::<chrono::Utc>::from(modified).timestamp_millis();
        Ok(Some((
            turn.binding.persona_id,
            turn.prompt.occurred_at.min(received),
            turn.reply.is_some(),
        )))
    }

    pub(super) fn persona_prompt_only(&self, key: &str) -> io::Result<bool> {
        Ok(self
            .scan_turn(key)?
            .is_some_and(|turn| !turn.started && turn.reply.is_none()))
    }

    // Direct Core reads cannot distinguish a partial SDK commit from a saved
    // turn. Inspect signed files without quarantining or starting a delivery.
    pub(crate) fn pending_turn(&self, binding: &PersonaBinding) -> io::Result<PendingTurn> {
        let keys = match self.persona_keys() {
            Ok(keys) => keys,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(PendingTurn::None),
            Err(e) => return Err(e),
        };
        let mut pending = PendingTurn::None;
        for key in keys {
            let turn = self.read_turn(&key?)?.ok_or(io::ErrorKind::NotFound)?;
            if turn.binding == *binding {
                if turn.started {
                    return Ok(PendingTurn::Started);
                }
                if turn.reply.is_some() {
                    // Keep looking for a partial commit, which takes precedence.
                    pending = PendingTurn::Ready;
                }
            }
        }
        Ok(pending)
    }

    pub(crate) fn persona_keys(&self) -> io::Result<impl Iterator<Item = io::Result<String>>> {
        #[cfg(test)]
        PENDING_SCANS.set(PENDING_SCANS.get() + 1);
        let pending = self.pending_personas();
        platform::validate_private_directory(&pending)?;
        Ok(fs::read_dir(pending)?.filter_map(|entry| {
            entry
                .map(|entry| {
                    let name = entry.file_name();
                    let key = name.to_str()?.strip_suffix(".json")?;
                    is_digest(key).then(|| key.to_owned())
                })
                .transpose()
        }))
    }

    // Inspect only signed, readable destinations. Unlike scan_turn, a preview
    // must not move damaged records or attach them to a discard decision.
    pub(crate) fn pending_persona_turns_locked(&self) -> io::Result<PendingTurns> {
        let mut groups = PendingTurns::new();
        let keys = match self.persona_keys() {
            Ok(keys) => keys,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(groups),
            Err(e) => return Err(e),
        };
        for key in keys {
            let key = key?;
            match self.read_turn_record(&key) {
                Ok(Some((turn, bytes))) => groups
                    .entry(turn.binding.persona_id)
                    .or_default()
                    .push((key, crate::encoding::sha256_hex(bytes))),
                Ok(None) => {}
                Err(e) if super::invalid_record(&e) => continue,
                Err(e) => return Err(e),
            }
        }
        Ok(groups)
    }

    pub(crate) fn discard_persona_turn_locked(
        &self,
        id: &str,
        key: &str,
        expected: &str,
    ) -> io::Result<bool> {
        // A Stop can complete the reviewed prompt without changing its key.
        let (turn, bytes) = match self.read_turn_record(key) {
            Ok(Some(record)) => record,
            Ok(None) => return Ok(false),
            Err(e) if super::invalid_record(&e) => return Ok(false),
            Err(e) => return Err(e),
        };
        if turn.binding.persona_id != id || crate::encoding::sha256_hex(bytes) != expected {
            return Ok(false);
        }
        self.finish_locked(key, "discarded")?;
        Ok(true)
    }

    // Creation previews must neither quarantine invalid records nor retire
    // turns. Even a prompt without a reply still fixes its destination.
    pub(crate) fn has_pending_persona_turn(&self, id: &str) -> io::Result<bool> {
        let keys = match self.persona_keys() {
            Ok(keys) => keys,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e),
        };
        for key in keys {
            if pending_turn_matches(id, self.read_turn(&key?))? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    // Recheck inside the capture lock immediately before the first SDK write.
    // After that, even a folder change must allow provenance repair.
    pub(crate) fn persona_pair(
        &self,
        key: &str,
        start: Option<&PersonaBinding>,
    ) -> io::Result<Option<Turn>> {
        self.persona_pair_for(key, None, start, |_| {})
    }

    pub(super) fn delivery_enabled(&self, directory: &str) -> io::Result<bool> {
        platform::directories::DirectoryStore::for_home(&self.paths.home)?
            .inventory()?
            .delivery_enabled(&self.paths.home, directory)
    }

    fn pending_persona_forget(&self, key: &str) -> io::Result<bool> {
        Ok(self
            .unfinished_forgetting()?
            .iter()
            .any(|(_, intent)| intent.pending.contains_key(key)))
    }

    pub(crate) fn persona_pair_for(
        &self,
        key: &str,
        only: Option<&PersonaBinding>,
        start: Option<&PersonaBinding>,
        deferred: impl FnOnce(i64),
    ) -> io::Result<Option<Turn>> {
        let _lock = self.lock()?;
        let Some(mut turn) = self.scan_turn(key)? else {
            return Ok(None);
        };
        // A different persona's directory may no longer exist. Leave that
        // pair for normal delivery before checking its receipts or directory.
        if only.is_some_and(|binding| *binding != turn.binding) {
            return Ok(None);
        }
        if self.has_receipt(key, "persona/receipts")? {
            self.remove_turn(key)?;
            return Ok(None);
        }
        // Keep the started body for deletion repair until promotion has
        // recorded its destination in an intent.
        if turn.started && self.urgent_turn(key)? {
            return Ok(None);
        }
        if !turn.started && self.marked_persona(key)? {
            self.finish_locked(key, "forgotten")?;
            return Ok(None);
        }
        if turn.reply.is_none() || !self.local_persona()? {
            return Ok(None);
        }
        // Handle forget markers first. A replacement may have postponed
        // delivery between the queue scan and the locked start check.
        if let Some(at) = turn.deliver_after
            && !staged_delay(at, chrono::Utc::now().timestamp_millis()).is_zero()
        {
            deferred(at);
            return Ok(None);
        }
        // An unstaged turn has no destination to gate during recovery.
        // Do not deliver a replay while its permanent marker is still pending.
        if start.is_some() && self.pending_persona_forget(key)? {
            return Ok(None);
        }
        if start.is_some_and(|expected| *expected != turn.binding) {
            return Err(error("PERSONA_BINDING_CHANGED"));
        }
        if !turn.started
            && turn.remote_generation.is_none()
            && !self.delivery_enabled(&turn.directory)?
        {
            self.finish_locked(key, "directory_disabled")?;
            return Ok(None);
        }
        if !turn.started && start.is_some() {
            turn.started = true;
            turn.deliver_after = None;
            if !self.write_turn(&turn)? {
                return Ok(None);
            }
        }
        Ok(Some(turn))
    }

    pub(crate) fn receive_remote_pair(
        &self,
        key: &str,
        issue: super::persona_links::RemoteIssue,
        prompt: Message,
        answer: Message,
    ) -> io::Result<Option<memnive_protocol::relay::CaptureReply>> {
        use memnive_protocol::relay::CaptureReply as Reply;
        let turn = Turn::pair(
            key.into(),
            PersonaBinding {
                persona_id: issue.persona_id,
            },
            issue.generation,
            issue.session,
            prompt,
            answer,
            true,
        );
        Ok(match self.receive_pair(&turn)? {
            Admission::Pending => None,
            Admission::Committed => Some(Reply::PersonaStored),
            Admission::Forgotten => Some(Reply::Forgotten),
            Admission::Gone => Some(Reply::TargetGone),
            Admission::Invalid | Admission::TooLarge => Some(Reply::Invalid),
        })
    }

    pub(crate) fn receive_pair(&self, turn: &Turn) -> io::Result<Admission> {
        let key = &turn.key;
        let _lock = self.lock()?;
        if !self.local_persona()? {
            return Err(error("PERSONA_UNAVAILABLE"));
        }
        if self.marked_persona(key)?
            || self
                .unfinished_forgetting()?
                .iter()
                .any(|(_, intent)| intent.pending.contains_key(key))
        {
            return Ok(Admission::Forgotten);
        }
        if self.committed_persona(key)?.is_some() {
            // Recovery can find a committed index row before the body was retired.
            if self.persona_path(key).try_exists()? {
                self.finish_locked(key, "committed")?;
            }
            return Ok(Admission::Committed);
        }
        if let Some(receipt) = self.persona_receipt(key, "persona/receipts")? {
            return Ok(if receipt.outcome == "record_too_large" {
                Admission::TooLarge
            } else {
                Admission::Gone
            });
        }
        // The first complete delivery owns the SDK dedupe keys and timestamps.
        if let Some(saved) = self.scan_turn(key)? {
            if let Some(http) = &turn.http
                && saved
                    .http
                    .is_none_or(|first| first.fingerprint != http.fingerprint)
            {
                return Ok(Admission::Invalid);
            }
        } else {
            for name in ["persona", "persona/pending"] {
                platform::ensure_private_directory(&self.root.join(name))?;
            }
            if !self.write_turn(turn)? {
                return Ok(Admission::TooLarge);
            }
        }
        Ok(Admission::Pending)
    }

    pub(crate) fn retire_remote_pair(&self, key: &str) -> io::Result<()> {
        let _lock = self.lock()?;
        self.finish_locked(key, "target_gone")
    }

    pub(crate) fn complete_persona(
        &self,
        key: &str,
        identity: &str,
        binding: &PersonaBinding,
    ) -> io::Result<()> {
        let _lock = self.lock()?;
        // Until this succeeds the started pair is the retry record for the SDK commit.
        self.record_committed_turn(key, identity, &binding.persona_id)?;
        self.finish_locked(key, "committed")
    }
}

#[test]
fn creation_preview_skips_only_missing_turns() {
    assert!(!pending_turn_matches("mira", Ok(None)).unwrap());
    assert!(!pending_turn_matches("mira", Err(io::ErrorKind::NotFound.into())).unwrap());
    assert!(pending_turn_matches("mira", Err(io::ErrorKind::PermissionDenied.into())).is_err());
    assert!(
        pending_turn_matches("mira", Err(super::RecordError::InvalidSignature.into())).is_err()
    );
}
