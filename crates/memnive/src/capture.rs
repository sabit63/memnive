//! Durable, masked Personal capture. Only the Worker writes to SQLite.
pub(crate) mod gemini;
mod switch;
mod urgent;
pub use switch::{Pending, Switch};
pub mod nudge;
pub mod persona;
pub(crate) mod persona_links;
pub mod remote_persona;
pub mod session_directory;
use crate::canonical::canonical_bytes;
use crate::{
    history::chunks::{self, Chunk, Keys},
    hook::Host,
    keys::{FINGERPRINT_KEY, MemoryKeyStore, REDACTION_KEY},
    platform::{self, PlatformPaths, sync_directory},
};
use memnive_protocol::access::{MemoryAccess, PersonaSelection};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use uuid::Uuid;

const MAX_SEQUENCE: u64 = 9_007_199_254_740_991;
const ENTRY_VERSION: u8 = 4;
const RECORD_LIMIT: u64 = memnive_protocol::frame::MAX_JSON_PAYLOAD_BYTES as u64;
const RECEIPT_LIMIT: u64 = 4096;
const REJECTION_LIMIT: u64 = 4096;
const REMOTE_SAVE: &str = "remote-save-pending.v1.json";
pub(crate) const HTTP_SOURCE: &str = "mcp-http";

/// Validate a caller-selected capture source before preparing keyed events.
pub fn validate_tool_source(source: &str) -> Result<(), &'static str> {
    if !(1..=64).contains(&source.len())
        || !source.bytes().enumerate().all(|(i, b)| {
            b.is_ascii_lowercase()
                || b.is_ascii_digit()
                || (i > 0 && matches!(b, b'-' | b'_' | b'.'))
        })
    {
        return Err(
            "Expected 1–64 lowercase ASCII letters, digits, dots, underscores or hyphens, starting with a letter or digit",
        );
    }
    if crate::redaction::contains_secret(source) {
        return Err("Capture source contains sensitive information");
    }
    if Host::is_source(source) || source == HTTP_SOURCE {
        return Err("This capture source is reserved for an official host");
    }
    Ok(())
}

#[derive(Serialize, Deserialize)]
pub(crate) struct RemoteDelivery {
    pub device: String,
    pub delivery: String,
    pub scope: String,
    pub persona_turn: Option<String>,
}

/// Only the server Dispatcher writes this one outstanding delivery.
#[derive(Serialize, Deserialize)]
pub(crate) struct RemoteSave {
    pub receipt: RemoteDelivery,
    pub environment: Uuid,
    pub conversation: Uuid,
    pub dedupe_key: String,
    pub time_zone: String,
    pub speaker: String,
    pub body: String,
    pub occurred_at: i64,
    pub source: String,
}

/// Which directory policy must be reread before delivery. This is not a host ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PermissionSource {
    DirectoryConfig,
    MemniveDirectories,
}

/// Transient normalized input; only its masked, fingerprinted preparation is persisted.
pub struct Record {
    pub source: String,
    pub directory: String,
    pub session: String,
    pub turn: String,
    pub body: Content,
}
pub enum Content {
    User { content: String },
    Assistant { content: String },
    ForgetTurn,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RejectionReason {
    MissingPromptId,
    InvalidEvent,
    GeminiForgetTurnMissing,
    GeminiForgetMapInvalid,
    GeminiForgetMapUnavailable,
}

#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RejectionCount {
    pub count: u64,
    pub last_at: i64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Rejections {
    version: u8,
    sources: BTreeMap<String, BTreeMap<RejectionReason, RejectionCount>>,
}

impl Default for Rejections {
    fn default() -> Self {
        Self {
            version: 2,
            sources: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Scope {
    pub id: Uuid,
    pub name: String,
    pub epoch: String,
}
#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct PolicyScope {
    pub scope: Scope,
    pub allow_capture: bool,
}
#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Policy {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub persona_generation: Option<Uuid>,
    pub scopes: Vec<PolicyScope>,
}
/// A known destination, or the log Scope identities present before Codex settings
/// could be read. Delivery binds one of those identities before writing to Core.
#[derive(Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub(crate) enum Destination {
    Bound(Scope),
    AwaitingSettings(Policy),
}

impl Policy {
    fn destination(mut self, grant: Option<&MemoryAccess>) -> io::Result<Option<Destination>> {
        self.scopes
            .retain(|entry| crate::scope_host::is_work_scope(&entry.scope.name));
        let Some(grant) = grant else {
            let allowed = self.scopes.iter().any(|scope| scope.allow_capture);
            self.persona_generation = None;
            return Ok(allowed.then_some(Destination::AwaitingSettings(self)));
        };
        let Some(name) = grant
            .capture_scope
            .as_ref()
            .filter(|name| crate::scope_host::is_work_scope(name))
        else {
            return Ok(None);
        };
        let scope = self
            .scopes
            .into_iter()
            .find(|entry| &entry.scope.name == name)
            .ok_or_else(|| error("CAPTURE_DESTINATION_UNAVAILABLE"))?;
        Ok(scope
            .allow_capture
            .then_some(Destination::Bound(scope.scope)))
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Body {
    pub speaker: String,
    pub chunks: Vec<Chunk>,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Prepared {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    persona_bound: bool,
    pub turn: String,
    pub connection: String,
    pub identity: String,
    pub directory: String,
    pub body: Body,
}
impl Prepared {
    fn turn_receipt_name(&self) -> String {
        turn_receipt_name(&self.identity, &self.turn)
    }
}

fn turn_receipt_name(identity: &str, turn: &str) -> String {
    let digest = crate::encoding::sha256_hex(canonical_bytes(&json!([identity, turn])));
    format!("turn-{digest}.json")
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct TurnReceipt {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub persona_bound: bool,
    // Keep the first successful admission per scoped event, even after Core forgets it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub completed_entries: BTreeMap<String, Uuid>,
    turn: String,
    pub inputs: BTreeMap<Uuid, Uuid>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub deliveries: BTreeMap<String, i64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TerminalReceipt {
    capture_id: String,
    status: String,
    stored: bool,
    links: Option<TurnReceipt>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ForgottenTurn {
    pub(crate) identity: String,
    turn: String,
    pub(crate) inputs: BTreeMap<Uuid, Uuid>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    deliveries: BTreeMap<String, i64>,
    expires_at: i64,
    stopped: bool,
}

const FORGET_LIFETIME_MS: i64 = 60 * 60 * 1000;
pub(crate) const DELIVERY_RETENTION_MS: i64 = 30 * TURN_RETENTION_MS;
const LOCK_TIMEOUT: Duration = Duration::from_secs(3);
pub(crate) const LOCK_POLL: Duration = Duration::from_millis(5);
const TURN_RETENTION_MS: i64 = 24 * 60 * 60 * 1000;

pub(crate) fn is_digest(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn older_than(path: &Path, now: i64, retention_ms: i64) -> io::Result<bool> {
    let modified = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata.modified()?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    Ok(
        now.saturating_sub(chrono::DateTime::<chrono::Utc>::from(modified).timestamp_millis())
            > retention_ms,
    )
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Entry {
    pub version: u8,
    pub source: String,
    pub permission_source: PermissionSource,
    pub id: Uuid,
    pub sequence: u64,
    pub created_at: i64,
    pub scope: Destination,
    pub prepared: Prepared,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Signed<T> {
    payload: T,
    mac: String,
}
fn queue_busy() -> io::Error {
    io::Error::new(io::ErrorKind::WouldBlock, "CAPTURE_QUEUE_BUSY")
}

fn error(reason: &'static str) -> io::Error {
    io::Error::other(reason)
}

#[derive(Debug, PartialEq, Eq)]
enum RecordError {
    FileTooLarge,
    InvalidFile,
    InvalidSignature,
    InvalidReceipt,
    InvalidPersonaTurn,
}

impl std::fmt::Display for RecordError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::FileTooLarge => "CAPTURE_FILE_TOO_LARGE",
            Self::InvalidFile => "CAPTURE_INVALID_FILE",
            Self::InvalidSignature => "CAPTURE_INVALID_SIGNATURE",
            Self::InvalidReceipt => "CAPTURE_INVALID_RECEIPT",
            Self::InvalidPersonaTurn => "INVALID_PERSONA_TURN",
        })
    }
}

impl std::error::Error for RecordError {}

impl From<RecordError> for io::Error {
    fn from(error: RecordError) -> Self {
        Self::other(error)
    }
}

pub(crate) fn invalid_record(error: &io::Error) -> bool {
    matches!(error.get_ref(), Some(cause) if cause.is::<RecordError>())
}

pub(crate) fn connection_name(requested: &str, directory: &str) -> String {
    if requested == "directory" {
        format!(
            "directory-{:.40}",
            crate::encoding::sha256_hex(directory.as_bytes())
        )
    } else {
        requested.to_owned()
    }
}

fn turn_key(source: &str, session: &str, turn: &str) -> Value {
    json!(["capture-turn-v1", source, session, turn])
}

pub(crate) fn capture_keys(keys: &MemoryKeyStore) -> io::Result<Keys> {
    let key = |name| {
        keys.read(name)?
            .ok_or_else(|| error("CAPTURE_KEY_UNAVAILABLE"))
    };
    Ok(Keys {
        fingerprint: key(FINGERPRINT_KEY)?,
        redaction: key(REDACTION_KEY)?,
    })
}

#[cfg(test)]
pub(crate) fn prepare(
    keys: &MemoryKeyStore,
    connection: &str,
    directory: &str,
    record: &Record,
) -> io::Result<Prepared> {
    let keys = capture_keys(keys)?;
    let session = &record.session;
    let identity = keys.session_digest(session);
    let turn = keys.digest(&turn_key(&record.source, session, &record.turn));
    prepare_with_keys(&keys, connection, directory, record, &identity, &turn)
}

fn prepare_with_keys(
    keys: &Keys,
    connection: &str,
    directory: &str,
    record: &Record,
    identity: &str,
    turn: &str,
) -> io::Result<Prepared> {
    let session = &record.session;
    let conversation = |speaker: &str, content: &str| {
        let chunks = chunks::prepare(
            keys,
            &record.source,
            session,
            &record.turn,
            speaker,
            content,
        );
        // History import splits a long message into chunks; a Hook message keeps
        // the single-message limit, so check the whole message.
        if chunks
            .iter()
            .map(|chunk| chunk.content.encode_utf16().count())
            .sum::<usize>()
            > chunks::MAX_CHUNK_UTF16_UNITS
        {
            return Err(error("CAPTURE_CONTENT_TOO_LARGE"));
        }
        Ok(Body {
            speaker: speaker.into(),
            chunks,
        })
    };
    let body = match &record.body {
        Content::User { content } => conversation("user", content)?,
        Content::Assistant { content } => conversation("assistant", content)?,
        Content::ForgetTurn => return Err(error("CAPTURE_INVALID_RECORD")),
    };
    Ok(Prepared {
        persona_bound: false,
        connection: connection.into(),
        identity: identity.into(),
        directory: directory.into(),
        turn: turn.into(),
        body,
    })
}

// Snapshot names only. A marker must not depend on another conversation's
// signed body or terminal receipt being readable.
pub(crate) struct PendingHeads<'a> {
    store: &'a Store,
    names: Vec<String>,
}

impl PendingHeads<'_> {
    pub(crate) fn entries(&self) -> impl Iterator<Item = io::Result<Entry>> {
        self.names
            .iter()
            .filter_map(|name| self.store.read_pending(name).transpose())
    }

    pub(crate) fn for_conversation(&self, identity: &str) -> io::Result<Option<Entry>> {
        let Ok(index) = self.names.binary_search_by(|name| name[..64].cmp(identity)) else {
            return Ok(None);
        };
        self.store.read_pending(&self.names[index])
    }
}

/// A selected conversation keeps its identity even if loading its oldest event fails.
pub(crate) struct SelectedCapture {
    pub conversation: String,
    pub entry: io::Result<Option<Entry>>,
}

/// The Hook opens only the persona link index in SQLite, read-only to check for a prior commit.
/// This store never persists an unmasked Hook payload.
pub struct Store {
    shared: PathBuf,
    registration: Option<String>,
    root: PathBuf,
    keys: MemoryKeyStore,
    paths: PlatformPaths,
    lock_timeout: Duration,
}
impl Store {
    pub(crate) fn paths(&self) -> &PlatformPaths {
        &self.paths
    }

    pub fn for_home(home: &Path) -> io::Result<Self> {
        let paths = PlatformPaths::for_home(home)?;
        let registration = Self::active(&paths)?;
        Self::for_destination(paths, registration)
    }

    fn for_destination(paths: PlatformPaths, registration: Option<String>) -> io::Result<Self> {
        let home = &paths.home;
        let shared = paths.root.join("capture");
        let root = registration.as_ref().map_or_else(
            || shared.clone(),
            |id| paths.root.join(format!("capture-{id}")),
        );
        Ok(Self {
            shared,
            registration,
            root,
            keys: MemoryKeyStore::for_home(home)?,
            paths,
            lock_timeout: LOCK_TIMEOUT,
        })
    }
    fn active(paths: &PlatformPaths) -> io::Result<Option<String>> {
        Ok(crate::WorkerSettings::read(paths)?
            .filter(crate::WorkerSettings::is_client)
            .and_then(|s| s.registration().map(str::to_owned)))
    }

    // Admission may have waited for a switch while the Hook masked its payload.
    fn changed_destination(&self) -> io::Result<Option<Self>> {
        let registration = Self::active(&self.paths)?;
        if registration == self.registration {
            return Ok(None);
        }
        let store = Self::for_destination(self.paths.clone(), registration)?;
        store.initialize()?;
        Ok(Some(store))
    }

    fn read_rejections(&self) -> io::Result<Rejections> {
        let file = match platform::read_private_file(&self.shared.join("rejections.json")) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Rejections::default()),
            Err(e) => return Err(e),
        };
        let records: Rejections = read_json(file, REJECTION_LIMIT)?;
        if records.version != 2 {
            return Err(RecordError::InvalidFile.into());
        }
        Ok(records)
    }
    /// Read diagnostics without creating files, acquiring a lock, or requiring keys.
    pub fn rejections(
        &self,
        source: &str,
    ) -> io::Result<BTreeMap<RejectionReason, RejectionCount>> {
        Ok(self
            .read_rejections()?
            .sources
            .remove(source)
            .unwrap_or_default())
    }
    /// Persist only aggregate metadata; no Hook content or cryptographic keys are needed.
    pub fn record_rejection(
        &self,
        source: &str,
        reason: RejectionReason,
        at: i64,
    ) -> io::Result<()> {
        let _lock = self.lock()?;
        // Only aggregate diagnostics live here: a damaged file starts over
        // instead of stopping every later count.
        let mut records = match self.read_rejections() {
            Err(e) if invalid_record(&e) => Rejections::default(),
            result => result?,
        };
        let count = records
            .sources
            .entry(source.to_owned())
            .or_default()
            .entry(reason)
            .or_default();
        count.count = count.count.saturating_add(1);
        count.last_at = at;
        persist_json(&self.shared.join("rejections.json"), &records)
    }
    fn initialize(&self) -> io::Result<()> {
        platform::ensure_private_directory(self.root.parent().unwrap())?;
        platform::ensure_private_directory(&self.root)?;
        for name in ["pending", "receipts"] {
            platform::ensure_private_directory(&self.root.join(name))?;
        }
        Ok(())
    }
    /// Override the lock wait deadline for this `Store` instance only.
    /// Derived stores created by `changed_destination()` or `Store::local()`
    /// keep the default `LOCK_TIMEOUT`.
    #[cfg(test)]
    pub(crate) fn with_lock_timeout(mut self, timeout: Duration) -> Self {
        self.lock_timeout = timeout;
        self
    }
    pub(crate) fn lock(&self) -> io::Result<File> {
        self.lock_until(Instant::now() + self.lock_timeout)
    }

    fn check_replacement(&self) -> io::Result<()> {
        match fs::symlink_metadata(self.paths.bundle_replacement()) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
            Ok(_) => Err(queue_busy()),
        }
    }

    fn lock_until(&self, until: Instant) -> io::Result<File> {
        self.check_replacement()?;
        self.initialize()?;
        platform::ensure_private_directory(&self.shared)?;
        let path = self.shared.join("queue.lock");
        let file = platform::open_lock_file(&path)?;
        loop {
            match file.try_lock() {
                Ok(()) => {
                    // A restore can start and crash while this Hook waits for queue.lock.
                    self.check_replacement()?;
                    return Ok(file);
                }
                Err(std::fs::TryLockError::WouldBlock) => {
                    let remaining = until.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return Err(queue_busy());
                    }
                    std::thread::sleep(remaining.min(LOCK_POLL));
                }
                Err(std::fs::TryLockError::Error(error)) => return Err(error),
            }
        }
    }
    /// Remove interrupted writes and turn records that have passed their retention period.
    pub(crate) fn cleanup_on_startup(&self) -> io::Result<()> {
        self.initialize()?;
        for dir in [
            &self.root,
            &self.root.join("pending"),
            &self.root.join("receipts"),
            &self.root.join("forget"),
            &self.root.join(persona_links::STAGED),
        ]
        .into_iter()
        .chain(&self.persona_directories())
        {
            let entries = match fs::read_dir(dir) {
                Ok(entries) => entries,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            };
            platform::validate_private_directory(dir)?;
            for item in entries {
                let item = item?;
                let name = item.file_name();
                let name = name.to_string_lossy();
                if name.starts_with(".capture-") && name.ends_with(".tmp") {
                    // Enumerate outside the lock, then wait for any active writer.
                    let _lock = self.lock()?;
                    match fs::remove_file(item.path()) {
                        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                        result => result?,
                    }
                }
            }
        }
        self.cleanup_old_turns(chrono::Utc::now().timestamp_millis())
    }

    pub(crate) fn cleanup_old_turns(&self, now: i64) -> io::Result<()> {
        let mut first_error = None;
        if self.registration.is_none() {
            first_error = self.cleanup_orphan_entry_receipts().err();
        }
        // Failures are local to one entry or directory. Keep scanning, but
        // report the first failure so the caller can retry cleanup.
        macro_rules! try_cleanup {
            ($result:expr) => {
                match $result {
                    Ok(value) => value,
                    Err(e) => {
                        first_error.get_or_insert(e);
                        continue;
                    }
                }
            };
        }
        for (dir, prefix, suffix) in [
            ("", "remote-save-pending.v1", ".invalid"),
            ("receipts", "turn-", ".json"),
            ("forget", "", ".expired"),
            ("persona/receipts", "", ".json"),
            ("persona/pending", "", ".json"),
            ("persona/pending", "", ".invalid"),
            ("persona/outbox", "", ".invalid"),
        ] {
            let remote_quarantine = dir.is_empty();
            let pending_persona = dir == "persona/pending" && suffix == ".json";
            let work_receipt = dir == "receipts"
                && self.registration.is_none()
                && try_cleanup!(self.root.join("persona/pending").try_exists());
            // Each upstream attempt rewrites the turn receipt before sending.
            let remote_receipts =
                matches!(dir, "receipts" | "persona/receipts") && self.registration.is_some();
            let retention = if remote_receipts {
                DELIVERY_RETENTION_MS
            } else {
                TURN_RETENTION_MS
            };
            let dir = self.root.join(dir);
            let entries = match fs::read_dir(&dir) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                result => try_cleanup!(result),
            };
            try_cleanup!(platform::validate_private_directory(&dir));
            let mut removed = false;
            for item in entries {
                let item = match item {
                    Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                    result => try_cleanup!(result),
                };
                let name = item.file_name();
                let key = name
                    .to_str()
                    .and_then(|s| s.strip_prefix(prefix))
                    .and_then(|s| s.strip_suffix(suffix));
                let path = item.path();
                let Some(key) = key.filter(|key| remote_quarantine || is_digest(key)) else {
                    continue;
                };
                if !try_cleanup!(older_than(&path, now, retention)) {
                    continue;
                }
                let _lock = try_cleanup!(self.lock());
                // A producer may have replaced the receipt since the directory scan.
                if !try_cleanup!(older_than(&path, now, retention)) {
                    continue;
                }
                // A completed pair may still be waiting for its first Worker wake.
                if pending_persona
                    && self.registration.is_none()
                    && !try_cleanup!(self.persona_prompt_only(key))
                {
                    continue;
                }
                if remote_receipts && try_cleanup!(self.has_pending()) {
                    break;
                }
                // A late prompt may still be waiting for Stop or an SDK retry.
                if work_receipt {
                    match self.read::<TurnReceipt>(&path, RECORD_LIMIT) {
                        Ok(receipt) => {
                            if is_digest(&receipt.turn)
                                && try_cleanup!(self.persona_path(&receipt.turn).try_exists())
                            {
                                try_cleanup!(self.publish_work_links(&receipt));
                            }
                        }
                        Err(e) if invalid_record(&e) => {}
                        Err(e) => {
                            first_error.get_or_insert(e);
                            continue;
                        }
                    }
                }
                match fs::remove_file(&path) {
                    Ok(()) => removed = true,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                    Err(e) => {
                        first_error.get_or_insert(e);
                    }
                }
            }
            if removed {
                try_cleanup!(sync_directory(&dir));
            }
        }
        first_error.map_or(Ok(()), Err)
    }

    fn session_digest(&self, domain: &str, source: &str, session: &str) -> io::Result<String> {
        Ok(crate::encoding::hex(&self.keys.digest(
            FINGERPRINT_KEY,
            &canonical_bytes(&json!([domain, source, session])),
        )?))
    }

    fn mac<T: Serialize>(&self, payload: &T) -> io::Result<String> {
        let payload = serde_json::to_value(payload)?;
        Ok(crate::encoding::hex(&self.keys.digest(
            FINGERPRINT_KEY,
            &canonical_bytes(&json!(["capture-v1", payload])),
        )?))
    }
    fn read<T: DeserializeOwned>(&self, path: &Path, limit: u64) -> io::Result<T> {
        self.decode_signed(&read_bytes(platform::read_private_file(path)?, limit)?)
    }
    fn decode_signed<T: DeserializeOwned>(&self, bytes: &[u8]) -> io::Result<T> {
        let signed: Signed<Value> =
            serde_json::from_slice(bytes).map_err(|_| RecordError::InvalidFile)?;
        let expected = self.mac(&signed.payload).map_err(|e| {
            // Only opening the record may report its absence. A missing key
            // must not make an existing, unverified receipt appear absent.
            if e.kind() == io::ErrorKind::NotFound {
                error("CAPTURE_KEY_UNAVAILABLE")
            } else {
                e
            }
        })?;
        if signed.mac != expected {
            return Err(RecordError::InvalidSignature.into());
        }
        serde_json::from_value(signed.payload).map_err(|_| RecordError::InvalidFile.into())
    }
    fn write<T: Serialize>(&self, path: &Path, payload: &T) -> io::Result<()> {
        let signed = Signed {
            payload,
            mac: self.mac(payload)?,
        };
        persist_json(path, &signed)
    }

    pub(crate) fn stage_remote_save(&self, save: &RemoteSave) -> io::Result<()> {
        platform::ensure_private_directory(&self.root)?;
        self.write(&self.root.join(REMOTE_SAVE), save)
    }

    pub(crate) fn pending_remote_save(&self) -> io::Result<Option<RemoteSave>> {
        // Allow for the signature and server IDs beyond a full relay frame.
        match self.read(&self.root.join(REMOTE_SAVE), RECORD_LIMIT + RECEIPT_LIMIT) {
            Ok(save) => Ok(Some(save)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    // The dispatcher serializes all writes. Hash the on-disk record even
    // when it is malformed or too large to decode into a RemoteSave.
    pub(crate) fn remote_save_status(&self) -> io::Result<Option<(String, bool)>> {
        use sha2::{Digest, Sha256};
        let damaged = match self.pending_remote_save() {
            Ok(None) => return Ok(None),
            Ok(Some(_)) => false,
            Err(e) if invalid_record(&e) => true,
            Err(e) => return Err(e),
        };
        let mut file = platform::read_private_file(&self.root.join(REMOTE_SAVE))?;
        let mut hash = Sha256::new();
        let mut buffer = [0; 8192];
        loop {
            let n = file.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            hash.update(&buffer[..n]);
        }
        Ok(Some((crate::encoding::hex(&hash.finalize()), damaged)))
    }

    pub(crate) fn discard_remote_save_locked(&self) -> io::Result<()> {
        let path = self.root.join(REMOTE_SAVE);
        if !fs::symlink_metadata(&path)?.is_file() {
            return Err(error("INVALID_REMOTE_SAVE_FILE"));
        }
        let mut destination = path.with_extension("invalid");
        if destination.try_exists()? {
            destination = path.with_extension(format!("{}.invalid", Uuid::now_v7()));
        }
        // A rename preserves the old mtime. Retain the body for one day
        // from quarantine even when delivery was stalled for longer.
        #[cfg(unix)]
        let file = platform::read_private_file(&path)?;
        #[cfg(windows)]
        let file = platform::windows::open_private_file_with_write(&path, false, true)?;
        file.set_modified(std::time::SystemTime::now())?;
        fs::rename(path, destination)?;
        let _ = crate::worker_logs::append(
            &self.paths.root.join("logs"),
            "warning",
            "REMOTE_SAVE_PENDING_DISCARDED",
            "The pending remote save was set aside in capture.",
            None,
        );
        sync_directory(&self.root)
    }

    pub(crate) fn finish_remote_save(&self) -> io::Result<()> {
        remove_and_sync(&self.root, REMOTE_SAVE)
    }

    pub(crate) fn policy(&self) -> io::Result<Policy> {
        self.read_policy(Self::active(&self.paths)?.as_deref())
    }

    pub(crate) fn remote_target(
        &self,
        registration: &str,
        directory: &Path,
        selection: &PersonaSelection,
    ) -> io::Result<Option<remote_persona::Target>> {
        use remote_persona::Target;
        if self.registration.as_deref() != Some(registration)
            || Self::active(&self.paths)? != self.registration
            || !directory.is_absolute()
            || !platform::persona::directory_enabled(&self.paths.home, directory)?
        {
            return Ok(None);
        }
        let selection = platform::persona::remote_selection(&self.paths, directory, selection)?;
        Ok(match selection {
            PersonaSelection::Disabled => None,
            PersonaSelection::Explicit(id) => Some(Target::Explicit(id)),
            PersonaSelection::Inherit => self
                .read_policy(Some(registration))?
                .persona_generation
                .map(Target::Default),
        })
    }

    pub(crate) fn invalidate_generation(&self, registration: &str, stale: Uuid) -> io::Result<()> {
        let _lock = self.lock()?;
        let mut policy = self.read_policy(Some(registration))?;
        if policy.persona_generation == Some(stale) {
            policy.persona_generation = None;
            self.write(&self.policy_path(Some(registration)), &policy)?;
        }
        Ok(())
    }

    fn policy_path(&self, registration: Option<&str>) -> PathBuf {
        match registration {
            Some(id) => self.shared.join(format!("policy-{id}.json")),
            None => self.shared.join("policy.json"),
        }
    }

    fn read_policy(&self, registration: Option<&str>) -> io::Result<Policy> {
        self.read(&self.policy_path(registration), 32 * 1024 * 1024)
    }
    pub fn should_refresh(&self) -> io::Result<bool> {
        let _guard = self.lock()?;
        let now = chrono::Utc::now().timestamp_millis();
        let path = self.root.join("refresh.json");
        if self
            .read::<i64>(&path, RECEIPT_LIMIT)
            .is_ok_and(|then| (0..30_000).contains(&now.saturating_sub(then)))
        {
            return Ok(false);
        }
        self.write(&path, &now)?;
        Ok(true)
    }

    pub fn allows_capture(&self, name: &str) -> bool {
        self.policy().is_ok_and(|p| {
            p.scopes
                .iter()
                .any(|s| s.allow_capture && s.scope.name == name)
        })
    }
    pub(crate) fn publish(&self, policy: &Policy) -> io::Result<()> {
        let _lock = self.lock()?;
        self.write(
            &self.policy_path(Self::active(&self.paths)?.as_deref()),
            policy,
        )
    }
    pub fn enqueue(
        &self,
        permission_source: PermissionSource,
        hello: &Value,
        record: &Record,
    ) -> io::Result<Value> {
        self.enqueue_record(permission_source, Some(hello), record, true)
    }

    /// Admit a Codex event whose directory settings could not yet be read.
    pub fn enqueue_deferred_codex(&self, record: &Record) -> io::Result<Value> {
        self.enqueue_record(PermissionSource::DirectoryConfig, None, record, true)
    }

    /// Work capture may proceed even when the Hook cannot confirm a direct session.
    /// Forget markers still apply to any earlier delivery of the same turn.
    pub fn enqueue_record(
        &self,
        permission_source: PermissionSource,
        hello: Option<&Value>,
        record: &Record,
        direct_session: bool,
    ) -> io::Result<Value> {
        self.enqueue_with_selection(
            permission_source,
            hello,
            record,
            direct_session,
            &PersonaSelection::Inherit,
        )
    }

    pub fn enqueue_with_selection(
        &self,
        permission_source: PermissionSource,
        hello: Option<&Value>,
        record: &Record,
        direct_session: bool,
        selection: &PersonaSelection,
    ) -> io::Result<Value> {
        let keys = capture_keys(&self.keys)?;
        let identity = keys.session_digest(&record.session);
        let turn = keys.digest(&turn_key(&record.source, &record.session, &record.turn));
        // Mask outside the lock. A concurrent forget still wins at admission.
        let prepared = platform::directory(&json!(record.directory))
            .map_err(|_| error("CAPTURE_INVALID_DIRECTORY"))
            .and_then(|directory| {
                let requested = hello
                    .and_then(|value| value["client"]["adapterId"].as_str())
                    .and_then(|v| v.strip_prefix("personal:"))
                    .unwrap_or("directory");
                if matches!(record.body, Content::ForgetTurn) {
                    return Ok(None);
                }
                prepare_with_keys(
                    &keys,
                    &connection_name(requested, &directory),
                    &directory,
                    record,
                    &identity,
                    &turn,
                )
                .map(Some)
            });
        // Bind the fallback before waiting. A switch may change even a saved
        // offline registration while admission is blocked.
        let fallback =
            matches!(record.body, Content::ForgetTurn).then(|| self.urgent_destination());
        let lock = match (self.lock(), fallback) {
            (Err(e), Some(destination)) if e.kind() == io::ErrorKind::WouldBlock => {
                self.publish_urgent(destination?, identity, turn, record, selection)?;
                return Ok(json!({"status":"queued","stored":false,"urgent":true}));
            }
            (result, _) => result?,
        };
        let current = self.changed_destination()?;
        let store = current.as_ref().unwrap_or(self);
        // Protect the persona even when reading the work receipt fails. Still
        // attempt work forgetting if the persona store itself is unavailable.
        let persona_forget = if Host::is_source(&record.source)
            && matches!(record.body, Content::ForgetTurn)
        {
            Self::local(&self.paths)
                .and_then(|local| local.forget_persona_locked(&turn, &record.directory, selection))
                .and(store.forget_remote_locked(&turn))
        } else {
            Ok(())
        };
        if let Some(outcome) = store.admit_marked_turn(
            &lock,
            &identity,
            &turn,
            matches!(record.body, Content::Assistant { .. }),
        )? {
            persona_forget?;
            return Ok(outcome);
        }
        if matches!(record.body, Content::ForgetTurn) {
            store.register_forget(&identity, &turn, chrono::Utc::now().timestamp_millis())?;
            persona_forget?;
            return Ok(json!({"status":"queued","stored":false}));
        }
        let grant = hello
            .map(|hello| MemoryAccess::parse(hello["memoryAccess"].clone()))
            .transpose()
            .map_err(|_| error("CAPTURE_INVALID_GRANT"))?;
        let Some(scope) = store
            .read_policy(store.registration.as_deref())?
            .destination(grant.as_ref())?
        else {
            return Ok(json!({"status":"skipped","stored":false}));
        };
        let mut prepared = prepared?.ok_or_else(|| error("CAPTURE_INVALID_RECORD"))?;
        // Staging the persona is a separate Hook operation and can fail.
        // Remember eligibility even if the folder changes before delivery.
        prepared.persona_bound = direct_session
            && Host::is_source(&record.source)
            && store.registration.is_none()
            && !matches!(
                persona::binding(&store.paths, &record.directory, selection),
                Ok(None)
            );
        let sequence_path = store.root.join("sequence.json");
        let sequence = store.next_sequence(&sequence_path)?;
        let entry = Entry {
            version: ENTRY_VERSION,
            source: record.source.clone(),
            permission_source,
            id: Uuid::now_v7(),
            sequence,
            created_at: chrono::Utc::now().timestamp_millis(),
            scope,
            prepared,
        };
        if store.encoded_entry(&entry)?.is_none() {
            return Err(error("CAPTURE_CONTENT_TOO_LARGE"));
        }
        let pending = store.root.join("pending");
        // Reserve the order before publishing the event. A crash may leave a
        // gap, but two producers can never reverse accepted conversation events.
        store.write(&sequence_path, &sequence)?;
        store.write(&pending.join(Self::pending_name(&entry)), &entry)?;
        if matches!(record.body, Content::User { .. }) {
            let _ = store.count_queued_prompt(&record.source, &record.session);
        }
        Ok(json!({"status":"queued","stored":false,"captureId":entry.id}))
    }
    fn encoded_entry(&self, entry: &Entry) -> io::Result<Option<Vec<u8>>> {
        let mut bytes = serde_json::to_vec(&Signed {
            payload: entry,
            mac: self.mac(entry)?,
        })?;
        bytes.push(b'\n');
        Ok((bytes.len() as u64 <= RECORD_LIMIT).then_some(bytes))
    }

    fn forget_path(&self, turn: &str) -> PathBuf {
        self.root.join("forget").join(format!("{turn}.json"))
    }

    // Distinguish damaged records from transient filesystem and key failures.
    fn read_forget(&self, path: &Path) -> io::Result<Option<ForgottenTurn>> {
        let record: ForgottenTurn = match self.read(path, RECORD_LIMIT) {
            Ok(record) => record,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        if !is_digest(&record.identity)
            || !is_digest(&record.turn)
            || path.file_stem().and_then(|name| name.to_str()) != Some(record.turn.as_str())
            || (path.extension().is_some_and(|ext| ext == "expired") && !record.inputs.is_empty())
        {
            return Err(RecordError::InvalidFile.into());
        }
        Ok(Some(record))
    }

    fn read_forget_locked(&self, path: &Path) -> io::Result<Option<ForgottenTurn>> {
        match self.read_forget(path) {
            Err(e) if invalid_record(&e) => {
                fs::remove_file(path)?;
                sync_directory(&self.root.join("forget"))?;
                Ok(None)
            }
            result => result,
        }
    }

    fn forgotten_turn(&self, turn: &str) -> io::Result<Option<ForgottenTurn>> {
        let path = self.forget_path(turn);
        match self.read_forget(&path) {
            Err(e) if invalid_record(&e) => {
                let _lock = self.lock()?;
                self.read_forget_locked(&path)
            }
            result => result,
        }
    }

    fn normal_turn_receipt(&self, identity: &str, turn: &str) -> io::Result<TurnReceipt> {
        let path = self
            .root
            .join("receipts")
            .join(turn_receipt_name(identity, turn));
        match self.read::<TurnReceipt>(&path, RECORD_LIMIT) {
            Ok(receipt) if receipt.turn == turn => Ok(receipt),
            Ok(_) => Err(error("CAPTURE_INVALID_RECEIPT")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(TurnReceipt {
                persona_bound: false,
                completed_entries: BTreeMap::new(),
                turn: turn.into(),
                inputs: BTreeMap::new(),
                deliveries: BTreeMap::new(),
            }),
            Err(e) => Err(e),
        }
    }

    pub(crate) fn turn_receipt(&self, prepared: &Prepared) -> io::Result<TurnReceipt> {
        if let Some(record) = self.forgotten_turn(&prepared.turn)? {
            return Ok(TurnReceipt {
                persona_bound: prepared.persona_bound,
                completed_entries: BTreeMap::new(),
                turn: record.turn,
                inputs: record.inputs,
                deliveries: record.deliveries,
            });
        }
        let mut receipt = self.normal_turn_receipt(&prepared.identity, &prepared.turn)?;
        receipt.persona_bound |= prepared.persona_bound;
        Ok(receipt)
    }

    pub(crate) fn work_turn_receipt(&self, entry: &Entry) -> io::Result<TurnReceipt> {
        let mut receipt = self.turn_receipt(&entry.prepared)?;
        if self.registration.is_none() && Host::is_source(&entry.source) && !receipt.persona_bound {
            let _lock = self.lock()?;
            receipt.persona_bound = self.persona_path(&receipt.turn).try_exists()?
                || self.committed_persona(&receipt.turn)?.is_some();
        }
        if receipt.persona_bound {
            let staged = self.root.join(persona_links::STAGED);
            if !staged.try_exists()? {
                platform::ensure_private_directory(&staged)?;
                sync_directory(&self.root)?;
            } else {
                platform::validate_private_directory(&staged)?;
            }
        }
        Ok(receipt)
    }

    fn register_forget(&self, identity: &str, turn: &str, now: i64) -> io::Result<()> {
        let dir = self.root.join("forget");
        platform::ensure_private_directory(&dir)?;
        let receipt = self.normal_turn_receipt(identity, turn)?;
        self.write(
            &self.forget_path(turn),
            &ForgottenTurn {
                identity: identity.into(),
                turn: turn.into(),
                inputs: receipt.inputs,
                deliveries: receipt.deliveries,
                expires_at: now.saturating_add(FORGET_LIFETIME_MS),
                stopped: false,
            },
        )?;
        self.remove_receipt_file(&turn_receipt_name(identity, turn))
    }

    /// Admit a Stop that has no eligible conversation body, including a disabled directory.
    pub fn enqueue_stop_only(&self, source: &str, session: &str, turn: &str) -> io::Result<Value> {
        let skipped = || json!({"status":"skipped", "stored":false});
        if self.urgent_files()?.is_empty()
            && !self.root.join("forget").try_exists()?
            && Self::active(&self.paths)? == self.registration
        {
            return Ok(skipped());
        }
        let keys = capture_keys(&self.keys)?;
        let lock = self.lock()?;
        let current = self.changed_destination()?;
        let turn = keys.digest(&turn_key(source, session, turn));
        Ok(current
            .as_ref()
            .unwrap_or(self)
            .admit_marked_turn(&lock, &keys.session_digest(session), &turn, true)?
            .unwrap_or_else(skipped))
    }

    // Called under queue.lock by both ordinary admission and bodyless Stop admission.
    fn admit_marked_turn(
        &self,
        lock: &File,
        identity: &str,
        turn: &str,
        stop: bool,
    ) -> io::Result<Option<Value>> {
        self.promote_for_turn_locked(lock, turn)?;
        self.existing_mark_locked(identity, turn, stop)
    }

    fn promote_for_turn_locked(&self, lock: &File, turn: &str) -> io::Result<()> {
        // Failed requests remain published. Proceed only if we can rule out
        // a pending request for this turn and destination.
        if let Err(error) = self.promote_urgent_locked(lock)
            && self.urgent_turn(turn)?
        {
            return Err(error);
        }
        Ok(())
    }

    fn existing_mark_locked(
        &self,
        identity: &str,
        turn: &str,
        stop: bool,
    ) -> io::Result<Option<Value>> {
        let path = self.forget_path(turn);
        if let Some(mut record) = self.read_forget_locked(&path)? {
            if record.identity != identity {
                return Err(error("CAPTURE_INVALID_RECEIPT"));
            }
            if stop && !record.stopped {
                record.stopped = true;
                self.write(&path, &record)?;
            }
            let status = if stop { "queued" } else { "skipped" };
            return Ok(Some(
                json!({"status":status,"forgotten":true,"stored":false}),
            ));
        }
        let expired = path.with_extension("expired");
        // Stop can arrive again for the same turn when another Stop hook continues
        // the reply, so only cleanup_old_turns removes this mark.
        if let Some(record) = self.read_forget_locked(&expired)? {
            if record.identity != identity {
                return Err(error("CAPTURE_INVALID_RECEIPT"));
            }
            return Ok(Some(
                json!({"status":"skipped","forgotten":true,"stored":false}),
            ));
        }
        Ok(None)
    }

    pub(crate) fn marked(&self, prepared: &Prepared) -> io::Result<bool> {
        Ok(self.urgent_turn(&prepared.turn)? || self.forgotten_turn(&prepared.turn)?.is_some())
    }

    /// Publish uncertainty before sending. A racing mark either blocks the send
    /// or inherits its delivery ID, even if no acknowledgement ever arrives.
    pub(crate) fn begin_delivery(
        &self,
        prepared: &Prepared,
        delivery: &str,
        now: i64,
    ) -> io::Result<Option<TurnReceipt>> {
        let lock = self.lock()?;
        self.promote_for_turn_locked(&lock, &prepared.turn)?;
        if self
            .read_forget_locked(&self.forget_path(&prepared.turn))?
            .is_some()
        {
            return Ok(None);
        }
        let mut receipt = self.normal_turn_receipt(&prepared.identity, &prepared.turn)?;
        if !receipt.persona_bound {
            let Some(linked) = self.remote_link(&prepared.turn, now)? else {
                return Err(io::ErrorKind::WouldBlock.into());
            };
            receipt.persona_bound = linked;
        }
        receipt.deliveries.entry(delivery.to_owned()).or_insert(now);
        self.write(
            &self
                .root
                .join("receipts")
                .join(prepared.turn_receipt_name()),
            &receipt,
        )?;
        Ok(Some(receipt))
    }

    pub(crate) fn write_turn_receipt(
        &self,
        prepared: &Prepared,
        receipt: &TurnReceipt,
    ) -> io::Result<()> {
        let lock = self.lock();
        // Only the Worker writes staged links. Preserve the lookup even on a
        // Hook lock timeout, or a crash between the receipt and finish_work.
        if self.registration.is_none() && receipt.persona_bound {
            self.stage_work_links(receipt)?;
        }
        let _lock = lock?;
        let path = self.forget_path(&prepared.turn);
        if let Some(mut record) = self.read_forget_locked(&path)? {
            // Hook admission can mark the turn between Core::save and this write.
            record.inputs.extend(&receipt.inputs);
            record.deliveries.extend(receipt.deliveries.clone());
            self.write(&path, &record)
        } else {
            self.write(
                &self
                    .root
                    .join("receipts")
                    .join(prepared.turn_receipt_name()),
                receipt,
            )
        }
    }

    pub(crate) fn expire_deliveries(
        &self,
        now: i64,
        mut forget: impl FnMut(&BTreeMap<Uuid, Uuid>, &BTreeMap<String, i64>) -> io::Result<()>,
    ) -> io::Result<bool> {
        self.expire_forgotten_turns(now, |turn| forget(&turn.inputs, &turn.deliveries))
    }

    pub(crate) fn expire_forgotten_turns(
        &self,
        now: i64,
        mut forget: impl FnMut(&ForgottenTurn) -> io::Result<()>,
    ) -> io::Result<bool> {
        let mut first_error = self.promote_urgent().err();
        let dir = self.root.join("forget");
        let items = match fs::read_dir(&dir) {
            Ok(items) => items,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return first_error.map_or(Ok(false), Err);
            }
            Err(e) => return Err(first_error.unwrap_or(e)),
        };
        if let Err(error) = platform::validate_private_directory(&dir) {
            return Err(first_error.unwrap_or(error));
        }
        let mut armed = false;
        for item in items {
            match item.and_then(|item| self.expire_forget(&item.path(), now, &mut forget)) {
                Ok(waiting) => armed |= waiting,
                Err(e) => {
                    first_error.get_or_insert(e);
                }
            }
        }
        if armed {
            // A failure on another record must not release this turn's idle hold.
            Ok(true)
        } else {
            first_error.map_or(Ok(false), Err)
        }
    }

    fn expire_forget(
        &self,
        path: &Path,
        now: i64,
        forget: &mut impl FnMut(&ForgottenTurn) -> io::Result<()>,
    ) -> io::Result<bool> {
        if path.extension().is_none_or(|ext| ext != "json") {
            return Ok(false);
        }
        let snapshot = match self.read_forget(path) {
            Err(e) if invalid_record(&e) => {
                let _lock = self.lock()?;
                self.read_forget_locked(path)?
            }
            result => result?,
        };
        let Some(snapshot) = snapshot else {
            return Ok(false);
        };
        let active = !snapshot.stopped && now <= snapshot.expires_at;
        let due = !snapshot.inputs.is_empty() || !snapshot.deliveries.is_empty();
        if active && !due {
            return Ok(true);
        }
        if due {
            forget(&snapshot)?;
        }
        // The active mark blocks new admissions for this turn while we inspect earlier events.
        let earlier_pending = !active && self.has_pending_turn(&snapshot)?;
        let _lock = self.lock()?;
        let Some(mut record) = self.read_forget_locked(path)? else {
            return Ok(false);
        };
        record
            .deliveries
            .retain(|id, _| !snapshot.deliveries.contains_key(id));
        record
            .inputs
            .retain(|id, scope| snapshot.inputs.get(id) != Some(scope));
        self.remove_receipt_file(&turn_receipt_name(&record.identity, &record.turn))?;
        // A pre-admitted pending body may still recover or add its deduped input IDs.
        // Until Stop or expiry, the mark keeps refusing the turn's later events.
        if active || !record.inputs.is_empty() || !record.deliveries.is_empty() || earlier_pending {
            if due {
                self.write(path, &record)?;
            }
            return Ok(true);
        }
        if older_than(path, now, TURN_RETENTION_MS)? {
            fs::remove_file(path)?;
            sync_directory(&self.root.join("forget"))?;
        } else {
            if due {
                self.write(path, &record)?;
            }
            fs::rename(path, path.with_extension("expired"))?;
            sync_directory(&self.root.join("forget"))?;
        }
        Ok(false)
    }

    fn has_pending_turn(&self, record: &ForgottenTurn) -> io::Result<bool> {
        for item in fs::read_dir(self.root.join("pending"))? {
            let item = item?;
            let name = item.file_name();
            let name = name.to_string_lossy();
            if name.starts_with(&record.identity) && Self::valid_pending_name(&name) {
                match self.read::<Entry>(&item.path(), RECORD_LIMIT) {
                    Ok(entry) if entry.prepared.turn == record.turn => return Ok(true),
                    Ok(_) => (),
                    Err(e) if invalid_record(&e) || e.kind() == io::ErrorKind::NotFound => (),
                    Err(e) => return Err(e),
                }
            }
        }
        Ok(false)
    }

    fn terminal_receipt(&self, id: Uuid) -> io::Result<Option<TerminalReceipt>> {
        let path = self.root.join("receipts").join(format!("{id}.json"));
        match self.read::<TerminalReceipt>(&path, RECORD_LIMIT + RECEIPT_LIMIT) {
            Ok(value) => {
                if value.capture_id != id.to_string()
                    || !matches!(value.status.as_str(), "stored" | "stopped")
                    || value.stored != (value.status == "stored")
                {
                    return Err(RecordError::InvalidReceipt.into());
                }
                Ok(Some(value))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }
    #[cfg(test)]
    pub(crate) fn next(&self, after: &mut Option<String>) -> io::Result<Option<Entry>> {
        let selected = self.next_with_pending(after.as_deref(), |_| {})?;
        *after = selected.as_ref().map(|item| item.conversation.clone());
        selected.map_or(Ok(None), |item| item.entry)
    }

    pub(crate) fn next_with_pending(
        &self,
        after: Option<&str>,
        observe_pending: impl FnOnce(&HashSet<String>),
    ) -> io::Result<Option<SelectedCapture>> {
        self.initialize()?;
        self.cleanup_orphan_entry_receipts()?;
        let files = self.pending_heads(observe_pending)?;
        // Check after listing so no admission beyond the switch boundary can slip through.
        if !files.is_empty() && self.delivery_paused()? {
            return Ok(None);
        }
        let name = files
            .iter()
            .find(|name| after.is_none_or(|last| &name[..64] > last))
            .or_else(|| files.first());
        Ok(name.map(|name| SelectedCapture {
            conversation: name[..64].to_owned(),
            entry: self.read_pending(name),
        }))
    }

    fn pending_heads(
        &self,
        observe_pending: impl FnOnce(&HashSet<String>),
    ) -> io::Result<Vec<String>> {
        let mut files = fs::read_dir(self.root.join("pending"))?
            .map(|item| item.map(|i| i.file_name().to_string_lossy().into_owned()))
            .collect::<io::Result<Vec<_>>>()?;
        files.retain(|name| Self::valid_pending_name(name));
        files.sort();
        // Only the oldest pending event of each conversation is eligible. A
        // transient failure must not reverse the conversation's source order.
        let mut identities = HashSet::new();
        files.retain(|name| identities.insert(name[..64].to_owned()));
        observe_pending(&identities);
        Ok(files)
    }

    // Only these entries could already have reached Core. Read one body at a time.
    pub(crate) fn pending_for_recovery(&self) -> io::Result<PendingHeads<'_>> {
        self.initialize()?;
        Ok(PendingHeads {
            store: self,
            names: self.pending_heads(|_| {})?,
        })
    }

    // Completion can remove both the pending file and its terminal receipt
    // while the delivery thread is resolving settings.
    pub(crate) fn still_pending(&self, entry: &Entry) -> io::Result<bool> {
        let name = Self::pending_name(entry);
        Ok(self.terminal_receipt(entry.id)?.is_none()
            && self.read_pending_body(&name, entry.id)?.is_some())
    }

    fn read_pending(&self, name: &str) -> io::Result<Option<Entry>> {
        let id = Uuid::parse_str(&name[name.len() - 41..name.len() - 5])
            .map_err(|_| RecordError::InvalidFile)?;
        if self.cleanup_completed(name, id)? {
            return Ok(None);
        }
        self.read_pending_body(name, id)
    }

    fn read_pending_body(&self, name: &str, id: Uuid) -> io::Result<Option<Entry>> {
        let entry: Entry = match self.read(&self.root.join("pending").join(name), RECORD_LIMIT) {
            Ok(entry) => entry,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) if invalid_record(&e) => {
                self.finish_record(name, id, "stopped", Some("CAPTURE_INVALID_RECORD"), None)?;
                return Ok(None);
            }
            Err(e) => return Err(e), // Filesystem/key failures must retain accepted events.
        };
        if entry.version != ENTRY_VERSION || Self::pending_name(&entry) != name {
            self.finish_record(name, id, "stopped", Some("CAPTURE_INVALID_RECORD"), None)?;
            return Ok(None);
        }
        Ok(Some(entry))
    }
    pub(crate) fn pending_session_ids(
        &self,
        scope: memnive_core::ScopeId,
    ) -> io::Result<std::collections::BTreeSet<String>> {
        let pending = self.root.join("pending");
        let entries = match fs::read_dir(&pending) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Default::default()),
            Err(e) => return Err(e),
        };
        platform::validate_private_directory(&self.root)?;
        platform::validate_private_directory(&pending)?;
        let mut sessions = std::collections::BTreeSet::new();
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str().filter(|name| Self::valid_pending_name(name)) else {
                continue;
            };
            let record: Entry = match self.read(&entry.path(), RECORD_LIMIT) {
                Ok(record) => record,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            };
            if record.version != ENTRY_VERSION || Self::pending_name(&record) != name {
                return Err(error("CAPTURE_INVALID_RECORD"));
            }
            let references_scope = match &record.scope {
                Destination::Bound(bound) => bound.id.as_bytes() == scope.as_bytes(),
                Destination::AwaitingSettings(policy) => policy
                    .scopes
                    .iter()
                    .any(|s| s.scope.id.as_bytes() == scope.as_bytes()),
            };
            if references_scope && self.terminal_receipt(record.id)?.is_none() {
                sessions.insert(record.prepared.identity);
            }
        }
        Ok(sessions)
    }

    fn pending_sequence(name: &str) -> Option<u64> {
        let (identity, tail) = name.strip_suffix(".json")?.split_once('-')?;
        let (sequence, id) = tail.split_once('-')?;
        if identity.len() == 64
            && identity.bytes().all(|b| b.is_ascii_hexdigit())
            && sequence.len() == 20
            && id.len() == 36
            && Uuid::parse_str(id).is_ok_and(|uuid| uuid.to_string() == id)
        {
            sequence.parse().ok()
        } else {
            None
        }
    }
    fn valid_pending_name(name: &str) -> bool {
        Self::pending_sequence(name).is_some()
    }
    // Called under queue.lock. Consult pending only when the signed counter needs rebuilding.
    fn next_sequence(&self, path: &Path) -> io::Result<u64> {
        let previous = match self.read::<u64>(path, 1024) {
            Ok(value) if value <= MAX_SEQUENCE => value,
            Err(e) if e.kind() != io::ErrorKind::NotFound && !invalid_record(&e) => return Err(e),
            _ => {
                let mut highest = 0;
                for item in fs::read_dir(self.root.join("pending"))? {
                    if let Some(sequence) =
                        Self::pending_sequence(&item?.file_name().to_string_lossy())
                    {
                        highest = highest.max(sequence);
                    }
                }
                highest
            }
        };
        previous
            .checked_add(1)
            .filter(|&v| v <= MAX_SEQUENCE)
            .ok_or_else(|| error("CAPTURE_SEQUENCE_EXHAUSTED"))
    }
    pub(crate) fn has_pending(&self) -> io::Result<bool> {
        let entries = match fs::read_dir(self.root.join("pending")) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e),
        };
        for item in entries {
            if Self::valid_pending_name(&item?.file_name().to_string_lossy()) {
                return Ok(true);
            }
        }
        Ok(false)
    }
    pub(crate) fn bind_destination(&self, entry: &Entry) -> io::Result<()> {
        let _lock = self.lock()?;
        self.write(
            &self.root.join("pending").join(Self::pending_name(entry)),
            entry,
        )
    }

    pub(crate) fn finish(
        &self,
        entry: &Entry,
        status: &str,
        reason: Option<&str>,
    ) -> io::Result<()> {
        self.finish_record(&Self::pending_name(entry), entry.id, status, reason, None)
    }

    // Carry only IDs across the boundary between a terminal work delivery
    // and a retryable index update. Forget markers can consume the turn receipt.
    pub(crate) fn finish_work(&self, entry: &Entry, turn: &TurnReceipt) -> io::Result<()> {
        let links = (Host::is_source(&entry.source) && self.registration.is_none()).then_some(turn);
        self.finish_record(&Self::pending_name(entry), entry.id, "stored", None, links)
    }
    fn pending_name(entry: &Entry) -> String {
        format!(
            "{}-{:020}-{}.json",
            entry.prepared.identity, entry.sequence, entry.id
        )
    }
    pub(crate) fn discarded(&self) -> io::Result<BTreeMap<String, u64>> {
        match self.read(&self.shared.join("discarded.json"), RECEIPT_LIMIT) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(BTreeMap::new()),
            result => result,
        }
    }

    fn count_discarded(&self, reason: &str, count: u64) -> io::Result<()> {
        let mut counts = match self.discarded() {
            Err(e) if invalid_record(&e) => BTreeMap::new(),
            result => result?,
        };
        let total = counts.entry(reason.into()).or_default();
        *total = total.saturating_add(count);
        self.write(&self.shared.join("discarded.json"), &counts)
    }

    fn finish_record(
        &self,
        name: &str,
        id: Uuid,
        status: &str,
        reason: Option<&str>,
        links: Option<&TurnReceipt>,
    ) -> io::Result<()> {
        let _lock = self.lock()?;
        if self.cleanup_completed_locked(name, id)? {
            return Ok(());
        }
        if let Some(reason) = reason
            && self.registration.is_some()
        {
            self.count_discarded(reason, 1)?;
        }
        let mut value =
            json!({"captureId":id,"status":status,"stored":status=="stored","reason":reason});
        if let Some(receipt) = links {
            value["links"] = json!(receipt);
        }
        self.write(
            &self.root.join("receipts").join(format!("{id}.json")),
            &value,
        )?;
        self.finish_terminal(name, id, links)
    }

    fn finish_terminal(&self, name: &str, id: Uuid, links: Option<&TurnReceipt>) -> io::Result<()> {
        self.remove_pending(name)?;
        if let Some(receipt) = links
            && self.publish_work_links(receipt).is_err()
        {
            // This work delivery is complete. Only the body-free receipt needs retry.
            let _ = crate::worker_logs::append(
                &self.paths.root.join("logs"),
                "warning",
                "PERSONA_LINK_FAILED",
                "The work input was saved. Its persona link will be retried.",
                None,
            );
            return Ok(());
        }
        self.remove_entry_receipt(id)
    }
    fn cleanup_completed(&self, name: &str, id: Uuid) -> io::Result<bool> {
        let _lock = self.lock()?;
        self.cleanup_completed_locked(name, id)
    }
    fn cleanup_completed_locked(&self, name: &str, id: Uuid) -> io::Result<bool> {
        let Some(receipt) = self.terminal_receipt(id)? else {
            return Ok(false);
        };
        // A previous write may have failed its directory sync.
        sync_directory(&self.root.join("receipts"))?;
        self.finish_terminal(name, id, receipt.links.as_ref())?;
        Ok(true)
    }
    fn remove_entry_receipt(&self, id: Uuid) -> io::Result<()> {
        self.remove_receipt_file(&format!("{id}.json"))
    }
    fn remove_receipt_file(&self, name: &str) -> io::Result<()> {
        remove_and_sync(&self.root.join("receipts"), name)
    }
    // Only quarantine under the capture lock, after ruling out transient errors.
    fn quarantine_invalid(&self, path: &Path, code: &str, message: &str) -> io::Result<()> {
        fs::rename(path, path.with_extension("invalid"))?;
        let _ = crate::worker_logs::append(
            &self.paths.root.join("logs"),
            "warning",
            code,
            message,
            None,
        );
        sync_directory(path.parent().expect("capture record directory"))
    }

    fn cleanup_orphan_entry_receipts(&self) -> io::Result<()> {
        let receipts = self.root.join("receipts");
        let mut candidates = HashSet::new();
        for item in fs::read_dir(&receipts)? {
            let name = item?.file_name();
            if let Some(stem) = name.to_str().and_then(|name| name.strip_suffix(".json"))
                && let Ok(id) = Uuid::parse_str(stem)
            {
                candidates.insert(id);
            }
        }
        if candidates.is_empty() {
            return Ok(());
        }
        let _lock = self.lock()?;
        let pending = self.root.join("pending");
        for item in fs::read_dir(&pending)? {
            let name = item?.file_name();
            if let Some(name) = name.to_str()
                && Self::valid_pending_name(name)
                && let Ok(id) = Uuid::parse_str(&name[name.len() - 41..name.len() - 5])
            {
                candidates.remove(&id);
            }
        }
        // A crash may have interrupted the sync after unlinking the body.
        if !candidates.is_empty() {
            sync_directory(&pending)?;
        }
        for id in candidates {
            let receipt = match self.terminal_receipt(id) {
                Ok(Some(receipt)) => receipt,
                Ok(None) => continue,
                Err(e) if invalid_record(&e) => {
                    self.quarantine_invalid(
                        &receipts.join(format!("{id}.json")),
                        "CAPTURE_INVALID_RECEIPT",
                        "An invalid orphaned capture receipt was set aside in capture/receipts.",
                    )?;
                    continue;
                }
                Err(e) => return Err(e),
            };
            if let Some(links) = receipt.links
                && self.publish_work_links(&links).is_err()
            {
                continue;
            }
            self.remove_entry_receipt(id)?;
        }
        Ok(())
    }
    fn remove_pending(&self, name: &str) -> io::Result<()> {
        remove_and_sync(&self.root.join("pending"), name)
    }

    pub(crate) fn sign_policy(&self, path: &Path, policy: &Policy) -> io::Result<()> {
        self.write(path, policy)
    }

    pub(crate) fn stage_policy(&self, registration: &str, policy: &Policy) -> io::Result<()> {
        let _lock = self.lock()?;
        self.write(&self.policy_path(Some(registration)), policy)
    }

    /// Only damaged records in the inactive queue are repaired on going online.
    pub fn upstream_pending(
        paths: &PlatformPaths,
        settings: &crate::WorkerSettings,
    ) -> io::Result<Option<Pending>> {
        match Self::upstream(paths, settings)?.pending() {
            Ok(pending) => Ok(Some(pending)),
            Err(error) if !settings.is_client() && invalid_record(&error) => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub fn pending_forgets(&self) -> io::Result<u64> {
        Ok(self.pending_urgent_forgets()?
            + self.pending_turns()?.len() as u64
            + self.pending_persona_forgets()?)
    }

    fn pending_turns(&self) -> io::Result<HashSet<String>> {
        let mut forget = HashSet::new();
        let dir = self.root.join("forget");
        if dir.try_exists()? {
            platform::validate_private_directory(&dir)?;
            for item in fs::read_dir(dir)? {
                let path = item?.path();
                if path.extension().is_some_and(|ext| ext == "json")
                    && let Some(record) = self.read_forget(&path)?
                    && (!record.inputs.is_empty() || !record.deliveries.is_empty())
                {
                    forget.insert(record.turn);
                }
            }
        }
        Ok(forget)
    }

    /// Homes that never used a relay keep the original status shape.
    pub fn ingestion(&self) -> io::Result<Value> {
        let mut counts = self.pending_counts()?;
        let discarded = self.discarded()?;
        if !discarded.is_empty() || self.registration.is_some() {
            counts["pendingForgetCount"] = json!(self.pending_forgets()?);
            counts["discarded"] = json!(discarded);
        }
        Ok(counts)
    }

    /// Count pending capture files and their bytes without reading their contents.
    pub fn pending_counts(&self) -> io::Result<Value> {
        let (mut pending, mut bytes, _) = self.outbox_counts()?;
        let entries = match fs::read_dir(self.root.join("pending")) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Ok(json!({"pendingCount":pending,"pendingBytes":bytes}));
            }
            Err(e) => return Err(e),
        };
        for item in entries {
            let item = item?;
            if !Self::valid_pending_name(&item.file_name().to_string_lossy()) {
                continue;
            }
            match item.metadata() {
                Ok(metadata) if metadata.is_file() => {
                    pending += 1;
                    bytes = bytes.saturating_add(metadata.len());
                }
                Ok(_) => (),
                // The Worker may have drained this entry since read_dir.
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                Err(e) => return Err(e),
            }
        }
        Ok(json!({"pendingCount":pending,"pendingBytes":bytes}))
    }
}
fn read_json<T: DeserializeOwned>(file: File, limit: u64) -> io::Result<T> {
    serde_json::from_slice(&read_bytes(file, limit)?).map_err(|_| RecordError::InvalidFile.into())
}

fn read_bytes(file: File, limit: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(RecordError::FileTooLarge.into());
    }
    Ok(bytes)
}

fn persist_json(path: &Path, record: &impl Serialize) -> io::Result<()> {
    let directory = path.parent().expect("capture file has a parent directory");
    let mut temporary = tempfile::Builder::new()
        .prefix(".capture-")
        .suffix(".tmp")
        .tempfile_in(platform::long_path(directory)?)?;
    platform::open_private_file(temporary.path(), false)?;
    serde_json::to_writer(temporary.as_file_mut(), record)?;
    temporary.as_file_mut().write_all(b"\n")?;
    temporary.as_file().sync_all()?;
    let target = platform::long_path(path)?;
    #[cfg(windows)]
    {
        const RETRIES: usize = 20;
        const RETRY_DELAY: Duration = Duration::from_millis(5);
        let mut attempt = 0;
        loop {
            match temporary.persist(&target) {
                Ok(_) => break,
                Err(err)
                    if attempt < RETRIES && matches!(err.error.raw_os_error(), Some(5 | 32)) =>
                {
                    temporary = err.file;
                    attempt += 1;
                    std::thread::sleep(RETRY_DELAY);
                }
                Err(err) => return Err(err.error),
            }
        }
    }
    #[cfg(not(windows))]
    temporary.persist(&target).map_err(|e| e.error)?;
    sync_directory(directory)
}

fn remove_and_sync(directory: &Path, name: &str) -> io::Result<()> {
    match fs::remove_file(directory.join(name)) {
        Ok(()) => (),
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(e) => return Err(e),
    }
    sync_directory(directory)
}

#[cfg(test)]
#[path = "capture_tests.rs"]
mod tests;

#[cfg(test)]
mod queue_tests {
    use super::*;

    fn sample_record(home: &Path, body: Content) -> Record {
        Record {
            source: "codex".into(),
            session: "session".into(),
            turn: "turn".into(),
            directory: home.to_str().unwrap().into(),
            body,
        }
    }

    fn forget_fixture(home: &Path) -> (Store, Prepared) {
        let store = Store::for_home(home).unwrap();
        store.keys.ensure_base_keys().unwrap();
        store
            .publish(&Policy {
                persona_generation: None,
                scopes: vec![PolicyScope {
                    allow_capture: true,
                    scope: Scope {
                        id: uuid::Uuid::now_v7(),
                        name: "other".into(),
                        epoch: "other".into(),
                    },
                }],
            })
            .unwrap();
        let record = sample_record(
            home,
            Content::User {
                content: "first".into(),
            },
        );
        let prepared = prepare(&store.keys, "connection", &record.directory, &record).unwrap();
        (store, prepared)
    }

    fn switch_fixture(home: &Path) -> (Store, Store, crate::WorkerSettings, Prepared) {
        let (local, prepared) = forget_fixture(home);
        let online: crate::WorkerSettings = serde_json::from_value(json!({
            "schemaVersion": 1,
            "upstream": {
                "host": "127.0.0.1", "port": 1,
                "registrationId": Uuid::now_v7(), "token": "a".repeat(64)
            }
        }))
        .unwrap();
        let remote = Store::upstream(&local.paths, &online).unwrap();
        local
            .stage_policy(online.registration().unwrap(), &local.policy().unwrap())
            .unwrap();
        crate::WorkerSettings::replace(&local.paths, Some(&online.offline())).unwrap();
        (local, remote, online, prepared)
    }

    #[test]
    fn offline_urgent_forget_blocks_work_moved_online_before_publication() {
        let home = tempfile::tempdir().unwrap();
        let (local, remote, online, prepared) = switch_fixture(home.path());
        let snapshot = local.prepare_switch().unwrap();
        local
            .enqueue_deferred_codex(&sample_record(
                home.path(),
                Content::User {
                    content: "prompt".into(),
                },
            ))
            .unwrap();
        // The Hook binds its fallback before waiting for the switch's lock.
        let destination = local.urgent_destination().unwrap();
        local
            .change_destination(&online.offline(), Some(&online), &snapshot, false)
            .unwrap();
        drop(snapshot);
        let moved = remote.next(&mut None).unwrap().unwrap();
        assert_eq!(moved.prepared.turn, prepared.turn);
        local
            .publish_urgent(
                destination,
                prepared.identity,
                prepared.turn.clone(),
                &sample_record(home.path(), Content::ForgetTurn),
                &PersonaSelection::Inherit,
            )
            .unwrap();
        assert!(
            remote
                .begin_delivery(&moved.prepared, "send", 0)
                .unwrap()
                .is_none()
        );
        assert!(local.forget_path(&prepared.turn).is_file());
        assert!(remote.forget_path(&prepared.turn).is_file());
        assert!(local.urgent_files().unwrap().is_empty());
    }

    #[test]
    fn damaged_receipt_only_gates_its_urgent_turn() {
        let home = tempfile::tempdir().unwrap();
        let (store, blocked) = forget_fixture(home.path());
        let receipt = store
            .root
            .join("receipts")
            .join(blocked.turn_receipt_name());
        platform::config::write_secure(&receipt, b"{").unwrap();
        store
            .publish_urgent(
                store.urgent_destination().unwrap(),
                blocked.identity.clone(),
                blocked.turn.clone(),
                &sample_record(home.path(), Content::ForgetTurn),
                &PersonaSelection::Inherit,
            )
            .unwrap();
        assert!(store.prepare_switch().is_err());
        assert!(store.enqueue_stop_only("codex", "session", "turn").is_err());
        assert!(store.begin_delivery(&blocked, "blocked", 0).is_err());
        let mut other = sample_record(
            home.path(),
            Content::User {
                content: "other".into(),
            },
        );
        other.turn = "other".into();
        store.enqueue_deferred_codex(&other).unwrap();
        let entry = store.next(&mut None).unwrap().unwrap();
        assert_ne!(entry.prepared.turn, blocked.turn);
        assert!(
            store
                .begin_delivery(&entry.prepared, "allowed", 0)
                .unwrap()
                .is_some()
        );
        assert!(store.urgent_turn(&blocked.turn).unwrap());
        fs::remove_file(receipt).unwrap();
        assert!(
            store
                .begin_delivery(&blocked, "retry", 0)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn an_answer_after_the_pause_follows_the_switch_even_with_a_saved_prompt() {
        let home = tempfile::tempdir().unwrap();
        let (local, remote, online, prepared) = switch_fixture(home.path());
        let mut receipt = local.turn_receipt(&prepared).unwrap();
        receipt.inputs.insert(Uuid::now_v7(), Uuid::now_v7());
        local.write_turn_receipt(&prepared, &receipt).unwrap();
        let snapshot = local.prepare_switch().unwrap();
        local
            .enqueue_deferred_codex(&sample_record(
                home.path(),
                Content::Assistant {
                    content: "answer".into(),
                },
            ))
            .unwrap();
        assert!(
            local
                .change_destination(&online.offline(), Some(&online), &snapshot, false)
                .unwrap()
                .empty()
        );
        assert!(!local.has_pending().unwrap());
        assert_eq!(
            remote.next(&mut None).unwrap().unwrap().prepared.turn,
            prepared.turn
        );
    }

    #[test]
    fn a_destination_forget_blocks_the_answer_even_after_expiry() {
        for expired in [false, true] {
            let home = tempfile::tempdir().unwrap();
            let (local, remote, online, prepared) = switch_fixture(home.path());
            crate::WorkerSettings::replace(&local.paths, Some(&online)).unwrap();
            remote
                .enqueue_deferred_codex(&sample_record(home.path(), Content::ForgetTurn))
                .unwrap();
            if expired {
                remote
                    .enqueue_stop_only("codex", "session", "turn")
                    .unwrap();
                remote
                    .expire_forgotten_turns(chrono::Utc::now().timestamp_millis(), |_| Ok(()))
                    .unwrap();
            }
            crate::WorkerSettings::replace(&local.paths, Some(&online.offline())).unwrap();
            let snapshot = local.prepare_switch().unwrap();
            local
                .enqueue_deferred_codex(&sample_record(
                    home.path(),
                    Content::Assistant {
                        content: "answer".into(),
                    },
                ))
                .unwrap();
            let left = local
                .change_destination(&online.offline(), Some(&online), &snapshot, false)
                .unwrap();
            assert_eq!(left.captures, 1);
            assert!(local.has_pending().unwrap());
            assert!(!remote.has_pending().unwrap());
            let ext = if expired { "expired" } else { "json" };
            assert!(
                remote
                    .forget_path(&prepared.turn)
                    .with_extension(ext)
                    .exists()
            );
            assert!(
                !local
                    .forget_path(&prepared.turn)
                    .with_extension(ext)
                    .exists()
            );
        }
    }

    #[test]
    fn leave_requires_fresh_consent_when_a_different_forget_replaces_a_stopped_turn() {
        let home = tempfile::tempdir().unwrap();
        let (_, remote, online, mut prepared) = switch_fixture(home.path());
        crate::WorkerSettings::replace(&remote.paths, Some(&online)).unwrap();
        let mut record = sample_record(home.path(), Content::ForgetTurn);
        remote
            .begin_delivery(&prepared, "first", 0)
            .unwrap()
            .unwrap();
        remote.enqueue_deferred_codex(&record).unwrap();
        let snapshot = remote.prepare_switch().unwrap();
        let now = chrono::Utc::now().timestamp_millis();
        remote.expire_deliveries(now, |_, _| Ok(())).unwrap();
        remote.acknowledge_remote(&prepared.turn, true).unwrap();
        assert!(remote.pending().unwrap().empty());
        record.turn = "second".into();
        prepared.turn = capture_keys(&remote.keys).unwrap().digest(&turn_key(
            &record.source,
            &record.session,
            &record.turn,
        ));
        remote
            .begin_delivery(&prepared, "second", 0)
            .unwrap()
            .unwrap();
        remote.enqueue_deferred_codex(&record).unwrap();
        assert_eq!(remote.pending().unwrap(), snapshot.pending);
        assert!(
            remote
                .change_destination(&online, None, &snapshot, true)
                .is_err()
        );
        assert!(crate::WorkerSettings::read(&remote.paths).unwrap() == Some(online.clone()));
        drop(snapshot);
        let confirmed = remote.prepare_switch().unwrap();
        assert_eq!(
            remote
                .change_destination(&online, None, &confirmed, true)
                .unwrap()
                .forgets,
            2
        );
    }

    #[test]
    fn leave_requires_fresh_consent_for_a_capture_that_replaces_a_delivered_one() {
        let home = tempfile::tempdir().unwrap();
        let (_, remote, online, _) = switch_fixture(home.path());
        crate::WorkerSettings::replace(&remote.paths, Some(&online)).unwrap();
        let mut record = sample_record(
            home.path(),
            Content::User {
                content: "shown".into(),
            },
        );
        remote.enqueue_deferred_codex(&record).unwrap();
        // The pause stops new deliveries, not the one already being sent.
        let entry = remote.next(&mut None).unwrap().unwrap();
        let shown = remote.prepare_switch().unwrap();
        remote.finish(&entry, "stored", None).unwrap();
        record.turn = "late".into();
        remote.enqueue_deferred_codex(&record).unwrap();
        assert_eq!(remote.pending().unwrap(), shown.pending);
        assert!(
            remote
                .change_destination(&online, None, &shown, true)
                .is_err()
        );
        assert!(remote.has_pending().unwrap());
        drop(shown);
        let confirmed = remote.prepare_switch().unwrap();
        let left = remote
            .change_destination(&online, None, &confirmed, true)
            .unwrap();
        assert_eq!(left.captures, 1);
    }

    #[test]
    fn switch_keeps_only_scopes_enabled_at_admission_and_destination() {
        let home = tempfile::tempdir().unwrap();
        let (local, remote, online, _) = switch_fixture(home.path());
        let scope = |name: &str, allow_capture| PolicyScope {
            scope: Scope {
                id: Uuid::now_v7(),
                name: name.into(),
                epoch: Uuid::new_v4().to_string(),
            },
            allow_capture,
        };
        local
            .publish(&Policy {
                persona_generation: None,
                scopes: vec![scope("a", true), scope("b", false)],
            })
            .unwrap();
        let a = scope("a", true);
        local
            .stage_policy(
                online.registration().unwrap(),
                &Policy {
                    persona_generation: Some(Uuid::new_v4()),
                    scopes: vec![a.clone(), scope("b", true), scope("new", true)],
                },
            )
            .unwrap();
        let snapshot = local.prepare_switch().unwrap();
        local
            .enqueue_deferred_codex(&sample_record(
                home.path(),
                Content::User {
                    content: "prompt".into(),
                },
            ))
            .unwrap();
        local
            .change_destination(&online.offline(), Some(&online), &snapshot, false)
            .unwrap();
        drop(snapshot);
        let moved = remote.next(&mut None).unwrap().unwrap();
        let Destination::AwaitingSettings(policy) = moved.scope else {
            panic!("settings still unavailable")
        };
        assert!(policy.scopes == [a]);
        assert!(policy.persona_generation.is_none());
    }

    #[test]
    fn switch_moves_a_burst_in_order() {
        let home = tempfile::tempdir().unwrap();
        let (local, remote, online, _) = switch_fixture(home.path());
        let snapshot = local.prepare_switch().unwrap();
        let mut ids = Vec::new();
        for i in 0..200 {
            let mut record = sample_record(
                home.path(),
                Content::User {
                    content: i.to_string(),
                },
            );
            record.turn = i.to_string();
            ids.push(local.enqueue_deferred_codex(&record).unwrap()["captureId"].clone());
        }
        let start = std::time::Instant::now();
        let left = local
            .change_destination(&online.offline(), Some(&online), &snapshot, false)
            .unwrap();
        let elapsed = start.elapsed();
        eprintln!("change_destination (200 captures): {elapsed:?}");
        // Keep the Hook timeout invariant enforced on Unix. On Windows CI,
        // 200 per-file sync_all() calls already exceed 3s even in serial debug runs.
        #[cfg(not(windows))]
        assert!(elapsed < LOCK_TIMEOUT, "{elapsed:?}");
        assert!(left.empty());
        assert!(!local.has_pending().unwrap());
        assert_eq!(remote.pending().unwrap().captures, 200);
        let mut paths = fs::read_dir(remote.root.join("pending"))
            .unwrap()
            .map(|item| item.unwrap().path())
            .collect::<Vec<_>>();
        paths.sort();
        for (path, id) in paths.iter().zip(ids) {
            let entry: Entry = remote.read(path, RECORD_LIMIT).unwrap();
            assert_eq!(json!(entry.id), id);
        }
        local
            .enqueue_deferred_codex(&sample_record(
                home.path(),
                Content::Assistant {
                    content: "next".into(),
                },
            ))
            .unwrap();
        assert_eq!(remote.pending().unwrap().captures, 201);
    }

    #[test]
    fn urgent_forget_promotion_preserves_active_links_and_expired_markers() {
        let home = tempfile::tempdir().unwrap();
        let (store, prepared) = forget_fixture(home.path());
        let mut receipt = store.turn_receipt(&prepared).unwrap();
        receipt.inputs.insert(Uuid::now_v7(), Uuid::now_v7());
        receipt.deliveries.insert("sent".into(), 123);
        store.write_turn_receipt(&prepared, &receipt).unwrap();
        let record = sample_record(home.path(), Content::ForgetTurn);
        store.enqueue_deferred_codex(&record).unwrap();
        let active = store.forget_path(&prepared.turn);
        for path in [active.clone(), active.with_extension("expired")] {
            let before = fs::read(&path).unwrap();
            let lock = store.lock().unwrap();
            platform::ensure_private_directory(&store.paths.bundle_replacement()).unwrap();
            store.enqueue_deferred_codex(&record).unwrap();
            fs::remove_dir(store.paths.bundle_replacement()).unwrap();
            store.promote_urgent_locked(&lock).unwrap();
            store.promote_urgent_locked(&lock).unwrap();
            assert_eq!(fs::read(&path).unwrap(), before);
            drop(lock);
            if path == active {
                store.enqueue_stop_only("codex", "session", "turn").unwrap();
                store
                    .expire_deliveries(124, |inputs, deliveries| {
                        assert_eq!(inputs, &receipt.inputs);
                        assert_eq!(deliveries, &receipt.deliveries);
                        Ok(())
                    })
                    .unwrap();
            }
        }
        assert!(!active.exists());
    }

    fn age_past_retention(path: &Path) {
        let old = std::time::SystemTime::now() - Duration::from_secs(25 * 3600);
        File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(old))
            .unwrap();
    }

    #[test]
    fn switching_workers_counts_bodies_and_forget_marks_without_draining_them() {
        let home = tempfile::tempdir().unwrap();
        let (store, prepared) = forget_fixture(home.path());
        // A mark that only waits for Stop leaves nothing to deliver.
        let mut waiting = sample_record(home.path(), Content::ForgetTurn);
        waiting.turn = "waiting".into();
        store.enqueue_deferred_codex(&waiting).unwrap();
        assert!(store.prepare_switch().unwrap().pending.empty());
        store.begin_delivery(&prepared, "sent", 0).unwrap().unwrap();
        for body in [
            Content::User {
                content: "pending".into(),
            },
            Content::ForgetTurn,
        ] {
            store
                .enqueue_deferred_codex(&sample_record(home.path(), body))
                .unwrap();
        }
        for _ in 0..2 {
            assert_eq!(
                store.prepare_switch().unwrap().pending,
                Pending {
                    captures: 1,
                    forgets: 1
                }
            );
        }
    }

    #[test]
    fn forget_admission_suppresses_both_speakers_without_reserving_another_sequence() {
        let home = tempfile::tempdir().unwrap();
        let (store, prepared) = forget_fixture(home.path());
        let send = |body| {
            store
                .enqueue_deferred_codex(&sample_record(home.path(), body))
                .unwrap()
        };
        let first = send(Content::User {
            content: "already pending".into(),
        });
        let seq_path = store.root.join("sequence.json");
        let previous = fs::read(&seq_path).unwrap();
        assert_eq!(
            send(Content::ForgetTurn),
            json!({"status":"queued","stored":false})
        );
        assert_eq!(
            send(Content::User {
                content: "suppressed".into()
            })["status"],
            "skipped"
        );
        assert_eq!(
            send(Content::Assistant {
                content: "also suppressed".into()
            })["status"],
            "queued"
        );
        assert_eq!(fs::read(seq_path).unwrap(), previous);
        assert_eq!(store.pending_counts().unwrap()["pendingCount"], 1);
        let pending = store
            .next_with_pending(None, |_| {})
            .unwrap()
            .unwrap()
            .entry
            .unwrap()
            .unwrap();
        assert_eq!(pending.id.to_string(), first["captureId"]);
        let path = store.forget_path(&prepared.turn);
        assert!(store.read_forget(&path).unwrap().unwrap().stopped);
        let now = chrono::Utc::now().timestamp_millis();
        let mut receipt = store.turn_receipt(&prepared).unwrap();
        for _ in 0..2 {
            receipt.inputs.insert(Uuid::now_v7(), Uuid::now_v7());
        }
        store.write_turn_receipt(&prepared, &receipt).unwrap();
        assert!(
            store
                .expire_forgotten_turns(now, |_| Err(io::ErrorKind::Interrupted.into()))
                .is_err()
        );
        let mut calls = 0;
        assert!(
            store
                .expire_forgotten_turns(now, |turn| {
                    assert_eq!(turn.inputs, receipt.inputs);
                    calls += 1;
                    Ok(())
                })
                .unwrap()
        );
        assert_eq!(calls, 1);
        assert!(path.exists(), "the pending save still can recover IDs");
        let mut recovered = store.turn_receipt(&prepared).unwrap();
        assert!(recovered.inputs.is_empty());
        recovered.inputs.insert(Uuid::now_v7(), Uuid::now_v7());
        store.write_turn_receipt(&prepared, &recovered).unwrap();
        store.finish(&pending, "stored", None).unwrap();
        assert!(
            !store
                .expire_forgotten_turns(now, |turn| {
                    assert_eq!(turn.inputs, recovered.inputs);
                    Ok(())
                })
                .unwrap()
        );
        let repeated_stop = send(Content::Assistant {
            content: "repeated stop".into(),
        });
        assert_eq!(repeated_stop["forgotten"], true);
        assert_eq!(store.pending_counts().unwrap()["pendingCount"], 0);
        assert!(!path.exists(), "a completed Stop moves the mark to expired");
    }

    #[test]
    fn expiry_avoids_reloading_cleaned_files_and_recognizes_a_late_stop() {
        let home = tempfile::tempdir().unwrap();
        let (store, prepared) = forget_fixture(home.path());
        let now = chrono::Utc::now().timestamp_millis();
        store
            .register_forget(&prepared.identity, &prepared.turn, now)
            .unwrap();
        assert!(
            store
                .expire_forgotten_turns(now, |_| panic!("not due"))
                .unwrap()
        );
        assert!(
            !store
                .expire_forgotten_turns(now + FORGET_LIFETIME_MS + 1, |_| Ok(()))
                .unwrap()
        );
        let path = store.forget_path(&prepared.turn).with_extension("expired");
        assert!(path.exists());
        for _ in 0..2 {
            assert_eq!(
                store.enqueue_stop_only("codex", "session", "turn").unwrap()["forgotten"],
                true
            );
        }
        // Active polling does not attempt to read the contents of retired paths.
        fs::remove_file(&path).unwrap();
        platform::ensure_private_directory(&path).unwrap();
        assert!(
            !store
                .expire_forgotten_turns(now, |_| panic!("already cleaned"))
                .unwrap()
        );
    }

    #[test]
    fn startup_and_live_retention_reclaim_old_receipts_and_expired_marks() {
        let home = tempfile::tempdir().unwrap();
        let (store, prepared) = forget_fixture(home.path());
        let now = chrono::Utc::now().timestamp_millis();
        for startup in [true, false] {
            let receipt = store.turn_receipt(&prepared).unwrap();
            store.write_turn_receipt(&prepared, &receipt).unwrap();
            let receipt_path = store
                .root
                .join("receipts")
                .join(prepared.turn_receipt_name());
            let producer = store.lock().unwrap();
            store.cleanup_old_turns(now).unwrap();
            assert!(receipt_path.exists());
            drop(producer);
            age_past_retention(&receipt_path);
            let expired = store.forget_path(&prepared.turn).with_extension("expired");
            platform::ensure_private_directory(expired.parent().unwrap()).unwrap();
            platform::open_private_file(&expired, true).unwrap();
            age_past_retention(&expired);
            if startup {
                store.cleanup_on_startup().unwrap();
            } else {
                store.cleanup_old_turns(now).unwrap();
            }
            assert!(!receipt_path.exists());
            assert!(!expired.exists());
        }
        let mut receipt = store.turn_receipt(&prepared).unwrap();
        receipt.inputs.insert(Uuid::now_v7(), Uuid::now_v7());
        store.write_turn_receipt(&prepared, &receipt).unwrap();
        store
            .register_forget(
                &prepared.identity,
                &prepared.turn,
                now - TURN_RETENTION_MS - 1,
            )
            .unwrap();
        let path = store.forget_path(&prepared.turn);
        age_past_retention(&path);
        store.cleanup_on_startup().unwrap();
        store.cleanup_old_turns(now).unwrap();
        assert!(path.exists());
        assert!(
            !store
                .expire_forgotten_turns(now, |turn| {
                    assert_eq!(turn.inputs, receipt.inputs);
                    Ok(())
                })
                .unwrap()
        );
        assert!(!path.exists());
        assert!(!path.with_extension("expired").exists());
    }

    #[test]
    fn corrupt_forget_record_is_removed_without_blocking_another_expired_turn() {
        let home = tempfile::tempdir().unwrap();
        let (store, prepared) = forget_fixture(home.path());
        let now = chrono::Utc::now().timestamp_millis();
        store
            .register_forget(
                &prepared.identity,
                &prepared.turn,
                now - FORGET_LIFETIME_MS - 1,
            )
            .unwrap();
        let damaged = store.forget_path(&"b".repeat(64));
        platform::open_private_file(&damaged, true)
            .unwrap()
            .write_all(b"{")
            .unwrap();
        assert!(!store.expire_forgotten_turns(now, |_| Ok(())).unwrap());
        assert!(!damaged.exists());
        assert!(
            store
                .forget_path(&prepared.turn)
                .with_extension("expired")
                .exists()
        );
    }

    #[test]
    fn a_waiting_forget_keeps_its_idle_hold_when_another_record_is_unreadable() {
        let home = tempfile::tempdir().unwrap();
        let (store, prepared) = forget_fixture(home.path());
        let now = chrono::Utc::now().timestamp_millis();
        store
            .register_forget(&prepared.identity, &prepared.turn, now)
            .unwrap();
        platform::ensure_private_directory(&store.forget_path(&"b".repeat(64))).unwrap();
        assert!(store.expire_forgotten_turns(now, |_| Ok(())).unwrap());
        assert!(
            store
                .expire_forgotten_turns(now + FORGET_LIFETIME_MS + 1, |_| Ok(()))
                .is_err()
        );
        assert!(
            store
                .forget_path(&prepared.turn)
                .with_extension("expired")
                .exists()
        );
    }

    #[test]
    fn lock_waits_for_a_slow_writer_and_only_startup_removes_temporary_files() {
        let home = tempfile::tempdir().unwrap();
        let store = Store::for_home(home.path()).unwrap();
        let lock = store.lock().unwrap();
        platform::ensure_private_directory(&store.root.join("forget")).unwrap();
        let directories = [
            store.root.clone(),
            store.root.join("pending"),
            store.root.join("receipts"),
            store.root.join("forget"),
        ];
        for dir in &directories {
            fs::write(dir.join(".capture-interrupted.tmp"), []).unwrap();
            fs::write(dir.join("other.tmp"), []).unwrap();
        }
        std::thread::scope(|scope| {
            let (started, wait) = std::sync::mpsc::channel();
            let store = &store;
            let waiter = scope.spawn(move || {
                started.send(()).unwrap();
                store.lock().unwrap()
            });
            wait.recv().unwrap();
            std::thread::sleep(Duration::from_millis(400));
            drop(lock);
            drop(waiter.join().unwrap());
        });
        assert!(
            directories
                .iter()
                .all(|dir| dir.join(".capture-interrupted.tmp").exists())
        );
        store.cleanup_on_startup().unwrap();
        for dir in directories {
            assert!(!dir.join(".capture-interrupted.tmp").exists());
            assert!(dir.join("other.tmp").exists());
        }
    }

    #[test]
    fn damaged_sequence_resumes_after_the_largest_pending_sequence() {
        let home = tempfile::tempdir().unwrap();
        let store = Store::for_home(home.path()).unwrap();
        store.keys.ensure_base_keys().unwrap();
        let scope = Scope {
            id: Uuid::now_v7(),
            name: "log".into(),
            epoch: "epoch".into(),
        };
        store
            .publish(&Policy {
                persona_generation: None,
                scopes: vec![PolicyScope {
                    scope,
                    allow_capture: true,
                }],
            })
            .unwrap();
        let hello =
            json!({"memoryAccess":{"readScopes":["log"],"writeScopes":[],"captureScope":"log"}});
        let enqueue = |session: &str| {
            let record = Record {
                source: "codex".into(),
                session: session.into(),
                directory: home.path().to_str().unwrap().into(),
                turn: "turn".into(),
                body: Content::User {
                    content: "text".into(),
                },
            };
            store.enqueue(PermissionSource::DirectoryConfig, &hello, &record)
        };
        let path = store.root.join("sequence.json");
        store.write(&path, &39_u64).unwrap();
        enqueue("session A").unwrap();
        enqueue("session B").unwrap();
        fs::write(store.root.join("pending/unrelated-9999.json"), []).unwrap();
        fs::write(&path, br#"{"mac":"wrong","payload":3}"#).unwrap();
        enqueue("session A").unwrap();
        assert_eq!(store.read::<u64>(&path, 1024).unwrap(), 42);
        store.write(&path, &json!({"counter":1})).unwrap();
        enqueue("session B").unwrap();
        assert_eq!(store.read::<u64>(&path, 1024).unwrap(), 43);
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        assert!(enqueue("session A").is_err());
        assert_eq!(store.pending_counts().unwrap()["pendingCount"], 4);
    }

    #[test]
    fn capture_and_history_share_the_session_digest_across_connections() {
        let home = tempfile::tempdir().unwrap();
        let store = Store::for_home(home.path()).unwrap();
        store.keys.ensure_base_keys().unwrap();
        let keys = Keys {
            fingerprint: store.keys.read(FINGERPRINT_KEY).unwrap().unwrap(),
            redaction: store.keys.read(REDACTION_KEY).unwrap().unwrap(),
        };
        let record = Record {
            source: "codex".into(),
            session: "session".into(),
            directory: home.path().to_str().unwrap().into(),
            turn: "turn".into(),
            body: Content::Assistant {
                content: "left\0right".into(),
            },
        };
        let history = chunks::prepare(
            &keys,
            "codex",
            "session",
            "turn",
            "assistant",
            "left\u{fffd}right",
        );
        for connection in ["directory-a", "named-connection"] {
            let capture = prepare(&store.keys, connection, &record.directory, &record).unwrap();
            assert_eq!(capture.identity, history[0].session);
            let chunks = capture.body.chunks;
            assert_eq!(chunks[0].session, history[0].session);
            assert_eq!(chunks[0].event, history[0].event);
            assert_eq!(chunks[0].content, "left\u{fffd}right");
        }
        assert_ne!(keys.session_digest("other session"), history[0].session);
    }
}
