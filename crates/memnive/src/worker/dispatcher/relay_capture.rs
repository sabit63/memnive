//! The dispatcher serializes delivery, forget and Scope changes. Receipts live
//! outside the Memory database so a restore cannot undo a delivery decision.
use super::{
    CoreDispatcher,
    capture_queue::forget_inputs,
    imports::conversation,
    relay::WorkerPeer,
    search::{Job, Remote, Search},
};
use crate::{
    capture::{RemoteDelivery, RemoteSave, Store},
    platform,
};
use memnive_core::{Cancel, ConversationId, EnvironmentId, Error, InputId, SaveInput, ScopeId};
use memnive_protocol::relay::{CaptureReply as Reply, CaptureRequest as Request, CaptureScope};
use rusqlite::{Connection, OptionalExtension, params};
use std::{collections::BTreeMap, io, path::Path};
use uuid::Uuid;

fn invalid() -> io::Error {
    io::Error::other("Invalid capture request.")
}

fn turn_key(device: &str, turn: &str) -> String {
    crate::encoding::sha256_hex(format!("remote-persona-turn:{device}:{turn}"))
}

fn session_key(device: &str, identity: &str) -> String {
    let digest = crate::encoding::sha256_hex(format!("remote-persona-session:{device}:{identity}"));
    digest[..40].to_owned()
}

// Leave time for a retry sent just before the terminal deadline to arrive.
const LEDGER_RETENTION_MS: i64 =
    crate::capture::DELIVERY_RETENTION_MS + chrono::Duration::days(1).num_milliseconds();

pub(super) enum PendingDelivery {
    CheckFile,
    Saved(InputId),
}

impl RemoteSave {
    fn into_input(self, scope_id: ScopeId) -> (RemoteDelivery, SaveInput) {
        let input = SaveInput {
            scope_id,
            environment_id: EnvironmentId::from_bytes(self.environment.into_bytes()),
            conversation_id: Some(ConversationId::from_bytes(self.conversation.into_bytes())),
            dedupe_key: Some(self.dedupe_key.into_bytes()),
            time_zone: Some(self.time_zone),
            speaker: Some(self.speaker),
            body: self.body,
            occurred_at: Some(self.occurred_at),
            source_tag: Some(self.source),
        };
        (self.receipt, input)
    }
}

impl RemoteDelivery {
    fn write(
        &self,
        db: &Connection,
        dispatcher: &CoreDispatcher<'_>,
        input: &str,
    ) -> io::Result<()> {
        if let Some(turn) = &self.persona_turn {
            dispatcher.link_delivery(turn, &self.scope, input)?;
        }
        db.execute(
            "INSERT INTO deliveries VALUES (?,?,?,?,0,?) ON CONFLICT(device,delivery) DO NOTHING",
            params![
                self.device,
                self.delivery,
                input,
                self.scope,
                chrono::Utc::now().timestamp_millis()
            ],
        )
        .map_err(io::Error::other)?;
        Ok(())
    }
}

fn ledger(root: &Path) -> io::Result<Connection> {
    let path = root.join("worker-deliveries.v1.sqlite");
    match platform::open_private_file(&path, true) {
        Ok(_) => (),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            platform::read_private_file(&path)?;
        }
        Err(e) => return Err(e),
    }
    let db = Connection::open(path).map_err(io::Error::other)?;
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS deliveries (
        device TEXT NOT NULL, delivery TEXT NOT NULL, input TEXT, scope TEXT,
        forgotten INTEGER NOT NULL, received INTEGER NOT NULL,
        PRIMARY KEY(device,delivery));
        CREATE INDEX IF NOT EXISTS expiry ON deliveries(received);",
    )
    .map_err(io::Error::other)?;
    db.execute(
        "DELETE FROM deliveries WHERE received <= ?",
        [chrono::Utc::now().timestamp_millis() - LEDGER_RETENTION_MS],
    )
    .map_err(io::Error::other)?;
    Ok(db)
}

type Receipt = (Option<String>, Option<String>, bool);

fn receipt(db: &Connection, device: &str, delivery: &str) -> io::Result<Option<Receipt>> {
    if delivery.len() != 64 || !delivery.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(invalid());
    }
    db.query_row(
        "SELECT input,scope,forgotten FROM deliveries WHERE device=? AND delivery=?",
        [device, delivery],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )
    .optional()
    .map_err(io::Error::other)
}

impl CoreDispatcher<'_> {
    fn link_delivery(&self, turn: &str, scope: &str, input: &str) -> io::Result<()> {
        let _publication = self.work.lock_persona_links();
        Store::local(self.paths)?.link_remote_original(
            turn,
            scope.parse().map_err(|_| invalid())?,
            input.parse().map_err(|_| invalid())?,
        )
    }

    fn finish_remote_save(&mut self, store: &Store) -> io::Result<()> {
        store.finish_remote_save()?;
        self.pending_delivery = None;
        Ok(())
    }

    pub(in crate::worker) fn retry_pending_delivery(&mut self) -> io::Result<()> {
        let Some(pending) = &self.pending_delivery else {
            return Ok(());
        };
        let store = Store::local(self.paths)?;
        let Some(save) = store.pending_remote_save()? else {
            self.pending_delivery = None;
            return Ok(());
        };
        let db = ledger(&self.paths.root)?;
        let delivery = &save.receipt;
        if receipt(&db, &delivery.device, &delivery.delivery)?.is_some() {
            return self.finish_remote_save(&store);
        }
        let scope = delivery.scope.parse().map_err(|_| invalid())?;
        let cancel = Cancel::new();
        if matches!(pending, PendingDelivery::CheckFile) {
            // A crash before save must leave admission to a fresh terminal request.
            let core = self.core().map_err(|e| io::Error::other(e.message))?;
            let scopes = core
                .dedupe_scopes(&[save.dedupe_key.as_bytes()], &cancel)
                .map_err(io::Error::other)?;
            if !scopes[0].contains(&scope) {
                return self.finish_remote_save(&store);
            }
        }
        self.save_staged_delivery(&store, &db, scope, save, &cancel)?;
        Ok(())
    }

    fn save_staged_delivery(
        &mut self,
        store: &Store,
        db: &Connection,
        scope: ScopeId,
        save: RemoteSave,
        cancel: &Cancel,
    ) -> io::Result<Reply> {
        let (delivery, input) = save.into_input(scope);
        let id = if let Some(PendingDelivery::Saved(id)) = self.pending_delivery {
            id
        } else {
            // On recovery Core compares the content too. A matching key alone
            // does not establish that this delivery belongs to the saved turn.
            let core = self.core().map_err(|e| io::Error::other(e.message))?;
            match core.save(&input, cancel) {
                Ok(id) => id,
                Err(Error::UnknownScope) => {
                    self.finish_remote_save(store)?;
                    return Ok(Reply::Revoked);
                }
                Err(Error::Invalid(_) | Error::Conflict) => {
                    self.finish_remote_save(store)?;
                    return Ok(Reply::Invalid);
                }
                Err(e) => return Err(io::Error::other(e)),
            }
        };
        self.pending_delivery = Some(PendingDelivery::Saved(id));
        let id = id.to_string();
        delivery.write(db, self, &id)?;
        self.finish_remote_save(store)?;
        self.work.wake_lanes();
        Ok(Reply::Stored { id })
    }

    #[cfg(test)]
    pub(in crate::worker) fn relay_capture(
        &mut self,
        peer: &WorkerPeer,
        request: Request,
        answer: Option<crate::capture::persona::Message>,
        received: std::time::Instant,
    ) -> io::Result<Reply> {
        self.dispatch_capture(peer, request, answer, received, &mut None)
    }

    pub(in crate::worker) fn dispatch_capture(
        &mut self,
        peer: &WorkerPeer,
        request: Request,
        answer: Option<crate::capture::persona::Message>,
        received: std::time::Instant,
        deferred: &mut Option<(Box<Job>, Remote)>,
    ) -> io::Result<Reply> {
        if self.registry.is_none() || peer.revoked.is_closed() {
            return Err(invalid());
        }
        // A failed receipt is the only link from a later forget to the saved
        // input. Repair it before allowing any other delivery to proceed.
        if matches!(request, Request::Save { .. } | Request::Forget { .. }) {
            self.retry_pending_delivery()?;
        }
        // Worker frames have no IPC request. Never inherit a cancelled IPC token.
        let cancel = Cancel::new();
        self.begin_request(cancel.clone(), None);
        let core = self.core().map_err(|e| io::Error::other(e.message))?;
        let device = &peer.registration;
        let config = || self.config().map_err(|e| io::Error::other(e.message));
        match request {
            Request::Policy => {
                let config = config()?;
                let mut scopes = Vec::new();
                for scope in core.list_scopes(&cancel).map_err(io::Error::other)? {
                    let p = config.scope_permission(scope.id);
                    if p.is_log() && crate::scope_host::is_work_scope(&scope.name) {
                        scopes.push(CaptureScope {
                            id: scope.id.to_string(),
                            name: scope.name,
                            epoch: p.capture_epoch.ok_or_else(invalid)?.to_string(),
                            allow_capture: p.captures(),
                        });
                    }
                }
                // An unavailable persona must not block work capture.
                let persona_generation = config
                    .persona_id
                    .as_deref()
                    .and_then(|id| self.persona_generation(id))
                    .map(|id| id.to_string());
                Ok(Reply::Policy {
                    scopes,
                    persona_generation,
                })
            }
            Request::PersonaGeneration { persona_id } => {
                if !platform::persona::valid_id(&persona_id) {
                    return Ok(Reply::Invalid);
                }
                Ok(match self.initialize_persona(&persona_id) {
                    Ok(notes) => Reply::PersonaGeneration {
                        generation: super::relay::config::restore_epoch(self.paths)?
                            .generation(notes)
                            .to_string(),
                    },
                    Err(error) if error.code == "NOT_FOUND" => Reply::PersonaNotFound,
                    Err(_) => Reply::NoContext,
                })
            }
            Request::PersonaContext {
                turn,
                identity,
                persona_id,
                generation,
                query,
                budget_ms,
            } => {
                let Ok(generation) = generation.parse() else {
                    return Ok(Reply::Invalid);
                };
                if !crate::capture::is_digest(&turn)
                    || !crate::capture::is_digest(&identity)
                    || persona_id
                        .as_deref()
                        .is_some_and(|id| !platform::persona::valid_id(id))
                    || query.encode_utf16().nth(crate::host::QUERY_LIMIT).is_some()
                {
                    return Ok(Reply::Invalid);
                }
                let deadline = received
                    + std::time::Duration::from_millis(budget_ms)
                        .min(crate::host::PERSONA_CONTEXT_TIMEOUT);
                let key = turn_key(device, &turn);
                let session = session_key(device, &identity);
                let request = Remote {
                    key,
                    session,
                    persona_id,
                    generation,
                    query,
                };
                let mut search = Search::new(deadline);
                let reply = self.remote_persona_context(&request, &mut search);
                *deferred = search.into_job().map(|job| (job, request));
                Ok(reply)
            }
            Request::PersonaReply { .. } => Ok(Reply::Invalid),
            Request::PersonaCancel { turn } => {
                if !crate::capture::is_digest(&turn) {
                    return Ok(Reply::Invalid);
                }
                let key = turn_key(device, &turn);
                let store = Store::local(self.paths)?;
                if store.remote_issue(&key)?.is_some()
                    && let Some((ticket, intent)) = store.cancel_remote_pair(&key)?
                {
                    self.apply_remote_cancel(&store, ticket, intent);
                }
                Ok(Reply::Forgotten)
            }
            Request::PersonaPrompt {
                turn,
                ticket,
                text,
                occurred_at,
            } => {
                let Some(answer) = answer else {
                    return Ok(Reply::Invalid);
                };
                let prompt = crate::capture::persona::Message { text, occurred_at };
                if !crate::capture::is_digest(&turn) || !prompt.valid() || !answer.valid() {
                    return Ok(Reply::Invalid);
                }
                let key = turn_key(device, &turn);
                let store = Store::local(self.paths)?;
                // Check before admission: a restored committed row also acknowledges retries.
                if store.stale_ticket(super::relay::config::restore_epoch(self.paths)?, &ticket)? {
                    return Ok(Reply::TargetGone);
                }
                let Some(issue) = store.remote_issue(&key)? else {
                    return Ok(Reply::TargetGone);
                };
                if issue.ticket != ticket {
                    return Ok(Reply::Invalid);
                }
                if let Some(reply) = store.receive_remote_pair(&key, issue, prompt, answer)? {
                    return Ok(reply);
                }
                match self.deliver_persona(&store, &key, None) {
                    Ok(true) => Ok(Reply::PersonaStored),
                    Ok(false) => Ok(Reply::TargetGone),
                    Err(e) => Err(io::Error::other(e.message)),
                }
            }
            Request::Save {
                persona_turn,
                delivery,
                scope,
                epoch,
                identity,
                event,
                index,
                speaker,
                content,
                source,
                occurred_at,
                time_zone,
            } => {
                if !crate::api::UTC_MILLIS.contains(&occurred_at)
                    || !matches!(speaker.as_str(), "user" | "assistant")
                {
                    return Ok(Reply::Invalid);
                }
                let db = ledger(&self.paths.root)?;
                let previous = receipt(&db, device, &delivery)?;
                if matches!(previous, Some((_, _, true))) {
                    return Ok(Reply::Forgotten);
                }
                let key = if let Some(turn) = persona_turn {
                    if !crate::capture::is_digest(&turn) || !crate::capture::is_digest(&identity) {
                        return Ok(Reply::Invalid);
                    }
                    let key = turn_key(device, &turn);
                    match Store::local(self.paths)?.remote_issue(&key)? {
                        Some(issue) if issue.session == session_key(device, &identity) => Some(key),
                        Some(_) => return Ok(Reply::Invalid),
                        // Persona archival removes the index. Work capture remains independent.
                        None => None,
                    }
                } else {
                    None
                };
                if let Some((id, saved_scope, _)) = previous {
                    let id = id.ok_or_else(invalid)?;
                    if let Some(key) = key {
                        if saved_scope.as_deref() != Some(&scope) {
                            return Ok(Reply::Invalid);
                        }
                        // The delivery ledger survives restore even when its input does not.
                        match core.get(
                            scope.parse().map_err(|_| invalid())?,
                            id.parse().map_err(|_| invalid())?,
                            &cancel,
                        ) {
                            Ok(Some(_)) => self.link_delivery(&key, &scope, &id)?,
                            Ok(None) | Err(Error::UnknownScope) => {}
                            Err(error) => return Err(io::Error::other(error)),
                        }
                    }
                    return Ok(Reply::Stored { id });
                }
                let scope_id = scope.parse().map_err(|_| invalid())?;
                let permission = config()?.scope_permission(scope_id);
                if !permission.captures()
                    || !core
                        .list_scopes(&cancel)
                        .map_err(io::Error::other)?
                        .iter()
                        .any(|s| s.id == scope_id && crate::scope_host::is_work_scope(&s.name))
                    || permission
                        .capture_epoch
                        .is_none_or(|id| id.to_string() != epoch)
                {
                    return Ok(Reply::Revoked);
                }
                let env = &peer.environment;
                let environment_id = env.id.parse().map_err(|_| invalid())?;
                core.register_environment(
                    environment_id,
                    &memnive_core::EnvironmentInfo {
                        name: env.name.clone(),
                        os: env.os.clone(),
                        os_version: env.os_version.clone(),
                    },
                    &cancel,
                )
                .map_err(io::Error::other)?;
                self.environment_registered(environment_id, &env.name, &env.os);
                let Ok(conversation) = conversation(&identity) else {
                    return Ok(Reply::Invalid);
                };
                let save = RemoteSave {
                    receipt: RemoteDelivery {
                        device: device.clone(),
                        delivery,
                        scope,
                        persona_turn: key,
                    },
                    environment: Uuid::from_bytes(*environment_id.as_bytes()),
                    conversation: Uuid::from_bytes(*conversation.as_bytes()),
                    dedupe_key: format!("memnive-capture:{conversation}:{event}:{index}"),
                    time_zone,
                    speaker,
                    body: content,
                    occurred_at,
                    source,
                };
                let store = Store::local(self.paths)?;
                // Even a failed directory sync can leave the staged file in place.
                self.pending_delivery = Some(PendingDelivery::CheckFile);
                store.stage_remote_save(&save)?;
                self.save_staged_delivery(&store, &db, scope_id, save, &cancel)
            }
            Request::Forget { deliveries, inputs } => {
                let mut ids = BTreeMap::<Uuid, Uuid>::new();
                for (id, scope) in inputs {
                    ids.insert(
                        id.parse().map_err(|_| invalid())?,
                        scope.parse().map_err(|_| invalid())?,
                    );
                }
                let mut db = ledger(&self.paths.root)?;
                let tx = db.transaction().map_err(io::Error::other)?;
                for delivery in deliveries {
                    if let Some((Some(id), Some(scope), _)) = receipt(&tx, device, &delivery)? {
                        ids.insert(
                            id.parse().map_err(|_| invalid())?,
                            scope.parse().map_err(|_| invalid())?,
                        );
                    }
                    tx.execute("INSERT INTO deliveries VALUES (?,?,NULL,NULL,1,?)
                        ON CONFLICT(device,delivery) DO UPDATE SET forgotten=1, received=excluded.received",
                        params![device,delivery,chrono::Utc::now().timestamp_millis()]).map_err(io::Error::other)?;
                }
                // Keep IDs in tombstones: retrying a crash here must still delete the inputs.
                tx.commit().map_err(io::Error::other)?;
                if !ids.is_empty() {
                    forget_inputs(
                        &self.work,
                        &Store::local(self.paths)?,
                        core,
                        self.environment_id()
                            .map_err(|e| io::Error::other(e.message))?,
                        &cancel,
                        &ids,
                    )?;
                }
                self.work.wake_lanes();
                Ok(Reply::Forgotten)
            }
        }
    }
}
