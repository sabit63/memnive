//! Private Worker operations. Session checks the original entry grant on every page.
use super::{
    CoreDispatcher, DispatchError, DispatchResult, admin, conflict, denied, history, invalid,
    jsonl, not_found, validate_input,
};
use crate::{dashboard_protocol, dashboard_staging::Store, platform::PlatformPaths};
use memnive_core::{Cancel, EnvironmentId, SaveInput, Scope, ScopeId, ScopePath};
use memnive_protocol::relay::{Project, Row, Transfer, TransferReply};
use serde_json::{Value, json};
use std::path::Path;

pub(in crate::worker) type Call<'a> = dyn Fn(Transfer) -> DispatchResult<TransferReply> + 'a;

impl CoreDispatcher<'_> {
    // Automatic forget can run off the dispatcher thread. Hold this guard
    // through the batch commit so no deletion can race the counter check.
    pub(super) fn lock_import(
        &self,
        deletions: u64,
    ) -> DispatchResult<std::sync::MutexGuard<'_, ()>> {
        let delivery = self.work.lock_capture_delivery();
        if deletions != self.work.deletions() {
            return Err(conflict("Data was deleted during import"));
        }
        Ok(delivery)
    }

    pub(super) fn transfer(
        &self,
        request: &Value,
        hello: &Value,
        generation: &str,
        action: Transfer,
    ) -> DispatchResult {
        self.cancel.check()?;
        if hello["generation"] != generation {
            return Err(conflict("Database generation changed"));
        }
        let conn = self
            .connections
            .get(hello["connectionId"].as_str().ok_or_else(denied)?)
            .ok_or_else(denied)?;
        let peer = conn.peer.ok_or_else(denied)?;
        let params = &request["params"];
        let (method, input) = if request["method"] == "dashboard.admin.execute.v1" {
            dashboard_protocol::prepare(params, hello, || {
                self.config()?
                    .revision
                    .try_into()
                    .map_err(|_| DispatchError::internal())
            })?
        } else {
            (
                request["method"].as_str().ok_or_else(denied)?,
                params.clone(),
            )
        };
        let mut input = input;
        if method == "admin.data.export" && request["method"] == "dashboard.admin.execute.v1" {
            input["destination"] = json!("terminal");
        }
        validate_input(method, &input)?;
        if let Some(scope) = input.get("scopeId") {
            self.check_work_target(super::connection::id(scope))?;
        }
        let reply = match method {
            "admin.data.export" | "admin.data.import" => {
                self.jsonl_transfer(method, &input, conn, action)
            }
            "admin.history.scan" | "admin.history.import" => {
                let _delivery = (method == "admin.history.import")
                    .then(|| self.lock_import(conn.deletions_at_open))
                    .transpose()?;
                self.history_transfer(method, &input, peer, action)
            }
            "admin.scope.delete.preview" if matches!(action, Transfer::Inspect) => {
                let id = super::connection::id(&input["scopeId"]);
                let scopes = self.work_scopes()?;
                let main = scopes.iter().find(|s| s.id == id).ok_or_else(not_found)?;
                let _permission = self.work.publish_config();
                let config = self.reconcile_scope_delete()?;
                let log = self
                    .live_log_scope(&config, id, &scopes)?
                    .map(|s| project(s, peer));
                Ok(TransferReply::Preview {
                    revision: config.revision,
                    main: project(main, peer),
                    log,
                })
            }
            _ => Err(denied()),
        }?;
        Ok(serde_json::to_value(reply)?)
    }
}

pub(super) fn project(scope: &Scope, peer: EnvironmentId) -> Project {
    Project {
        id: scope.id.to_string(),
        name: scope.name.clone(),
        paths: scope
            .paths
            .iter()
            .filter(|p| p.environment_id == peer)
            .map(|p| p.path.clone())
            .collect(),
        generation: false,
        embedding: false,
    }
}

pub(super) fn scope(project: Project, environment_id: EnvironmentId) -> DispatchResult<Scope> {
    Ok(Scope {
        id: project.id.parse().map_err(|_| DispatchError::internal())?,
        name: project.name,
        aliases: Vec::new(),
        paths: project
            .paths
            .into_iter()
            .map(|path| ScopePath {
                environment_id,
                path,
            })
            .collect(),
    })
}

pub(super) fn row(save: &SaveInput, key: String) -> Row {
    Row {
        scope: save.scope_id.to_string(),
        environment: save.environment_id.to_string(),
        time_zone: save.time_zone.clone(),
        speaker: save.speaker.clone(),
        body: save.body.clone(),
        occurred_at: save.occurred_at,
        source_tag: save.source_tag.clone(),
        conversation: save.conversation_id.map(|id| id.to_string()),
        key,
    }
}

pub(super) fn save(row: Row, scope_id: ScopeId, key: Vec<u8>) -> DispatchResult<SaveInput> {
    if row
        .speaker
        .as_deref()
        .is_some_and(crate::redaction::contains_secret)
    {
        return Err(invalid("Invalid speaker"));
    }
    if row
        .occurred_at
        .is_some_and(|ms| !crate::api::UTC_MILLIS.contains(&ms))
    {
        return Err(invalid("Invalid timestamp"));
    }
    let bad = || invalid("Invalid import identifier");
    Ok(SaveInput {
        scope_id,
        environment_id: row.environment.parse().map_err(|_| bad())?,
        time_zone: row.time_zone,
        speaker: row.speaker,
        body: row.body,
        occurred_at: row.occurred_at,
        source_tag: row.source_tag,
        conversation_id: row
            .conversation
            .map(|id| id.parse().map_err(|_| bad()))
            .transpose()?,
        dedupe_key: Some(key),
    })
}

pub(in crate::worker) fn run(
    paths: &PlatformPaths,
    peer: EnvironmentId,
    method: &str,
    input: &Value,
    cancel: &Cancel,
    call: &Call<'_>,
) -> DispatchResult {
    let info = call(Transfer::Inspect)?;
    cancel.check()?;
    match (method, info) {
        (
            "admin.scope.delete.preview",
            TransferReply::Preview {
                revision,
                main,
                log,
            },
        ) => admin::preview(
            &paths.home,
            peer,
            revision,
            &scope(main, peer)?,
            log.map(|p| scope(p, peer)).transpose()?.as_ref(),
        ),
        ("admin.history.scan" | "admin.history.import", info) => {
            history::remote(paths, peer, method, input, cancel, info, call)
        }
        ("admin.data.export", TransferReply::Ready) => {
            let destination = Path::new(input["destination"].as_str().ok_or_else(denied)?);
            jsonl::export(
                &Store {
                    root: paths.root.join("run/dashboard"),
                },
                cancel,
                super::connection::id(&input["scopeId"]),
                destination,
                call,
            )
        }
        ("admin.data.import", TransferReply::Ready) => jsonl::import(paths, input, cancel, call),
        _ => Err(denied()),
    }
}

pub(super) fn send_rows(
    rows: impl Iterator<Item = Row>,
    mut send: impl FnMut(Vec<Row>) -> DispatchResult<()>,
) -> DispatchResult<()> {
    let mut batch = Vec::new();
    let mut bytes = 0;
    for row in rows {
        let len = serde_json::to_vec(&row)?.len() + 1;
        if !batch.is_empty() && (batch.len() >= 128 || bytes + len > 4 * 1024 * 1024) {
            send(std::mem::take(&mut batch))?;
            bytes = 0;
        }
        batch.push(row);
        bytes += len;
    }
    if !batch.is_empty() {
        send(batch)?;
    }
    Ok(())
}
