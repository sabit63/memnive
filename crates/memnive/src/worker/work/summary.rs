use super::{
    Capability, EMBEDDING_REQUIRED, Kind, Phase, SUBJECTS, VECTORS_PENDING, Work, WorkKey,
    generation::plan_ready_at,
};
use crate::{platform::config::Config, providers::registry::Provider, worker::storage::error_kind};
use chrono::{DateTime, Datelike, SecondsFormat, Utc};
use memnive_core::{Cancel, Core, LlmWorkQuery, ScopeId, Stage, VectorTarget, WorkFailureSummary};
use serde_json::{Value, json};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::worker) enum SummaryMode {
    Details,
    Overview,
}

impl Work {
    pub(super) fn refresh_summary(
        &self,
        core: &Core,
        cancel: &Cancel,
        last_failure: &mut Option<&'static str>,
    ) {
        let result = self.background_summary(core, cancel);
        if !cancel.is_cancelled() {
            self.log_changed_failure(
                last_failure,
                result.err(),
                "WORK_SUMMARY_ERROR",
                "Could not refresh background work summary",
            );
        }
    }

    pub(in crate::worker) fn background_summary(
        &self,
        core: &Core,
        cancel: &Cancel,
    ) -> Result<Vec<Value>, &'static str> {
        let _summary = self.lock_summary();
        let config = self.read_config().map_err(|error| match error {
            crate::platform::config::Error::Io(_) => "CONFIG_IO",
            crate::platform::config::Error::Invalid { .. } => "CONFIG_INVALID",
        })?;
        let scopes = core
            .list_scopes(cancel)
            .map_err(|error| error_kind(&error))?;
        let scopes: Vec<_> = scopes
            .into_iter()
            .filter(|scope| crate::scope_host::is_work_scope(&scope.name))
            .map(|scope| scope.id)
            .collect();
        self.summary(core, cancel, &config, &scopes, SummaryMode::Overview)
            .map_err(|error| error_kind(&error))
    }

    /// Builds the `system.work` rows for `scopes` and dates each row's phase.
    pub(in crate::worker) fn summary(
        &self,
        core: &Core,
        cancel: &Cancel,
        config: &Config,
        scopes: &[ScopeId],
        mode: SummaryMode,
    ) -> memnive_core::Result<Vec<Value>> {
        let generation = self.try_selected(Capability::Generation, config);
        let vector = self.try_selected(Capability::Vector, config);
        let vector_target = vector
            .as_ref()
            .ok()
            .and_then(Option::as_ref)
            .map(|provider| self.target(provider));
        let mut items = Vec::new();
        for capability in Capability::ALL {
            let (selection, kinds): (_, &[Kind]) = match capability {
                Capability::Generation => (&generation, &Stage::ALL.map(Kind::Llm)),
                Capability::Vector => (&vector, &SUBJECTS.map(Kind::Vector)),
            };
            let provider = selection.as_ref().ok().and_then(Option::as_ref);
            for &scope in scopes {
                let permitted = capability.permitted(config, scope);
                let target = vector_target.filter(|_| Capability::Vector.permitted(config, scope));
                for &kind in kinds {
                    let key = (scope, kind);
                    let status = if permitted {
                        let mut status = WorkStatus::read(core, cancel, config, key, target)?;
                        if selection.is_err() {
                            status.blocked = Some("PROVIDER_UNAVAILABLE");
                        }
                        status
                    } else {
                        let pending = if mode == SummaryMode::Details {
                            let target = if matches!(kind, Kind::Vector(_)) {
                                vector_target
                            } else {
                                target
                            };
                            WorkStatus::read(core, cancel, config, key, target)?.pending
                        } else {
                            0
                        };
                        WorkStatus {
                            pending,
                            blocked: Some(crate::SCOPE_PERMISSION_REQUIRED),
                            ..WorkStatus::default()
                        }
                    };
                    let mut item = self.summary_item(key, status, provider, config.revision);
                    if let (Kind::Vector(_), Some(target)) = (kind, target) {
                        item["targetId"] = json!(crate::encoding::hex(target.id.as_bytes()));
                    }
                    items.push(item);
                }
            }
        }
        Ok(items)
    }

    fn summary_item(
        &self,
        key: WorkKey,
        status: WorkStatus,
        provider: Option<&Provider>,
        revision: i64,
    ) -> Value {
        let (scope, kind) = key;
        let WorkStatus {
            pending,
            plan_at,
            mut blocked,
            failure,
        } = status;
        // Credential resolution may wait for the login shell. Finish it before locking.
        if blocked.is_none() && pending > 0 {
            blocked = match provider {
                Some(provider) => self.credential(provider, &Value::Null).err(),
                None => Some("PROVIDER_UNAVAILABLE"),
            };
        }
        let mut state = self.lock();
        let running = state.running.contains_key(&key);
        let mut item = kind.fields(scope);
        // A full count may have been truncated at the contract limit.
        item["pending"] = json!({"count":pending,"more":pending == 100});
        item["running"] = json!(running);
        let mut next_attempt = None;
        if blocked.is_none()
            && pending > 0
            && let Some(provider) = provider
        {
            if let Some(reason) = state.blocked(provider, revision) {
                blocked = Some(reason);
            } else {
                let retry_at = state.next_attempt(provider, revision).map(str::to_owned);
                next_attempt = plan_at.max(retry_at);
            }
        }
        let phase = if let Some(code) = blocked {
            item["blocked"] = json!({"code":code,"values":{}});
            Phase::Blocked(code.to_owned())
        } else if let Some(code) = failure.reason {
            item["blocked"] = json!({"code":code,"values":{"count":failure.count}});
            Phase::Blocked(code)
        } else if running || pending > 0 {
            Phase::Active
        } else {
            Phase::Idle
        };
        let since = state
            .since
            .entry(key)
            .or_insert_with(|| (phase.clone(), Utc::now()));
        if since.0 != phase {
            *since = (phase, Utc::now());
        }
        item["stateSince"] = json!(since.1.to_rfc3339_opts(SecondsFormat::Millis, true));
        if let Some(at) = next_attempt {
            item["nextAttemptAt"] = json!(at);
        }
        item
    }
}

/// Core counts and preconditions for one row, before considering live Provider state.
#[derive(Default)]
struct WorkStatus {
    pending: usize,
    plan_at: Option<String>,
    blocked: Option<&'static str>,
    failure: WorkFailureSummary,
}

impl WorkStatus {
    fn read(
        core: &Core,
        cancel: &Cancel,
        config: &Config,
        (scope, kind): WorkKey,
        target: Option<VectorTarget>,
    ) -> memnive_core::Result<Self> {
        let mut status = Self::default();
        match kind {
            Kind::Llm(stage) => {
                let query = match stage {
                    Stage::Plan => Some(LlmWorkQuery::Plan),
                    Stage::Contents => Some(LlmWorkQuery::Contents),
                    Stage::Entity => target.map(LlmWorkQuery::Entity),
                };
                if let Some(query) = query {
                    let work = core.llm_work_status(query, &[scope], 100, cancel)?;
                    status.pending = work
                        .pending_unleased
                        .saturating_add(work.active_requests)
                        .min(100) as usize;
                    status.plan_at = work
                        .earliest_last_saved_at
                        .and_then(|at| plan_ready_at(at, config))
                        .filter(|&at| at > Utc::now().timestamp_millis())
                        .and_then(DateTime::from_timestamp_millis)
                        .filter(|date| (0..=9999).contains(&date.year()))
                        .map(|date| date.to_rfc3339_opts(SecondsFormat::Millis, true));
                    if !work.waiting_for_vectors.is_empty() {
                        status.blocked = Some(VECTORS_PENDING);
                    }
                } else {
                    status.blocked = Some(EMBEDDING_REQUIRED);
                }
                status.failure = core.llm_failure_summary(stage, scope, cancel)?;
            }
            Kind::Vector(subject) => {
                if let Some(target) = target {
                    status.pending =
                        core.count_missing_vectors(&target, subject, &[scope], 100, cancel)?
                            as usize;
                    status.failure =
                        core.vector_failure_summary(target.id, subject, scope, cancel)?;
                }
            }
        }
        Ok(status)
    }
}
