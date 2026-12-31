//! Dashboard reads use the SDK's visibility rules for pending saves and forgetting.
use super::super::connection;
use super::{CoreDispatcher, DispatchError, DispatchResult, PARTNER_ID, creation, records::date};
use psynive_core::{
    AdminChange, Belief, BeliefId, BeliefScope, BeliefStatus, Change, ContextDelivery, EventKind,
    EvidenceTotals, FindMemoriesInput, HistoryEvent, MemoryItem, MemorySource, MemoryTargets,
    Stance,
};
use serde_json::{Value, json};

fn scope(value: &BeliefScope) -> &'static str {
    match value {
        BeliefScope::Global => "global",
        BeliefScope::Partner(_) => "partner",
    }
}

pub(super) fn belief_summary(b: &Belief) -> Value {
    let status = match b.status {
        BeliefStatus::Active => "active",
        BeliefStatus::Hypothesis => "hypothesis",
        BeliefStatus::Contested => "contested",
        BeliefStatus::Archived => "archived",
    };
    json!({"beliefId":b.id,"statement":b.statement,"status":status,"scope":scope(&b.scope)})
}

fn memory(item: &MemoryItem, text: &str) -> Value {
    let mut value = json!({
        "inputId":item.input_id.to_string(), "occurredAt":item.occurred_at.map(date),
        "text":text
    });
    if let MemorySource::Background(owner) = &item.source {
        value["scope"] = json!(scope(owner));
    }
    value
}

// 20 pairs × 2 messages × 16 KiB × 6 for JSON escaping stays below 4 MiB.
const PREVIEW_BYTES: usize = 16 * 1024;

fn preview(item: &MemoryItem) -> Value {
    let text = &item.text[..item.text.floor_char_boundary(PREVIEW_BYTES)];
    let mut value = memory(item, text);
    value["truncated"] = json!(text.len() < item.text.len());
    value
}

fn reply(item: &MemoryItem, delivery: ContextDelivery) -> Value {
    let mut value = preview(item);
    value["contextSupplied"] = json!(delivery == ContextDelivery::Supplied);
    value
}

fn totals(value: &EvidenceTotals) -> Value {
    json!({"traces":value.traces,"sessions":value.sessions})
}

impl CoreDispatcher<'_> {
    pub(in crate::worker::dispatcher) fn read_persona(
        &self,
        method: &str,
        input: &Value,
    ) -> DispatchResult {
        let id = input["personaId"].as_str().expect("validated persona");
        self.resume_forgetting(Some(id))?;
        self.with_persona(id, false, |persona| {
            let cursor = input["cursor"].as_str();
            let mut result = match method {
                "admin.persona.seed" => {
                    let count = creation::count(&self.paths.root.join("personas").join(id))?;
                    json!({"seed":persona.seed()?, "backgroundCount":count})
                }
                "admin.persona.conversations" => {
                    let page = persona.list_conversations(PARTNER_ID, cursor, &self.cancel)?;
                    let sessions: Vec<_> = page.sessions.iter().map(|session| {
                        let turns: Vec<_> = session.turns.iter().map(|turn|
                            json!({"utterance":preview(&turn.utterance),"reply":reply(&turn.reply, turn.context_delivery)})
                        ).collect();
                        json!({"conversationId":session.session_id,"turns":turns})
                    }).collect();
                    json!({"conversations":sessions,"nextCursor":page.next_cursor})
                }
                "admin.persona.memories" => {
                    let request = FindMemoriesInput {
                        partner_id: PARTNER_ID.into(),
                        targets: MemoryTargets {
                            conversation: false,
                            notes: input["kind"] == "notes",
                            background: input["kind"] == "background",
                        },
                        cursor: cursor.map(str::to_owned),
                        ..Default::default()
                    };
                    let page = persona.find_memories(&request, &self.cancel)?;
                    let items: Vec<_> = page.items.iter().map(preview).collect();
                    json!({"items":items,"nextCursor":page.next_cursor})
                }
                "admin.persona.memory" => {
                    let input_id = connection::id(&input["inputId"]);
                    let item = persona.get_memory(PARTNER_ID, input_id, &self.cancel)?;
                    json!({"item":item.as_ref().map(|item| memory(item, &item.text))})
                }
                "admin.persona.state" => {
                    let beliefs: Vec<_> = persona.list_beliefs(PARTNER_ID)?.iter().map(|b| {
                        let mut value = belief_summary(b);
                        value["seed"] = json!(b.is_seed);
                        value["revisable"] = json!(b.revisable);
                        value["createdAt"] = json!(date(b.created_at));
                        value["replaces"] = json!(b.replaces);
                        value["support"] = totals(&b.evidence.support);
                        value["counter"] = totals(&b.evidence.counter);
                        value
                    }).collect();
                    let values: Vec<_> = persona.list_values()?.iter().map(|v| json!({
                        "valueId":v.id,"statement":v.statement,"rigidity":v.rigidity,
                        "seedLevel":v.seed_level,"level":v.level,"upUnits":v.up_units,"downUnits":v.down_units
                    })).collect();
                    json!({"beliefs":beliefs,"values":values})
                }
                "admin.persona.evidence" => {
                    let belief = BeliefId(super::super::integer(&input["beliefId"])?.ok_or_else(|| super::invalid("Invalid belief ID"))?);
                    let page = persona.list_belief_evidence(PARTNER_ID, belief, cursor, &self.cancel)?;
                    let items: Vec<_> = page.items.iter().map(|item| {
                        let links: Vec<_> = item.links.iter().map(|(id, link)| {
                            let stance = match link.stance {
                                Stance::Support => "support",
                                Stance::Counter => "counter",
                            };
                            json!({"beliefId":id,"stance":stance,"origin":link.origin})
                        }).collect();
                        json!({"links":links,"conversationId":item.session_id,
                            "utterance":preview(&item.utterance),"reply":item.reply.as_ref().map(|r| reply(r, item.context_delivery))})
                    }).collect();
                    json!({"beliefId":belief,"items":items,"nextCursor":page.next_cursor})
                }
                "admin.persona.history" => {
                    let page = persona.list_history(PARTNER_ID, super::super::integer(&input["cursor"]).map_err(|_| DispatchError::from(psynive_core::Error::Invalid("cursor")))?)?;
                    let events = page.events.into_iter().map(history_event).collect::<DispatchResult<Vec<_>>>()?;
                    json!({"events":events,"nextCursor":page.next_before_version})
                }
                _ => unreachable!("persona read operation"),
            };
            result["personaId"] = json!(id);
            Ok(result)
        })
    }
}

fn history_event(event: HistoryEvent) -> DispatchResult {
    let (version, at, kind, changes, counts) = match event {
        HistoryEvent::Evolution(e) => match e.kind {
            EventKind::Proposal {
                reviewed_trace_ids,
                changes,
                ..
            } => (
                e.state_version,
                e.created_at,
                "proposal",
                changes
                    .into_iter()
                    .map(proposal_change)
                    .collect::<DispatchResult<Vec<_>>>()?,
                json!({"reviewed":reviewed_trace_ids.len()}),
            ),
            EventKind::Forget {
                inputs,
                traces,
                beliefs,
                links,
            } => (
                e.state_version,
                e.created_at,
                "forget",
                vec![],
                json!({"inputs":inputs,"traces":traces,"beliefs":beliefs,"links":links}),
            ),
            _ => {
                return Err(DispatchError::internal_with_cause(
                    "Unknown persona evolution event",
                ));
            }
        },
        HistoryEvent::Consolidation(e) => {
            let changes = e
                .changes
                .into_iter()
                .map(|change| {
                    let kind = if change.recognized {
                        "recognized"
                    } else {
                        "consolidated"
                    };
                    let mut value =
                        json!({"kind":kind,"beliefId":change.belief_id,"sources":change.sources});
                    if let Some(rule) = change.exception_of {
                        value["exceptionOf"] = json!(rule);
                    }
                    value
                })
                .collect();
            (
                e.state_version,
                e.created_at,
                "consolidation",
                changes,
                json!({}),
            )
        }
        HistoryEvent::LearningDirection(e) => {
            return Ok(json!({
                "version":e.state_version,"createdAt":date(e.created_at),"kind":"direction",
                "action":e.action.as_str(),"revision":e.revision,
            }));
        }
        HistoryEvent::Admin(e) => (
            e.state_version,
            e.created_at,
            "admin",
            vec![admin_change(e.change)],
            json!({"beliefs":e.impact.beliefs.len(),"links":e.impact.links,
                "replacements":e.impact.replacements,"exceptions":e.impact.exceptions}),
        ),
        _ => {
            return Err(DispatchError::internal_with_cause(
                "Unknown persona history event",
            ));
        }
    };
    Ok(
        json!({"version":version,"createdAt":date(at),"kind":kind,"changes":changes,"counts":counts}),
    )
}

fn proposal_change(change: Change) -> DispatchResult {
    Ok(match change {
        Change::BeliefCreated {
            belief_id,
            replaces,
            links,
            ..
        } => {
            let mut value = json!({"kind":"created","beliefId":belief_id,"links":links.len()});
            if let Some(target) = replaces {
                value["replaces"] = json!(target);
            }
            value
        }
        Change::BeliefLinked { belief_id, links } => {
            json!({"kind":"linked","beliefId":belief_id,"links":links.len()})
        }
        Change::ValueLinked { value_id, links } => {
            json!({"kind":"valueLinked","valueId":value_id,"links":links.len()})
        }
        Change::BeliefArchived { belief_id } => json!({"kind":"archived","beliefId":belief_id}),
        _ => {
            return Err(DispatchError::internal_with_cause(
                "Unknown persona proposal change",
            ));
        }
    })
}

fn admin_change(change: AdminChange) -> Value {
    let (kind, id) = match change {
        AdminChange::DeleteBelief { belief_id } => ("deleteBelief", belief_id),
        AdminChange::RemoveSupport { belief_id, .. } => ("removeSupport", belief_id),
        AdminChange::RemoveCounter { belief_id, .. } => ("removeCounter", belief_id),
        AdminChange::RemoveReplacement { belief_id } => ("removeReplacement", belief_id),
        AdminChange::RemoveException { belief_id } => ("removeException", belief_id),
        AdminChange::RemoveValueEvidence { value_id, .. } => {
            return json!({"kind":"removeValueEvidence","valueId":value_id});
        }
        AdminChange::ResetValue { value_id } => {
            return json!({"kind":"resetValue","valueId":value_id});
        }
    };
    json!({"kind":kind,"beliefId":id})
}
