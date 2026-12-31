//! Stateless read adaptation and Worker replay checks.
use super::{McpServer, cursor::Cursor, failure, writes};
use crate::{
    api::memory::validate,
    encoding::hex,
    presentation::mcp::{
        call_json,
        models::{Next, Position, RenderError},
        read,
    },
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const RESTART: &str = "Start again with the original arguments and omit cursor.";
const CHANGED: &str =
    "Search results changed. Start again with the original arguments and omit cursor.";

fn http_session(session: &Value, text: &str, tools: &[&str]) -> Value {
    let names = |field: &str| {
        session[field]
            .as_array()
            .expect("validated scopes")
            .iter()
            .map(|scope| scope["name"].as_str().expect("validated scope name"))
            .collect::<Vec<_>>()
    };
    let reads = names("readScopes");
    let writable = tools.contains(&"memory_write");
    let writes = if writable {
        names("writeScopes")
    } else {
        Vec::new()
    };
    let default = session["writeScope"]["name"].as_str().filter(|_| writable);
    let log = session["captureScope"]["name"]
        .as_str()
        .filter(|_| writable);
    let capture = log.is_some() && session["capture"] == true;
    let persona = tools.contains(&"memory_persona_context")
        && writes
            .iter()
            .any(|name| !crate::scope_host::is_work_scope(name));
    // A capture grant permits forgetting even when capture is switched off.
    let forget =
        tools.contains(&"memory_forget") && writes::forget_scopes(session).next().is_some();
    json!({
        "text": text,
        "readOnly": writes.is_empty() && log.is_none() && !forget,
        "allowedTools": tools.iter().filter(|&&name| name != "memory_persona_context" || persona).collect::<Vec<_>>(),
        "allowedActions": {
            "read": !reads.is_empty(), "write": !writes.is_empty(),
            "capture": capture, "forget": forget, "persona": persona,
        },
        "readScopes": reads, "writeScopes": writes,
        "defaultScope": default, "captureScope": log,
        "captureEnabled": capture, "personaEnabled": persona,
    })
}

#[test]
fn http_session_withholds_persona_tools_without_live_notes() {
    let session = json!({"readScopes":[],"writeScopes":[{"name":"work"}]});
    let permissions = http_session(&session, "", &super::HOOKLESS_TOOLS);
    assert_eq!(permissions["allowedTools"], json!(super::MEMORY_TOOLS));
    assert_eq!(permissions["allowedActions"]["persona"], false);
    assert_eq!(permissions["personaEnabled"], false);
}

#[test]
fn capture_grant_remains_writable_when_capture_and_forget_are_disabled() {
    let session =
        json!({"readScopes":[],"writeScopes":[],"captureScope":{"name":"log"},"capture":false});
    let permissions = http_session(&session, "", &["memory_read", "memory_write"]);
    assert_eq!(permissions["captureEnabled"], false);
    assert_eq!(permissions["readOnly"], false);
    assert_eq!(
        http_session(&session, "", &["memory_read"])["readOnly"],
        true
    );
}

impl McpServer {
    pub(super) async fn read(&mut self, input: &Value, request: &str) -> Result<Value, Value> {
        if input["action"] == "persona_direction" {
            let direction = self
                .worker("persona.direction.show", json!({}), request)
                .await?;
            return Ok(json!({"text":super::markdown::direction(&direction)}));
        }
        if input["action"] == "session" {
            let http_persona = self.hookless() && self.persona_mcp();
            let tools = self.http.map(|_| self.allowed_tools(http_persona));
            let session = self.session(request).await?;
            let text = super::markdown::session(session, http_persona);
            if let Some(tools) = tools {
                return Ok(http_session(session, &text, tools));
            }
            return Ok(json!({"text":text}));
        }
        let action = input["action"].as_str().expect("validated read action");
        let method = match action {
            "search" => "memory.search",
            "find" => "memory.find",
            "recent" => "memory.recent",
            "remembered" => "memory.remembered",
            "context" => "memory.context",
            "related" => "memory.related",
            "get" => "memory.get",
            _ => "memory.sources",
        };
        let resumed = input.get("cursor").is_some();
        let budget = input["charBudget"].as_f64().map(|n| n as usize);
        let invalid = || {
            failure(
                request,
                "INVALID_ARGUMENT",
                &format!("Invalid cursor. {RESTART}"),
                false,
            )
        };
        let changed = || failure(request, "SEARCH_CHANGED", CHANGED, false);
        let mut cursor = if let Some(token) = input["cursor"].as_str() {
            Cursor::decode(token, action).ok_or_else(invalid)?
        } else {
            Cursor {
                action: action.to_owned(),
                timeline: input["timeline"] == true,
                input: self.read_params(input, request).await?,
                worker: None,
                worker_times: None,
                position: Position::start(1),
                budget: if matches!(action, "get" | "sources" | "context") {
                    12000
                } else {
                    6000
                },
                hash: String::new(),
                route: None,
                generation: None,
            }
        };
        let search = cursor.is_search();
        if resumed
            && action == "recent"
            && crate::api::timestamp(&cursor.input["knownAt"])
                .is_some_and(|at| at > self.connected_at.timestamp_millis())
        {
            return Err(invalid());
        }
        if let Some(budget) = budget {
            cursor.budget = budget;
        }
        // The time fields this first call asks with. A Worker cursor it
        // returns must be continued with exactly these, including omissions.
        let original_times = if resumed {
            None
        } else {
            times(action, &cursor.input)
        };
        let params = worker_params(
            &cursor,
            cursor.worker.as_deref(),
            cursor.worker_times.as_ref(),
        );
        if resumed && validate(method, &params).is_err() {
            return Err(invalid());
        }
        let mut value = self
            .read_worker(method, params, request, cursor.generation.as_deref())
            .await?;
        let generation = self.open(request).await?.generation.clone();
        if cursor.timeline {
            value["timeline"] = json!(true);
        }
        if search && can_show_neighbours(&cursor.input) {
            self.add_neighbours(&mut value, request, &generation)
                .await?;
        }
        let hash = page_hash(&cursor, &value);
        if resumed
            && (cursor.hash != hash || search && cursor.route.as_ref() != value.get("searchRoute"))
        {
            return Err(changed());
        }
        // The time fields that produced this page's Worker cursor.
        let fetched_times = if cursor.worker.is_some() {
            cursor.worker_times.clone()
        } else if resumed {
            times(action, &cursor.input)
        } else {
            original_times
        };
        if !resumed
            && matches!(
                action,
                "search" | "find" | "related" | "context" | "recent" | "remembered"
            )
        {
            // Replays without a Worker cursor read at the time core resolved,
            // including in refs, so later writes stay out.
            let at = value["knownAt"].clone();
            cursor.input["knownAt"] = at.clone();
            // Memory refs carry no time; only refs that have one change.
            for pointer in ["/target/ref/knownAt", "/conditions/relatedTo/ref/knownAt"] {
                if let Some(time) = cursor.input.pointer_mut(pointer) {
                    time.clone_from(&at);
                }
            }
        }
        if search {
            cursor.route = value.get("searchRoute").cloned();
            cursor.generation = Some(generation.clone());
        }
        cursor.hash = hash;

        let worker_next = value["nextCursor"]
            .as_str()
            .or(value["record"]["nextCursor"].as_str())
            .map(str::to_owned);
        let current_worker = cursor.worker.take();
        let current_times = cursor.worker_times.take();
        let place = |cursor: &mut Cursor, next: Next| {
            let (worker, times) = match next {
                Next::Here(position) => {
                    cursor.position = position;
                    (&current_worker, &current_times)
                }
                Next::Worker(position) => {
                    cursor.position = position;
                    (&worker_next, &fetched_times)
                }
            };
            cursor.worker.clone_from(worker);
            cursor.worker_times = worker.as_ref().and(times.clone());
        };
        let position = cursor.position;
        let budget = cursor.budget;
        let mut page = read::page(action, &value, cursor.input["words"].as_str());
        if cursor.input.get("words").is_some()
            && page.segments.is_empty()
            && let Some(guidance) = read::empty_words_guidance(action)
        {
            page.heading.push_str(guidance);
            page.heading.push_str("\n\n");
        }
        let (mut text, next) = page.render(position, budget, worker_next.is_some(), |next| {
            place(&mut cursor, next);
            next_call(action, &cursor.encode())
        }).map_err(|error| match error {
            RenderError::InvalidPosition => invalid(),
            RenderError::Budget { required } => failure(
                request,
                "INVALID_ARGUMENT",
                &if required <= 32000 {
                    format!("This page needs a charBudget of at least {required} to include text and its continuation. Retry with a larger charBudget.")
                } else {
                    "The page cannot fit within charBudget. Shorten the read arguments and start again.".into()
                },
                false,
            ),
        })?;
        if let Some(next) = next {
            place(&mut cursor, next);
            let draft = cursor.encode();
            if draft.len() > super::cursor::MAX_LENGTH {
                return Err(failure(
                    request,
                    "INVALID_ARGUMENT",
                    "Read arguments exceed the continuation size limit. Shorten them and start again.",
                    false,
                ));
            }
            // Only a Memory body continues a get, and its hash is the same on
            // every chunk, so the current hash already describes the next page.
            if matches!(next, Next::Worker(_)) && action != "get" {
                // The next token describes the next Worker page, including its
                // ordered IDs. Look ahead only when this page is fully shown.
                let params = worker_params(&cursor, worker_next.as_deref(), fetched_times.as_ref());
                let next_page = self
                    .read_worker(method, params, request, Some(&generation))
                    .await?;
                cursor.hash = page_hash(&cursor, &next_page);
                let at = text.len() - next_call(action, &draft).len();
                text.truncate(at);
                text.push_str(&next_call(action, &cursor.encode()));
            }
        }
        Ok(json!({"text":text}))
    }

    // Keep the search snapshot and the hit's Scope for every lookup. In
    // timeline mode cover up to three conversations, starting from the
    // earliest matching utterance in each one, independent of rank.
    async fn add_neighbours(
        &mut self,
        page: &mut Value,
        request: &str,
        generation: &str,
    ) -> Result<(), Value> {
        let hits = page["hits"].as_array().expect("validated search hits");
        if page["timeline"] == true {
            let mut groups: Vec<((&Value, &str), usize)> = Vec::new();
            for (index, hit) in hits.iter().enumerate() {
                let Some(id) = hit["record"]["conversationId"].as_str() else {
                    continue;
                };
                let key = (&hit["scopeId"], id);
                if let Some((_, first)) = groups.iter_mut().find(|(pair, _)| *pair == key) {
                    if crate::api::timestamp(&hit["at"])
                        < crate::api::timestamp(&hits[*first]["at"])
                    {
                        *first = index;
                    }
                } else if groups.len() < 3 {
                    groups.push((key, index));
                }
            }
            let indices: Vec<_> = groups.into_iter().map(|(_, index)| index).collect();
            for index in indices {
                self.attach_window(page, index, 12, request, generation)
                    .await?;
            }
        } else if let Some(index) = hits.iter().take(3).position(|hit| {
            hit["record"]["kind"] == "memory"
                && hit["record"]["attributes"]["speaker"] == "assistant"
        }) {
            self.attach_window(page, index, 4, request, generation)
                .await?;
        }
        Ok(())
    }

    async fn attach_window(
        &mut self,
        page: &mut Value,
        index: usize,
        after: usize,
        request: &str,
        generation: &str,
    ) -> Result<(), Value> {
        let hits = page["hits"].as_array().expect("validated search hits");
        let hit = &hits[index];
        let params = json!({
            "scopes":[hit["scopeId"]], "target":hit["ref"], "knownAt":page["knownAt"],
            "before":0, "after":after
        });
        let window = self
            .read_worker("memory.context", params, request, Some(generation))
            .await?;
        let context = &window["context"];
        if window["knownAt"] != page["knownAt"]
            || context["scopeId"] != hit["scopeId"]
            || context["anchor"] != 0
            || context["items"][0]["ref"] != hit["ref"]
        {
            return Err(failure(request, "SEARCH_CHANGED", CHANGED, false));
        }
        let items = context["items"].as_array().expect("validated context");
        let neighbours: Vec<_> = items
            .iter()
            .skip(1)
            .filter(|item| item["attributes"]["speaker"] == "user")
            .map(|item| {
                if hits.iter().any(|other| other["ref"] == item["ref"]) {
                    json!({"ref":item["ref"],"inResults":true})
                } else {
                    item.clone()
                }
            })
            .collect();
        if context.get("conversationId").is_some() || !neighbours.is_empty() {
            page["hits"][index]["neighbours"] = json!({
                "items":neighbours,
                "laterTurns":items.len() - 1,
                "moreAfter":context["moreAfter"]
            });
        }
        Ok(())
    }

    pub(super) async fn read_worker(
        &mut self,
        method: &str,
        params: Value,
        request: &str,
        expected_generation: Option<&str>,
    ) -> Result<Value, Value> {
        self.check_generation(request, expected_generation).await?;
        let result = match self.worker(method, params.clone(), request).await {
            Err(_) if self.client.is_none() && memnive_protocol::methods::can_replay(method) => {
                self.check_generation(request, expected_generation).await?;
                self.worker(method, params, request).await
            }
            result => result,
        };
        result.map_err(|mut error| {
            if matches!(
                error["error"]["reason"].as_str(),
                Some("CURSOR_EXPIRED" | "INVALID_CURSOR" | "KNOWN_AT_MISMATCH")
            ) {
                error["error"]["message"] = json!(format!(
                    "{}. {RESTART}",
                    error["error"]["message"]
                        .as_str()
                        .unwrap_or("Invalid cursor")
                        .trim_end_matches('.')
                ));
            }
            error
        })
    }

    async fn check_generation(
        &mut self,
        request: &str,
        expected: Option<&str>,
    ) -> Result<(), Value> {
        let generation = &self.open(request).await?.generation;
        if expected.is_some_and(|expected| expected != generation) {
            return Err(failure(request, "SEARCH_CHANGED", CHANGED, false));
        }
        Ok(())
    }

    async fn read_params(&mut self, input: &Value, request: &str) -> Result<Value, Value> {
        let action = input["action"].as_str().expect("validated action");
        let mut params = fields(
            input,
            &[
                "query",
                "words",
                "knownAt",
                "limit",
                "before",
                "after",
                "conversations",
            ],
        );
        if let Some(words) = input["words"].as_array() {
            params["words"] = json!(
                words
                    .iter()
                    .map(|word| word.as_str().expect("validated find word"))
                    .collect::<Vec<_>>()
                    .join(" ")
            );
        }
        if let Some(period) = input.get("observedPeriod") {
            params["period"] = period.clone();
        }
        if let Some(value) = input.get("ref") {
            params["target"] = writes::target(value, request)?;
        }
        match action {
            "search" => {
                if let Some(anchor) = input.get("conversationOf") {
                    params["conversationOf"] = super::reference::parse(anchor)
                        .map_err(|message| writes::ref_error(request, message))?["id"]
                        .clone();
                }
                if let Some(since) = input.get("knownSince") {
                    params["knownSince"] = since.clone();
                }
                let current = input["preset"] == "current";
                let mut ranking = fields(input, &["nearTime"]);
                if let Some(axis) = input["recency"].as_str().or(current.then_some("observed")) {
                    ranking["recency"] = json!(match axis {
                        "observed" => "at",
                        "recorded" => "recorded",
                        "validFrom" => "validFrom",
                        "validTo" => "expiry",
                        _ => unreachable!("validated recency axis"),
                    });
                }
                if ranking != json!({}) {
                    params["ranking"] = ranking;
                }
                let mut scope = fields(input, &["kinds", "includeRepresented"]);
                if current || input["timeline"] == true {
                    if input.get("kinds").is_none() {
                        scope["kinds"] = json!(["memory", "claim"]);
                    }
                    if input.get("includeRepresented").is_none() {
                        scope["includeRepresented"] = json!(true);
                    }
                }
                if scope != json!({}) {
                    params["scope"] = scope;
                }
                let mut conditions =
                    fields(input, &["occurredPeriod", "position", "includeUnknown"]);
                if let Some(at) = input.get("validAt") {
                    conditions["validity"] = json!({"kind":"at","at":at});
                }
                if let Some(period) = input.get("validPeriod") {
                    conditions["validity"] =
                        json!({"kind":"period","range":fields(period, &["from","to"])});
                    if let Some(mode) = period.get("mode") {
                        conditions["validity"]["mode"] = mode.clone();
                    }
                }
                if let Some(reference) = input.get("relatedTo") {
                    conditions["relatedTo"] = writes::target(reference, request)?;
                }
                if let Some(reference) = input.get("appliesTo") {
                    conditions["appliesTo"] = super::reference::parse(reference)
                        .map_err(|message| writes::ref_error(request, message))?["id"]
                        .clone();
                }
                if conditions != json!({}) {
                    params["conditions"] = conditions;
                }
            }
            "recent" => {
                params["knownAt"] = self
                    .connected_at
                    .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
                    .into();
            }
            "find" => {
                if let Some(kinds) = input["kinds"].as_array() {
                    params["targets"] = json!({
                        "memory": kinds.contains(&json!("memory")),
                        "claim": kinds.contains(&json!("claim")),
                        "topic": kinds.contains(&json!("topic")),
                        "entity": kinds.contains(&json!("entity")),
                    });
                }
            }
            "related" => {
                if let Some(kinds) = input.get("kinds") {
                    params["kinds"] = kinds.clone();
                }
            }
            _ => {}
        }
        if let Some(names) = input["scopes"].as_array() {
            // Resolving work names must not start persona recovery, even on
            // the first tool call before a session has been cached.
            let work;
            let session = if self.persona_mcp()
                && names
                    .iter()
                    .all(|name| name.as_str().is_some_and(crate::scope_host::is_work_scope))
            {
                work = self
                    .read_worker("session.get", json!({"workOnly":true}), request, None)
                    .await?;
                &work
            } else {
                self.session(request).await?
            };
            let ids = names
                .iter()
                .map(|name| {
                    writes::resolve_scope(
                        session["readScopes"]
                            .as_array()
                            .expect("validated scopes")
                            .iter()
                            .chain(session.get("personaConversation")),
                        name.as_str().expect("validated Scope name"),
                        request,
                    )
                })
                .collect::<Result<Vec<_>, _>>()?;
            params["scopes"] = json!(ids);
        }
        Ok(params)
    }
}

// Context does not support these filters. Do not silently relax them.
fn can_show_neighbours(input: &Value) -> bool {
    ["period", "knownSince", "conditions", "sourceTag"]
        .iter()
        .all(|field| input.get(field).is_none())
}

fn fields(input: &Value, names: &[&str]) -> Value {
    Value::Object(
        names
            .iter()
            .filter_map(|&name| {
                input
                    .get(name)
                    .map(|value| (name.to_owned(), value.clone()))
            })
            .collect(),
    )
}

// The time fields core compares on a find or related cursor: knownAt and
// the target ref's time, each kept only when present.
fn times(action: &str, input: &Value) -> Option<Value> {
    if !matches!(action, "find" | "related" | "remembered") {
        return None;
    }
    let mut times = json!({});
    if let Some(at) = input.get("knownAt") {
        times["knownAt"] = at.clone();
    }
    if let Some(at) = input.pointer("/target/ref/knownAt") {
        times["ref"] = at.clone();
    }
    Some(times)
}

fn worker_params(cursor: &Cursor, worker_cursor: Option<&str>, times: Option<&Value>) -> Value {
    let mut params = cursor.input.clone();
    let Some(worker) = worker_cursor else {
        return params;
    };
    // A decoded cursor has an object input; Worker validation checks the rest.
    let Some(object) = params.as_object_mut() else {
        return params;
    };
    object.insert("cursor".to_owned(), json!(worker));
    if let Some(times) = times {
        object.remove("knownAt");
        if let Some(at) = times.get("knownAt") {
            object.insert("knownAt".to_owned(), at.clone());
        }
        if let (Some(at), Some(time)) =
            (times.get("ref"), params.pointer_mut("/target/ref/knownAt"))
        {
            time.clone_from(at);
        }
    }
    params
}

fn next_call(action: &str, token: &str) -> String {
    call_json("memory_read", &json!({"action":action,"cursor":token}))
}

fn page_hash(cursor: &Cursor, value: &Value) -> String {
    let action = cursor.action.as_str();
    let ids = match action {
        "search" if value["timeline"] == true => value["hits"].clone(),
        "get" => {
            let record = &value["record"];
            let claims: Vec<_> = record["claims"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|claim| &claim["claimId"])
                .collect();
            json!([value["ref"]["id"], claims, record["profile"]["members"]])
        }
        "context" => value["context"].clone(),
        "recent" if value.get("conversations").is_some() => value["conversations"].clone(),
        "sources" => {
            // A single Memory can supply multiple spans or multiple Claims.
            let spans: Vec<_> = value["items"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|item| {
                    [
                        &item["claimId"],
                        &item["inputId"],
                        &item["startChar"],
                        &item["endChar"],
                    ]
                })
                .collect();
            json!(spans)
        }
        _ => {
            let hits: Vec<_> = value["hits"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|hit| match hit.get("neighbours") {
                    Some(neighbours) => json!([hit["ref"]["id"], neighbours]),
                    None => hit["ref"]["id"].clone(),
                })
                .collect();
            json!(hits)
        }
    };
    let mut hash = Sha256::new();
    // Offsets are relative to the rendered excerpt. Version its layout inside
    // the existing digest so older continuations fail without larger tokens.
    if matches!(action, "find" | "remembered") && cursor.input.get("words").is_some() {
        hash.update(b"focused-excerpt-v1");
    }
    hash.update(serde_json::to_vec(&ids).expect("page IDs are serializable"));
    hex(&hash.finalize()[..16])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_expand_search_filters_that_context_cannot_replay() {
        let mut params = json!({"knownAt":"2025-01-01T00:00:00Z","scopes":["work"]});
        assert!(can_show_neighbours(&params));
        for field in ["knownSince", "period", "conditions", "sourceTag"] {
            params[field] = json!("filter");
            assert!(!can_show_neighbours(&params));
            params.as_object_mut().unwrap().remove(field);
        }
    }

    #[tokio::test]
    async fn current_preset_replays_expanded_defaults_and_preserves_overrides() {
        let home = tempfile::tempdir().unwrap();
        let mut server = super::super::tests::server_without_worker(home.path());
        let at = "2026-01-03T00:00:00Z";
        let mut input = json!({"action":"search","query":"chart","preset":"current","knownAt":at});
        let params = server.read_params(&input, "test").await.unwrap();
        assert_eq!(
            params,
            json!({
                "query":"chart","knownAt":at,"ranking":{"recency":"at"},
                "scope":{"kinds":["memory","claim"],"includeRepresented":true}
            })
        );
        let cursor = Cursor {
            action: "search".into(),
            timeline: false,
            input: params.clone(),
            worker: None,
            worker_times: None,
            position: Position {
                item: 1,
                number: 2,
                offset: 0,
            },
            budget: 2000,
            hash: "0".repeat(32),
            route: Some(json!({"lexical":true,"semantic":"disabled"})),
            generation: Some("1".repeat(32)),
        };
        let resumed = Cursor::decode(&cursor.encode(), "search").unwrap();
        assert_eq!(resumed.position, cursor.position);
        let replay = worker_params(&resumed, None, None);
        assert_eq!(replay, params);
        assert!(validate("memory.search", &replay).is_ok());

        input["recency"] = json!("recorded");
        input["nearTime"] = json!(at);
        input["validAt"] = json!(at);
        input["kinds"] = json!(["claim"]);
        input["includeRepresented"] = json!(false);
        assert_eq!(
            server.read_params(&input, "test").await.unwrap(),
            json!({
                "query":"chart","knownAt":at,"ranking":{"recency":"recorded","nearTime":at},
                "scope":{"kinds":["claim"],"includeRepresented":false},
                "conditions":{"validity":{"kind":"at","at":at}}
            })
        );
    }

    #[tokio::test]
    async fn search_forwards_temporal_parameters_and_replays_them_from_cursor() {
        let home = tempfile::tempdir().unwrap();
        let mut server = super::super::tests::server_without_worker(home.path());
        let since = "2026-01-01T09:00:00+09:00";
        let near = "2026-01-02T00:00:00Z";
        let at = "2026-01-03T00:00:00Z";
        for (mcp_axis, worker_axis) in [
            ("observed", "at"),
            ("recorded", "recorded"),
            ("validFrom", "validFrom"),
            ("validTo", "expiry"),
        ] {
            let input = json!({
                "action":"search","query":"chart","knownSince":since,
                "recency":mcp_axis,"nearTime":near,
            });
            let mut params = server.read_params(&input, "test").await.unwrap();
            let mut expected = json!({
                "query":"chart","knownSince":since,
                "ranking":{"recency":worker_axis,"nearTime":near},
            });
            assert_eq!(params, expected);

            params["knownAt"] = json!(at);
            let cursor = Cursor {
                timeline: false,
                action: "search".into(),
                input: params,
                worker: None,
                worker_times: None,
                position: Position::start(2),
                budget: 1000,
                hash: "0".repeat(32),
                route: Some(json!({"lexical":true,"semantic":"disabled"})),
                generation: Some("1".repeat(32)),
            };
            let resumed = Cursor::decode(&cursor.encode(), "search").unwrap();
            let replay = worker_params(
                &resumed,
                resumed.worker.as_deref(),
                resumed.worker_times.as_ref(),
            );
            expected["knownAt"] = json!(at);
            assert_eq!(replay, expected);
            assert!(validate("memory.search", &replay).is_ok());
        }
    }
}
