//! Work and persona originals select whole persona turns. Only the SDK resolves and
//! deletes private inputs, including turns whose text has been released.
use super::{
    Cancel, CoreDispatcher, DispatchError, DispatchResult, Error, InputId, PARTNER_ID,
    PERSONA_RETRY_INTERVAL, RestoreEpoch, ScopeId, SharedPersona, Store, Value, confirmation, json,
    utterance_key,
};
use crate::capture::persona_links::{Destination, ForgetIntent, PersonaTurn};
use psynive_core::ForgetPreview;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Instant,
};
use uuid::Uuid;

#[derive(Default)]
struct Group {
    turns: Vec<PersonaTurn>,
    inputs: Vec<InputId>,
    preview: Option<ForgetPreview>,
    saved: Vec<String>,
    unavailable: usize,
}

#[derive(Default)]
pub(in crate::worker::dispatcher) struct Plan {
    direct: Option<Direct>,
    groups: BTreeMap<String, Group>,
    unstaged: Vec<String>,
}

struct Direct {
    persona_id: String,
    // Notes have no paired turns. A conversation may include zero complete pairs.
    turns: Option<usize>,
    preview: ForgetPreview,
}

fn changed() -> DispatchError {
    confirmation::rejected("Persona forget plan changed")
}

impl Plan {
    pub(in crate::worker::dispatcher) fn is_empty(&self) -> bool {
        self.direct.is_none() && self.groups.is_empty() && self.unstaged.is_empty()
    }

    // BTreeMap and Store::persona_turns supply canonical persona and turn order.
    // Length prefixes keep variable-sized fields distinct even for pending turns
    // that have no SDK check yet.
    pub(in crate::worker::dispatcher) fn digest(&self, restore_epoch: RestoreEpoch) -> [u8; 32] {
        fn string(hash: &mut Sha256, value: &str) {
            hash.update((value.len() as u64).to_be_bytes());
            hash.update(value.as_bytes());
        }
        let mut hash = Sha256::new();
        hash.update(b"memnive/persona-forget/v2\0");
        match restore_epoch.0 {
            None => hash.update([0u8]),
            Some(epoch) => {
                hash.update([1u8]);
                hash.update(epoch.as_bytes());
            }
        }
        string(&mut hash, PARTNER_ID);
        if let Some(direct) = &self.direct {
            hash.update(b"direct");
            string(&mut hash, &direct.persona_id);
            if let Some(turns) = direct.turns {
                hash.update(b"conversation");
                hash.update((turns as u64).to_be_bytes());
            } else {
                hash.update(b"notes");
            }
            hash.update(direct.preview.check.digest());
        } else {
            hash.update(b"work");
            hash.update((self.unstaged.len() as u64).to_be_bytes());
            for turn in &self.unstaged {
                string(&mut hash, turn);
            }
            for (id, group) in &self.groups {
                string(&mut hash, id);
                hash.update((group.turns.len() as u64).to_be_bytes());
                for turn in &group.turns {
                    string(&mut hash, &turn.turn);
                    let destination = match turn.destination {
                        Destination::Unstaged => 0,
                        Destination::Suppressed(_) => 1,
                        Destination::Pending(_) => 2,
                        Destination::Committed(_) => 3,
                    };
                    hash.update([destination, u8::from(turn.started), u8::from(turn.queued)]);
                }
                hash.update((group.unavailable as u64).to_be_bytes());
                hash.update((group.saved.len() as u64).to_be_bytes());
                for turn in &group.saved {
                    string(&mut hash, turn);
                }
                // The SDK hashes an unordered set. Keep the turn-to-pair mapping too.
                hash.update((group.inputs.len() as u64).to_be_bytes());
                for input in &group.inputs {
                    hash.update(input.as_bytes());
                }
                hash.update([u8::from(group.preview.is_some())]);
                if let Some(preview) = &group.preview {
                    hash.update(preview.check.digest());
                }
            }
        }
        hash.finalize().into()
    }

    pub(in crate::worker::dispatcher) fn notices(&self) -> Vec<Value> {
        if let Some(Direct { turns, preview, .. }) = &self.direct {
            let Some(turns) = turns else {
                return vec![json!({"code":"PERSONA_NOTES","values":{}})];
            };
            return vec![json!({"code":"PERSONA_CONVERSATION","values":{
                "turns":turns,"beliefs":preview.beliefs.len(),
                "links":preview.links,"traces":preview.traces.len()
            }})];
        }
        let mut notices = vec![json!({"code":"KNOWLEDGE_REBUILT","values":{}})];
        let (mut saved, mut pending, mut unavailable) = (0, self.unstaged.len(), 0);
        let (mut beliefs, mut links, mut traces) = (0, 0, 0);
        for group in self.groups.values() {
            unavailable += group.unavailable;
            saved += group.saved.len();
            pending += group
                .turns
                .len()
                .saturating_sub(group.saved.len())
                .saturating_sub(group.unavailable);
            if let Some(preview) = &group.preview {
                beliefs += preview.beliefs.len();
                links += preview.links;
                traces += preview.traces.len();
            }
        }
        if saved > 0 {
            notices.push(json!({"code":"PERSONA_TURNS","values":{
                "turns":saved,"beliefs":beliefs,"links":links,"traces":traces
            }}));
        }
        if pending > 0 {
            notices.push(json!({"code":"PERSONA_PENDING","values":{"turns":pending}}));
        }
        if unavailable > 0 {
            notices.push(json!({"code":"PERSONA_UNAVAILABLE","values":{"turns":unavailable}}));
        }
        notices
    }
}

fn preview(
    persona: &SharedPersona,
    inputs: &[InputId],
    cancel: &Cancel,
) -> DispatchResult<ForgetPreview> {
    persona
        .forget_preview(PARTNER_ID, inputs, cancel)
        .map_err(DispatchError::from)
}

fn execute(
    persona: &SharedPersona,
    inputs: &[InputId],
    plan: &ForgetPreview,
) -> DispatchResult<()> {
    let cancel = Cancel::new();
    persona
        .forget_execute_checked(PARTNER_ID, inputs, &plan.check, &cancel)
        .map_err(|e| match e {
            Error::ForgetChanged => changed(),
            _ => e.into(),
        })?;
    persona.finish_forgetting(PARTNER_ID, &cancel)?;
    Ok(())
}

// The SDK commits forgotten_input before removing originals from Core.
// A generic SDK error alone cannot distinguish a rollback from failed cleanup.
fn markers_committed(dir: &std::path::Path, ids: &[InputId]) -> rusqlite::Result<bool> {
    let db = rusqlite::Connection::open_with_flags(
        dir.join("persona.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let snapshot = db.unchecked_transaction()?;
    let mut marker = snapshot.prepare("SELECT 1 FROM forgotten_input WHERE input_id = ?")?;
    for id in ids {
        if !marker.exists([id])? {
            return Ok(false);
        }
    }
    Ok(!ids.is_empty())
}

impl super::PersonaAccess {
    pub(in crate::worker::dispatcher) fn conversation_plan(
        &self,
        ids: &mut BTreeSet<InputId>,
        cancel: &Cancel,
    ) -> DispatchResult<Plan> {
        let mut pairs = BTreeSet::new();
        for &id in ids.iter() {
            if let Some(pair) = self.persona.turn_of_input(PARTNER_ID, id)? {
                pairs.insert(pair);
            }
        }
        // Keep originals left without a turn record by an interrupted save.
        for &(utterance, reply) in &pairs {
            ids.extend([utterance, reply]);
        }
        let inputs: Vec<_> = ids.iter().copied().collect();
        let preview = preview(&self.persona, &inputs, cancel)?;
        Ok(Plan {
            direct: Some(Direct {
                persona_id: self.binding.persona_id.clone(),
                turns: Some(pairs.len()),
                preview,
            }),
            ..Plan::default()
        })
    }

    pub(in crate::worker::dispatcher) fn notes_plan(
        &self,
        ids: &BTreeSet<InputId>,
        cancel: &Cancel,
    ) -> DispatchResult<Plan> {
        let inputs: Vec<_> = ids.iter().copied().collect();
        let preview = preview(&self.persona, &inputs, cancel)?;
        if preview.inputs != ids.len()
            || !preview.traces.is_empty()
            || !preview.beliefs.is_empty()
            || preview.links != 0
        {
            return Err(confirmation::rejected("Unexpected persona forget plan"));
        }
        Ok(Plan {
            direct: Some(Direct {
                persona_id: self.binding.persona_id.clone(),
                turns: None,
                preview,
            }),
            ..Plan::default()
        })
    }

    pub(in crate::worker::dispatcher) fn forget_direct(
        &self,
        dispatcher: &CoreDispatcher<'_>,
        ids: &[InputId],
        plan: Plan,
    ) -> DispatchResult<Option<&'static str>> {
        let Direct { turns, preview, .. } = plan.direct.expect("direct plan");
        if turns.is_none() {
            dispatcher.cancel.check()?;
        } else {
            dispatcher.revoke_learning_call(&self.binding.persona_id);
        }
        // A direct forget can commit tombstones before Core cleanup fails.
        // It has no work-scope ticket to wake the Worker.
        if let Err(error) = execute(&self.persona, ids, &preview) {
            dispatcher.schedule_new_persona_retry();
            if dispatcher
                .inspection_directory(&self.binding.persona_id)
                .is_ok_and(|dir| matches!(markers_committed(&dir, ids), Ok(true)))
            {
                return Ok(Some("Persona deletion"));
            }
            return Err(error);
        }
        if turns.is_some() {
            dispatcher.release_persona(&self.binding.persona_id);
        }
        Ok(None)
    }
}

#[test]
fn persona_notes_check_cancellation_then_finish_pending_deletions() {
    use crate::{keys::MemoryKeyStore, platform::PlatformPaths, worker::storage::Storage};

    let home = tempfile::tempdir().unwrap();
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    MemoryKeyStore::for_home(home.path())
        .unwrap()
        .ensure_base_keys()
        .unwrap();
    let mut d = CoreDispatcher::new(&paths, Storage::open(&paths));
    d.create_persona(&json!({"personaId":"mira","dryRun":false,
        "seedJson":json!({"name":"mira","profile":"Local","beliefs":[]}).to_string()}))
        .unwrap();
    let persona = d.with_persona("mira", false, Ok).unwrap();
    let notes = persona.ensure_notes_scope(PARTNER_ID, &d.cancel).unwrap();
    let previous = persona
        .record_note(PARTNER_ID, "previous", 1, &d.cancel)
        .unwrap();
    let id = persona
        .record_note(PARTNER_ID, "current", 2, &d.cancel)
        .unwrap();
    let access = super::PersonaAccess {
        persona,
        binding: super::PersonaBinding {
            persona_id: "mira".into(),
        },
        notes,
        conversation: None,
    };
    let plan = access.notes_plan(&[id].into(), &d.cancel).unwrap();
    d.cancel.cancel();
    assert_eq!(
        access.forget_direct(&d, &[id], plan).unwrap_err().code,
        "CANCELLED"
    );
    d.cancel = Cancel::new();
    let plan = access.notes_plan(&[id].into(), &d.cancel).unwrap();
    // Simulate another deletion interrupted after its persona.db commit.
    let db = rusqlite::Connection::open(paths.root.join("personas/mira/persona.db")).unwrap();
    db.execute(
        "INSERT INTO forgotten_input(input_id) VALUES (?)",
        [previous],
    )
    .unwrap();
    access.forget_direct(&d, &[id], plan).unwrap();
    for input in [previous, id] {
        assert!(
            d.core()
                .unwrap()
                .get(notes, input, &d.cancel)
                .unwrap()
                .is_none()
        );
    }
}

impl CoreDispatcher<'_> {
    // A started pair can have Core originals but no SDK provenance yet.
    // Reuse the signed messages and dedupe keys to recover both IDs.
    fn repair_started_pair(
        &self,
        store: &Store,
        persona: &SharedPersona,
        id: &str,
        key: &str,
    ) -> DispatchResult<Option<(InputId, InputId)>> {
        let Some(turn) = store
            .persona_pair(key, None)
            .map_err(DispatchError::internal_with_cause)?
            .filter(|t| t.binding.persona_id == id)
        else {
            return Ok(None);
        };
        if !turn.started {
            return Err(changed());
        }
        if turn.remote_generation.is_some() && self.generation(persona)? != turn.remote_generation {
            return Ok(None);
        }
        self.commit_pair(persona, &turn).map(Some)
    }

    pub(in crate::worker::dispatcher) fn turn_plan(
        &self,
        scope: ScopeId,
        ids: &BTreeSet<InputId>,
    ) -> DispatchResult<Plan> {
        let mut plan = Plan::default();
        // The first save may still be creating both the index and staging directory.
        let publication = self.work.lock_persona_links();
        let Some(store) =
            Store::persona_links(self.paths).map_err(DispatchError::internal_with_cause)?
        else {
            return Ok(plan);
        };
        let originals: Vec<_> = ids
            .iter()
            .map(|id| Uuid::from_bytes(*id.as_bytes()))
            .collect();
        let turns = store
            .persona_turns(Uuid::from_bytes(*scope.as_bytes()), &originals)
            .map_err(DispatchError::internal_with_cause)?;
        drop(publication);
        for turn in turns {
            match &turn.destination {
                Destination::Unstaged => plan.unstaged.push(turn.turn),
                Destination::Suppressed(id)
                | Destination::Pending(id)
                | Destination::Committed(id) => {
                    plan.groups.entry(id.clone()).or_default().turns.push(turn);
                }
            }
        }
        for (id, group) in &mut plan.groups {
            let persona = match self.with_persona(id, false, Ok) {
                Ok(persona) => persona,
                Err(error) if error.code != "NOT_FOUND" => return Err(error),
                Err(error) => {
                    self.log_error("persona forget preview", &error);
                    group.unavailable = group
                        .turns
                        .iter()
                        .filter(|turn| {
                            turn.started || !matches!(turn.destination, Destination::Pending(_))
                        })
                        .count();
                    continue;
                }
            };
            self.resume_forgetting(Some(id))?;
            for turn in &group.turns {
                let pair = persona.turn_inputs(PARTNER_ID, &turn.utterance_key)?;
                let (utterance, reply) = if let Some(pair) = pair {
                    pair
                } else if turn.started {
                    let Some(pair) = self.repair_started_pair(&store, &persona, id, &turn.turn)?
                    else {
                        group.unavailable += 1;
                        continue;
                    };
                    pair
                } else if matches!(turn.destination, Destination::Pending(_)) {
                    continue;
                } else {
                    // A replacement persona with the same name lacks the pair.
                    group.unavailable += 1;
                    continue;
                };
                group.saved.push(turn.turn.clone());
                group.inputs.extend([utterance, reply]);
            }
            if !group.inputs.is_empty() {
                group.preview = Some(preview(&persona, &group.inputs, &self.cancel)?);
            }
        }
        Ok(plan)
    }

    pub(in crate::worker::dispatcher) fn forget_turns(
        &self,
        scope: ScopeId,
        ids: &[InputId],
        plan: Plan,
    ) -> DispatchResult<(Vec<InputId>, Option<&'static str>)> {
        if plan.is_empty() {
            return Ok((self.core()?.forget(scope, ids, &self.cancel)?, None));
        }
        let store =
            Store::for_home(&self.paths.home).map_err(DispatchError::internal_with_cause)?;
        let mut intent = ForgetIntent {
            scope: Uuid::from_bytes(*scope.as_bytes()),
            originals: ids
                .iter()
                .map(|id| Uuid::from_bytes(*id.as_bytes()))
                .collect(),
            pending: plan.unstaged.into_iter().map(|turn| (turn, None)).collect(),
            saved: BTreeMap::new(),
        };
        for (id, group) in &plan.groups {
            intent.saved.insert(id.clone(), group.saved.clone());
            intent.pending.extend(
                group
                    .turns
                    .iter()
                    .filter(|t| t.queued)
                    .map(|t| (t.turn.clone(), Some(id.clone()))),
            );
        }
        // Validate every SDK check before admitting a recoverable deletion.
        // A crash during validation must not turn a stale plan into an intent.
        for (id, group) in &plan.groups {
            if let Some(expected) = &group.preview {
                self.with_persona(id, false, |persona| {
                    if preview(&persona, &group.inputs, &self.cancel)?.check != expected.check {
                        return Err(changed());
                    }
                    Ok(())
                })?;
            }
        }
        let ticket = store
            .begin_forgetting(&intent)
            // Directory sync can fail after the ticket is already visible.
            .inspect_err(|_| self.mark_forgetting_pending())
            .map_err(DispatchError::internal_with_cause)?;
        // The serialized Worker has verified all plans before admission. From
        // here on a storage failure means accepted work awaiting recovery.
        let progress = self
            .apply_intent(&store, ticket, intent, Some(&plan.groups))
            .inspect_err(|error| {
                // A rejected confirmation already removed its ticket.
                if error.reason != Some("CONFIRMATION_REQUIRED") {
                    self.mark_forgetting_pending();
                }
            })?;
        for (id, group) in &plan.groups {
            if !group.saved.is_empty() && !progress.blocked_personas.contains(id) {
                self.release_persona(id);
            }
        }
        let notice = match (
            progress.work_pending,
            !progress.blocked_personas.is_empty() || progress.delivery_pending,
        ) {
            (true, true) => Some("Deletion in both the work Scope and the persona"),
            (true, false) => Some("Work Scope deletion"),
            (false, true) => Some("Persona deletion"),
            (false, false) if progress.journal_pending => Some("Final cleanup"),
            _ => None,
        };
        if notice.is_some() {
            self.mark_forgetting_pending();
        }
        Ok((progress.deleted, notice))
    }

    fn mark_forgetting_pending(&self) {
        // A request may finish the journal before the background pass. Keep
        // that pass scheduled for the subsequent release of old turn text.
        self.schedule_new_persona_retry();
        // The first retry can run on the next request. A new ticket must
        // neither postpone an earlier retry nor bypass its cooldown.
        if self.forget_retry_at.get().is_none() {
            self.forget_retry_at.set(Some(Instant::now()));
        }
    }

    // Only the newly admitted cancellation is due now. Other tickets keep
    // the retry deadline checked by the Worker before each capture request.
    pub(in crate::worker::dispatcher) fn apply_remote_cancel(
        &self,
        store: &Store,
        ticket: Uuid,
        intent: ForgetIntent,
    ) {
        let _deletion = self.work.record_deletion();
        let result = self.apply_intent(store, ticket, intent, None);
        let needs_retry = result.map_or(true, |progress| progress.pending());
        if needs_retry {
            self.schedule_new_persona_retry();
            if self.forget_retry_at.get().is_none() {
                self.forget_retry_at
                    .set(Some(Instant::now() + PERSONA_RETRY_INTERVAL));
            }
        }
    }

    pub(in crate::worker) fn retry_pending_forgetting(&mut self) {
        if self
            .forget_retry_at
            .get()
            .is_some_and(|at| Instant::now() >= at)
        {
            // The terminal may have disconnected. If repair still fails,
            // resume_forgetting skips only intents that would delete originals.
            let _ = self.retry_pending_delivery();
            self.recover_forgetting();
        }
    }

    pub(in crate::worker::dispatcher) fn recover_forgetting(&self) {
        // Only a full pass can establish that no other ticket remains.
        match self.resume_forgetting(None) {
            Ok(_) => self.forget_retry_at.set(None),
            Err(error) => {
                self.schedule_persona_retry();
                self.forget_retry_at
                    .set(Some(Instant::now() + PERSONA_RETRY_INTERVAL));
                self.log_error("persona forget recovery", &error);
            }
        }
    }

    // Return whether any request has an unknown owner due to invalid data.
    // Local recovery still processes every readable request.
    pub(in crate::worker::dispatcher) fn resume_forgetting(
        &self,
        only: Option<&str>,
    ) -> DispatchResult<bool> {
        let Some(store) =
            Store::forgetting_queue(self.paths).map_err(DispatchError::internal_with_cause)?
        else {
            return Ok(false);
        };
        let mut blocked = false;
        let scan = store
            .scan_forgetting()
            .map_err(DispatchError::internal_with_cause)?;
        for (ticket, intent) in scan.intents {
            if only.is_some_and(|id| !intent.saved.contains_key(id)) {
                continue;
            }
            // Recovery can run before the request that retries a failed delivery.
            if self.pending_delivery.is_some() && !intent.originals.is_empty() {
                blocked = true;
                continue;
            }
            let _deletion = self.work.record_deletion();
            let progress = self.apply_intent(&store, ticket, intent, None)?;
            blocked |= only.map_or_else(
                || progress.pending(),
                |id| {
                    progress.work_pending
                        || progress.journal_pending
                        || progress.blocked_personas.contains(id)
                },
            );
        }
        if blocked {
            return Err(DispatchError::internal_with_cause(
                "Persona forgetting is pending",
            ));
        }
        Ok(scan.has_invalid)
    }

    fn lock_for_persona_forget(&self) -> DispatchResult<std::sync::MutexGuard<'_, ()>> {
        let store = Store::local(self.paths).map_err(DispatchError::internal_with_cause)?;
        let core = self
            .core()
            .map_err(|err| DispatchError::internal_with_cause(err.message))?;
        crate::worker::dispatcher::capture_queue::lock_for_deletion(
            &self.work,
            &store,
            core,
            self.environment_id()?,
            &Cancel::new(),
        )
        .map_err(DispatchError::internal_with_cause)
    }

    fn forget_originals(
        &self,
        intent: &mut ForgetIntent,
        progress: &mut Progress,
    ) -> DispatchResult<()> {
        if !intent.originals.is_empty() {
            let _delivery = if self.capture_delivery_locked {
                None
            } else {
                match self.lock_for_persona_forget() {
                    Ok(guard) => Some(guard),
                    Err(err) => {
                        self.log_error("persona forget delivery lock", &err);
                        progress.work_pending = true;
                        return Ok(());
                    }
                }
            };
            let scope = ScopeId::from_bytes(*intent.scope.as_bytes());
            let ids: Vec<_> = intent
                .originals
                .iter()
                .map(|id| InputId::from_bytes(*id.as_bytes()))
                .collect();
            match self.core()?.forget(scope, &ids, &Cancel::new()) {
                Ok(deleted) => progress.deleted = deleted,
                Err(memnive_core::Error::UnknownScope) => (),
                Err(_) => progress.work_pending = true,
            }
            if !progress.work_pending {
                intent.originals.clear();
            }
        }
        Ok(())
    }

    // Archival retires the entire persona generation, but cannot discharge
    // a deletion in the work database. Keep the journal until the move.
    pub(in crate::worker::dispatcher) fn finish_work_for_discard(&self) -> DispatchResult<()> {
        let store = Store::local(self.paths).map_err(DispatchError::internal_with_cause)?;
        let intents = store
            .unfinished_forgetting()
            .map_err(DispatchError::internal_with_cause)?;
        let verified = intents.len() as u64;
        for (ticket, mut intent) in intents {
            if intent.originals.is_empty() {
                continue;
            }
            let _deletion = self.work.record_deletion();
            let mut progress = Progress::default();
            self.forget_originals(&mut intent, &mut progress)?;
            if progress.work_pending {
                return Err(DispatchError::internal_with_cause(
                    "Work forgetting is pending",
                ));
            }
            store
                .update_forgetting(ticket, &intent)
                .map_err(DispatchError::internal_with_cause)?;
        }
        // Quarantined or otherwise unverified records may still name originals.
        if store
            .pending_persona_forgets()
            .map_err(DispatchError::internal_with_cause)?
            != verified
        {
            return Err(super::conflict("Persona forgetting is pending"));
        }
        Ok(())
    }

    fn apply_intent(
        &self,
        store: &Store,
        ticket: Uuid,
        mut intent: ForgetIntent,
        checked: Option<&BTreeMap<String, Group>>,
    ) -> DispatchResult<Progress> {
        let cancel = Cancel::new();
        let mut progress = Progress::default();
        let mut attempted = false;
        for (id, keys) in &mut intent.saved {
            if keys.is_empty() {
                continue;
            }
            self.revoke_learning_call(id);
            let result = self.with_persona(id, false, |persona| {
                if let Some(groups) = checked {
                    let group = &groups[id];
                    return execute(
                        &persona,
                        &group.inputs,
                        group.preview.as_ref().expect("saved pair"),
                    );
                }
                let mut inputs = Vec::new();
                for key in keys.iter() {
                    let pair = match persona.turn_inputs(PARTNER_ID, &utterance_key(key))? {
                        Some(pair) => Some(pair),
                        None => self.repair_started_pair(store, &persona, id, key)?,
                    };
                    let Some((u, r)) = pair else {
                        // A replacement persona can reuse the ID without the old turn.
                        let _ = crate::worker_logs::append(
                            &self.paths.root.join("logs"),
                            "warning",
                            "PERSONA_FORGET_MISSING_TURN",
                            &format!("Persona turn {key} was absent from both the database and the pending queue. Skipping deletion."),
                            None,
                        );
                        continue;
                    };
                    inputs.extend([u, r]);
                }
                if inputs.is_empty() {
                    // A prior attempt may have removed the pair before Core cleanup failed.
                    persona.finish_forgetting(PARTNER_ID, &cancel)?;
                    return Ok(());
                }
                let plan = preview(&persona, &inputs, &cancel)?;
                execute(&persona, &inputs, &plan)
            });
            match result {
                Ok(()) => keys.clear(),
                Err(error)
                    if !attempted
                        && checked.is_some()
                        && error.reason == Some("CONFIRMATION_REQUIRED") =>
                {
                    store
                        .end_forgetting(ticket)
                        .map_err(DispatchError::internal_with_cause)?;
                    return Err(error);
                }
                Err(error) => {
                    self.log_error("persona forget", &error);
                    progress.blocked_personas.insert(id.clone());
                }
            }
            // Even a failed SDK operation may have committed before cleanup.
            attempted = true;
        }
        store.cancel_persona_turns(&mut intent);
        progress.delivery_pending = !intent.pending.is_empty();
        progress
            .blocked_personas
            .extend(intent.pending.values().flatten().cloned());
        // A missing persona must not hold the selected work originals hostage.
        self.forget_originals(&mut intent, &mut progress)?;
        if !progress.work_pending {
            intent
                .saved
                .retain(|id, _| progress.blocked_personas.contains(id));
        }
        progress.journal_pending = if !progress.work_pending
            && !progress.delivery_pending
            && progress.blocked_personas.is_empty()
        {
            store.end_forgetting(ticket)
        } else {
            store.update_forgetting(ticket, &intent)
        }
        .is_err();
        Ok(progress)
    }
}

impl Progress {
    fn pending(&self) -> bool {
        self.work_pending
            || self.journal_pending
            || self.delivery_pending
            || !self.blocked_personas.is_empty()
    }
}

#[derive(Default)]
struct Progress {
    deleted: Vec<InputId>,
    work_pending: bool,
    delivery_pending: bool,
    journal_pending: bool,
    blocked_personas: BTreeSet<String>,
}

#[test]
fn persona_pending_notice_saturates_for_overlapping_counts() {
    let mut plan = Plan::default();
    plan.groups.insert(
        "mira".into(),
        Group {
            saved: vec!["saved".into()],
            unavailable: 1,
            ..Group::default()
        },
    );
    assert!(
        !plan
            .notices()
            .iter()
            .any(|notice| notice["code"] == "PERSONA_PENDING")
    );
}

#[test]
fn persona_retry_finishes_forgotten_input_after_pair_disappears() {
    use crate::{keys::MemoryKeyStore, platform::PlatformPaths, worker::storage::Storage};
    let home = tempfile::tempdir().unwrap();
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    MemoryKeyStore::for_home(home.path())
        .unwrap()
        .ensure_base_keys()
        .unwrap();
    let d = CoreDispatcher::new(&paths, Storage::open(&paths));
    d.create_persona(&json!({"personaId":"mira","dryRun":false,
        "seedJson":json!({"name":"mira","profile":"Local","beliefs":[]}).to_string()}))
        .unwrap();
    let persona = d.with_persona("mira", false, Ok).unwrap();
    let notes = persona.ensure_notes_scope(PARTNER_ID, &d.cancel).unwrap();
    let id = persona
        .record_note(PARTNER_ID, "pending", 1, &d.cancel)
        .unwrap();
    let db = rusqlite::Connection::open(paths.root.join("personas/mira/persona.db")).unwrap();
    db.execute("INSERT INTO forgotten_input(input_id) VALUES (?)", [id])
        .unwrap();
    let store = Store::for_home(home.path()).unwrap();
    store
        .begin_forgetting(&ForgetIntent {
            scope: Uuid::nil(),
            originals: vec![],
            pending: BTreeMap::new(),
            saved: BTreeMap::from([("mira".into(), vec!["a".repeat(64)])]),
        })
        .unwrap();
    d.resume_forgetting(Some("mira")).unwrap();
    assert!(
        d.core()
            .unwrap()
            .get(notes, id, &d.cancel)
            .unwrap()
            .is_none()
    );
    assert!(store.unfinished_forgetting().unwrap().is_empty());
}
