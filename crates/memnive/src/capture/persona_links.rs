//! The Worker updates the SQLite index under the capture lock.
//! The Hook only checks for a previous commit, using a read-only connection.
use super::{RECORD_LIMIT, Store, TurnReceipt, error, is_digest, persona::utterance_key};
use crate::platform;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
};
use uuid::Uuid;

pub(super) const STAGED: &str = "persona-linking";
const INDEX: &str = "persona-links.v1.sqlite";
const SCHEMA_VERSION: i64 = 2;

pub(crate) fn checked_schema_version(db: &Connection) -> io::Result<i64> {
    let version = db
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(io::Error::other)?;
    if !(0..=SCHEMA_VERSION).contains(&version) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Unsupported persona links schema version",
        ));
    }
    Ok(version)
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Destination {
    Unstaged,
    Suppressed(String),
    Pending(String),
    Committed(String),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct PersonaTurn {
    pub turn: String,
    pub destination: Destination,
    pub utterance_key: String,
    pub started: bool,
    pub queued: bool,
}

pub(crate) struct HttpReceipt {
    pub fingerprint: String,
    pub occurred_at: i64,
    pub context_supplied: bool,
    pub captured: bool,
}

/// The index and signed pending pairs retain the SDK's Notes Scope UUID.
/// Only identifiers crossing the Worker boundary change on each restore.
#[derive(Clone, Copy)]
pub(crate) struct RestoreEpoch(pub Option<Uuid>);

impl RestoreEpoch {
    pub(crate) fn generation(self, notes: Uuid) -> Uuid {
        self.0.map_or(notes, |epoch| {
            derived_uuid("persona-generation", epoch, notes, "")
        })
    }

    fn ticket(self, notes: Uuid, key: &str) -> Option<Uuid> {
        self.0
            .map(|epoch| derived_uuid("persona-ticket", epoch, notes, key))
    }
}

fn derived_uuid(domain: &str, epoch: Uuid, notes: Uuid, key: &str) -> Uuid {
    let digest = Sha256::new()
        .chain_update(domain)
        .chain_update(epoch.as_bytes())
        .chain_update(notes.as_bytes())
        .chain_update(key)
        .finalize();
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&digest[..16]);
    uuid::Builder::from_custom_bytes(bytes).into_uuid()
}

pub(crate) enum TicketStatus {
    Unknown,
    Stale,
    Issued {
        turn: String,
        persona_id: String,
        generation: Uuid,
        session: String,
    },
}

pub(crate) struct RemoteIssue {
    pub ticket: String,
    pub persona_id: String,
    pub generation: Uuid,
    pub session: String,
}

fn committed(db: &Connection, key: &str) -> io::Result<Option<String>> {
    db.query_row(
        "SELECT persona FROM committed WHERE turn = ?",
        [key],
        |row| row.get(0),
    )
    .optional()
    .map_err(io::Error::other)
}

fn insert_inputs(db: &Connection, receipt: &TurnReceipt) -> io::Result<()> {
    let mut insert = db
        .prepare(
            "INSERT INTO originals(scope, input, turn) VALUES (?,?,?)
             ON CONFLICT(scope,input) DO NOTHING",
        )
        .map_err(io::Error::other)?;
    for (input, scope) in &receipt.inputs {
        insert
            .execute((scope.as_bytes(), input.as_bytes(), &receipt.turn))
            .map_err(io::Error::other)?;
    }
    Ok(())
}

impl Store {
    fn read_index(&self) -> io::Result<Option<Connection>> {
        Ok(self.read_versioned_index()?.map(|(db, _)| db))
    }

    fn read_versioned_index(&self) -> io::Result<Option<(Connection, i64)>> {
        let path = self.root.join(INDEX);
        match platform::read_private_file(&path) {
            Ok(_) => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        }
        let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(io::Error::other)?;
        db.busy_timeout(super::LOCK_TIMEOUT)
            .map_err(io::Error::other)?;
        let version = checked_schema_version(&db)?;
        Ok(Some((db, version)))
    }

    fn write_index(&self) -> io::Result<Connection> {
        let path = self.root.join(INDEX);
        match platform::open_private_file(&path, true) {
            Ok(_) => (),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                platform::read_private_file(&path)?;
            }
            Err(e) => return Err(e),
        }
        let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)
            .map_err(io::Error::other)?;
        db.busy_timeout(super::LOCK_TIMEOUT)
            .map_err(io::Error::other)?;
        db.execute_batch("PRAGMA synchronous = FULL;")
            .map_err(io::Error::other)?;
        if checked_schema_version(&db)? == SCHEMA_VERSION {
            return Ok(db);
        }
        // Version zero includes older indexes with existing tables.
        db.execute_batch(&format!(
            "BEGIN IMMEDIATE;
             CREATE TABLE IF NOT EXISTS originals (
                 scope BLOB NOT NULL, input BLOB NOT NULL, turn TEXT NOT NULL,
                 PRIMARY KEY(scope,input)
             ) STRICT, WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS committed (
                 turn TEXT PRIMARY KEY, persona TEXT NOT NULL
             ) STRICT, WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS remote_turns (
                 turn TEXT PRIMARY KEY, ticket TEXT NOT NULL UNIQUE,
                 persona_id TEXT NOT NULL, generation TEXT NOT NULL,
                 session TEXT NOT NULL, issued_at INTEGER NOT NULL
             ) STRICT, WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS http_turns (
                 turn TEXT PRIMARY KEY, fingerprint TEXT NOT NULL, occurred_at INTEGER NOT NULL,
                 supplied INTEGER NOT NULL, captured INTEGER NOT NULL
             ) STRICT, WITHOUT ROWID;
             PRAGMA user_version = {SCHEMA_VERSION};
             COMMIT;"
        ))
        .map_err(io::Error::other)?;
        Ok(db)
    }

    // Issuance binds an eventual pair, but never enters the pending queue.
    // A retry may recover its ticket, never rebind it to a new destination.
    pub(crate) fn issue_remote_turn(
        &self,
        key: &str,
        persona: &str,
        generation: Uuid,
        epoch: RestoreEpoch,
        session: &str,
        deadline: std::time::Instant,
    ) -> io::Result<Option<String>> {
        let _lock = self.lock_until(deadline)?;
        if std::time::Instant::now() >= deadline || !self.local_persona()? {
            return Ok(None);
        }
        let db = self.write_index()?;
        if std::time::Instant::now() >= deadline {
            return Ok(None);
        }
        let ticket = epoch.ticket(generation, key);
        let generation = generation.to_string();
        db.execute(
            "INSERT INTO remote_turns VALUES (?,?,?,?,?,?)
             ON CONFLICT(turn) DO UPDATE SET ticket=excluded.ticket, issued_at=excluded.issued_at
             WHERE ? AND ticket<>excluded.ticket AND persona_id=excluded.persona_id
               AND generation=excluded.generation AND session=excluded.session",
            (
                key,
                ticket.unwrap_or_else(Uuid::new_v4).to_string(),
                persona,
                &generation,
                session,
                chrono::Utc::now().timestamp_millis(),
                ticket.is_some(),
            ),
        )
        .map_err(io::Error::other)?;
        db.query_row(
            "SELECT ticket FROM remote_turns WHERE turn=? AND persona_id=? AND generation=? AND session=?",
            (key, persona, generation, session), |row| row.get(0),
        ).optional().map_err(io::Error::other)
    }

    // Check the ticket's own turn so a current ticket supplied for another
    // conversation keeps its normal mismatch semantics. A restore can remove
    // the issuing row entirely, and reissuance replaces the old ticket.
    pub(crate) fn stale_ticket(&self, epoch: RestoreEpoch, ticket: &str) -> io::Result<bool> {
        Ok(epoch.0.is_some() && matches!(self.ticket_status(epoch, ticket)?, TicketStatus::Stale))
    }

    pub(crate) fn ticket_status(
        &self,
        epoch: RestoreEpoch,
        ticket: &str,
    ) -> io::Result<TicketStatus> {
        // Non-UUID strings have never been issued and remain ordinary mismatches.
        if Uuid::try_parse(ticket).is_err() {
            return Ok(TicketStatus::Unknown);
        }
        let missing = if epoch.0.is_some() {
            TicketStatus::Stale
        } else {
            TicketStatus::Unknown
        };
        let Some(db) = self.read_index()? else {
            return Ok(missing);
        };
        let row = db
            .query_row(
                "SELECT turn,persona_id,generation,session FROM remote_turns WHERE ticket=?",
                [ticket],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get(1)?,
                        r.get::<_, String>(2)?,
                        r.get(3)?,
                    ))
                },
            )
            .optional()
            .map_err(io::Error::other)?;
        let Some((turn, persona_id, notes, session)) = row else {
            return Ok(missing);
        };
        let generation = notes.parse().map_err(io::Error::other)?;
        if epoch
            .ticket(generation, &turn)
            .is_some_and(|expected| expected.to_string() != ticket)
        {
            return Ok(TicketStatus::Stale);
        }
        Ok(TicketStatus::Issued {
            turn,
            persona_id,
            generation,
            session,
        })
    }

    pub(crate) fn remote_issue(&self, key: &str) -> io::Result<Option<RemoteIssue>> {
        let Some(db) = self.read_index()? else {
            return Ok(None);
        };
        let row = db
            .query_row(
                "SELECT ticket,persona_id,generation,session FROM remote_turns WHERE turn=?",
                [key],
                |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, String>(2)?, r.get(3)?)),
            )
            .optional()
            .map_err(io::Error::other)?;
        row.map(|(ticket, persona_id, generation, session)| {
            Ok(RemoteIssue {
                ticket,
                persona_id,
                generation: generation.parse().map_err(io::Error::other)?,
                session,
            })
        })
        .transpose()
    }

    pub(crate) fn link_remote_original(
        &self,
        turn: &str,
        scope: Uuid,
        input: Uuid,
    ) -> io::Result<()> {
        let receipt = TurnReceipt {
            turn: turn.to_owned(),
            persona_bound: true,
            completed_entries: BTreeMap::new(),
            inputs: [(input, scope)].into(),
            deliveries: BTreeMap::new(),
        };
        let lock = self.lock();
        self.stage_work_links(&receipt)?;
        // Forget previews also read the signed link. Index publication can
        // fail without blocking other registrations or replaying this save.
        if let Ok(_lock) = lock {
            let _ = self.publish_work_links(&receipt);
        }
        Ok(())
    }

    // Check the same tables and receipt keys that retirement needs, without
    // creating or migrating an index before the decision is durable.
    pub(crate) fn check_persona_links_locked(&self, id: &str) -> io::Result<()> {
        let Some((db, version)) = self.read_versioned_index()? else {
            return Ok(());
        };
        let integrity: String = db
            .query_row("PRAGMA quick_check(1)", [], |row| row.get(0))
            .map_err(io::Error::other)?;
        if integrity != "ok" {
            return Err(error("INVALID_PERSONA_INDEX"));
        }
        for (table, query) in [
            ("committed", "SELECT turn FROM committed WHERE persona=?"),
            (
                "remote_turns",
                "SELECT turn FROM remote_turns WHERE persona_id=?",
            ),
            ("http_turns", "SELECT turn FROM http_turns WHERE 0"),
        ] {
            // write_index creates missing tables when upgrading an older index.
            if version < SCHEMA_VERSION
                && !db.table_exists(None, table).map_err(io::Error::other)?
            {
                continue;
            }
            let mut statement = db.prepare(query).map_err(io::Error::other)?;
            if table == "http_turns" {
                continue;
            }
            let keys = statement
                .query_map([id], |row| row.get::<_, String>(0))
                .map_err(io::Error::other)?;
            for key in keys {
                if !is_digest(&key.map_err(io::Error::other)?) {
                    return Err(error("INVALID_PERSONA_KEY"));
                }
            }
        }
        Ok(())
    }

    // Retire destination-specific rows, keeping the work originals index.
    // Publish permanent replay guards before removing any committed binding.
    pub(crate) fn retire_persona_links_locked(&self, id: &str) -> io::Result<()> {
        if !platform::present(&self.root.join(INDEX))? {
            return Ok(());
        }
        let mut db = self.write_index()?;
        let tx = db.transaction().map_err(io::Error::other)?;
        let turns = "SELECT turn FROM committed WHERE persona=?1
                     UNION SELECT turn FROM remote_turns WHERE persona_id=?1";
        {
            let mut query = tx.prepare(turns).map_err(io::Error::other)?;
            let rows = query
                .query_map([id], |row| row.get::<_, String>(0))
                .map_err(io::Error::other)?;
            for key in rows {
                self.retire_persona_receipt(&key.map_err(io::Error::other)?)?;
            }
        }
        tx.execute(
            &format!("DELETE FROM http_turns WHERE turn IN ({turns})"),
            [id],
        )
        .map_err(io::Error::other)?;
        tx.execute("DELETE FROM committed WHERE persona=?", [id])
            .map_err(io::Error::other)?;
        tx.execute("DELETE FROM remote_turns WHERE persona_id=?", [id])
            .map_err(io::Error::other)?;
        tx.commit().map_err(io::Error::other)
    }

    pub(super) fn committed_persona(&self, key: &str) -> io::Result<Option<String>> {
        match self.read_index()? {
            Some(db) => committed(&db, key),
            None => Ok(None),
        }
    }

    // This body-free record outlives expiring queue receipts. Publish it before
    // the committed row so a crash always leaves either a pair or a replay check.
    pub(crate) fn record_http_receipt(&self, key: &str, receipt: &HttpReceipt) -> io::Result<()> {
        let _lock = self.lock()?;
        let db = self.write_index()?;
        db.execute(
            "INSERT INTO http_turns VALUES (?,?,?,?,?) ON CONFLICT(turn) DO NOTHING",
            (
                key,
                &receipt.fingerprint,
                receipt.occurred_at,
                receipt.context_supplied,
                receipt.captured,
            ),
        )
        .map_err(io::Error::other)?;
        Ok(())
    }

    pub(crate) fn http_receipt(&self, key: &str) -> io::Result<HttpReceipt> {
        self.read_index()?
            .ok_or_else(|| error("MISSING_PERSONA_INDEX"))?
            .query_row(
                "SELECT fingerprint,occurred_at,supplied,captured FROM http_turns WHERE turn=?",
                [key],
                |row| {
                    Ok(HttpReceipt {
                        fingerprint: row.get(0)?,
                        occurred_at: row.get(1)?,
                        context_supplied: row.get(2)?,
                        captured: row.get(3)?,
                    })
                },
            )
            .map_err(io::Error::other)
    }

    // A failed first Hook may have queued work without staging the persona.
    // Backfill the receipt in the same transaction as the original binding.
    pub(super) fn record_committed_turn(
        &self,
        key: &str,
        identity: &str,
        persona: &str,
    ) -> io::Result<()> {
        // Remote originals are published by Save, never by a local work receipt.
        let receipt = (!identity.is_empty())
            .then(|| self.normal_turn_receipt(identity, key))
            .transpose()?;
        let mut db = self.write_index()?;
        let tx = db.transaction().map_err(io::Error::other)?;
        tx.execute(
            "INSERT INTO committed VALUES (?,?) ON CONFLICT(turn) DO NOTHING",
            (key, persona),
        )
        .map_err(io::Error::other)?;
        if committed(&tx, key)?.as_deref() != Some(persona) {
            return Err(error("PERSONA_LINK_CONFLICT"));
        }
        if let Some(receipt) = receipt {
            insert_inputs(&tx, &receipt)?;
        }
        tx.commit().map_err(io::Error::other)
    }

    // Keep signed point lookups until the index transaction commits.
    // A link failure must never cause another work delivery.
    fn staged_link(&self, scope: Uuid, input: Uuid) -> std::path::PathBuf {
        self.root.join(STAGED).join(format!("{scope}-{input}.json"))
    }

    pub(super) fn stage_work_links(&self, receipt: &TurnReceipt) -> io::Result<()> {
        platform::ensure_private_directory(&self.root.join(STAGED))?;
        for (&input, &scope) in &receipt.inputs {
            self.write(
                &self.staged_link(scope, input),
                &(scope, input, &receipt.turn),
            )?;
        }
        Ok(())
    }

    pub(super) fn publish_work_links(&self, receipt: &TurnReceipt) -> io::Result<()> {
        let key = &receipt.turn;
        if !is_digest(key) {
            return Err(error("INVALID_PERSONA_LINK"));
        }
        let pending = receipt.persona_bound || self.persona_path(key).try_exists()?;
        if !pending && !self.root.join(INDEX).try_exists()? {
            return Ok(());
        }
        // Open writable even on recovery: a crash can leave a hot SQLite journal.
        let mut db = self.write_index().inspect_err(|_| {
            if pending {
                let _ = self.stage_work_links(receipt);
            }
        })?;
        if !pending && committed(&db, key)?.is_none() {
            return Ok(());
        }
        let publish = db.transaction().map_err(io::Error::other).and_then(|tx| {
            insert_inputs(&tx, receipt)?;
            tx.commit().map_err(io::Error::other)
        });
        publish.inspect_err(|_| {
            let _ = self.stage_work_links(receipt);
        })?;
        for (&input, &scope) in &receipt.inputs {
            let _ = fs::remove_file(self.staged_link(scope, input));
        }
        Ok(())
    }

    /// Resolve each affected turn once, including a failed or expired prompt.
    pub(crate) fn persona_turns(
        &self,
        scope: Uuid,
        inputs: &[Uuid],
    ) -> io::Result<Vec<PersonaTurn>> {
        // Publication commits the index row before unlinking the staged file.
        // Looking in this order also covers an unlink racing the file open.
        let mut turns = BTreeSet::new();
        let mut missing = Vec::new();
        for &input in inputs {
            let path = self.staged_link(scope, input);
            if path.try_exists()? {
                platform::validate_private_directory(&self.root.join(STAGED))?;
                match self.read::<(Uuid, Uuid, String)>(&path, super::RECEIPT_LIMIT) {
                    Ok((saved_scope, saved_input, turn)) => {
                        if (scope, input) != (saved_scope, saved_input) {
                            return Err(error("INVALID_PERSONA_LINK"));
                        }
                        turns.insert(turn);
                        continue;
                    }
                    Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                    Err(e) => return Err(e),
                }
            }
            missing.push(input);
        }
        let mut db = self.read_index()?;
        if let Some(db) = &db
            && !missing.is_empty()
        {
            let mut query = db
                .prepare("SELECT turn FROM originals WHERE scope=? AND input=?")
                .map_err(io::Error::other)?;
            for input in missing {
                if let Some(turn) = query
                    .query_row((scope.as_bytes(), input.as_bytes()), |row| {
                        row.get::<_, String>(0)
                    })
                    .optional()
                    .map_err(io::Error::other)?
                {
                    turns.insert(turn);
                }
            }
        }
        if turns.is_empty() {
            return Ok(Vec::new());
        }
        let _lock = self.lock()?;
        if db.is_none() {
            db = self.read_index()?;
        }
        let mut result = Vec::new();
        for turn in turns {
            if !is_digest(&turn) {
                return Err(error("INVALID_PERSONA_LINK"));
            }
            let mut started = false;
            let destination = if let Some(id) = db
                .as_ref()
                .map(|db| committed(db, &turn))
                .transpose()?
                .flatten()
            {
                Destination::Committed(id)
            } else if let Some(pending) = self.scan_turn(&turn)? {
                started = pending.started;
                Destination::Pending(pending.binding.persona_id)
            } else if let Some(id) = self.suppressed_persona(&turn)? {
                Destination::Suppressed(id)
            } else {
                Destination::Unstaged
            };
            result.push(PersonaTurn {
                queued: self.persona_path(&turn).try_exists()?,
                utterance_key: utterance_key(&turn),
                turn,
                destination,
                started,
            });
        }
        Ok(result)
    }
}

// Hooks and the Worker write signed intents. Keep the turn keys independent
// of receipt retention and resolve the private input IDs through the SDK.
#[derive(Serialize, Deserialize)]
pub(crate) struct ForgetIntent {
    pub scope: Uuid,
    pub originals: Vec<Uuid>,
    // A turn with failed or expired staging has no known destination.
    pub pending: BTreeMap<String, Option<String>>,
    pub saved: BTreeMap<String, Vec<String>>,
}

impl ForgetIntent {
    fn persona_ids(&self) -> impl Iterator<Item = &str> {
        self.saved
            .keys()
            .chain(self.pending.values().flatten())
            .map(String::as_str)
    }
}

#[derive(Default)]
pub(crate) struct ForgettingScan {
    pub intents: Vec<(Uuid, ForgetIntent)>,
    pub has_invalid: bool,
}

const FORGETTING: &str = "persona/forgetting";

impl Store {
    pub(crate) fn persona_links(paths: &platform::PlatformPaths) -> io::Result<Option<Self>> {
        let root = paths.root.join("capture");
        if !root.join(INDEX).try_exists()? && !root.join(STAGED).try_exists()? {
            return Ok(None);
        }
        let store = Self::for_home(&paths.home)?;
        Ok(store.local_persona()?.then_some(store))
    }

    pub(crate) fn forgetting_queue(paths: &platform::PlatformPaths) -> io::Result<Option<Self>> {
        Self::local(paths)?.promote_urgent()?;
        if !paths.root.join("capture").join(FORGETTING).try_exists()? {
            return Ok(None);
        }
        let store = Self::for_home(&paths.home)?;
        Ok(store.local_persona()?.then_some(store))
    }

    pub(crate) fn begin_forgetting(&self, intent: &ForgetIntent) -> io::Result<Uuid> {
        let _lock = self.lock()?;
        self.begin_forgetting_locked(intent)
    }

    pub(super) fn begin_forgetting_locked(&self, intent: &ForgetIntent) -> io::Result<Uuid> {
        let dir = self.root.join(FORGETTING);
        platform::ensure_private_directory(&self.root.join("persona"))?;
        platform::ensure_private_directory(&dir)?;
        super::sync_directory(&self.root.join("persona"))?;
        let id = Uuid::new_v4();
        self.update_forgetting(id, intent)?;
        Ok(id)
    }

    // Admission and upload count even quarantined requests. An unreadable
    // request cannot establish that its work originals have been removed.
    pub(crate) fn pending_persona_forgets(&self) -> io::Result<u64> {
        let dir = self.root.join(FORGETTING);
        if self.registration.is_some() {
            return Ok(self.outbox_counts()?.2);
        }
        if !dir.try_exists()? {
            return Ok(0);
        }
        platform::validate_private_directory(&dir)?;
        let mut count = 0;
        for entry in fs::read_dir(dir)? {
            if entry?
                .path()
                .extension()
                .is_some_and(|ext| ext == "json" || ext == "invalid")
            {
                count += 1;
            }
        }
        Ok(count)
    }

    // Admission holds State, which restore takes after queue.lock. Inspect only
    // published files here. A negative result pauses commits until recovery,
    // since even an unrelated urgent request may still be awaiting promotion.
    pub(crate) fn permits_learning(&self, persona: &str) -> io::Result<bool> {
        // Promotion writes the intent before removing its urgent precursor.
        if self.pending_urgent_forgets()? > 0 {
            return Ok(false);
        }
        let paths = super::urgent::published_entries(&self.shared.join(FORGETTING))?;
        self.intents_permit_learning(persona, paths)
    }

    fn intents_permit_learning(
        &self,
        persona: &str,
        paths: Vec<std::path::PathBuf>,
    ) -> io::Result<bool> {
        for path in paths {
            if path.extension().is_none_or(|ext| ext != "json")
                || path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .is_none_or(|s| Uuid::parse_str(s).is_err())
            {
                return Ok(false);
            }
            let intent = match self.read_forget_intent(&path) {
                Ok(intent) => intent,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            };
            if intent
                .persona_ids()
                .any(|id| id == persona || !platform::persona::valid_id(id))
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    // Promotion publishes the signed intent before removing the urgent marker.
    // Until then its destination is unresolved. Quarantined files stay isolated.
    pub(crate) fn persona_forgetting_pending(&self, persona: &str) -> io::Result<bool> {
        if !self.urgent_files()?.is_empty() {
            return Ok(true);
        }
        for path in super::urgent::published_entries(&self.root.join(FORGETTING))? {
            if path.extension().is_some_and(|ext| ext == "json")
                && self
                    .read_forget_intent(&path)?
                    .persona_ids()
                    .any(|id| id == persona)
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    // A backup must fail closed without quarantining or rewriting live intents.
    pub(crate) fn check_forget_intent(&self, path: &std::path::Path) -> io::Result<()> {
        self.read_forget_intent(path).map(drop)
    }

    fn read_forget_intent(&self, path: &std::path::Path) -> io::Result<ForgetIntent> {
        let intent: ForgetIntent = self.read(path, RECORD_LIMIT)?;
        if !intent
            .pending
            .keys()
            .chain(intent.saved.values().flatten())
            .all(|key| is_digest(key))
        {
            return Err(super::RecordError::InvalidFile.into());
        }
        Ok(intent)
    }

    pub(crate) fn unfinished_forgetting(&self) -> io::Result<Vec<(Uuid, ForgetIntent)>> {
        Ok(self.scan_forgetting()?.intents)
    }

    // Recovery and external learning must agree about quarantines, including
    // malformed requests discovered or unsuccessfully moved during this scan.
    pub(crate) fn scan_forgetting(&self) -> io::Result<ForgettingScan> {
        let dir = self.root.join(FORGETTING);
        let mut scan = ForgettingScan::default();
        for path in super::urgent::published_entries(&dir)? {
            if path.extension().is_none_or(|ext| ext != "json") {
                scan.has_invalid = true;
                continue;
            }
            let id = path
                .file_stem()
                .and_then(|s| s.to_str())
                .and_then(|s| s.parse().ok());
            let intent = match self.read_forget_intent(&path) {
                Ok(intent) => Some(intent),
                Err(e) if super::invalid_record(&e) => None,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                // A temporary storage or key failure does not invalidate the record.
                Err(e) => return Err(e),
            };
            if let (Some(id), Some(intent)) = (id, intent) {
                // Keep readable requests available for local recovery, even
                // when a malformed destination prevents external learning.
                scan.has_invalid |= intent
                    .persona_ids()
                    .any(|id| !platform::persona::valid_id(id));
                scan.intents.push((id, intent));
                continue;
            }
            scan.has_invalid = true;
            let quarantine = dir.join(format!("{}.invalid", Uuid::new_v4()));
            let message = if fs::rename(&path, quarantine).is_ok() {
                "An invalid persona forget request was set aside in capture/persona/forgetting. Review it before uploading."
            } else {
                "An invalid persona forget request could not be set aside in capture/persona/forgetting."
            };
            let _ = crate::worker_logs::append(
                &self.paths.root.join("logs"),
                "warning",
                "PERSONA_FORGET_INVALID",
                message,
                None,
            );
        }
        Ok(scan)
    }

    pub(crate) fn update_forgetting(&self, id: Uuid, intent: &ForgetIntent) -> io::Result<()> {
        self.write(
            &self.root.join(FORGETTING).join(format!("{id}.json")),
            intent,
        )
    }

    pub(crate) fn end_forgetting(&self, id: Uuid) -> io::Result<()> {
        super::remove_and_sync(&self.root.join(FORGETTING), &format!("{id}.json"))
    }
}

#[test]
fn learning_skips_an_intent_removed_after_listing_and_checks_the_rest() {
    let home = tempfile::tempdir().unwrap();
    let store = Store::for_home(home.path()).unwrap();
    store.keys.ensure_base_keys().unwrap();
    let intent = ForgetIntent {
        scope: Uuid::nil(),
        originals: vec![],
        pending: BTreeMap::new(),
        saved: [("mira".into(), vec!["a".repeat(64)])].into(),
    };
    let removed = store.begin_forgetting(&intent).unwrap();
    let mut paths = super::urgent::published_entries(&store.shared.join(FORGETTING)).unwrap();
    store.end_forgetting(removed).unwrap();
    assert!(
        store
            .intents_permit_learning("mira", paths.clone())
            .unwrap()
    );
    let live = store.begin_forgetting(&intent).unwrap();
    paths.push(store.shared.join(FORGETTING).join(format!("{live}.json")));
    assert!(!store.intents_permit_learning("mira", paths).unwrap());
}
