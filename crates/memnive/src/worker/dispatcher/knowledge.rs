use super::{
    CoreDispatcher, DispatchError, DispatchResult, Storage,
    admin::config_error,
    confirmation,
    connection::{Connection, PersonaRead, id},
    denied, not_found, reason, records,
};
use crate::{
    encoding::hex,
    keys::FINGERPRINT_KEY,
    platform::config::{Config, ScopePermission},
    providers::registry::Provider,
    worker::work::{Capability, EMBEDDING_REQUIRED, Kind},
};
use chrono::Utc;
use memnive_core::{
    AcceptedGenerators, Cancel, ConversationExtraction, ConversationPosition, ConversationSummary,
    Core, FailedTargets, GeneratorId, GroupId, ScopeId, Stage,
};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashSet};

impl Connection {
    pub(super) fn knowledge_scope(&self, input: &Value) -> DispatchResult<ScopeId> {
        let scope = id(&input["scopeId"]);
        if self.global_admin || self.dashboard_scope == Some(scope) {
            Ok(scope)
        } else {
            Err(denied())
        }
    }
}

impl CoreDispatcher<'_> {
    pub(super) fn outdated_knowledge(
        &self,
        input: &Value,
        connection: &Connection,
    ) -> DispatchResult {
        let requested = input.get("scopeId").map(id::<ScopeId>);
        if requested.is_some_and(|scope| !connection.can_read(scope)) {
            return Err(denied());
        }
        let core = self.core()?;
        let scopes = match requested {
            Some(scope) => vec![scope],
            None => self.read_scopes(input, connection, None, PersonaRead::None)?,
        };
        let config = self.config()?;
        let provider = self.work.selected(Capability::Generation, &config);
        let ids = extraction_ids(provider.as_ref());
        let accepted = accepted_generators(ids.as_ref());
        let mut items = Vec::new();
        for scope in scopes {
            let groups = core.list_outdated_conversations(scope, &accepted, 100, &self.cancel)?;
            let entities = core.count_entities(scope, &self.cancel)?;
            if !groups.is_empty() || entities > 0 {
                items.push(json!({
                    "scopeId":scope.to_string(),
                    "conversations":{"count":groups.len(),"more":groups.len() == 100},
                    "entities":entities
                }));
            }
        }
        Ok(json!({"items":items}))
    }

    pub(super) fn knowledge_sessions(
        &self,
        input: &Value,
        connection: &Connection,
    ) -> DispatchResult {
        let scope = id(&input["scopeId"]);
        if !connection.can_read(scope) {
            return Err(denied());
        }
        let after = input["cursor"].as_str().map(decode_position).transpose()?;
        let limit = super::integer::<u32>(&input["limit"])?.unwrap_or(50);
        let config = self.config()?;
        let provider = self.work.selected(Capability::Generation, &config);
        let ids = extraction_ids(provider.as_ref());
        let accepted = accepted_generators(ids.as_ref());
        let core = self.core()?;
        // The first hundred outdated conversations open the list. The pages after the
        // first follow time order alone, so one of them comes again at its own time:
        // the reader keeps the row it already has.
        let mut conversations = Vec::new();
        if after.is_none() {
            let outdated = core.list_outdated_conversations(scope, &accepted, 100, &self.cancel)?;
            conversations =
                core.conversation_summaries(scope, &accepted, &outdated, &self.cancel)?;
            conversations.sort_by_key(|c| c.first_at);
        }
        let opening: HashSet<_> = conversations.iter().map(|c| c.group_id).collect();
        let page = core.list_conversations(scope, &accepted, limit, after, &self.cancel)?;
        conversations.extend(
            page.conversations
                .into_iter()
                .filter(|c| !opening.contains(&c.group_id)),
        );
        let labels = self.environment_labels(connection)?;
        let items: Vec<_> = conversations
            .iter()
            .map(|c| labels.mark(session_item(c), c.environment_id))
            .collect();
        let mut result = json!({"items":items});
        if let Some(next) = page.next {
            let (first_at, row_id) = next.to_parts();
            result["nextCursor"] = json!(format!("{first_at}_{row_id}"));
        }
        if let Err(code) = self.rebuild_provider(&config, scope, provider) {
            result["rebuildBlocked"] = json!({"code":code,"values":{}});
        }
        Ok(result)
    }

    pub(super) fn rebuild_knowledge(&mut self, input: &Value, scope: ScopeId) -> DispatchResult {
        let core = self.core()?;
        let Storage::Available { generation, .. } = &self.storage else {
            unreachable!("Core must be open")
        };
        let config = self.config()?;
        let sessions = &input["sessions"];
        let (selection, ids) = if let Some(ids) = sessions["ids"].as_array() {
            ("ids", ids.iter().map(id::<GroupId>).collect())
        } else {
            ("all", all_conversations(core, scope, &self.cancel)?)
        };
        let message = |issued: &Value| {
            let ids: Vec<_> = ids.iter().map(ToString::to_string).collect();
            Ok(serde_json::to_vec(&(
                "memnive-rebuild",
                scope.to_string(),
                selection,
                ids,
                config.revision,
                hex(generation),
                issued,
            ))?)
        };
        let key = self.key(FINGERPRINT_KEY)?;
        let now = Utc::now().timestamp_millis();
        if input["mode"] == "preview" {
            let confirmation = confirmation::issue(&key, now, message)?;
            return Ok(
                json!({"scopeId":scope.to_string(),"mode":"preview","sessions":ids.len(),
                "confirmation":confirmation,"notices":embedding_notices(&config, scope)}),
            );
        }
        const INVALID_CONFIRMATION: &str = "Rebuild confirmation is invalid, expired or used";
        let tag = confirmation::verify(
            &key,
            &input["confirmation"],
            now,
            INVALID_CONFIRMATION,
            message,
        )?;
        if self.used_confirmations.contains(&tag) {
            return Err(confirmation::rejected(INVALID_CONFIRMATION));
        }
        self.check_rebuild_generation(&config, scope)?;
        let ids: Vec<_> = ids.into_iter().collect();
        let rebuilt = core.rebuild_conversations(scope, &ids, &self.cancel)?;
        // A stage stays blocked if another session still has a failure there.
        for stage in [Stage::Plan, Stage::Contents] {
            if core
                .llm_failure_summary(stage, scope, &self.cancel)
                .is_ok_and(|failure| failure.count == 0)
            {
                self.work
                    .lock()
                    .clear_blocked_since(|key| *key == (scope, Kind::Llm(stage)));
            }
        }
        // Kept until the Core closes: a clock set back must not revive a used confirmation.
        self.used_confirmations.insert(tag);
        Ok(
            json!({"scopeId":scope.to_string(),"mode":"execute","sessions":rebuilt.conversations,
            "topics":rebuilt.topics}),
        )
    }

    /// Has the selected model compare the Scope's Entities again, including
    /// those whose judgment failed. Nothing is deleted: each Entity stays in
    /// its profile until it is compared again.
    pub(super) fn rejudge_entities(&mut self, input: &Value, scope: ScopeId) -> DispatchResult {
        let core = self.core()?;
        let Storage::Available { generation, .. } = &self.storage else {
            unreachable!("Core must be open")
        };
        let config = self.config()?;
        let message = |issued: &Value| {
            Ok(serde_json::to_vec(&(
                "memnive-rejudge",
                scope.to_string(),
                config.revision,
                hex(generation),
                issued,
            ))?)
        };
        let key = self.key(FINGERPRINT_KEY)?;
        let now = Utc::now().timestamp_millis();
        if input["mode"] == "preview" {
            let confirmation = confirmation::issue(&key, now, message)?;
            return Ok(json!({"scopeId":scope.to_string(),"mode":"preview",
                "entities":core.count_entities(scope, &self.cancel)?,
                "confirmation":confirmation,"notices":embedding_notices(&config, scope)}));
        }
        const INVALID_CONFIRMATION: &str = "Rejudge confirmation is invalid, expired or used";
        let tag = confirmation::verify(
            &key,
            &input["confirmation"],
            now,
            INVALID_CONFIRMATION,
            message,
        )?;
        if self.used_confirmations.contains(&tag) {
            return Err(confirmation::rejected(INVALID_CONFIRMATION));
        }
        let _write = self.work.lock_writes();
        core.reopen_entity_judgments(scope, FailedTargets::Retry, &self.cancel)?;
        self.work
            .lock()
            .clear_blocked_since(|key| *key == (scope, Kind::Llm(Stage::Entity)));
        self.used_confirmations.insert(tag);
        Ok(json!({"scopeId":scope.to_string(),"mode":"execute"}))
    }

    /// Deletes the Scope's knowledge and keeps its Memories. Generation is
    /// switched off first, so the knowledge is made again only after someone
    /// allows generation for the Scope.
    pub(super) fn delete_knowledge(&mut self, scope: ScopeId, input: &Value) -> DispatchResult {
        let current = self
            .current_scopes()?
            .into_iter()
            .find(|known| known.id == scope)
            .ok_or_else(not_found)?;
        super::admin::check_confirmed_name(input, &current)?;
        // Count it first: a deletion that fails midway still makes copies stale.
        self.knowledge_deletions += 1;
        let core = self.core()?;
        let switched_off = {
            // A call admitted before this was leased before the deletion,
            // which discards its reply.
            let _permission = self.work.publish_config();
            let mut config = self.config()?;
            let before = config.scope_permission(scope);
            if before.allow_generation {
                let off = ScopePermission {
                    allow_generation: false,
                    ..before
                };
                config.scope_permissions.insert(scope.to_string(), off);
                self.prepare_config(&mut config)?
                    .commit()
                    .map_err(config_error)?;
            }
            before.allow_generation
        };
        // Once something is committed, finish even if the request has been
        // cancelled. Until then the request can still be cancelled.
        let finish = Cancel::new();
        let cancel = if switched_off { &finish } else { &self.cancel };
        let ids: Vec<_> = all_conversations(core, scope, cancel)?
            .into_iter()
            .collect();
        let deleted = core.rebuild_conversations(scope, &ids, cancel)?;
        for stage in Stage::ALL {
            core.clear_llm_failures(stage, scope, &finish)?;
        }
        Ok(json!({"scopeId":scope.to_string(),"topics":deleted.topics}))
    }

    /// Refuses when the selected Provider's last recorded call failed.
    /// A rebuild deletes knowledge that the Provider generates again; Memories stay.
    /// `admin.provider.test` records a fresh result.
    pub(super) fn check_rebuild_generation(
        &self,
        config: &Config,
        scope: ScopeId,
    ) -> DispatchResult<()> {
        let provider = self
            .rebuild_provider(
                config,
                scope,
                self.work.selected(Capability::Generation, config),
            )
            .map_err(rebuild_precondition)?;
        if let Some(code) = self.work.last_failure(&provider) {
            let mut error = rebuild_precondition("PROVIDER_CHECK_FAILED");
            error.values = Some(Box::new(json!({"failureCode":code})));
            return Err(error);
        }
        Ok(())
    }

    fn rebuild_provider(
        &self,
        config: &Config,
        scope: ScopeId,
        selected: Option<Provider>,
    ) -> Result<Provider, &'static str> {
        // Work::selected(Generation) only returns registered providers with a known model.
        let provider = selected.ok_or("GENERATION_NOT_SELECTED")?;
        if !Capability::Generation.permitted(config, scope) {
            return Err(crate::SCOPE_PERMISSION_REQUIRED);
        }
        self.work
            .credential(&provider, &Value::Null)?
            .ok_or("CREDENTIAL_MISSING")?;
        Ok(provider)
    }
}

fn all_conversations(
    core: &Core,
    scope: ScopeId,
    cancel: &Cancel,
) -> DispatchResult<BTreeSet<GroupId>> {
    let mut ids = BTreeSet::new();
    let mut after = None;
    loop {
        let page =
            core.list_conversations(scope, &AcceptedGenerators::default(), 100, after, cancel)?;
        ids.extend(page.conversations.iter().map(|item| item.group_id));
        after = page.next;
        if after.is_none() {
            return Ok(ids);
        }
    }
}

/// Entity judgments wait while the Scope cannot make Vectors.
fn embedding_notices(config: &Config, scope: ScopeId) -> Vec<Value> {
    let ready = Capability::Vector.selected(config).is_some()
        && Capability::Vector.permitted(config, scope);
    if ready {
        Vec::new()
    } else {
        vec![json!({"code":EMBEDDING_REQUIRED,"values":{}})]
    }
}

fn rebuild_precondition(code: &'static str) -> DispatchError {
    reason(
        DispatchError::new(
            "FAILED_PRECONDITION",
            -32002,
            "Generation Provider is unavailable for rebuild",
        ),
        code,
    )
}

fn decode_position(cursor: &str) -> DispatchResult<ConversationPosition> {
    let position = cursor.split_once('_').and_then(|(at, row)| {
        let at = at.parse::<i64>().ok()?;
        let row = row.parse::<i64>().ok()?;
        (at >= 0 && row > 0).then(|| ConversationPosition::from_parts(at, row))
    });
    position.ok_or_else(|| memnive_core::Error::InvalidCursor.into())
}

fn session_item(summary: &ConversationSummary) -> Value {
    let extraction = match summary.extraction {
        ConversationExtraction::Done => json!({"state":"done"}),
        ConversationExtraction::Pending => json!({"state":"pending"}),
        ConversationExtraction::Failed(stage) => json!({"state":"failed","stage":stage.as_str()}),
    };
    json!({
        "id":summary.group_id.to_string(),
        "firstAt":records::date(summary.first_at),
        "lastAt":records::date(summary.last_at),
        "memories":summary.memories,
        "extraction":extraction,
        "outdated":summary.outdated,
    })
}

fn extraction_ids(provider: Option<&Provider>) -> Option<[GeneratorId; 2]> {
    let provider = provider?;
    Some([
        provider.generator_id(Stage::Plan)?,
        provider.generator_id(Stage::Contents)?,
    ])
}

fn accepted_generators(ids: Option<&[GeneratorId; 2]>) -> AcceptedGenerators<'_> {
    // With no usable selection, both knowledge reads compare only the prompts.
    ids.map_or_default(|[plan, contents]| AcceptedGenerators {
        plan: Some(std::slice::from_ref(plan)),
        contents: Some(std::slice::from_ref(contents)),
    })
}
