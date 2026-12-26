use super::{
    CoreDispatcher, DispatchError, DispatchResult,
    connection::{Connection, PersonaRead, id},
    denied, invalid, reason, records,
};
use memnive_core::{
    Cancel, ClaimId, ConversationContextInput, ConversationMemory, Core, EntityId, EvidenceSpan,
    FindHit, FindInput, FindTargets, InputId, Knowledge, KnowledgeRef, Memory, Period, Position,
    ProfileHistoryInput, ProfilesInput, RecencyAxis, RecentConversation, RecentConversationsInput,
    RecentConversationsOutput, RecordKind, RelatedInput, ScopeId, ScopedConversation,
    SearchConditions, SearchInput, SearchRanking, SearchRef, SearchScope, SearchValidity,
    ValidPeriodMode,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const BODY_BYTES: usize = 256 * 1024;

fn persona_read(method: &str) -> PersonaRead {
    match method {
        "memory.export"
        | "memory.conversations"
        | "memory.recent"
        | "topic.list"
        | "profile.list" => PersonaRead::None,
        "memory.remembered" => PersonaRead::Notes,
        _ => PersonaRead::All,
    }
}

impl CoreDispatcher<'_> {
    pub(super) fn read(
        &self,
        method: &str,
        input: &Value,
        connection: &Connection,
    ) -> DispatchResult {
        let core = self.core()?;
        if method == "profile.history" {
            return self.profile_history(core, input, connection);
        }
        let mut scopes = self.read_scopes(input, connection, None, persona_read(method))?;
        let log_only = match method {
            "memory.recent" => Some(true),
            "memory.remembered" => Some(false),
            _ => None,
        };
        if let Some(log) = log_only {
            let config = self.config()?;
            scopes.retain(|&id| config.scope_permission(id).is_log() == log);
        }
        match method {
            "memory.search" => self.search(connection, core, input, scopes),
            "memory.find" | "memory.remembered" | "topic.list" => {
                let topics_only = method == "topic.list";
                let words = input["words"].as_str().map(str::to_owned);
                let mut period = records::period(&input["period"])?;
                if topics_only && words.is_none() && period.is_none() {
                    period = Some(Period::default());
                }
                let find = FindInput {
                    environment_ids: None,
                    scope_ids: scopes,
                    words,
                    period,
                    source_tag: self.redacted_source_tag(input, connection)?,
                    targets: find_targets(&input["targets"], topics_only),
                    known_at: records::time(&input["knownAt"])?,
                    limit: limit(input)?,
                    cursor: input["cursor"].as_str().map(str::to_owned),
                };
                let output = core.find(&find, &self.cancel)?;
                let key = if topics_only { "items" } else { "hits" };
                let mut value = page(
                    &self.environment_labels(connection)?,
                    &output.hits,
                    output.known_at,
                    output.next_cursor,
                    key,
                );
                if method == "memory.find" && output.hits.is_empty() && !find.targets.memory {
                    let kinds: Vec<_> = [
                        (find.targets.claim, RecordKind::Claim),
                        (find.targets.topic, RecordKind::Topic),
                        (find.targets.entity, RecordKind::Entity),
                    ]
                    .into_iter()
                    .filter_map(|(selected, kind)| selected.then_some(kind))
                    .collect();
                    if let Some(diagnostic) = self.empty_knowledge_diagnostic(
                        core,
                        &find.scope_ids,
                        &kinds,
                        output.known_at,
                    )? {
                        value["diagnostics"] = json!([diagnostic]);
                    }
                }
                Ok(value)
            }
            "profile.list" => {
                let output = core.profiles(
                    &ProfilesInput {
                        scope_ids: scopes,
                        words: input["words"].as_str().map(str::to_owned),
                        known_at: records::time(&input["knownAt"])?,
                        limit: limit(input)?,
                        cursor: input["cursor"].as_str().map(str::to_owned),
                    },
                    &self.cancel,
                )?;
                Ok(records::profiles(
                    &self.environment_labels(connection)?,
                    output,
                ))
            }
            "memory.conversations" => self.conversations(connection, core, input, scopes),
            "memory.recent" => self.recent(connection, core, input, scopes),
            "memory.context" => self.context(connection, core, input, &scopes),
            "memory.related" => self.related(connection, core, input, &scopes),
            "memory.get" => self.get(connection, core, input, &scopes),
            "memory.sources" => self.sources(connection, core, input, &scopes),
            "memory.export" => {
                let labels = self.environment_labels(connection)?;
                let mut items = Vec::new();
                for value in input["ids"].as_array().expect("validated IDs") {
                    if let Some(memory) = get_memory(core, &scopes, id(value), &self.cancel)? {
                        items.push(json!({"scopeId":memory.scope_id.to_string(), "attributes":labels.attributes(&memory.attributes), "body":memory.body}));
                    }
                }
                Ok(json!({"items":items}))
            }
            _ => unreachable!("routed read operation"),
        }
    }

    fn redacted_source_tag(
        &self,
        input: &Value,
        connection: &Connection,
    ) -> DispatchResult<Option<String>> {
        let Some(tag) = input["sourceTag"].as_str() else {
            return Ok(None);
        };
        if connection.peer.is_some() {
            return Ok(Some(tag.to_owned()));
        }
        let redact = self.redactor()?;
        Ok(Some(redact(tag)))
    }

    fn search(
        &self,
        connection: &Connection,
        core: &Core,
        input: &Value,
        mut scopes: Vec<ScopeId>,
    ) -> DispatchResult {
        let options = &input["scope"];
        let mut scope = SearchScope::default();
        if let Some(kinds) = options["kinds"].as_array() {
            scope.kinds = kinds.iter().map(record_kind).collect();
        }
        scope.include_represented = options["includeRepresented"]
            .as_bool()
            .unwrap_or(scope.include_represented);

        let filters = &input["conditions"];
        let known_at = records::time(&input["knownAt"])?;
        let (related_to, known_at) = if let Some(target) = filters.get("relatedTo") {
            let (record, at) = records::target(target, known_at)?;
            (Some(record), at)
        } else {
            (None, known_at)
        };
        // Resolve the anchor again on every page. A missing anchor must never
        // turn a conversation search into an unrestricted one.
        let mut known_at = known_at;
        let mut conversations = None;
        if let Some(anchor) = input.get("conversationOf") {
            let at = snapshot(core, known_at, &self.cancel)?;
            let target = get_memory(core, &scopes, id(anchor), &self.cancel)?
                .filter(|memory| memory.attributes.saved_at <= at)
                .and_then(|memory| {
                    Some(ScopedConversation {
                        scope_id: memory.scope_id,
                        conversation_id: memory.attributes.conversation_id?,
                    })
                });
            let Some(target) = target else {
                return Ok(empty_search(at));
            };
            scopes = vec![target.scope_id];
            conversations = Some(vec![target]);
            known_at = Some(at);
            if options.get("includeRepresented").is_none() {
                scope.include_represented = true;
            }
        }
        let validity = &filters["validity"];
        let validity = match validity["kind"].as_str() {
            Some("at") => Some(SearchValidity::At(
                records::time(&validity["at"])?.expect("validated at"),
            )),
            Some("period") => Some(SearchValidity::Period {
                range: records::time_range(&validity["range"])?,
                mode: if validity["mode"] == "covers" {
                    ValidPeriodMode::Covers
                } else {
                    ValidPeriodMode::Overlap
                },
            }),
            _ => None,
        };
        let conditions = SearchConditions {
            validity,
            occurred_period: filters
                .get("occurredPeriod")
                .map(records::time_range)
                .transpose()?,
            position: filters["position"]
                .as_str()
                .and_then(|name| Position::ALL.iter().copied().find(|p| p.as_str() == name)),
            related_to,
            applies_to: filters.get("appliesTo").map(id),
            include_unknown: filters["includeUnknown"]
                .as_bool()
                .unwrap_or(SearchConditions::default().include_unknown),
        };
        let ranking = &input["ranking"];
        let ranking = SearchRanking {
            recency: ranking["recency"].as_str().map(|axis| match axis {
                "at" => RecencyAxis::At,
                "recorded" => RecencyAxis::Recorded,
                "validFrom" => RecencyAxis::ValidFrom,
                "expiry" => RecencyAxis::Expiry,
                _ => unreachable!("validated recency axis"),
            }),
            near_time: records::time(&ranking["nearTime"])?,
        };
        let known_since = records::time(&input["knownSince"])?;
        let query = input["query"].as_str().expect("validated query");
        self.run_search(
            connection,
            core,
            SearchInput {
                scope_ids: scopes,
                conversations,
                query: query.to_owned(),
                source_tag: self.redacted_source_tag(input, connection)?,
                period: records::period(&input["period"])?,
                scope,
                conditions,
                ranking,
                known_since,
                known_at,
                limit: limit(input)?,
                ..SearchInput::default()
            },
        )
    }

    fn run_search(
        &self,
        connection: &Connection,
        core: &Core,
        mut input: SearchInput,
    ) -> DispatchResult {
        // Persona access never grants permission to send a query for embedding.
        let work: Vec<_> = input
            .scope_ids
            .iter()
            .copied()
            .filter(|id| connection.can_read(*id))
            .collect();
        let selection = self.work.query_embedder_for(&work, &self.cancel);
        let embedding = selection.as_ref().ok().and_then(Option::as_ref);
        input.query_vector_cache = embedding.is_some_and(|query| query.query_vector_cache);
        input.min_similarity = embedding.map(|query| query.provider.min_similarity());
        let output = core.search(
            &input,
            embedding.map(|query| query.embedder.as_ref()),
            &self.cancel,
        )?;
        let route = selection.and_then(|embedding| match embedding {
            Some(query) => query.record(&self.work, output.semantic, &self.cancel),
            None => Ok("disabled"),
        });
        let (semantic, mut diagnostics) = match route {
            Ok(route) => (route, Vec::new()),
            Err(code) => ("unavailable", vec![json!({"code":code,"values":{}})]),
        };
        if output.hits.is_empty() {
            diagnostics.extend(self.empty_knowledge_diagnostic(
                core,
                &input.scope_ids,
                &input.scope.kinds,
                output.known_at,
            )?);
        }
        let labels = self.environment_labels(connection)?;
        let hits: Vec<_> = output
            .hits
            .iter()
            .map(|hit| {
                let (reference, record) = records::search_record(&labels, &hit.record);
                let mut value = json!({
                    "scopeId":hit.scope_id.to_string(), "at":records::date(hit.at),
                    "ref":records::reference(reference, output.known_at), "record":record,
                    "lexical":hit.lexical, "unverified":hit.unverified,
                });
                records::optional(
                    &mut value,
                    "similarity",
                    hit.similarity.map(|score| json!(score)),
                );
                value
            })
            .collect();
        Ok(
            json!({"hits":hits,"candidates":output.candidates,"knownAt":records::date(output.known_at),
            "searchRoute":{"lexical":true,"semantic":semantic},"diagnostics":diagnostics}),
        )
    }

    fn empty_knowledge_diagnostic(
        &self,
        core: &Core,
        scopes: &[ScopeId],
        kinds: &[RecordKind],
        known_at: i64,
    ) -> DispatchResult<Option<Value>> {
        if kinds.is_empty()
            || kinds.contains(&RecordKind::Memory)
            || core.has_knowledge(scopes, kinds, known_at, &self.cancel)?
        {
            return Ok(None);
        }
        let names: Vec<_> = [
            (RecordKind::Claim, "claim"),
            (RecordKind::Topic, "topic"),
            (RecordKind::Entity, "entity"),
        ]
        .into_iter()
        .filter_map(|(kind, name)| kinds.contains(&kind).then_some(name))
        .collect();
        Ok(Some(
            json!({"code":"KNOWLEDGE_EMPTY","values":{"kinds":names}}),
        ))
    }

    fn conversations(
        &self,
        connection: &Connection,
        core: &Core,
        input: &Value,
        scopes: Vec<ScopeId>,
    ) -> DispatchResult {
        let selection = RecentConversationsInput {
            environment_ids: None,
            scope_ids: scopes,
            known_at: records::time(&input["knownAt"])?,
            limit: limit(input)?.or(Some(memnive_core::DEFAULT_LIMIT)),
            cursor: input["cursor"].as_str().map(str::to_owned),
        };
        let output = core.recent_conversations(&selection, &self.cancel)?;
        let items = self.conversation_rows(connection, &output)?;
        let mut page = json!({"items":items,"knownAt":records::date(output.known_at)});
        if let Some(next) = output.next_cursor {
            page["nextCursor"] = Value::String(next);
        }
        Ok(page)
    }

    fn recent(
        &self,
        connection: &Connection,
        core: &Core,
        input: &Value,
        scopes: Vec<ScopeId>,
    ) -> DispatchResult {
        let selection = RecentConversationsInput {
            environment_ids: None,
            scope_ids: scopes,
            known_at: records::time(&input["knownAt"])?,
            cursor: None,
            limit: super::integer(&input["conversations"])?,
        };
        let output = core.recent_conversations(&selection, &self.cancel)?;
        let known_at = output.known_at;
        if let Some(query) = input["query"].as_str() {
            if output.conversations.is_empty() {
                return Ok(empty_search(known_at));
            }
            let mut scopes = selection.scope_ids;
            scopes.retain(|id| output.conversations.iter().any(|c| c.scope_id == *id));
            return self.run_search(
                connection,
                core,
                SearchInput {
                    scope_ids: scopes,
                    conversations: Some(
                        output
                            .conversations
                            .iter()
                            .map(RecentConversation::conversation)
                            .collect(),
                    ),
                    query: query.to_owned(),
                    scope: SearchScope {
                        kinds: vec![RecordKind::Memory],
                        include_represented: true,
                    },
                    ranking: SearchRanking {
                        recency: Some(RecencyAxis::At),
                        near_time: None,
                    },
                    known_at: Some(known_at),
                    limit: limit(input)?,
                    ..SearchInput::default()
                },
            );
        }
        let conversations = self.conversation_rows(connection, &output)?;
        Ok(json!({"conversations":conversations,"knownAt":records::date(known_at)}))
    }

    fn conversation_rows(
        &self,
        connection: &Connection,
        output: &RecentConversationsOutput,
    ) -> DispatchResult<Vec<Value>> {
        let known_at = output.known_at;
        let labels = self.environment_labels(connection)?;
        let utterance = |memory: &ConversationMemory| {
            let attributes = &memory.attributes;
            json!({"ref": records::reference(SearchRef::Memory(attributes.input_id), known_at),
                "at": records::date(attributes.occurred_at.unwrap_or(attributes.saved_at)),
                "attributes":labels.attributes(attributes), "excerpt":records::excerpt(&memory.excerpt)})
        };
        let conversations: Vec<_> = output.conversations.iter().map(|c| {
            labels.mark(json!({"scopeId":c.scope_id.to_string(),"conversationId":c.conversation_id.to_string(),
                "memories":c.memories,"first":utterance(&c.first),"last":utterance(&c.last)}), c.first.attributes.environment_id)
        }).collect();
        Ok(conversations)
    }

    fn context(
        &self,
        connection: &Connection,
        core: &Core,
        input: &Value,
        scopes: &[ScopeId],
    ) -> DispatchResult {
        let (target, requested) =
            records::target(&input["target"], records::time(&input["knownAt"])?)?;
        let SearchRef::Memory(input_id) = target else {
            unreachable!("validated Memory target")
        };
        let known_at = snapshot(core, requested, &self.cancel)?;
        let mut output = json!({"knownAt":records::date(known_at),"context":null});
        let Some(scope_id) = locate(core, scopes, target, known_at, &self.cancel)? else {
            return Ok(output);
        };
        if let Some(context) = core.conversation_context(
            &ConversationContextInput {
                scope_id,
                input_id,
                before: super::integer(&input["before"])?.unwrap_or(5),
                after: super::integer(&input["after"])?.unwrap_or(5),
                known_at: Some(known_at),
            },
            &self.cancel,
        )? {
            let labels = self.environment_labels(connection)?;
            let items: Vec<_> = context.memories.iter().map(|memory| {
                let mut chars = memory.body.chars();
                let text: String = chars.by_ref().take(2000).collect();
                json!({"ref":records::reference(SearchRef::Memory(memory.attributes.input_id), known_at),
                    "attributes": labels.attributes(&memory.attributes), "text":text,"truncated":chars.next().is_some()})
            }).collect();
            output["context"] = json!({"scopeId":scope_id.to_string(),"items":items,"anchor":context.anchor,
                "moreBefore":context.more_before,"moreAfter":context.more_after});
            records::optional(
                &mut output["context"],
                "conversationId",
                context.conversation_id.map(|id| json!(id.to_string())),
            );
        }
        Ok(output)
    }

    fn profile_history(
        &self,
        core: &Core,
        input: &Value,
        connection: &Connection,
    ) -> DispatchResult {
        let requested = records::time(&input["knownAt"])?;
        let (entity, requested) = if let Some(target) = input.get("entity") {
            let (SearchRef::Entity(entity), time) = records::target(target, requested)? else {
                unreachable!("validated Entity target");
            };
            (Some(entity), time)
        } else {
            (None, requested)
        };
        let empty = |at| json!({"knownAt": records::date(at), "profile": null});
        let (scope, entity, cursor) = if let Some(cursor) = input["cursor"].as_str() {
            let (scope, rest) = split_related_cursor(cursor)?;
            let (anchor, cursor) = rest.split_once('.').ok_or_else(invalid_cursor)?;
            let anchor: EntityId = anchor.parse().map_err(|_| invalid_cursor())?;
            if cursor.is_empty() || entity.is_some_and(|id| id != anchor) {
                return Err(invalid_cursor());
            }
            let scopes = self.read_scopes(input, connection, Some(scope), PersonaRead::None)?;
            if !scopes.contains(&scope) {
                return Err(denied());
            }
            (scope, anchor, Some(cursor.to_owned()))
        } else {
            let scopes = self.read_scopes(input, connection, None, PersonaRead::None)?;
            if let Some(entity) = entity {
                let at = snapshot(core, requested, &self.cancel)?;
                let Some(scope) =
                    locate(core, &scopes, SearchRef::Entity(entity), at, &self.cancel)?
                else {
                    return Ok(empty(at));
                };
                (scope, entity, None)
            } else {
                let page = core.profiles(
                    &ProfilesInput {
                        scope_ids: scopes,
                        known_at: requested,
                        limit: Some(1),
                        ..ProfilesInput::default()
                    },
                    &self.cancel,
                )?;
                let Some(hit) = page.hits.first() else {
                    return Ok(empty(page.known_at));
                };
                (hit.scope_id, hit.entity, None)
            }
        };
        let Some(history) = core.profile_history(
            &ProfileHistoryInput {
                scope_id: scope,
                entity,
                known_at: requested,
                limit: limit(input)?,
                cursor,
            },
            &self.cancel,
        )?
        else {
            return Ok(empty(snapshot(core, requested, &self.cancel)?));
        };
        let known_at = history.known_at;
        let mut profile = records::profile_history(&self.environment_labels(connection)?, &history);
        profile["scopeId"] = json!(scope.to_string());
        profile["ref"] = records::reference(SearchRef::Entity(entity), known_at);
        records::optional(
            &mut profile,
            "nextCursor",
            history
                .next_cursor
                .map(|cursor| json!(related_cursor(scope, &format!("{entity}.{cursor}")))),
        );
        Ok(json!({"knownAt": records::date(known_at), "profile": profile}))
    }

    fn related(
        &self,
        connection: &Connection,
        core: &Core,
        input: &Value,
        scopes: &[ScopeId],
    ) -> DispatchResult {
        let (target, requested) =
            records::target(&input["target"], records::time(&input["knownAt"])?)?;
        let kinds = input["kinds"]
            .as_array()
            .map(|kinds| kinds.iter().map(record_kind).collect());
        // Core reads one Scope; the target's Scope holds every record one step
        // away. A continuation names the Scope of its first page, so core checks
        // the cursor even after the target is forgotten or restored away.
        let (scope, cursor) = if let Some(cursor) = input["cursor"].as_str() {
            let (scope, cursor) = split_related_cursor(cursor)?;
            // A Scope deleted after the first page, or missing from a restored
            // backup, holds nothing to read: core answers with an empty page or
            // CURSOR_EXPIRED. A Scope that still exists must be readable.
            if !scopes.contains(&scope)
                && self.current_scopes()?.iter().any(|item| item.id == scope)
            {
                return Err(denied());
            }
            (scope, Some(cursor.to_owned()))
        } else {
            let known_at = snapshot(core, requested, &self.cancel)?;
            let Some(scope) = locate(core, scopes, target, known_at, &self.cancel)? else {
                return Ok(page(
                    &self.environment_labels(connection)?,
                    &[],
                    known_at,
                    None,
                    "hits",
                ));
            };
            (scope, None)
        };
        let output = core.related(
            &RelatedInput {
                kinds,
                known_at: requested,
                limit: limit(input)?,
                cursor,
                ..RelatedInput::new(scope, target)
            },
            &self.cancel,
        )?;
        let next = output
            .next_cursor
            .map(|cursor| related_cursor(scope, &cursor));
        Ok(page(
            &self.environment_labels(connection)?,
            &output.hits,
            output.known_at,
            next,
            "hits",
        ))
    }

    fn get(
        &self,
        connection: &Connection,
        core: &Core,
        input: &Value,
        scopes: &[ScopeId],
    ) -> DispatchResult {
        let (target, requested) =
            records::target(&input["target"], records::time(&input["knownAt"])?)?;
        let cursor = input["cursor"]
            .as_str()
            .map(|cursor| serde_json::from_str::<BodyCursor>(cursor).map_err(|_| invalid_cursor()))
            .transpose()?;
        let (known_at, record, scope) = if let SearchRef::Memory(id) = target {
            if let Some(cursor) = &cursor {
                cursor.check(id, scopes, requested)?;
            }
            let known_at = snapshot(
                core,
                cursor
                    .as_ref()
                    .map_or(requested, |cursor| Some(cursor.known_at)),
                &self.cancel,
            )?;
            let Some(memory) = get_memory(core, scopes, id, &self.cancel)? else {
                return Ok(json!({"record":null}));
            };
            if memory.attributes.saved_at > known_at {
                return Ok(json!({"record":null}));
            }
            let scope = memory.scope_id;
            let record = slice_body(
                &self.environment_labels(connection)?,
                &memory,
                cursor,
                known_at,
                requested,
            )?;
            (known_at, record, scope)
        } else {
            if cursor.is_some() {
                return Err(invalid_cursor());
            }
            let known_at = snapshot(core, requested, &self.cancel)?;
            let reference = records::knowledge_ref(target).expect("knowledge target");
            let Some((scope, knowledge)) =
                get_knowledge(core, scopes, reference, known_at, &self.cancel)?
            else {
                return Ok(json!({"record":null}));
            };
            (
                known_at,
                records::knowledge(&self.environment_labels(connection)?, &knowledge),
                scope,
            )
        };
        Ok(
            json!({"record":record,"scopeId":scope.to_string(),"knownAt":records::date(known_at),
            "ref":records::reference(target, known_at)}),
        )
    }

    fn sources(
        &self,
        connection: &Connection,
        core: &Core,
        input: &Value,
        scopes: &[ScopeId],
    ) -> DispatchResult {
        let (record, requested) =
            records::target(&input["target"], records::time(&input["knownAt"])?)?;
        let known_at = snapshot(core, requested, &self.cancel)?;
        let reference = records::knowledge_ref(record).expect("validated source target");
        let labels = self.environment_labels(connection)?;
        let mut items = Vec::new();
        if let Some((scope, knowledge)) =
            get_knowledge(core, scopes, reference, known_at, &self.cancel)?
        {
            for (claim, span) in claim_evidence(core, scope, knowledge, known_at, &self.cancel)? {
                let memory = core
                    .get(scope, span.input_id, &self.cancel)?
                    .ok_or_else(denied)?;
                let range = span.start_char as usize..span.end_char as usize;
                let text = scalar_slice(&memory.body, range).ok_or_else(DispatchError::internal)?;
                let mut item = records::evidence(&span);
                item["scopeId"] = json!(scope.to_string());
                item["claimId"] = json!(claim.to_string());
                item["attributes"] = labels.attributes(&memory.attributes);
                item["text"] = json!(text);
                item["total"] = json!(memory.body.chars().count());
                items.push(item);
            }
        }
        Ok(json!({"items":items,"knownAt":records::date(known_at)}))
    }
}

fn empty_search(at: i64) -> Value {
    json!({"hits":[],"candidates":0,"knownAt":records::date(at),
        "searchRoute":{"lexical":true,"semantic":"disabled"},"diagnostics":[]})
}

fn limit(input: &Value) -> DispatchResult<Option<u32>> {
    super::integer(&input["limit"])
}

fn record_kind(value: &Value) -> RecordKind {
    match value.as_str().expect("validated record kind") {
        "memory" => RecordKind::Memory,
        "claim" => RecordKind::Claim,
        "topic" => RecordKind::Topic,
        "entity" => RecordKind::Entity,
        _ => unreachable!("validated record kind"),
    }
}

fn find_targets(input: &Value, topics_only: bool) -> FindTargets {
    if topics_only {
        FindTargets {
            memory: false,
            topic: true,
            ..FindTargets::default()
        }
    } else if input.is_object() {
        FindTargets {
            memory: input["memory"] == true,
            claim: input["claim"] == true,
            topic: input["topic"] == true,
            entity: input["entity"] == true,
        }
    } else {
        FindTargets::default()
    }
}

// A page of find or related hits under `key`, with refs at `known_at`.
fn page(
    labels: &records::EnvironmentLabels,
    hits: &[FindHit],
    known_at: i64,
    next_cursor: Option<String>,
    key: &str,
) -> Value {
    let hits: Vec<_> = hits
        .iter()
        .map(|hit| {
            let (reference, record) = records::find_record(labels, &hit.record);
            json!({
                "scopeId": hit.scope_id.to_string(), "at": records::date(hit.at),
                "ref": records::reference(reference, known_at),
                "record": record, "excerpt": records::excerpt(&hit.excerpt),
            })
        })
        .collect();
    let mut value = json!({ key: hits, "knownAt": records::date(known_at) });
    if key == "hits" {
        value["diagnostics"] = json!([]);
    }
    records::optional(
        &mut value,
        "nextCursor",
        next_cursor.map(|cursor| json!(cursor)),
    );
    value
}

// The readable Scope that holds `target` at `known_at`.
fn locate(
    core: &Core,
    scopes: &[ScopeId],
    target: SearchRef,
    known_at: i64,
    cancel: &Cancel,
) -> DispatchResult<Option<ScopeId>> {
    let Some(reference) = records::knowledge_ref(target) else {
        let SearchRef::Memory(id) = target else {
            unreachable!("only Memory has no knowledge reference");
        };
        return Ok(get_memory(core, scopes, id, cancel)?.map(|memory| memory.scope_id));
    };
    Ok(get_knowledge(core, scopes, reference, known_at, cancel)?.map(|(scope, _)| scope))
}

// A related cursor is the target's Scope ahead of core's cursor.
fn related_cursor(scope: ScopeId, cursor: &str) -> String {
    format!("{scope}.{cursor}")
}

fn split_related_cursor(value: &str) -> DispatchResult<(ScopeId, &str)> {
    let (scope, cursor) = value.split_once('.').ok_or_else(invalid_cursor)?;
    Ok((scope.parse().map_err(|_| invalid_cursor())?, cursor))
}

pub(super) fn snapshot(core: &Core, known_at: Option<i64>, cancel: &Cancel) -> DispatchResult<i64> {
    // Find with an empty Scope selection supplies core's clamped snapshot time.
    let output = core.find(
        &FindInput {
            period: Some(Period::default()),
            targets: FindTargets {
                memory: false,
                ..FindTargets::default()
            },
            known_at,
            ..FindInput::default()
        },
        cancel,
    )?;
    Ok(output.known_at)
}

fn get_memory(
    core: &Core,
    scopes: &[ScopeId],
    id: InputId,
    cancel: &Cancel,
) -> DispatchResult<Option<Memory>> {
    for &scope in scopes {
        if let Some(memory) = core.get(scope, id, cancel)? {
            return Ok(Some(memory));
        }
    }
    Ok(None)
}

fn get_knowledge(
    core: &Core,
    scopes: &[ScopeId],
    record: KnowledgeRef,
    known_at: i64,
    cancel: &Cancel,
) -> DispatchResult<Option<(ScopeId, Knowledge)>> {
    for &scope in scopes {
        if let Some(knowledge) = core.get_knowledge(scope, record, known_at, cancel)? {
            return Ok(Some((scope, knowledge)));
        }
    }
    Ok(None)
}

pub(super) fn claim_evidence(
    core: &Core,
    scope: ScopeId,
    knowledge: Knowledge,
    known_at: i64,
    cancel: &Cancel,
) -> DispatchResult<Vec<(ClaimId, EvidenceSpan)>> {
    match knowledge {
        Knowledge::Claim(claim) => Ok(claim
            .evidence
            .into_iter()
            .map(|span| (claim.id, span))
            .collect()),
        Knowledge::Topic(topic) => {
            let mut evidence = Vec::new();
            for item in topic.claims {
                let reference = KnowledgeRef::Claim(item.claim_id);
                let Some(Knowledge::Claim(claim)) =
                    core.get_knowledge(scope, reference, known_at, cancel)?
                else {
                    return Err(denied());
                };
                evidence.extend(claim.evidence.into_iter().map(|span| (claim.id, span)));
            }
            Ok(evidence)
        }
        Knowledge::Entity(_) => Err(invalid("Target has no Claim evidence")),
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct BodyCursor {
    id: String,
    scope: String,
    known_at: i64,
    requested_at: Option<i64>,
    start: usize,
}

impl BodyCursor {
    fn check(&self, id: InputId, scopes: &[ScopeId], requested: Option<i64>) -> DispatchResult<()> {
        if self.id != id.to_string() || self.start == 0 || self.known_at < 0 {
            return Err(invalid_cursor());
        }
        let scope: ScopeId = self.scope.parse().map_err(|_| invalid_cursor())?;
        if !scopes.contains(&scope) {
            return Err(denied());
        }
        if requested.is_some_and(|at| Some(at) != self.requested_at && at != self.known_at) {
            return Err(reason(
                invalid("Record time differs from cursor"),
                "KNOWN_AT_MISMATCH",
            ));
        }
        Ok(())
    }
}

fn slice_body(
    labels: &records::EnvironmentLabels,
    memory: &Memory,
    cursor: Option<BodyCursor>,
    known_at: i64,
    requested: Option<i64>,
) -> DispatchResult {
    let scope = memory.scope_id.to_string();
    let start = cursor.as_ref().map_or(0, |cursor| cursor.start);
    let body = &memory.body;
    let mut record = json!({"kind":"memory","attributes":labels.attributes(&memory.attributes)});
    if cursor.is_none() && body.len() <= BODY_BYTES {
        record["body"] = json!(body);
        return Ok(record);
    }
    if cursor
        .as_ref()
        .is_some_and(|cursor| cursor.scope != scope || cursor.known_at != known_at)
    {
        return Err(invalid_cursor());
    }
    let start_byte = body
        .char_indices()
        .nth(start)
        .map(|(byte, _)| byte)
        .ok_or_else(invalid_cursor)?;
    let mut end_byte = (start_byte + BODY_BYTES).min(body.len());
    while !body.is_char_boundary(end_byte) {
        end_byte -= 1;
    }
    let part = &body[start_byte..end_byte];
    let end = start + part.chars().count();
    record["body"] = json!(part);
    record["bodyRange"] = json!({"start":start,"end":end,"total":body.chars().count()});
    if end_byte < body.len() {
        let cursor = BodyCursor {
            id: memory.attributes.input_id.to_string(),
            scope,
            known_at,
            requested_at: cursor.map_or(requested, |cursor| cursor.requested_at),
            start: end,
        };
        record["nextCursor"] = json!(serde_json::to_string(&cursor)?);
    }
    Ok(record)
}

fn invalid_cursor() -> DispatchError {
    reason(invalid("Invalid cursor"), "INVALID_CURSOR")
}

fn scalar_slice(text: &str, range: std::ops::Range<usize>) -> Option<&str> {
    let mut offsets = text
        .char_indices()
        .map(|(byte, _)| byte)
        .chain([text.len()]);
    let start = offsets.nth(range.start)?;
    if range.is_empty() {
        return Some(&text[start..start]);
    }
    let end = offsets.nth(range.len() - 1)?;
    Some(&text[start..end])
}

#[test]
fn persona_read_by_method() {
    assert!(matches!(
        persona_read("memory.conversations"),
        PersonaRead::None
    ));
    assert!(matches!(persona_read("memory.recent"), PersonaRead::None));
    assert!(matches!(
        persona_read("memory.remembered"),
        PersonaRead::Notes
    ));
    assert!(matches!(persona_read("memory.find"), PersonaRead::All));
}
