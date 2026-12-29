use super::{
    CoreDispatcher, DispatchError, DispatchResult, Home, Store, Value, confirmation, conflict,
    creation, json, validate_private_directory,
};
use crate::capture::persona::PendingTurns;
use std::{collections::HashSet, fs::File, io, path::Path};

mod incomplete;
pub(in crate::worker::dispatcher) use incomplete::{
    pending_incomplete_archive, resume as resume_incomplete,
};

#[cfg(test)]
thread_local! {
    static BETWEEN_BATCHES: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
}
const DISCARD_BATCH: usize = 16;

fn undeliverable(root: &Path, dir: &Path) -> io::Result<bool> {
    match validate_private_directory(&root.join("personas"))
        .and_then(|()| validate_private_directory(dir))
    {
        Ok(()) => Ok(creation::pending(dir)? || !dir.join("persona.db").try_exists()?),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(e) => Err(e),
    }
}

fn changed() -> DispatchError {
    confirmation::rejected("Pending saves changed during review")
}

fn forgetting(store: &Store, check_quarantined: bool) -> DispatchResult<HashSet<String>> {
    let intents = store
        .unfinished_forgetting()
        .map_err(DispatchError::internal_with_cause)?;
    if check_quarantined
        && store
            .pending_persona_forgets()
            .map_err(DispatchError::internal_with_cause)?
            != intents.len() as u64
    {
        return Err(conflict("Persona forgetting is pending"));
    }
    let mut keys = HashSet::new();
    for (_, intent) in intents {
        keys.extend(intent.pending.into_keys());
        keys.extend(intent.saved.into_values().flatten());
    }
    Ok(keys)
}

fn sorted_turns(groups: &PendingTurns) -> Vec<(&str, &str, &str)> {
    groups
        .iter()
        .flat_map(|(id, turns)| {
            turns
                .iter()
                .map(move |(key, digest)| (id.as_str(), key.as_str(), digest.as_str()))
        })
        .collect()
}

fn turn_digest(turns: &[(&str, &str, &str)]) -> DispatchResult<Option<String>> {
    if turns.is_empty() {
        return Ok(None);
    }
    // JSON preserves the boundaries between the fields of each sorted turn.
    Ok(Some(crate::encoding::sha256_hex(serde_json::to_vec(
        turns,
    )?)))
}

impl CoreDispatcher<'_> {
    fn recovery_lock(&self, store: &Store) -> DispatchResult<File> {
        let guard = store.lock().map_err(DispatchError::internal_with_cause)?;
        if self
            .paths
            .archival_pending()
            .map_err(DispatchError::internal_with_cause)?
        {
            return Err(crate::worker::dispatcher::reason(
                conflict("Persona archival is pending"),
                "PERSONA_ARCHIVAL_PENDING",
            ));
        }
        Ok(guard)
    }

    fn recovery_turns(&self, store: &Store, filter: Option<&str>) -> DispatchResult<PendingTurns> {
        let home = Home::resolve(Some(&self.paths.root))?;
        if let Some(id) = filter {
            home.persona_dir(id)?;
        }
        let protected = forgetting(store, false)?;
        let mut groups = PendingTurns::new();
        for (id, mut keys) in store
            .pending_persona_turns_locked()
            .map_err(DispatchError::internal_with_cause)?
        {
            self.cancel.check()?;
            if filter.is_some_and(|target| target != id) {
                continue;
            }
            keys.retain(|(key, _)| !protected.contains(key));
            if !keys.is_empty()
                && undeliverable(&self.paths.root, &home.persona_dir(&id)?)
                    .map_err(DispatchError::internal_with_cause)?
            {
                keys.sort_unstable();
                groups.insert(id, keys);
            }
        }
        Ok(groups)
    }

    #[cfg(test)]
    pub(in crate::worker::dispatcher) fn between_discard_batches(
        callback: impl FnOnce() + 'static,
    ) {
        BETWEEN_BATCHES.set(Some(Box::new(callback)));
    }

    fn discard_undeliverable(&self, store: &Store, input: &Value) -> DispatchResult<()> {
        let mut guard = self.recovery_lock(store)?;
        let groups = self.recovery_turns(store, input["personaId"].as_str())?;
        let turns = sorted_turns(&groups);
        let digest = turn_digest(&turns)?.ok_or_else(changed)?;
        if input["expectedUndeliverableDigest"] != digest {
            return Err(changed());
        }

        let home = Home::resolve(Some(&self.paths.root))?;
        let mut protected = forgetting(store, true)?;
        let mut discarded_count: usize = 0;
        let result = (|| -> DispatchResult<()> {
            for (index, batch) in turns.chunks(DISCARD_BATCH).enumerate() {
                if index != 0 {
                    // Give waiting Hooks one queue-lock polling interval. A newly
                    // accepted forget takes precedence over the reviewed discard.
                    drop(guard);
                    #[cfg(test)]
                    if let Some(callback) = BETWEEN_BATCHES.take() {
                        callback();
                    }
                    std::thread::sleep(crate::capture::LOCK_POLL);
                    guard = self.recovery_lock(store)?;
                    protected = forgetting(store, true)?;
                }
                for &(id, key, expected) in batch {
                    self.cancel.check()?;
                    if protected.contains(key)
                        || !undeliverable(&self.paths.root, &home.persona_dir(id)?)
                            .map_err(DispatchError::internal_with_cause)?
                        || !store
                            .discard_persona_turn_locked(id, key, expected)
                            .map_err(DispatchError::internal_with_cause)?
                    {
                        return Err(changed());
                    }
                    discarded_count += 1;
                }
            }
            Ok(())
        })();
        result.map_err(|mut error| {
            if discarded_count > 0 {
                let values = error.values.get_or_insert_with(|| Box::new(json!({})));
                values["discardedCount"] = json!(discarded_count);
            }
            error
        })
    }

    pub(in crate::worker::dispatcher) fn persona_recover(
        &mut self,
        input: &Value,
    ) -> DispatchResult {
        let store = Store::local(self.paths).map_err(DispatchError::internal_with_cause)?;
        // Finish a durable decision before any new review, even a dry run.
        // Use the same lock order as discard_incomplete and reuse the live Core.
        if crate::platform::present(&self.paths.incomplete_journal())
            .map_err(DispatchError::internal_with_cause)?
        {
            let _delivery = self.work.lock_capture_delivery();
            let _links = self.work.lock_persona_links();
            let _queue = store.lock().map_err(DispatchError::internal_with_cause)?;
            if crate::platform::present(&self.paths.discard_stage())
                .map_err(DispatchError::internal_with_cause)?
            {
                return Err(conflict("Persona archival is pending"));
            }
            let _publish = self.work.publish_config();
            if let Err(mut error) = incomplete::resume_locked(self.paths, self.core()?) {
                error
                    .log_cause
                    .get_or_insert_with(|| error.message.to_string().into_boxed_str());
                self.log_error("admin.persona.recover", &error);
                return Err(conflict("Persona archival is pending"));
            }
        }
        // The contract admits exactly one discard action or a preview.
        #[derive(PartialEq)]
        enum Action {
            Preview,
            Remote,
            Turns,
        }
        let action = if input["dryRun"] == true {
            Action::Preview
        } else if input["discardIncompletePersonas"] == true {
            return self.discard_incomplete(&store, input);
        } else if input["discardRemoteSave"] == true {
            Action::Remote
        } else {
            self.discard_undeliverable(&store, input)?;
            Action::Turns
        };

        let _guard = self.recovery_lock(&store)?;
        let mut result = json!({});
        match store.remote_save_status() {
            Err(_) if action == Action::Turns => {}
            Err(e) => return Err(DispatchError::internal_with_cause(e)),
            Ok(mut status) => {
                if action == Action::Remote {
                    self.cancel.check()?;
                    let (digest, _) = status.take().ok_or_else(changed)?;
                    if input["expectedRemoteSaveDigest"] != digest {
                        return Err(changed());
                    }
                    store
                        .discard_remote_save_locked()
                        .map_err(DispatchError::internal_with_cause)?;
                    self.pending_delivery = None;
                }
                result["remoteSavePending"] = json!({
                    "present":status.is_some(),
                    "damaged":status.as_ref().is_some_and(|(_, damaged)| *damaged),
                    "digest":status.map(|(digest, _)| digest),
                });
            }
        }

        // A preview requires both queues. After a discard, omit an unreadable
        // unrelated queue instead of reporting it as empty or failing recovery.
        let filter = if action == Action::Turns {
            None
        } else {
            input["personaId"].as_str()
        };
        let groups = match self.recovery_turns(&store, filter) {
            Ok(groups) => groups,
            Err(_) if action == Action::Remote => return Ok(result),
            Err(e) => return Err(e),
        };
        let turns = sorted_turns(&groups);
        result["undeliverableDigest"] = json!(turn_digest(&turns)?);
        result["totalUndeliverableTurns"] = json!(turns.len());
        result["undeliverableTurns"] = groups
            .into_iter()
            .map(|(id, keys)| json!({"personaId":id,"count":keys.len()}))
            .collect();
        if action == Action::Preview {
            self.preview_incomplete(&mut result, filter)?;
        }
        Ok(result)
    }
}

#[test]
fn persona_recovery_contract_excludes_combined_discards() {
    assert!(!memnive_protocol::contract::operation_input(
        "admin.persona.recover",
        &json!({
            "dryRun": false, "discardRemoteSave": true, "expectedRemoteSaveDigest": "remote",
            "discardUndeliverableTurns": true, "expectedUndeliverableDigest": "turns"
        })
    ));
}
