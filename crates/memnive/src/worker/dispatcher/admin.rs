use super::{
    CoreDispatcher, DispatchError, DispatchResult, Storage, conflict,
    connection::{Connection, id},
    denied, invalid, not_found, reason, records,
};
use crate::worker::storage::{database_size, database_status, diagnosis, storage_state};
use crate::worker::work::{Capability, SummaryMode};
use crate::{
    capture,
    platform::{
        self, capture_since,
        config::{self, Config, PreparedConfig, ScopePermission},
        directories::{CodexDirectoryStore, DirectoryStore},
    },
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use memnive_core::{
    AliasKind, FindInput, FindRecord, Period, Scope, ScopeAlias, ScopeId, ScopePath,
    ScopePathsUpdate, ScopeUpdate,
};
use serde_json::{Value, json};
use std::{collections::BTreeSet, fs, io, path::Path};
use uuid::Uuid;

pub(super) fn check_confirmed_name(input: &Value, scope: &Scope) -> DispatchResult<()> {
    if input
        .get("confirmedName")
        .is_some_and(|name| *name != scope.name)
    {
        return Err(reason(
            conflict("Scope name no longer matches"),
            "CONFIRMATION_REQUIRED",
        ));
    }
    Ok(())
}

pub(super) const PENDING_SCOPE_DELETE: &str = "pending-scope-delete.v1.json";

impl CoreDispatcher<'_> {
    pub(super) fn config(&self) -> DispatchResult<Config> {
        self.work.read_config().map_err(config_error)
    }

    // A restored database may predate a log pair. Only a confirmed deletion
    // authorizes pruning permissions, and only for targets already gone.
    // Called under publish_config on startup and on live retries.
    pub(super) fn reconcile_scope_delete(&self) -> DispatchResult<Config> {
        let mut config = self.config()?;
        let path = self.paths.root.join(PENDING_SCOPE_DELETE);
        if !platform::present(&path).map_err(file_error)? {
            return Ok(config);
        }
        let targets: Vec<Uuid> =
            serde_json::from_reader(platform::read_private_file(&path).map_err(file_error)?)?;
        let live = self.current_scopes()?;
        let before = config.scope_permissions.len();
        for id in targets {
            if !live.iter().any(|s| s.id.as_bytes() == id.as_bytes()) {
                config.scope_permissions.remove(&id.to_string());
            }
        }
        if config.scope_permissions.len() != before {
            self.prepare_config(&mut config)?
                .commit()
                .map_err(config_error)?;
        }
        self.clear_scope_delete()?;
        Ok(config)
    }

    // A restored database can predate its log. A private Scope excluded from
    // the work inventory is still present and must block work administration.
    pub(super) fn live_log_scope<'a>(
        &self,
        config: &Config,
        main: ScopeId,
        work: &'a [Scope],
    ) -> DispatchResult<Option<&'a Scope>> {
        let Some(id) = config.log_scope_id(main) else {
            return Ok(None);
        };
        let log = work.iter().find(|s| s.id == id);
        if log.is_none() {
            self.check_work_target(id)?;
        }
        Ok(log)
    }

    fn clear_scope_delete(&self) -> DispatchResult<()> {
        fs::remove_file(self.paths.root.join(PENDING_SCOPE_DELETE)).map_err(file_error)?;
        platform::sync_directory(&self.paths.root).map_err(file_error)
    }

    pub(super) fn prepare_config(&self, config: &mut Config) -> DispatchResult<PreparedConfig> {
        config.revision = config
            .revision
            .checked_add(1)
            .filter(|revision| *revision <= config::MAX_REVISION)
            .ok_or_else(|| conflict("Configuration revision is exhausted"))?;
        config::prepare_save(&self.paths.root.join("config.json"), config).map_err(config_error)
    }

    pub(super) fn admin(
        &self,
        method: &str,
        input: &Value,
        connection: &Connection,
    ) -> DispatchResult {
        match method {
            "admin.config.get" | "admin.config.list" => {
                let config = self.config()?;
                let values = json!({
                    "schemaVersion": 1,
                    "revision": config.revision,
                    "waitHours": config.plan_wait_hours(),
                    "personaFullContextInterval": config.persona_full_context_interval.unwrap_or(0),
                    "generationConcurrency": config.generation_concurrency(),
                    "queryVectorCache": config.query_vector_cache_enabled(),
                });
                if method == "admin.config.get" {
                    let key = input["key"].as_str().expect("validated config key");
                    return Ok(json!({"key":key,"value":values[key]}));
                }
                let values = values
                    .as_object()
                    .expect("configuration values")
                    .iter()
                    .map(|(key, value)| json!({"key":key,"value":value}))
                    .collect::<Vec<_>>();
                Ok(json!({"values":values}))
            }
            "admin.database.status" | "system.status" | "system.diagnose" => {
                self.status(method, input, connection)
            }
            "admin.search.cache.clear" => {
                self.core()?.clear_query_vectors();
                self.query_cache_epoch
                    .set(self.query_cache_epoch.get().wrapping_add(1));
                Ok(json!({"cleared":true}))
            }
            "admin.scope.create" => {
                let _permission = self.work.publish_config();
                let core = self.core()?;
                let log_of = input.get("logOf").map(id);
                let mut paired_config = None;
                let generated;
                let name = if let Some(main) = log_of {
                    self.check_work_target(main)?;
                    let scopes = self.work_scopes()?;
                    let parent = scopes
                        .iter()
                        .find(|scope| scope.id == main)
                        .ok_or_else(not_found)?;
                    let mut config = self.reconcile_scope_delete()?;
                    if config.scope_permission(main).is_log()
                        || self.live_log_scope(&config, main, &scopes)?.is_some()
                    {
                        return Err(conflict("Scope already belongs to a log pair"));
                    }
                    // Only explicit replacement supersedes a missing log's pairing.
                    // Keep the entry and unrelated permissions in the same publication.
                    if let Some(missing) = config.log_scope_id(main) {
                        let old = config
                            .scope_permissions
                            .get_mut(&missing.to_string())
                            .expect("configured log");
                        old.log_of = None;
                        old.capture_epoch = None;
                        old.allow_capture = false;
                    }
                    paired_config = Some(config);
                    generated = log_name(&parent.name, None, &scopes)?;
                    &generated
                } else {
                    input["name"].as_str().expect("validated Scope name")
                };
                require_work_name(name)?;
                let permission = ScopePermission {
                    log_of,
                    capture_epoch: log_of.map(|_| uuid::Uuid::now_v7()),
                    allow_capture: input["allowCapture"].as_bool().unwrap_or(false),
                    allow_generation: input["allowGeneration"].as_bool().unwrap_or(false),
                    allow_embedding: input["allowEmbedding"].as_bool().unwrap_or(false),
                };
                let local = self.origin_id(connection)?;
                let scope = core.create_scope(
                    name,
                    &aliases(&input["aliases"])?,
                    &paths(&input["paths"], connection.peer.is_some())
                        .into_iter()
                        .map(|path| ScopePath {
                            environment_id: local,
                            path,
                        })
                        .collect::<Vec<_>>(),
                    &self.cancel,
                )?;
                if permission != ScopePermission::default() {
                    let config = paired_config.map_or_else(|| self.config(), Ok);
                    let published = config.and_then(|mut config| {
                        config
                            .scope_permissions
                            .insert(scope.to_string(), permission);
                        self.prepare_config(&mut config)?
                            .publish()
                            .map_err(config_error)
                    });
                    match published {
                        Ok(config) => config.sync().map_err(config_error)?,
                        Err(error) => {
                            // Cleanup must finish even if the request has been cancelled.
                            core.delete_scope(scope, &memnive_core::Cancel::new())?;
                            return Err(error);
                        }
                    }
                }
                Ok(json!({"scopeId":scope.to_string()}))
            }
            "admin.scope.list" => self.list_scopes(input, connection),
            _ => self.admin_scope(method, input, connection),
        }
    }

    fn list_scopes(&self, input: &Value, connection: &Connection) -> DispatchResult {
        let cursor = input["cursor"]
            .as_str()
            .map(|cursor| {
                URL_SAFE_NO_PAD
                    .decode(cursor)
                    .ok()
                    .and_then(|name| String::from_utf8(name).ok())
                    .filter(|name| (1..=64).contains(&name.chars().count()) && !name.contains('\0'))
                    .ok_or_else(|| reason(invalid("Invalid Scope cursor"), "INVALID_CURSOR"))
            })
            .transpose()?;
        let limit = super::integer::<usize>(&input["limit"])?.unwrap_or(50);
        let scopes = self.work_scopes()?;
        let mut page = scopes.iter().filter(|scope| {
            connection.can_read(scope.id) && cursor.as_ref().is_none_or(|after| scope.name > *after)
        });
        let selected: Vec<_> = page.by_ref().take(limit).collect();
        let mut config = self.config()?;
        config.retain_work_permissions(&scopes);
        let labels = self.environment_labels(connection)?;
        let items = selected
            .iter()
            .map(|scope| scope_value(scope, &config, &labels))
            .collect::<Vec<_>>();
        let mut result = json!({"items":items});
        if page.next().is_some()
            && let Some(last) = selected.last()
        {
            result["nextCursor"] = json!(URL_SAFE_NO_PAD.encode(&last.name));
        }
        Ok(result)
    }

    fn admin_scope(&self, method: &str, input: &Value, connection: &Connection) -> DispatchResult {
        let core = self.core()?;
        let id: ScopeId = id(&input["scopeId"]);
        if !connection.can_read(id) {
            return Err(denied());
        }
        let scopes = self.work_scopes()?;
        let lookup_scope = || {
            scopes
                .iter()
                .find(|scope| scope.id == id)
                .ok_or_else(not_found)
        };
        match method {
            "admin.scope.show" => {
                let mut config = self.config()?;
                config.retain_work_permissions(&scopes);
                Ok(scope_value(
                    lookup_scope()?,
                    &config,
                    &self.environment_labels(connection)?,
                ))
            }
            "admin.scope.update" => {
                let _permission = self.work.publish_config();
                let mut scope = lookup_scope()?.clone();
                if let Some(name) = input["name"].as_str() {
                    require_work_name(&scope.name)?;
                    require_work_name(name)?;
                }
                let mut config = self.reconcile_scope_delete()?;
                let before = config.scope_permission(id);
                if input.get("allowCapture").is_some() && !before.is_log() {
                    let log = self.live_log_scope(&config, id, &scopes)?.map(|s| &s.name);
                    let message = match &log {
                        Some(log) => {
                            format!("Change automatic capture on the paired log Scope '{log}'.")
                        }
                        None => format!("Scope '{}' has no paired log Scope.", scope.name),
                    };
                    let mut error = reason(
                        DispatchError::new("INVALID_ARGUMENT", -32602, message),
                        "SCOPE_ROLE_MISMATCH",
                    );
                    error.values = Some(Box::new(json!({"logScope":log})));
                    return Err(error);
                }
                let key = id.to_string();
                if let Some(expected) = input.get("expectedAliases") {
                    let expected = aliases(expected)?.into_iter().collect::<BTreeSet<_>>();
                    if expected != scope.aliases.iter().cloned().collect() {
                        return Err(conflict("Scope aliases changed during review"));
                    }
                }
                let local = self.origin_id(connection)?;
                if let Some(expected) = input.get("expectedPaths")
                    && paths(expected, connection.peer.is_some())
                        .into_iter()
                        .collect::<BTreeSet<_>>()
                        != scope
                            .paths
                            .iter()
                            .filter(|p| p.environment_id == local)
                            .map(|p| p.path.clone())
                            .collect()
                {
                    return Err(conflict("Scope paths changed during review"));
                }
                let mut permission = ScopePermission {
                    allow_capture: input["allowCapture"]
                        .as_bool()
                        .unwrap_or(before.allow_capture),
                    allow_generation: input["allowGeneration"]
                        .as_bool()
                        .unwrap_or(before.allow_generation),
                    allow_embedding: input["allowEmbedding"]
                        .as_bool()
                        .unwrap_or(before.allow_embedding),
                    ..before
                };
                if permission.captures() != before.captures() {
                    permission.capture_epoch = Some(uuid::Uuid::now_v7());
                }
                let update = ScopeUpdate {
                    paths: input.get("paths").map(|value| ScopePathsUpdate {
                        environment_id: local,
                        paths: paths(value, connection.peer.is_some()),
                    }),
                    name: input["name"].as_str().map(str::to_owned),
                    aliases: input.get("aliases").map(aliases).transpose()?,
                };
                let labels = self.environment_labels(connection)?;
                let prepared = if permission == before {
                    None
                } else {
                    config.scope_permissions.insert(key, permission);
                    Some(self.prepare_config(&mut config)?)
                };
                let enabled_agents = if !before.captures() && permission.captures() {
                    capture_since::capture_agents(&crate::integration::catalog::read(
                        &self.paths.root.join("integrations.v1.json"),
                    )?)
                } else {
                    Vec::new()
                };
                self.cancel.check()?;
                let mut undo = Vec::new();
                let published = (|| -> DispatchResult<_> {
                    if let Some(name) = update.name.as_deref().filter(|name| *name != scope.name)
                        && let Some(log) = self.live_log_scope(&config, id, &scopes)?
                    {
                        let new_name = log_name(name, Some(&log.name), &scopes)?;
                        require_work_name(&new_name)?;
                        core.update_scope(
                            log.id,
                            &ScopeUpdate {
                                name: Some(new_name),
                                ..Default::default()
                            },
                            &self.cancel,
                        )?;
                        undo.push((
                            log.id,
                            ScopeUpdate {
                                name: Some(log.name.clone()),
                                ..Default::default()
                            },
                        ));
                    }
                    if update != ScopeUpdate::default() {
                        core.update_scope(id, &update, &self.cancel)?;
                        if prepared.is_some() {
                            undo.push((id, reverse_update(&scope, &update)));
                        }
                    }
                    let Some(prepared) = prepared else {
                        return Ok(None);
                    };
                    if enabled_agents.is_empty() {
                        return prepared.publish().map(Some).map_err(config_error);
                    }
                    // Record starts before enabling capture to avoid duplicate history imports.
                    let starts = platform::private_stage(&self.paths.root).map_err(file_error)?;
                    let result = capture_since::record_matching_with_undo(
                        &self.paths.home,
                        &enabled_agents,
                        chrono::Utc::now(),
                        |name| name == update.name.as_deref().unwrap_or(&scope.name),
                        Some(starts.path()),
                    )
                    .map_err(file_error)
                    .and_then(|()| prepared.publish().map_err(config_error));
                    if result.is_err() {
                        capture_since::rollback_starts(self.paths, starts.path())
                            .map_err(file_error)?;
                    }
                    result.map(Some)
                })();
                match published {
                    Ok(Some(config)) => config.sync().map_err(config_error)?,
                    Ok(None) => {}
                    Err(error) => {
                        // Restore the main Scope first, then its log, even on cancellation.
                        let finish = memnive_core::Cancel::new();
                        let mut restored = Ok(());
                        for (id, original) in undo.into_iter().rev() {
                            restored = restored.and(core.update_scope(id, &original, &finish));
                        }
                        restored?;
                        return Err(error);
                    }
                }
                if let Some(update) = update.paths {
                    scope.paths.retain(|p| p.environment_id != local);
                    scope
                        .paths
                        .extend(update.paths.into_iter().map(|path| ScopePath {
                            environment_id: local,
                            path,
                        }));
                    scope.paths.sort();
                }
                if let Some(name) = update.name {
                    scope.name = name;
                }
                if let Some(mut aliases) = update.aliases {
                    aliases.sort();
                    scope.aliases = aliases;
                }
                config.retain_work_permissions(&scopes);
                Ok(scope_value(&scope, &config, &labels))
            }
            "admin.scope.delete.preview" => {
                self.delete_preview(lookup_scope()?, &scopes, connection)
            }
            "admin.scope.delete" => {
                let _summary = self.work.lock_summary();
                let _permission = self.work.publish_config();
                if input["confirmedName"] != lookup_scope()?.name {
                    return Err(reason(
                        conflict("Scope name no longer matches"),
                        "CONFIRMATION_REQUIRED",
                    ));
                }
                let mut config = self.reconcile_scope_delete()?;
                let log = self.live_log_scope(&config, id, &scopes)?.map(|log| log.id);
                if super::integer::<i64>(&input["expectedConfigRevision"])? != Some(config.revision)
                    || input["expectedLogScopeId"] != json!(log.map(|id| id.to_string()))
                {
                    return Err(reason(
                        conflict(
                            "Configuration or paired log changed. Preview the deletion again.",
                        ),
                        "CONFIRMATION_REQUIRED",
                    ));
                }
                let mut deletions = Vec::with_capacity(2);
                if let Some(log) = log {
                    self.check_work_target(log)?;
                }
                for target in log.into_iter().chain([id]) {
                    let prepared = if config
                        .scope_permissions
                        .remove(&target.to_string())
                        .is_some()
                    {
                        Some(self.prepare_config(&mut config)?)
                    } else {
                        None
                    };
                    deletions.push((target, prepared));
                }
                let targets: Vec<_> = deletions
                    .iter()
                    .map(|(id, _)| Uuid::from_bytes(*id.as_bytes()))
                    .collect();
                super::backups::write_json(&self.paths.root.join(PENDING_SCOPE_DELETE), &targets)
                    .map_err(file_error)?;
                let finish = memnive_core::Cancel::new();
                let mut cancel = &self.cancel;
                let _deletion = self.work.record_deletion();
                for (target, prepared) in deletions {
                    core.delete_scope(target, cancel)?;
                    // Finish the confirmed pair once the first deletion commits.
                    cancel = &finish;
                    self.work
                        .lock()
                        .since
                        .retain(|(scope, _), _| *scope != target);
                    if let Some(prepared) = prepared {
                        prepared.commit().map_err(config_error)?;
                    }
                }
                if self.clear_scope_delete().is_err() {
                    let _ = crate::worker_logs::append(
                        &self.paths.root.join("logs"),
                        "warning",
                        "SCOPE_DELETE_CLEANUP_FAILED",
                        "Scope deletion committed, but could not remove the pending delete marker.",
                        None,
                    );
                }
                Ok(json!({"status":"completed"}))
            }
            "admin.data.purge" => {
                check_confirmed_name(input, lookup_scope()?)?;
                if !connection.global_admin && connection.dashboard_scope != Some(id) {
                    return Err(denied());
                }
                if input["scopeId"] != input["confirmedScopeId"] {
                    return Err(reason(
                        conflict("Confirmation names a different Scope"),
                        "CONFIRMATION_REQUIRED",
                    ));
                }
                if let Some(period) = records::purge_period(&input["period"])? {
                    if !self.config()?.scope_permission(id).is_log() {
                        return Err(reason(
                            invalid("Only log Scopes can be purged by period"),
                            "SCOPE_ROLE_MISMATCH",
                        ));
                    }
                    return self.purge_period(id, period, input["dryRun"] == true);
                }
                if input["dryRun"] == true {
                    if self.config()?.scope_permission(id).is_log() {
                        return self.purge_period(
                            id,
                            Period {
                                from: None,
                                to: None,
                            },
                            true,
                        );
                    }
                    return Ok(json!({"scopeId":id.to_string(),"status":"planned"}));
                }
                self.finish_http_before_purge(id, None)?;
                let _deletion = self.work.record_deletion();
                let count = core.clear_scope(id, &self.cancel)?;
                Ok(json!({"scopeId":id.to_string(),"status":"purged","recordCount":count}))
            }
            _ => unreachable!("routed admin operation"),
        }
    }

    fn purge_period(&self, id: ScopeId, period: Period, dry_run: bool) -> DispatchResult {
        let core = self.core()?;
        // FindInput defaults to Memory records across all Environments.
        let mut query = FindInput {
            scope_ids: vec![id],
            period: Some(period),
            limit: Some(100),
            ..Default::default()
        };
        let mut count = 0;
        if dry_run {
            let mut oldest = None;
            let mut newest = None;
            loop {
                let page = core.find(&query, &self.cancel)?;
                count += page.hits.len();
                // Core returns hits newest first, including across cursor pages.
                if let Some(first) = page.hits.first() {
                    newest.get_or_insert(first.at);
                }
                if let Some(last) = page.hits.last() {
                    oldest = Some(last.at);
                }
                query.cursor = page.next_cursor;
                if query.cursor.is_none() {
                    break;
                }
            }
            let mut result =
                json!({"scopeId":id.to_string(),"status":"planned","recordCount":count});
            records::optional(&mut result, "oldestAt", oldest.map(records::date));
            records::optional(&mut result, "newestAt", newest.map(records::date));
            return Ok(result);
        }
        self.finish_http_before_purge(id, Some(period))?;
        // A cancelled purge may already have deleted a page.
        let _deletion = self.work.record_deletion();
        loop {
            let page = core.find(&query, &self.cancel)?;
            if page.hits.is_empty() {
                break;
            }
            let ids: Vec<_> = page
                .hits
                .into_iter()
                .map(|hit| match hit.record {
                    FindRecord::Memory(memory) => memory.input_id,
                    _ => unreachable!("find targets only Memories"),
                })
                .collect();
            count += core.forget(id, &ids, &self.cancel)?.len();
        }
        Ok(json!({"scopeId":id.to_string(),"status":"purged","recordCount":count}))
    }

    fn delete_preview(
        &self,
        scope: &Scope,
        scopes: &[Scope],
        connection: &Connection,
    ) -> DispatchResult {
        let config = {
            let _permission = self.work.publish_config();
            self.reconcile_scope_delete()?
        };
        let log = self.live_log_scope(&config, scope.id, scopes)?;
        preview(
            &self.paths.home,
            self.origin_id(connection)?,
            config.revision,
            scope,
            log,
        )
    }

    pub(super) fn fts(&self) -> &'static str {
        if matches!(self.storage, Storage::Available { .. }) {
            "ready"
        } else {
            "unavailable"
        }
    }

    fn status(&self, method: &str, input: &Value, connection: &Connection) -> DispatchResult {
        let reason = self.storage.unavailable_reason();
        let pending = || match &self.storage {
            Storage::Available { core, .. } => {
                Ok::<_, DispatchError>(Some(core.pending_scope_deletions(&self.cancel)?))
            }
            _ => Ok(None),
        };
        match method {
            "admin.database.status" => {
                let size = match database_size(self.paths) {
                    Ok(size) => size,
                    Err(_) if reason.is_some() => None,
                    Err(error) => return Err(file_error(error)),
                };
                let mut result = database_status(self.paths, reason, size);
                super::records::optional(
                    &mut result,
                    "pendingScopeDeletions",
                    pending()?.map(|n| json!(n)),
                );
                Ok(result)
            }
            "system.status" => {
                let (items, reasons) = if self.work.update_pending() {
                    (Vec::new(), vec!["PROVIDER_UNAVAILABLE"])
                } else if reason.is_none() {
                    match self.work_items(input, connection, SummaryMode::Overview) {
                        Ok(items) => (items, Vec::new()),
                        Err(error) if error.code == "FAILED_PRECONDITION" => {
                            (Vec::new(), vec!["PROVIDER_UNAVAILABLE"])
                        }
                        Err(error) => return Err(error),
                    }
                } else {
                    (Vec::new(), Vec::new())
                };
                let ingestion = capture::Store::for_home(&self.paths.home)
                    .and_then(|store| store.ingestion())
                    .map_err(file_error)?;
                let mut result = json!({
                    "storage": storage_state(reason),
                    "capabilities": {"fts":self.fts(),"vector":self.vector_state()},
                    "workerState":"ready", "providerHealth":self.provider_health(), "reasons":reasons,
                    "work":{
                        "pending":items.iter().any(|item| item["pending"]["count"].as_u64().is_some_and(|n| n > 0)),
                        "running":items.iter().any(|item| item["running"] == true),
                        "blocked":items.iter().any(|item| item.get("blocked").is_some()
                            && item["blocked"]["code"] != crate::SCOPE_PERMISSION_REQUIRED),
                    },
                    "ingestion":ingestion,
                });
                super::records::optional(
                    &mut result,
                    "pendingScopeDeletions",
                    pending()?.map(|n| json!(n)),
                );
                Ok(result)
            }
            "system.diagnose" => {
                let mut result = diagnosis(self.paths, reason);
                if self.paths.root.join("capture/discarded.json").exists() {
                    result["local"] =
                        super::relay::local_state(&self.paths.home, "ready").map_err(file_error)?;
                }
                let checks = result["checks"]
                    .as_array_mut()
                    .expect("database diagnosis checks");
                // Without the database capture cannot run, unless it failed on its own.
                let capture = self.work.lock().capture.check();
                // A pass would claim that conversations are saved while every log is off.
                // A restored database may lack a log that the configuration still allows.
                let off = self.current_scopes().is_ok_and(|scopes| {
                    self.config().is_ok_and(|config| {
                        !scopes
                            .iter()
                            .any(|scope| config.scope_permission(scope.id).captures())
                    })
                });
                let unused = match capture["state"].as_str() {
                    Some("error") => false,
                    Some("pass") => off || reason.is_some(),
                    _ => reason.is_some(),
                };
                checks.push(if unused {
                    json!({"id":"capture","state":"skipped"})
                } else {
                    capture
                });
                // Without a readable configuration no provider can be told
                // apart from an unselected one, and background work stops.
                let configured = self.config().is_ok();
                let health = self.provider_health();
                for capability in Capability::ALL {
                    let id = capability.name();
                    let observation = health
                        .iter()
                        .find(|entry| entry["capability"] == id)
                        .and_then(|entry| entry["observation"]["state"].as_str());
                    let (state, reason) = match observation {
                        _ if !configured => ("error", Some("PROVIDER_UNAVAILABLE")),
                        None => ("skipped", None),
                        Some("ok") => ("pass", None),
                        Some("error") => ("warning", Some("PROVIDER_UNAVAILABLE")),
                        Some("disabled") => ("error", Some("PROVIDER_UNAVAILABLE")),
                        Some(_) => ("info", None),
                    };
                    let mut check = json!({"id":id,"state":state});
                    super::records::optional(&mut check, "reason", reason.map(Value::from));
                    checks.push(check);
                }
                Ok(result)
            }
            _ => unreachable!("routed database status operation"),
        }
    }
}

pub(super) fn preview(
    home: &Path,
    local: memnive_core::EnvironmentId,
    revision: i64,
    scope: &Scope,
    log: Option<&Scope>,
) -> DispatchResult {
    let affected = || std::iter::once(scope).chain(log);
    // A grant that no longer validates still names this Scope, so the
    // preview reads every stored grant instead of only the valid ones.
    let directories = DirectoryStore::for_home(home)
        .and_then(|store| store.inventory())
        .map_err(file_error)?;
    let codex = CodexDirectoryStore::for_home(home)
        .and_then(|store| store.read())
        .map_err(file_error)?;

    let matches_path = |path: &Path| {
        let canonical = path.canonicalize().ok();
        affected().flat_map(|s| &s.paths).any(|item| {
            item.environment_id == local
                && (path == Path::new(&item.path)
                    || canonical.as_deref() == Some(Path::new(&item.path)))
        })
    };
    let directory_paths: BTreeSet<_> = directories
        .entries
        .iter()
        .filter(|entry| {
            affected().any(|scope| {
                entry.access.read_scopes.contains(&scope.name)
                    || entry.access.write_scopes.contains(&scope.name)
                    || entry.access.write_scope.as_ref() == Some(&scope.name)
                    || entry.access.capture_scope.as_ref() == Some(&scope.name)
            }) || matches_path(Path::new(&entry.path))
        })
        .map(|entry| entry.path.as_str())
        .chain(
            codex
                .iter()
                .filter(|path| matches_path(path))
                .filter_map(|path| path.to_str()),
        )
        .collect();
    let store = capture::Store::for_home(home).map_err(file_error)?;
    let mut pending = BTreeSet::new();
    for scope in affected() {
        pending.extend(store.pending_session_ids(scope.id).map_err(file_error)?);
    }
    let mut result = json!({"scopeId":scope.id.to_string(),"name":scope.name,"configRevision":revision,
            "references":{"directoryPaths":directory_paths,"pendingSessionIds":pending}});
    if let Some(log) = log {
        result["logScope"] = json!({"scopeId":log.id.to_string(),"name":log.name});
    }
    Ok(result)
}

fn scope_value(
    scope: &Scope,
    config: &Config,
    labels: &super::records::EnvironmentLabels,
) -> Value {
    let paths: Vec<_> = scope
        .paths
        .iter()
        .map(|p| labels.mark(json!({"path":p.path}), p.environment_id))
        .collect();
    let scope_id = scope.id.to_string();
    let permission = config.scope_permission(scope.id);
    let aliases = scope
        .aliases
        .iter()
        .map(|alias| json!({"kind":alias_kind(alias.kind),"value":alias.value}))
        .collect::<Vec<_>>();
    let mut value = json!({"scopeId":scope_id,"name":scope.name,"aliases":aliases,"paths":paths,
        "allowGeneration":permission.allow_generation,"allowEmbedding":permission.allow_embedding});
    if let Some(main) = permission.log_of {
        value["logOf"] = json!(main.to_string());
        value["allowCapture"] = json!(permission.captures());
    } else if let Some(log) = config.log_scope_id(scope.id) {
        value["logScopeId"] = json!(log.to_string());
    }
    value
}

fn reverse_update(scope: &Scope, update: &ScopeUpdate) -> ScopeUpdate {
    ScopeUpdate {
        name: update.name.as_ref().map(|_| scope.name.clone()),
        aliases: update.aliases.as_ref().map(|_| scope.aliases.clone()),
        paths: update.paths.as_ref().map(|paths| ScopePathsUpdate {
            environment_id: paths.environment_id,
            paths: scope
                .paths
                .iter()
                .filter(|path| path.environment_id == paths.environment_id)
                .map(|path| path.path.clone())
                .collect(),
        }),
    }
}

fn require_work_name(name: &str) -> DispatchResult<()> {
    if crate::scope_host::is_work_scope(name) {
        Ok(())
    } else {
        Err(invalid("Scope name is reserved for personas"))
    }
}

fn log_name(main: &str, current: Option<&str>, scopes: &[Scope]) -> DispatchResult<String> {
    const ALPHABET: &[u8; 36] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    if main.chars().count() + "-log-".len() + 6 > 64 {
        return Err(invalid(
            "The paired log Scope name would exceed 64 characters",
        ));
    }
    if let Some((_, suffix)) = current.and_then(|name| name.rsplit_once("-log-"))
        && suffix.len() == 6
        && suffix.bytes().all(|b| ALPHABET.contains(&b))
    {
        let name = format!("{main}-log-{suffix}");
        if !scopes.iter().any(|scope| scope.name == name) {
            return Ok(name);
        }
    }
    loop {
        let mut suffix = String::new();
        while suffix.len() < 6 {
            let mut bytes = [0; 6];
            getrandom::fill(&mut bytes).map_err(|e| file_error(io::Error::other(e)))?;
            suffix.extend(
                bytes
                    .into_iter()
                    .filter(|b| *b < 252)
                    .take(6 - suffix.len())
                    .map(|b| char::from(ALPHABET[usize::from(b % 36)])),
            );
        }
        let name = format!("{main}-log-{suffix}");
        if !scopes.iter().any(|scope| scope.name == name) {
            return Ok(name);
        }
    }
}

fn paths(input: &Value, remote: bool) -> Vec<String> {
    input
        .as_array()
        .into_iter()
        .flatten()
        .map(|path| {
            let path = path.as_str().expect("validated path");
            if remote {
                return path.to_owned();
            }
            Path::new(path)
                .canonicalize()
                .ok()
                .as_deref()
                .and_then(Path::to_str)
                .unwrap_or(path)
                .to_owned()
        })
        .collect()
}

fn aliases(input: &Value) -> DispatchResult<Vec<ScopeAlias>> {
    input
        .as_array()
        .into_iter()
        .flatten()
        .map(|alias| {
            let value = alias["value"].as_str().expect("validated alias value");
            let (kind, value) = match alias["kind"].as_str().expect("validated alias kind") {
                "gitRemote" => (
                    AliasKind::GitRemote,
                    crate::scope_host::normalize_git_alias(value)
                        .ok_or_else(|| invalid("Invalid Git remote alias"))?,
                ),
                "displayName" => (AliasKind::DisplayName, value.to_owned()),
                "importLabel" => (AliasKind::ImportLabel, value.to_owned()),
                _ => unreachable!("validated alias kind"),
            };
            Ok(ScopeAlias { kind, value })
        })
        .collect()
}

fn alias_kind(kind: AliasKind) -> &'static str {
    match kind {
        AliasKind::GitRemote => "gitRemote",
        AliasKind::DisplayName => "displayName",
        AliasKind::ImportLabel => "importLabel",
    }
}

fn file_error(error: io::Error) -> DispatchError {
    DispatchError::internal_with_cause(error)
}

pub(super) fn config_error(error: config::Error) -> DispatchError {
    match error {
        config::Error::Invalid { .. } => DispatchError::new(
            "FAILED_PRECONDITION",
            -32002,
            "Worker configuration is invalid",
        ),
        config::Error::Io(error) => file_error(error),
    }
}
