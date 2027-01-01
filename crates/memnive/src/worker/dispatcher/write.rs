use super::{
    CoreDispatcher, DispatchError, DispatchResult, Storage, confirmation,
    connection::{Connection, id},
    denied,
    read::{claim_evidence, snapshot},
    reason, records,
};
use crate::{
    encoding::{hex, sha256_hex},
    keys::{self, FINGERPRINT_KEY, MemoryKeyStore, REDACTION_KEY},
    redaction,
};
use chrono::Utc;
use memnive_core::{ConversationId, Core, InputId, SaveInput, ScopeId, SearchRef, TopicId};
use serde_json::{Value, json};
use std::collections::BTreeSet;

const CONFIRMATION_PURPOSE: &str = "memnive-forget";
const PREVIEW_SCALARS: usize = 1_000;

pub(super) fn key(home: &std::path::Path, name: &str) -> DispatchResult<[u8; 32]> {
    MemoryKeyStore::for_home(home)
        .and_then(|store| store.read(name))
        .ok()
        .flatten()
        .ok_or_else(|| {
            let error = DispatchError::new(
                "FAILED_PRECONDITION",
                -32002,
                "Memory protection key is unavailable",
            );
            if name == REDACTION_KEY {
                reason(error, "REDACTION_KEY_UNAVAILABLE")
            } else {
                error
            }
        })
}

pub(in crate::worker) fn redactor(
    home: &std::path::Path,
) -> DispatchResult<impl Fn(&str) -> String + use<>> {
    let key = key(home, REDACTION_KEY)?;
    Ok(move |text: &str| {
        redaction::redact_text(text, |bytes| keys::digest(&key, REDACTION_KEY, bytes)).value
    })
}

fn conversation(home: &std::path::Path, external: &str) -> DispatchResult<ConversationId> {
    let key = key(home, FINGERPRINT_KEY)?;
    let digest = keys::digest(&key, "memnive-remember-conversation", external.as_bytes());
    let mut bytes: [u8; 16] = digest[..16].try_into().expect("16 digest bytes");
    // RFC 9562 version 8: application-assigned UUID with the RFC variant.
    bytes[6] = (bytes[6] & 0x0f) | 0x80;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Ok(ConversationId::from_bytes(bytes))
}

pub(in crate::worker) fn protect(
    home: &std::path::Path,
    input: &mut Value,
    external: Option<&str>,
) -> DispatchResult<()> {
    let redact = redactor(home)?;
    if let Some(statement) = input["statement"].as_str() {
        let masked = redact(statement);
        psynive_core::Psynive::validate_learning_direction(&masked)?;
        input["statement"] = masked.into();
    }
    if let Some(body) = input["body"].as_str() {
        input["body"] = json!(redact(body));
        if input.get("conversationId").is_none()
            && let Some(external) = external
        {
            input["conversationId"] = json!(conversation(home, external)?.to_string());
        }
    }
    if let Some(tag) = input["sourceTag"].as_str() {
        input["sourceTag"] = json!(redact(tag));
    }
    Ok(())
}

impl CoreDispatcher<'_> {
    pub(super) fn write(
        &self,
        method: &str,
        input: &Value,
        connection: &Connection,
    ) -> DispatchResult {
        let core = self.core()?;
        if method == "memory.forget" {
            return self.forget(core, connection, input);
        }
        if method == "memory.remember"
            && let Some(scope) = input.get("scope").map(id::<ScopeId>)
            && !connection.can_write(scope)
            && let Ok(Some(access)) = self.work_persona_access(connection)
            && access.notes == scope
        {
            if input.get("retryKey").is_some() {
                return Err(super::invalid("Persona notes do not support retryKey"));
            }
            return access.remember(self, input, connection);
        }
        let scope = self.write_scope(&input["scope"], connection)?;
        let config = self.config()?;
        if config.scope_permission(scope).is_log() {
            return Err(denied());
        }
        match method {
            "memory.remember" => self.remember(core, scope, input, connection),
            "topic.rebuild" => {
                self.check_rebuild_generation(&config, scope)?;
                let count = core.rebuild_topic(scope, id::<TopicId>(&input["id"]), &self.cancel)?;
                Ok(json!({"deletedTopics":count}))
            }
            _ => unreachable!("routed write operation"),
        }
    }

    pub(super) fn key(&self, name: &str) -> DispatchResult<[u8; 32]> {
        key(&self.paths.home, name)
    }

    pub(super) fn redactor(&self) -> DispatchResult<impl Fn(&str) -> String> {
        redactor(&self.paths.home)
    }

    pub(super) fn capture(&self, input: &Value, connection: &Connection) -> DispatchResult {
        let Some(log) = &connection.capture_scope else {
            return Ok(json!({"status":"skipped","stored":false,"reason":"captureScopeUnset"}));
        };
        // Recheck the live switch, even if the client just read session.get.
        if !self.captures(connection)? {
            return Ok(json!({"status":"skipped","stored":false,"reason":"captureOff"}));
        }
        let conversation =
            super::imports::conversation(input["session"].as_str().expect("validated session"))?;
        let event = input["event"].as_str().expect("validated event");
        let save = SaveInput {
            environment_id: self.origin_id(connection)?,
            time_zone: self.save_time_zone(connection)?,
            scope_id: log.id,
            body: input["body"].as_str().expect("validated body").to_owned(),
            speaker: input["speaker"].as_str().map(str::to_owned),
            source_tag: Some(
                input["sourceTag"]
                    .as_str()
                    .unwrap_or(crate::capture::HTTP_SOURCE)
                    .into(),
            ),
            occurred_at: records::time(&input["occurredAt"])?,
            conversation_id: Some(conversation),
            // Same per-Scope key as a single Hook chunk. The event includes the
            // source, conversation, speaker and original text, but no timestamp.
            dedupe_key: Some(format!("memnive-capture:{conversation}:{event}:0").into_bytes()),
        };
        match self.core()?.save_observed_now(&save, &self.cancel) {
            Ok(id) => Ok(json!({"id":id.to_string()})),
            // A retry with changed observation metadata cannot replace the first record.
            Err(memnive_core::Error::Conflict) => {
                Ok(json!({"status":"skipped","stored":false,"reason":"alreadyCaptured"}))
            }
            Err(error) => Err(error.into()),
        }
    }

    pub(super) fn save_time_zone(&self, connection: &Connection) -> DispatchResult<Option<String>> {
        if connection.peer.is_none() {
            return Ok(None);
        }
        let super::relay::Context::Operation {
            time_zone: Some(zone),
            ..
        } = &self.context
        else {
            return Err(super::invalid("Missing terminal time zone"));
        };
        Ok(Some(zone.clone()))
    }

    fn remember(
        &self,
        core: &Core,
        scope: ScopeId,
        input: &Value,
        connection: &Connection,
    ) -> DispatchResult {
        let mut protected;
        let time_zone = self.save_time_zone(connection)?;
        let input = if connection.peer.is_some() {
            input
        } else {
            protected = input.clone();
            protect(
                &self.paths.home,
                &mut protected,
                connection.external_session.as_deref(),
            )?;
            &protected
        };
        let mut save = SaveInput {
            environment_id: self.origin_id(connection)?,
            time_zone,
            scope_id: scope,
            body: input["body"].as_str().expect("validated body").to_owned(),
            source_tag: input["sourceTag"].as_str().map(str::to_owned),
            speaker: input["speaker"].as_str().map(str::to_owned),
            occurred_at: records::time(&input["occurredAt"])?,
            conversation_id: input.get("conversationId").map(id),
            dedupe_key: None,
        };
        // Only explicit hookless retry IDs bind a single payload. Core compares
        // its content_hash under the same per-Scope key, including across relays.
        save.dedupe_key = Some(if let Some(id) = input["retryKey"].as_str() {
            format!("memnive-remember-retry:{scope}:{id}").into_bytes()
        } else {
            // Ordinary conversations can contain many distinct Memories.
            let fields = json!([
                save.body,
                save.source_tag,
                save.speaker,
                save.occurred_at,
                save.conversation_id.map(|id| id.to_string()),
            ]);
            format!(
                "memnive-remember:{scope}:{}",
                sha256_hex(fields.to_string())
            )
            .into_bytes()
        });
        // A Memory saved without an observation time was observed now.
        // Reconnecting changes the conversation ID, so keyed retries compare against the stored one.
        let saved = if input.get("retryKey").is_some() {
            core.save_observed_now_reusing_conversation(&save, &self.cancel)?
        } else {
            core.save_observed_now(&save, &self.cancel)?
        };
        Ok(json!({"id":saved.to_string()}))
    }

    fn forget(&self, core: &Core, connection: &Connection, input: &Value) -> DispatchResult {
        let config = self.config()?;
        let mut scopes: Vec<_> = self
            .current_scopes()?
            .into_iter()
            .filter(|s| {
                connection.can_write(s.id)
                    || (connection
                        .capture_scope
                        .as_ref()
                        .is_some_and(|log| log.id == s.id)
                        && config.scope_permission(s.id).is_log())
            })
            .map(|s| s.id)
            .collect();
        // Resolving persona access retries queued turns. Locate work originals first
        // so even a preview without an explicit Scope can cancel a pending pair.
        let requested = input.get("scope").map(id::<ScopeId>);
        let located = if connection.persona_mcp && requested.is_none() && !scopes.is_empty() {
            match self.forget_targets(core, &scopes, &input["targets"]) {
                Ok(targets) => Some(targets),
                Err(error) if error.code == "SCOPE_DENIED" => None,
                Err(error) => return Err(error),
            }
        } else {
            None
        };
        let persona = if located.is_some() || requested.is_some_and(|s| scopes.contains(&s)) {
            None
        } else {
            self.work_persona_access(connection).ok().flatten()
        };
        if let Some(access) = &persona {
            scopes.push(access.notes);
            scopes.extend(access.conversation.iter().map(|s| s.id));
        }
        let notes = |scope| persona.as_ref().filter(|access| access.notes == scope);
        let conversation = |scope| {
            persona
                .as_ref()
                .filter(|access| access.conversation.as_ref().is_some_and(|s| s.id == scope))
        };
        if let Some(requested) = requested {
            scopes.retain(|scope| *scope == requested);
        }
        if scopes.is_empty() {
            return Err(denied());
        }
        let Storage::Available { generation, .. } = &self.storage else {
            unreachable!("Core must be open")
        };
        let now = Utc::now().timestamp_millis();
        let key = self.key(FINGERPRINT_KEY)?;
        // Explicit work deletion follows the original destination even for
        // peers without persona access. Only counts appear in the notices.
        let turn_plan = |scope, ids: &mut BTreeSet<_>| -> DispatchResult<_> {
            let plan = if let Some(access) = conversation(scope) {
                access.conversation_plan(ids, &self.cancel)
            } else if let Some(access) = notes(scope) {
                access.notes_plan(ids, &self.cancel)
            } else {
                if config.scope_permission(scope).is_log() {
                    self.repair_http_links(scope)?;
                }
                self.turn_plan(scope, ids)
            }?;
            let digest = if plan.is_empty() {
                None
            } else {
                Some(plan.digest(self.restore_epoch()?))
            };
            Ok((plan, digest))
        };
        // A persona plan survives a Worker restart within the same restore epoch.
        // Work-only confirmations remain tied to this Worker generation.
        let message = |scope, ids: &BTreeSet<_>, issued: &Value, digest: Option<[u8; 32]>| {
            let binding = digest
                .as_ref()
                .map_or(generation.as_slice(), |d| d.as_slice());
            confirmation_message(scope, ids, binding, issued)
        };
        if input["mode"] == "preview" {
            let (scope, mut ids) = match located {
                Some(targets) => targets,
                None => self.forget_targets(core, &scopes, &input["targets"])?,
            };
            let (plan, digest) = turn_plan(scope, &mut ids)?;
            let items = self.forget_items(core, scope, &ids)?;
            let notices = plan.notices();
            let confirmation =
                confirmation::issue(&key, now, |issued| message(scope, &ids, issued, digest))?;
            Ok(
                json!({"mode":"preview","scope":scope.to_string(),"items":items,
                "confirmation":confirmation,
                "notices":notices}),
            )
        } else {
            let scope = scopes[0]; // Execute requires the Scope bound to the confirmation.
            let ids: BTreeSet<InputId> = input["ids"]
                .as_array()
                .expect("validated IDs")
                .iter()
                .map(id)
                .collect();
            // The confirmation binds the previewed IDs, so half a turn fails below.
            let (plan, digest) = turn_plan(scope, &mut ids.clone())?;
            confirmation::verify(
                &key,
                &input["confirmation"],
                now,
                "Forget confirmation is invalid or expired",
                |issued| message(scope, &ids, issued, digest),
            )?;
            let ids: Vec<_> = ids.into_iter().collect();
            let _deletion = self.work.record_deletion();
            let (deleted, notice) =
                if let Some(access) = conversation(scope).or_else(|| notes(scope)) {
                    let pending = access.forget_direct(self, &ids, plan)?;
                    (ids, pending)
                } else {
                    self.forget_turns(scope, &ids, plan)?
                };
            let ids = deleted.iter().map(ToString::to_string).collect::<Vec<_>>();
            if let Some(pending) = notice {
                // Keep the negotiated execute result unchanged. This delivery
                // is already durable, so the caller must not resubmit it.
                let mut accepted = reason(
                    DispatchError::new(
                        "FAILED_PRECONDITION",
                        -32002,
                        format!(
                            "Forgetting accepted. {pending} is pending and will complete automatically."
                        ),
                    ),
                    "CAPTURE_DELIVERY_FAILED",
                );
                accepted.values = Some(Box::new(json!({"kind":"ForgettingAccepted","ids":ids})));
                return Err(accepted);
            }
            Ok(json!({"mode":"execute","ids":ids}))
        }
    }

    pub(super) fn forget_items(
        &self,
        core: &Core,
        scope: ScopeId,
        ids: &BTreeSet<InputId>,
    ) -> DispatchResult<Vec<Value>> {
        let mut items = Vec::new();
        for id in ids {
            let memory = core.get(scope, *id, &self.cancel)?.ok_or_else(denied)?;
            let total = memory.body.chars().count();
            let text: String = memory.body.chars().take(PREVIEW_SCALARS).collect();
            let end = total.min(PREVIEW_SCALARS);
            items.push(
                json!({"id":id.to_string(),"excerpt":{"text":text,"start":0,"end":end,"total":total,
                    "omittedBefore":false,"omittedAfter":end<total}}),
            );
        }
        Ok(items)
    }

    fn forget_targets(
        &self,
        core: &Core,
        scopes: &[ScopeId],
        targets: &Value,
    ) -> DispatchResult<(ScopeId, BTreeSet<InputId>)> {
        let mut selected = None;
        let mut ids = BTreeSet::new();
        for target in targets.as_array().expect("validated targets") {
            let (record, at) = records::target(target, None)?;
            let mut found = None;
            for &scope in scopes {
                if let SearchRef::Memory(id) = record {
                    if core.get(scope, id, &self.cancel)?.is_none() {
                        continue;
                    }
                    ids.insert(id);
                } else {
                    let at = snapshot(core, at, &self.cancel)?;
                    let reference = records::knowledge_ref(record).expect("knowledge target");
                    let Some(target) = core.get_knowledge(scope, reference, at, &self.cancel)?
                    else {
                        continue;
                    };
                    let evidence = claim_evidence(core, scope, target, at, &self.cancel)?;
                    if evidence.is_empty() {
                        return Err(denied());
                    }
                    ids.extend(evidence.into_iter().map(|(_, span)| span.input_id));
                }
                found = Some(scope);
                break;
            }
            let scope = found.ok_or_else(denied)?;
            if selected
                .replace(scope)
                .is_some_and(|previous| previous != scope)
            {
                return Err(reason(
                    super::invalid("Forget targets span multiple Scopes"),
                    "FORGET_MULTIPLE_SCOPES",
                ));
            }
        }
        Ok((selected.ok_or_else(denied)?, ids))
    }
}

pub(super) fn confirmation_message(
    scope: ScopeId,
    ids: &BTreeSet<InputId>,
    binding: &[u8],
    issued: &Value,
) -> DispatchResult<Vec<u8>> {
    let ids: Vec<_> = ids.iter().map(ToString::to_string).collect();
    Ok(serde_json::to_vec(&(
        CONFIRMATION_PURPOSE,
        scope.to_string(),
        ids,
        hex(binding),
        issued,
    ))?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::PlatformPaths;

    use memnive_protocol::session::Dispatcher;
    use uuid::Uuid;

    #[test]
    fn keyed_remember_retries_reuse_conversation_conflict_on_changes_and_save_after_forget() {
        let (_home, paths) = super::super::tests::home();
        let mut dispatcher = CoreDispatcher::new(&paths, Storage::open(&paths));
        let scope = dispatcher
            .core()
            .unwrap()
            .create_scope("work", &[], &[], &dispatcher.cancel)
            .unwrap();
        let hello = dispatcher
            .hello(
                &json!({
                    "connectionKind":"scoped",
                    "memoryAccess":{"readScopes":["work"],"writeScopes":["work"],"writeScope":"work"}
                }),
                "",
            )
            .unwrap();
        let remember = |dispatcher: &mut CoreDispatcher<'_>, input: &Value| {
            dispatcher.operation(
                "memory.remember",
                input,
                &json!(Uuid::now_v7()),
                &hello,
                &Value::Null,
            )
        };
        let conversation_id = ConversationId::from_bytes(*Uuid::now_v7().as_bytes());
        let other_conversation_id = ConversationId::from_bytes(*Uuid::now_v7().as_bytes());
        let original = json!({
            "body":"remembered text",
            "speaker":"assistant",
            "sourceTag":"session",
            "occurredAt":"2025-01-02T03:04:05Z",
            "conversationId":conversation_id.to_string(),
            "retryKey":"a".repeat(64),
        });
        let first = remember(&mut dispatcher, &original).unwrap()["value"].clone();
        let first_id: InputId = first["id"].as_str().unwrap().parse().unwrap();

        let mut retry = original.clone();
        retry["conversationId"] = json!(other_conversation_id.to_string());
        assert_eq!(
            remember(&mut dispatcher, &retry).unwrap()["value"]["id"],
            first["id"]
        );
        let stored = dispatcher
            .core()
            .unwrap()
            .get(scope, first_id, &dispatcher.cancel)
            .unwrap()
            .unwrap();
        assert_eq!(stored.attributes.conversation_id, Some(conversation_id));

        for (field, changed) in [
            ("body", json!("changed text")),
            ("speaker", json!("user")),
            ("sourceTag", json!("different session")),
            ("occurredAt", json!("2025-01-02T03:04:06Z")),
        ] {
            let mut changed_input = original.clone();
            changed_input[field] = changed;
            assert_eq!(
                remember(&mut dispatcher, &changed_input).unwrap_err().code,
                "CONFLICT",
                "changing {field} must conflict"
            );
        }

        let preview = dispatcher
            .operation(
                "memory.forget",
                &json!({"mode":"preview","targets":[{"kind":"memory","id":first["id"]}]}),
                &json!(Uuid::now_v7()),
                &hello,
                &Value::Null,
            )
            .unwrap()["value"]
            .clone();
        dispatcher
            .operation(
                "memory.forget",
                &json!({
                    "mode":"execute",
                    "scope":preview["scope"],
                    "ids":[first["id"]],
                    "confirmation":preview["confirmation"],
                }),
                &json!(Uuid::now_v7()),
                &hello,
                &Value::Null,
            )
            .unwrap();
        let after_forget = remember(&mut dispatcher, &retry).unwrap()["value"].clone();
        assert_ne!(after_forget["id"], first["id"]);
        let after_id: InputId = after_forget["id"].as_str().unwrap().parse().unwrap();
        let after_stored = dispatcher
            .core()
            .unwrap()
            .get(scope, after_id, &dispatcher.cancel)
            .unwrap()
            .unwrap();
        assert_eq!(
            after_stored.attributes.conversation_id,
            Some(other_conversation_id)
        );
    }

    #[test]
    fn remember_reuses_the_id_for_the_same_redacted_body_and_scope() {
        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        MemoryKeyStore::for_home(home.path())
            .unwrap()
            .ensure_base_keys()
            .unwrap();
        let mut dispatcher = CoreDispatcher::new(&paths, Storage::open(&paths));
        dispatcher
            .core()
            .unwrap()
            .create_scope("global", &[], &[], &dispatcher.cancel)
            .unwrap();
        let other = dispatcher
            .core()
            .unwrap()
            .create_scope("other", &[], &[], &dispatcher.cancel)
            .unwrap();
        let hello = dispatcher.hello(&json!({
            "connectionKind":"scoped",
            "memoryAccess": { "readScopes":["global","other"], "writeScopes":["global","other"], "writeScope":"global" }
        }), "").unwrap();
        let mut remember = |params: Value| {
            dispatcher
                .operation(
                    "memory.remember",
                    &params,
                    &json!(Uuid::now_v7()),
                    &hello,
                    &Value::Null,
                )
                .unwrap()["value"]["id"]
                .clone()
        };
        let body = "token ghp_synthetic12345678901234567890";
        let first = remember(json!({"body":body}));
        assert_eq!(remember(json!({"body":body})), first);
        assert_ne!(remember(json!({"body":"a different body"})), first);
        assert_ne!(
            remember(json!({"scope":other.to_string(),"body":body})),
            first
        );
        let tagged = remember(json!({"body":body, "sourceTag":"different source"}));
        assert_ne!(tagged, first);
        assert_eq!(
            remember(json!({"body":body, "sourceTag":"different source"})),
            tagged
        );
        assert_ne!(
            remember(json!({"body":body, "conversationId":Uuid::now_v7().to_string()})),
            first
        );
        let redacted = dispatcher.redactor().unwrap()(body);
        assert_ne!(redacted, body);
        let reply = dispatcher
            .operation(
                "memory.remember",
                &json!({"body":redacted}),
                &json!(Uuid::now_v7()),
                &hello,
                &Value::Null,
            )
            .unwrap();
        assert_eq!(reply["value"]["id"], first);
    }
}
