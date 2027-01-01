use super::McpServer;
use crate::{
    SCOPE_PERMISSION_REQUIRED,
    markdown::code,
    status_command::{Issue, Kind, ReadScope, command},
};
use serde_json::{Value, json};
use std::{collections::HashMap, fmt::Write as _};

struct Status<'a> {
    worker: &'a str,
    storage: &'a str,
    storage_reason: Option<&'a str>,
    upstream: Option<&'a str>,
    fts: &'a str,
    vector: &'a str,
    providers: Vec<Provider<'a>>,
    reasons: Vec<&'a str>,
    work: Vec<Row<'a>>,
}

struct Provider<'a> {
    capability: &'a str,
    state: &'a str,
    failure: Option<&'a str>,
}

struct Row<'a> {
    scope: ReadScope<'a>,
    kind: Kind<'a>,
    pending: u64,
    more: bool,
    running: bool,
    next_attempt: Option<&'a str>,
    state: State<'a>,
}

enum State<'a> {
    Idle,
    Active,
    NoPermission,
    Blocked { code: &'a str, count: Option<u64> },
}

impl McpServer {
    pub(super) async fn status(&mut self, request: &str) -> Result<Value, Value> {
        let text = match self.status_text(request).await {
            Ok(text) => text,
            Err(error) if error["error"]["code"] == "WORKER_UNAVAILABLE" => {
                "Worker: unreachable\n".into()
            }
            Err(error) => return Err(error),
        };
        Ok(json!({"text":text}))
    }

    async fn status_text(&mut self, request: &str) -> Result<String, Value> {
        let session = self.session(request).await?;
        let scopes = session["readScopes"]
            .as_array()
            .expect("validated read scopes");
        if scopes.is_empty() {
            let mut text = String::from("Worker: reachable\n");
            if session["diagnostics"].as_array().is_some_and(|items| {
                items
                    .iter()
                    .any(|item| item["code"] == "STORAGE_UNAVAILABLE")
            }) {
                text.push_str("Storage: unavailable\n");
            }
            return Ok(text);
        }
        let scopes = scopes.clone();
        let status = self
            .read_worker("system.status", json!({}), request, None)
            .await?;
        let work = match self
            .read_worker("system.work", json!({}), request, None)
            .await
        {
            Ok(work) => work,
            Err(error) if error["error"]["code"] == "FAILED_PRECONDITION" => json!({"items":[]}),
            Err(error) => return Err(error),
        };
        Ok(Status::scoped(&scopes, &status, &work).render())
    }
}

fn field(value: &Value) -> &str {
    value.as_str().expect("validated Worker string")
}

impl<'a> Status<'a> {
    fn scoped(scopes: &'a [Value], status: &'a Value, work: &'a Value) -> Self {
        let providers = status["providerHealth"]
            .as_array()
            .expect("validated providers")
            .iter()
            .map(|item| Provider {
                capability: field(&item["capability"]),
                state: field(&item["observation"]["state"]),
                failure: item["observation"]["failureCode"].as_str(),
            })
            .collect();
        let work = work["items"]
            .as_array()
            .expect("validated work items")
            .iter()
            .filter_map(|item| {
                let scope = scopes.iter().find(|scope| scope["id"] == item["scopeId"])?;
                let scope = ReadScope {
                    id: field(&scope["id"]),
                    name: field(&scope["name"]),
                };
                Some(Row::new(scope, item))
            })
            .collect();
        Self {
            worker: field(&status["workerState"]),
            storage: field(&status["storage"]["state"]),
            storage_reason: status["storage"]["reason"].as_str(),
            upstream: status["upstream"]["state"].as_str(),
            fts: field(&status["capabilities"]["fts"]),
            vector: field(&status["capabilities"]["vector"]),
            providers,
            reasons: status["reasons"]
                .as_array()
                .expect("validated reasons")
                .iter()
                .map(field)
                .collect(),
            work,
        }
    }

    fn render(self) -> String {
        let Self {
            worker,
            storage,
            storage_reason,
            upstream,
            fts,
            vector,
            providers,
            reasons,
            work,
        } = self;
        let mut out = format!("# Status\n\n- Worker: reachable ({worker})\n- Storage: {storage}");
        if let Some(reason) = storage_reason {
            let _ = write!(out, " ({reason})");
        }
        if let Some(state) = upstream {
            let _ = write!(out, "\n- Upstream: {state}");
        }
        let _ = write!(out, "\n- FTS: {fts}\n- Vector: {vector}");
        for reason in reasons {
            let _ = write!(out, "\n- Reason: {reason}");
            suggest(&mut out, Issue::Reason(reason, None));
        }
        for provider in providers {
            let _ = write!(
                out,
                "\n- Provider {}: {}",
                provider.capability, provider.state
            );
            if let Some(code) = provider.failure {
                let _ = write!(out, " ({code})");
                suggest(&mut out, Issue::Reason(code, Some(provider.capability)));
            }
        }
        if !work.is_empty() {
            out.push_str("\n\n## Background work\n");
            let mut denied_vectors = HashMap::new();
            for row in &work {
                if let (Kind::Vector(_), State::NoPermission) = (row.kind, &row.state) {
                    denied_vectors.insert(row.scope.id, row.kind);
                }
            }
            for row in work {
                let denied = denied_vectors.get(row.scope.id).copied();
                row.render(&mut out, denied);
            }
        }
        out.push('\n');
        out
    }
}

impl<'a> Row<'a> {
    fn new(scope: ReadScope<'a>, item: &'a Value) -> Self {
        let pending = item["pending"]["count"].as_u64().expect("validated count");
        let running = item["running"] == true;
        let blocked = &item["blocked"];
        let state = match blocked["code"].as_str() {
            Some(SCOPE_PERMISSION_REQUIRED) => State::NoPermission,
            Some(code) => State::Blocked {
                code,
                count: blocked["values"]["count"].as_u64(),
            },
            None if running || pending > 0 => State::Active,
            None => State::Idle,
        };
        Self {
            scope,
            kind: if item["kind"] == "llm" {
                Kind::Llm(field(&item["stage"]))
            } else {
                Kind::Vector(field(&item["subject"]))
            },
            pending,
            more: item["pending"]["more"] == true,
            running,
            next_attempt: item["nextAttemptAt"].as_str(),
            state,
        }
    }

    fn render(self, out: &mut String, denied_vector: Option<Kind<'a>>) {
        let Self {
            scope,
            kind,
            pending,
            more,
            running,
            next_attempt,
            state,
        } = self;
        let _ = write!(out, "\n- {} {kind}", code(scope.name));
        let _ = write!(out, " · pending={pending} more={more} running={running}");
        if let Some(at) = next_attempt {
            let _ = write!(out, " nextAttemptAt={at}");
        }
        out.push_str(" · ");
        match state {
            State::Idle => out.push_str("idle"),
            State::Active => out.push_str("active"),
            State::NoPermission => {
                out.push_str("no permission (SCOPE_PERMISSION_REQUIRED)");
                suggest(out, Issue::Permission { scope, kind });
            }
            State::Blocked { code, count } => {
                let _ = write!(out, "blocked ({code})");
                if let Some(count) = count {
                    let _ = write!(out, " failed={count}");
                    suggest(out, Issue::SavedFailure { scope, kind });
                    if matches!(kind, Kind::Vector(_)) {
                        out.push_str(" (all Scopes)");
                    }
                } else if let ("EMBEDDING_REQUIRED", Some(kind)) = (code, denied_vector) {
                    suggest(out, Issue::Permission { scope, kind });
                } else {
                    suggest(out, Issue::Reason(code, Some(kind.capability())));
                }
            }
        }
    }
}

fn suggest(out: &mut String, issue: Issue<'_>) {
    if let Some(command) = command(issue) {
        if command.contains(['\n', '\r']) {
            // Inline Markdown normalizes line breaks in a quoted Scope name.
            let fence = psynive_core::fence(&command);
            let _ = write!(out, "\n\nOn the server:\n{fence}sh\n{command}\n{fence}\n");
        } else {
            let _ = write!(out, "\n  - On the server: {}", code(&command));
        }
    }
}
