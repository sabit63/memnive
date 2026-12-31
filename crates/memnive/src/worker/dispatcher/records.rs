use super::{DispatchResult, connection::id, invalid, reason};
use chrono::{DateTime, SecondsFormat, Utc};
use memnive_core::{
    ClaimId, ClaimView, EntityClaim, EntityId, EntityView, EvidenceSpan, Excerpt, FindRecord,
    InputId, Knowledge, KnowledgeRef, MemoryAttributes, Period, ProfileHistory, ProfileView,
    ProfilesOutput, RecordPeriod, SearchEntity, SearchRecord, SearchRef, SearchTimeRange,
    SearchTopic, TimeBound, TopicId, TopicView,
};
use serde_json::{Value, json};

pub(super) type EnvironmentLabelMap = std::collections::HashMap<memnive_core::EnvironmentId, Value>;

fn label(name: &str, os: &str) -> Value {
    json!({"name":name,"os":os})
}

pub(super) struct EnvironmentLabels {
    all: std::sync::Arc<EnvironmentLabelMap>,
    origin: memnive_core::EnvironmentId,
}

impl super::CoreDispatcher<'_> {
    /// Listing Environments scans every Memory, so reads share one cached map.
    /// Registrations only invalidate it when the displayed label changes.
    pub(super) fn environment_labels(
        &self,
        connection: &super::Connection,
    ) -> DispatchResult<EnvironmentLabels> {
        let origin = self.origin_id(connection)?;
        let mut cached = self.environment_labels.lock().expect("label cache lock");
        if let Some(labels) = &*cached {
            return Ok(EnvironmentLabels {
                all: labels.clone(),
                origin,
            });
        }
        let mut labels = EnvironmentLabelMap::new();
        for env in self.core()?.list_environments(&self.cancel)? {
            if let Some(latest) = env.history.last() {
                labels.insert(env.id, label(&latest.info.name, &latest.info.os));
            }
        }
        let labels = std::sync::Arc::new(labels);
        *cached = Some(labels.clone());
        Ok(EnvironmentLabels {
            all: labels,
            origin,
        })
    }

    pub(super) fn environment_registered(
        &self,
        id: memnive_core::EnvironmentId,
        name: &str,
        os: &str,
    ) {
        let mut cached = self.environment_labels.lock().expect("label cache lock");
        if let Some(labels) = cached.as_ref()
            && !labels
                .get(&id)
                .is_some_and(|item| item["name"] == name && item["os"] == os)
        {
            *cached = None;
        }
    }

    pub(super) fn forget_environment_labels(&self) {
        *self.environment_labels.lock().expect("label cache lock") = None;
    }
}

impl EnvironmentLabels {
    pub(super) fn mark(&self, mut value: Value, id: memnive_core::EnvironmentId) -> Value {
        if id != self.origin {
            optional(&mut value, "environment", self.all.get(&id).cloned());
        }
        value
    }

    pub(super) fn attributes(&self, record: &MemoryAttributes) -> Value {
        let mut value = attributes(record);
        if record.environment_id == psynive_core::ENVIRONMENT {
            match record.speaker.as_deref() {
                Some(super::persona::PARTNER_ID) => value["speaker"] = json!("user"),
                Some("user") => value["speaker"] = json!("persona"),
                _ => {}
            }
        }
        self.mark(value, record.environment_id)
    }
}

pub(super) fn date(timestamp: i64) -> Value {
    // Core stores Unix milliseconds. Its generated timestamps are representable.
    json!(
        DateTime::<Utc>::from_timestamp_millis(timestamp)
            .map(|time| time.to_rfc3339_opts(SecondsFormat::Millis, true))
    )
}

pub(super) fn time(value: &Value) -> DispatchResult<Option<i64>> {
    value
        .as_str()
        .map(|_| crate::api::utc_timestamp(value).ok_or_else(|| invalid("Invalid timestamp")))
        .transpose()
}

pub(super) fn period(value: &Value) -> DispatchResult<Option<Period>> {
    value
        .is_object()
        .then(|| {
            Ok(Period {
                from: time(&value["from"])?,
                to: time(&value["to"])?,
            })
        })
        .transpose()
}

pub(super) fn purge_period(value: &Value) -> DispatchResult<Option<Period>> {
    if value.is_null() {
        return Ok(None);
    }
    let period = exact_period(value)?;
    if period.from.is_none() && period.to.is_none() {
        return Err(invalid("Purge period requires from or to"));
    }
    Ok(Some(period))
}

pub(super) fn exact_period(value: &Value) -> DispatchResult<Period> {
    let bound = |key: &str| {
        value
            .get(key)
            .map(|v| crate::api::exact_millis(v).ok_or_else(|| invalid("Invalid period timestamp")))
            .transpose()
    };
    let from = bound("from")?;
    let to = bound("to")?;
    if !value.is_object() || from.zip(to).is_some_and(|(from, to)| from >= to) {
        return Err(invalid("Invalid period"));
    }
    Ok(Period { from, to })
}

pub(super) fn time_range(value: &Value) -> DispatchResult<SearchTimeRange> {
    Ok(SearchTimeRange {
        from: time(&value["from"])?.expect("validated from"),
        to: time(&value["to"])?.expect("validated to"),
    })
}

pub(super) fn optional(value: &mut Value, key: &str, field: Option<Value>) {
    if let Some(field) = field {
        value[key] = field;
    }
}

pub(super) fn attributes(record: &MemoryAttributes) -> Value {
    let mut value = json!({
        "inputId": record.input_id.to_string(),
        "savedAt": date(record.saved_at),
        "savedTimeZone": record.saved_time_zone,
    });
    optional(
        &mut value,
        "speaker",
        record.speaker.as_ref().map(|v| json!(v)),
    );
    optional(
        &mut value,
        "sourceTag",
        record.source_tag.as_ref().map(|v| json!(v)),
    );
    optional(&mut value, "occurredAt", record.occurred_at.map(date));
    value
}

pub(super) fn excerpt(record: &Excerpt) -> Value {
    json!({"text":record.text,"start":record.start,"end":record.end,"total":record.total,
        "omittedBefore":record.omitted_before,"omittedAfter":record.omitted_after})
}

fn time_bound(bound: &TimeBound) -> Value {
    let mut value = match bound {
        TimeBound::Unknown => json!({"kind":"unknown"}),
        TimeBound::Unbounded => json!({"kind":"unbounded"}),
        TimeBound::Absolute { value, basis, .. } => {
            json!({"kind":"absolute","value":value,"basis":basis})
        }
        TimeBound::Relative {
            offset_days, basis, ..
        } => json!({"kind":"relative","offsetDays":offset_days,"basis":basis}),
    };
    optional(&mut value, "resolvedAt", bound.resolved_at().map(date));
    value
}

pub(super) fn evidence(span: &EvidenceSpan) -> Value {
    json!({"inputId":span.input_id.to_string(),"startChar":span.start_char,"endChar":span.end_char})
}

fn claim(labels: &EnvironmentLabels, record: &ClaimView) -> Value {
    let mut value = json!({
        "id": record.id.to_string(),
        "text": record.text,
        "validFrom": time_bound(&record.valid_from),
        "validTo": time_bound(&record.valid_to),
        "evidence": record.evidence.iter().map(evidence).collect::<Vec<_>>(),
        "knownFrom": date(record.known_from),
    });
    optional(
        &mut value,
        "position",
        record.position.map(|v| json!(v.as_str())),
    );
    optional(
        &mut value,
        "occurred",
        record
            .occurred
            .as_ref()
            .map(|(from, to)| json!({"from":time_bound(from),"to":time_bound(to)})),
    );
    labels.mark(value, record.environment_id)
}

fn topic_heading(
    id: TopicId,
    title: &str,
    category: memnive_core::TopicCategory,
    known_from: i64,
) -> Value {
    json!({"id":id.to_string(),"title":title,"category":category.as_str(),"knownFrom":date(known_from)})
}

fn topic(labels: &EnvironmentLabels, record: &TopicView) -> Value {
    let mut value = topic_heading(record.id, &record.title, record.category, record.known_from);
    value["claims"] = json!(
        record
            .claims
            .iter()
            .map(|item| json!({"claimId":item.claim_id.to_string(),"text":item.text}))
            .collect::<Vec<_>>()
    );
    labels.mark(value, record.environment_id)
}

fn search_topic(labels: &EnvironmentLabels, record: &SearchTopic) -> Value {
    let mut value = topic_heading(record.id, &record.title, record.category, record.known_from);
    value["claims"] = json!(
        record
            .claims
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
    );
    labels.mark(value, record.environment_id)
}

fn search_entity(labels: &EnvironmentLabels, record: &SearchEntity) -> Value {
    labels.mark(
        json!({"id":record.id.to_string(),"name":record.name}),
        record.environment_id,
    )
}

fn profile(record: &ProfileView) -> Value {
    let mut value =
        json!({"members":record.members.iter().map(ToString::to_string).collect::<Vec<_>>()});
    optional(&mut value, "name", record.name.as_ref().map(|v| json!(v)));
    optional(
        &mut value,
        "description",
        record.description.as_ref().map(|v| json!(v)),
    );
    value
}

fn entity_claims(claims: &[EntityClaim]) -> Vec<Value> {
    claims
        .iter()
        .map(|item| json!({"claimId":item.claim_id.to_string(),"isTarget":item.is_target}))
        .collect()
}

pub(super) fn profiles(labels: &EnvironmentLabels, page: ProfilesOutput) -> Value {
    let hits: Vec<_> = page.hits.into_iter().map(|hit| {
        let mut value = json!({
            "scopeId": hit.scope_id.to_string(), "ref": reference(SearchRef::Entity(hit.entity), page.known_at),
            "entityName": hit.entity_name, "entities": hit.entities, "at": date(hit.at),
        });
        optional(&mut value, "name", hit.name.map(Value::String));
        labels.mark(value, hit.environment_id)
    }).collect();
    let mut value = json!({"items": hits, "knownAt": date(page.known_at)});
    optional(
        &mut value,
        "nextCursor",
        page.next_cursor.map(Value::String),
    );
    value
}

fn record_period(period: &RecordPeriod) -> Value {
    let mut value = json!({"knownFrom": date(period.known_from)});
    optional(&mut value, "knownTo", period.known_to.map(date));
    value
}

fn present(periods: &[RecordPeriod]) -> Vec<Value> {
    periods.iter().map(record_period).collect()
}

pub(super) fn profile_history(labels: &EnvironmentLabels, history: &ProfileHistory) -> Value {
    let names: Vec<_> = history
        .names
        .iter()
        .map(|n| json!({"name": n.name, "period": record_period(&n.period)}))
        .collect();
    let entities: Vec<_> = history.entities.iter().map(|e| {
        let mut entity = json!({"id": e.id.to_string(), "name": e.name, "knownFrom": date(e.known_from)});
        optional(&mut entity, "description", e.description.as_ref().map(|v| json!(v)));
        json!({"entity": labels.mark(entity, e.environment_id), "claims": entity_claims(&e.claims), "present": present(&e.present)})
    }).collect();
    let claims: Vec<_> = history
        .claims
        .iter()
        .map(|c| {
            let others: Vec<_> = c
                .others
                .iter()
                .map(|e| {
                    let mut value = json!({"id": e.id.to_string(), "name": e.name});
                    optional(
                        &mut value,
                        "profileName",
                        e.profile_name.as_ref().map(|v| json!(v)),
                    );
                    value
                })
                .collect();
            json!({"claim": claim(labels, &c.claim), "others": others, "present": present(&c.present)})
        })
        .collect();
    let topics: Vec<_> = history
        .topics
        .iter()
        .map(|t| {
            let mut topic = topic_heading(t.id, &t.title, t.category, t.known_from);
            topic["claims"] = json!(t.claims.iter().map(ToString::to_string).collect::<Vec<_>>());
            json!({"topic": labels.mark(topic,t.environment_id), "present": present(&t.present)})
        })
        .collect();
    json!({"names": names, "entities": entities, "claims": claims, "topics": topics})
}

fn entity(labels: &EnvironmentLabels, record: &EntityView) -> Value {
    let mut value = json!({
        "id": record.id.to_string(),
        "name": record.name,
        "claims": entity_claims(&record.claims),
        "profile": profile(&record.profile),
        "knownFrom": date(record.known_from),
    });
    optional(
        &mut value,
        "description",
        record.description.as_ref().map(|v| json!(v)),
    );
    labels.mark(value, record.environment_id)
}

pub(super) fn knowledge(labels: &EnvironmentLabels, record: &Knowledge) -> Value {
    let (kind, mut value) = match record {
        Knowledge::Claim(record) => ("claim", claim(labels, record)),
        Knowledge::Topic(record) => ("topic", topic(labels, record)),
        Knowledge::Entity(record) => ("entity", entity(labels, record)),
    };
    value["kind"] = json!(kind);
    value
}

pub(super) fn search_record(
    labels: &EnvironmentLabels,
    record: &SearchRecord,
) -> (SearchRef, Value) {
    match record {
        SearchRecord::Memory {
            attributes: attrs,
            excerpt: window,
        } => {
            let mut record = json!({"kind":"memory","attributes":labels.attributes(attrs),"excerpt":excerpt(window)});
            optional(
                &mut record,
                "conversationId",
                attrs.conversation_id.map(|id| json!(id.to_string())),
            );
            (SearchRef::Memory(attrs.input_id), record)
        }
        SearchRecord::Claim {
            claim: record,
            topics,
            entities,
        } => (
            SearchRef::Claim(record.id),
            json!({
                "kind":"claim","claim":claim(labels, record),"topics":topics.iter().map(|t| search_topic(labels, t)).collect::<Vec<_>>(),
                "entities":entities.iter().map(|e| search_entity(labels, e)).collect::<Vec<_>>(),
            }),
        ),
        SearchRecord::Topic(record) => {
            let mut value = search_topic(labels, record);
            value["kind"] = json!("topic");
            (SearchRef::Topic(record.id), value)
        }
        SearchRecord::Entity {
            entity,
            description,
            known_from,
            profile: record,
        } => {
            let mut value = json!({"kind":"entity","entity":search_entity(labels, entity),"knownFrom":date(*known_from),"profile":profile(record)});
            optional(
                &mut value,
                "description",
                description.as_ref().map(|v| json!(v)),
            );
            (SearchRef::Entity(entity.id), value)
        }
    }
}

pub(super) fn find_record(labels: &EnvironmentLabels, record: &FindRecord) -> (SearchRef, Value) {
    match record {
        FindRecord::Memory(record) => (
            SearchRef::Memory(record.input_id),
            json!({"kind":"memory","attributes":labels.attributes(record)}),
        ),
        FindRecord::Claim {
            id,
            position,
            environment_id,
        } => {
            let mut value = json!({"kind":"claim","id":id.to_string()});
            optional(&mut value, "position", position.map(|v| json!(v.as_str())));
            (SearchRef::Claim(*id), labels.mark(value, *environment_id))
        }
        FindRecord::Topic {
            id,
            category,
            environment_id,
        } => (
            SearchRef::Topic(*id),
            labels.mark(
                json!({"kind":"topic","id":id.to_string(),"category":category.as_str()}),
                *environment_id,
            ),
        ),
        FindRecord::Entity { id, environment_id } => (
            SearchRef::Entity(*id),
            labels.mark(
                json!({"kind":"entity","id":id.to_string()}),
                *environment_id,
            ),
        ),
    }
}

pub(super) fn reference(record: SearchRef, known_at: i64) -> Value {
    let (kind, id) = match record {
        SearchRef::Memory(id) => return json!({"kind":"memory","id":id.to_string()}),
        SearchRef::Claim(id) => ("claim", id.to_string()),
        SearchRef::Topic(id) => ("topic", id.to_string()),
        SearchRef::Entity(id) => ("entity", id.to_string()),
    };
    json!({"kind":kind,"id":id,"knownAt":date(known_at)})
}

pub(super) fn target(
    input: &Value,
    requested: Option<i64>,
) -> DispatchResult<(SearchRef, Option<i64>)> {
    let value = input.get("ref").unwrap_or(input);
    let at = time(&value["knownAt"])?;
    if at.zip(requested).is_some_and(|(a, b)| a != b) {
        return Err(reason(
            invalid("Record time differs from reference"),
            "KNOWN_AT_MISMATCH",
        ));
    }
    let record = match value["kind"].as_str().expect("validated record kind") {
        "memory" => SearchRef::Memory(id::<InputId>(&value["id"])),
        "claim" => SearchRef::Claim(id::<ClaimId>(&value["id"])),
        "topic" => SearchRef::Topic(id::<TopicId>(&value["id"])),
        "entity" => SearchRef::Entity(id::<EntityId>(&value["id"])),
        _ => unreachable!("validated record kind"),
    };
    Ok((record, at.or(requested)))
}

pub(super) fn knowledge_ref(record: SearchRef) -> Option<KnowledgeRef> {
    match record {
        SearchRef::Memory(_) => None,
        SearchRef::Claim(id) => Some(KnowledgeRef::Claim(id)),
        SearchRef::Topic(id) => Some(KnowledgeRef::Topic(id)),
        SearchRef::Entity(id) => Some(KnowledgeRef::Entity(id)),
    }
}
