//! Hookless connections submit complete turns. The SDK session is
//! independent of both the transport session and the Worker's connection ID.
use super::super::{denied, imports::conversation};
use super::{
    Connection, CoreDispatcher, DispatchError, DispatchResult, PARTNER_ID, PersonaAccess,
    PersonaSelection, Store, conflict, context::Retrieval, invalid, records, utterance_key,
};
use crate::{
    capture::{
        persona::{Admission, HttpLog, HttpPair, Message, Turn},
        persona_links::{HttpReceipt, TicketStatus},
    },
    encoding::sha256_hex,
};
use memnive_core::{Cancel, EnvironmentId, Period, SaveInput, SaveManyOutcome, ScopeId};
use serde_json::{Value, json};
use uuid::Uuid;

struct Target {
    access: PersonaAccess,
    generation: Uuid,
    session: String,
    key: String,
}

impl CoreDispatcher<'_> {
    fn http_target(&self, connection: &Connection, input: &Value) -> DispatchResult<Target> {
        if !connection.tool_client
            && !matches!(connection.persona_selection, PersonaSelection::Explicit(_))
        {
            return Err(denied());
        }
        // This also rechecks directory policy and recovers interrupted pairs.
        let access = self.persona_access(connection)?.ok_or_else(denied)?;
        // Keep the dedupe and forget keys stable when a bundle restores the same Notes Scope.
        let generation = Uuid::from_bytes(*access.notes.as_bytes());
        let identity = input["session"].as_str().expect("validated identity");
        let turn = input["turn"].as_str().expect("validated turn");
        let peer = connection.peer.map_or_default(|id| id.to_string());
        let session =
            sha256_hex(format!("http-persona-session:{peer}:{identity}"))[..40].to_owned();
        let key = sha256_hex(format!(
            "http-persona-turn:{}:{generation}:{session}:{turn}",
            access.binding.persona_id
        ));
        Ok(Target {
            access,
            generation,
            session,
            key,
        })
    }

    pub(in crate::worker::dispatcher) fn http_context(
        &self,
        input: &Value,
        connection: &Connection,
        search: &mut super::search::Search,
    ) -> DispatchResult {
        // The original deadline includes queue recovery on both dispatches.
        let deadline = search.deadline;
        let target = self.http_target(connection, input)?;
        let unavailable =
            || conflict("Persona context unavailable. Retry or save without a ticket");
        // Rebuild the snapshot on resume, after any intervening turns.
        let config = self.config()?;
        let work_boundary = config.work_boundary(&target.access.binding.persona_id);
        let mut request = self.persona_sessions.start(
            &target.access.binding.persona_id,
            Some(target.generation),
            &target.session,
            &target.key,
            config.persona_full_context_interval,
            work_boundary,
        );
        let retrieval = if input["contextMode"] == "incremental" {
            Retrieval::Incremental {
                history: &request.before,
                work_boundary,
            }
        } else {
            // Full-only callers should not evict incremental sessions.
            request.existing_only = true;
            Retrieval::Explicit { work_boundary }
        };
        let rendered = self.render_context(
            &target.access.persona,
            &target.access.binding.persona_id,
            &target.session,
            retrieval,
            input["query"].as_str().expect("validated query"),
            search,
        )?;
        if search.pending() {
            return Ok(Value::Null);
        }
        let rendered = rendered.ok_or_else(unavailable)?;
        let context = rendered.text.ok_or_else(unavailable)?;
        let epoch = self.restore_epoch()?;
        let ticket = Store::local(self.paths)
            .and_then(|store| {
                store.issue_remote_turn(
                    &target.key,
                    &target.access.binding.persona_id,
                    target.generation,
                    epoch,
                    &target.session,
                    deadline,
                )
            })
            .map_err(DispatchError::internal_with_cause)?
            .ok_or_else(unavailable)?;
        // A full render refreshes the baseline for an already tracked session.
        let kind = if rendered.delivery.full {
            "full"
        } else {
            "incremental"
        };
        self.record_context(request, rendered.delivery, search)?;
        Ok(json!({"context":context,"contextTicket":ticket,"contextKind":kind}))
    }

    fn http_epoch(&self, store: &Store, scope: Uuid) -> DispatchResult<Option<Uuid>> {
        let permission = self
            .config()?
            .scope_permission(ScopeId::from_bytes(scope.into_bytes()));
        if !permission.captures() || self.work.lock().capture.policy_failed {
            return Ok(None);
        }
        Ok(store.policy().ok().and_then(|policy| {
            policy
                .scopes
                .iter()
                .find(|s| s.scope.id == scope && s.allow_capture)
                .and_then(|s| s.scope.epoch.parse().ok())
                .filter(|epoch| permission.capture_epoch == Some(*epoch))
        }))
    }

    fn http_log(
        &self,
        store: &Store,
        connection: &Connection,
        input: &Value,
    ) -> DispatchResult<Option<HttpLog>> {
        let Some(log) = &connection.capture_scope else {
            return Ok(None);
        };
        let scope = Uuid::from_bytes(*log.id.as_bytes());
        let Some(epoch) = self.http_epoch(store, scope)? else {
            return Ok(None);
        };
        Ok(Some(HttpLog {
            session: Some(
                input["session"]
                    .as_str()
                    .expect("validated identity")
                    .into(),
            ),
            source_tag: input["sourceTag"].as_str().map(str::to_owned),
            scope,
            epoch: Some(epoch),
            environment: Uuid::from_bytes(*self.origin_id(connection)?.as_bytes()),
            time_zone: self.save_time_zone(connection)?,
        }))
    }

    pub(in crate::worker::dispatcher) fn http_turn(
        &self,
        input: &Value,
        connection: &Connection,
    ) -> DispatchResult {
        let Target {
            access,
            generation,
            session,
            key,
        } = self.http_target(connection, input)?;
        let store = Store::local(self.paths).map_err(DispatchError::internal_with_cause)?;
        let occurred_at = records::time(&input["occurredAt"])?
            .unwrap_or_else(|| chrono::Utc::now().timestamp_millis());
        let message = |field: &str| {
            let message = Message {
                text: input[field].as_str().expect("validated message").into(),
                occurred_at,
            };
            if !message.valid()
                || message
                    .text
                    .encode_utf16()
                    .nth(crate::history::chunks::MAX_CHUNK_UTF16_UNITS)
                    .is_some()
            {
                return Err(invalid("Invalid persona message after redaction"));
            }
            Ok(message)
        };
        // Look up the issuing turn, since the current key changes with the persona.
        let supplied = if let Some(ticket) = input["contextTicket"].as_str() {
            match store
                .ticket_status(self.restore_epoch()?, ticket)
                .map_err(DispatchError::internal_with_cause)?
            {
                TicketStatus::Unknown => false,
                TicketStatus::Stale => {
                    return Err(conflict(
                        "Persona context is unknown or expired after restore. Request memory_persona_context again",
                    ));
                }
                TicketStatus::Issued {
                    turn,
                    persona_id,
                    generation: issued,
                    session: origin,
                } => {
                    if persona_id != access.binding.persona_id || issued != generation {
                        return Err(conflict(
                            "Persona changed. Request memory_persona_context again",
                        ));
                    }
                    turn == key && origin == session
                }
            }
        } else {
            false
        };
        let fingerprint = input["fingerprint"]
            .as_str()
            .expect("validated fingerprint");
        let mut turn = Turn::pair(
            key,
            access.binding,
            generation,
            session,
            message("prompt")?,
            message("reply")?,
            supplied,
        );
        turn.http = Some(HttpPair {
            fingerprint: fingerprint.into(),
            log: self.http_log(&store, connection, input)?,
        });
        let different = || conflict("The persona turn already has different content");
        let admission = store
            .receive_pair(&turn)
            .inspect_err(|_| self.schedule_new_persona_retry())
            .map_err(DispatchError::internal_with_cause)?;
        match admission {
            Admission::Forgotten => return Err(conflict("The persona turn was forgotten")),
            Admission::Gone => return Err(conflict("The persona turn is unavailable")),
            Admission::Invalid => return Err(different()),
            Admission::TooLarge => {
                return Err(invalid("The persona turn exceeds the 16 MiB record limit"));
            }
            Admission::Pending => {
                let delivered = self.deliver_persona(&store, &turn.key, Some(&turn.binding));
                if !matches!(delivered, Ok(true)) {
                    self.schedule_new_persona_retry();
                }
                if !delivered? {
                    return Err(conflict("The persona turn could not be delivered"));
                }
            }
            Admission::Committed => {}
        }
        let saved = store
            .http_receipt(&turn.key)
            .map_err(DispatchError::internal_with_cause)?;
        if saved.fingerprint != fingerprint {
            return Err(different());
        }
        if matches!(admission, Admission::Committed) {
            // Text release preserves the utterance trace. Forgetting either
            // side through Memnive removes the pair and its trace together.
            let (utterance, _) = access
                .persona
                .turn_inputs(PARTNER_ID, &utterance_key(&turn.key))?
                .ok_or_else(|| conflict("The persona turn is unavailable"))?;
            if access
                .persona
                .forget_preview(PARTNER_ID, &[utterance], &self.cancel)?
                .traces
                .is_empty()
            {
                return Err(conflict("The persona turn was forgotten"));
            }
        }
        Ok(json!({"captured":saved.captured,"contextSupplied":saved.context_supplied}))
    }

    pub(super) fn finish_http_pair(
        &self,
        store: &Store,
        turn: &Turn,
        http: &HttpPair,
    ) -> DispatchResult<()> {
        let captured = match &http.log {
            Some(log) => {
                let enabled =
                    log.epoch.is_some() && self.http_epoch(store, log.scope)? == log.epoch;
                self.capture_http_pair(store, turn, log, enabled)?
            }
            None => false,
        };
        store
            .record_http_receipt(
                &turn.key,
                &HttpReceipt {
                    fingerprint: http.fingerprint.clone(),
                    occurred_at: turn.prompt.occurred_at,
                    context_supplied: turn.context_supplied,
                    captured,
                },
            )
            .map_err(DispatchError::internal_with_cause)
    }

    // A crash can leave both originals in Core before the first link is staged.
    // Resolve only keys already present in this Scope, never admit a new save
    // while planning deletion. The dispatcher serializes HTTP writes and forget.
    pub(in crate::worker::dispatcher) fn repair_http_links(
        &self,
        scope: ScopeId,
    ) -> DispatchResult<()> {
        self.for_started_http_pairs(scope, |store, turn, log| {
            self.capture_http_pair(store, turn, log, false)?;
            Ok(())
        })
    }

    // Purge removes Core's dedupe keys. Finish the durable replay check
    // before deleting even the first page of originals.
    pub(in crate::worker::dispatcher) fn finish_http_before_purge(
        &self,
        scope: ScopeId,
        period: Option<Period>,
    ) -> DispatchResult<()> {
        if self
            .paths
            .archival_pending()
            .map_err(DispatchError::internal_with_cause)?
        {
            return Err(conflict(
                "Purge aborted because persona archival is pending",
            ));
        }
        self.for_started_http_pairs(scope, |store, turn, log| {
            if let Some(period) = period
                && !period.contains(turn.prompt.occurred_at)
                && !turn
                    .reply
                    .as_ref()
                    .is_some_and(|reply| period.contains(reply.occurred_at))
            {
                return Ok(());
            }
            // Delivery can retire a stale pair without committing it.
            if !self.deliver_persona(store, &turn.key, Some(&turn.binding))?
                && store
                    .started_http_pair(&turn.key, log.scope)
                    .map_err(DispatchError::internal_with_cause)?
                    .is_some()
            {
                return Err(conflict("Persona delivery is pending"));
            }
            Ok(())
        })
        .map_err(|mut error| {
            error.message =
                "Purge aborted because a pending HTTP persona turn could not be completed".into();
            error
        })
    }

    fn for_started_http_pairs(
        &self,
        scope: ScopeId,
        visit: impl Fn(&Store, &Turn, &HttpLog) -> DispatchResult<()>,
    ) -> DispatchResult<()> {
        let Some(store) =
            Store::persona_queue(self.paths).map_err(DispatchError::internal_with_cause)?
        else {
            return Ok(());
        };
        // Completion removes pending files. Finish reading the directory first.
        let keys = store
            .persona_keys()
            .and_then(Iterator::collect::<std::io::Result<Vec<_>>>)
            .map_err(DispatchError::internal_with_cause)?;
        for key in keys {
            if let Some(turn) = store
                .started_http_pair(&key, Uuid::from_bytes(*scope.as_bytes()))
                .map_err(DispatchError::internal_with_cause)?
                && let Some(log) = turn.http.as_ref().and_then(|pair| pair.log.as_ref())
            {
                visit(&store, &turn, log)?;
            }
        }
        Ok(())
    }

    fn capture_http_pair(
        &self,
        store: &Store,
        turn: &Turn,
        log: &HttpLog,
        enabled: bool,
    ) -> DispatchResult<bool> {
        let scope_id = ScopeId::from_bytes(log.scope.into_bytes());
        let core = self.core()?;
        let cancel = Cancel::new();
        // Older pending pairs may already have saved both rows under the SDK session.
        let conversation_id = conversation(log.session.as_deref().unwrap_or(&turn.session))?;
        let messages = [
            ("user", &turn.prompt),
            ("assistant", turn.reply.as_ref().expect("complete pair")),
        ];
        let keys = messages
            .map(|(speaker, _)| format!("memnive-http-turn:{}:{speaker}", turn.key).into_bytes());
        let existing = if enabled {
            None
        } else {
            Some(core.dedupe_scopes(&keys, &cancel)?)
        };
        let mut inputs = Vec::with_capacity(2);
        for (i, ((speaker, message), key)) in messages.into_iter().zip(keys).enumerate() {
            if existing
                .as_ref()
                .is_some_and(|scopes| !scopes[i].contains(&scope_id))
            {
                continue;
            }
            inputs.push(SaveInput {
                scope_id,
                environment_id: EnvironmentId::from_bytes(log.environment.into_bytes()),
                time_zone: log.time_zone.clone(),
                conversation_id: Some(conversation_id),
                speaker: Some(speaker.into()),
                body: message.text.clone(),
                source_tag: Some(
                    log.source_tag
                        .as_deref()
                        .unwrap_or(crate::capture::HTTP_SOURCE)
                        .into(),
                ),
                occurred_at: Some(message.occurred_at),
                dedupe_key: Some(key),
            });
        }
        if inputs.is_empty() {
            return Ok(false);
        }
        let publication = self.work.lock_persona_links();
        for outcome in core.save_many(&inputs, &cancel)? {
            let id = match outcome {
                SaveManyOutcome::Saved(id) | SaveManyOutcome::Duplicate(id) => id,
                SaveManyOutcome::Conflict => return Err(conflict("Conflicting work log entry")),
                SaveManyOutcome::Invalid(_) => return Err(invalid("Invalid work log entry")),
            };
            store
                .link_remote_original(&turn.key, log.scope, Uuid::from_bytes(*id.as_bytes()))
                .map_err(DispatchError::internal_with_cause)?;
        }
        drop(publication);
        if enabled {
            self.work.wake_lanes();
        }
        Ok(inputs.len() == 2)
    }
}
