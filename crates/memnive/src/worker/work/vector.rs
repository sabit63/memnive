use super::{Capability, Kind, Lane, Work, failure_code};
use crate::{platform::config::Config, providers::registry::Provider};
use memnive_core::{
    ApiError, ApiErrorKind, Cancel, Core, Embedder, ScopeId, SemanticSearch, TargetId, VectorMark,
    VectorPolicy, VectorStep, VectorStepOutcome, VectorSubject, VectorTarget,
};
use std::{
    cell::{Cell, RefCell},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

#[derive(Default)]
pub(super) struct VectorCleanup {
    pub(super) epoch: Option<u64>,
    last_failure: Option<&'static str>,
}

impl VectorCleanup {
    pub(super) fn run(
        &mut self,
        work: &Work,
        core: &Core,
        cancel: &Cancel,
        epoch: u64,
        keep: Option<TargetId>,
    ) {
        let result = {
            let _write = work.lock_writes();
            let state = work.lock();
            if state.draining || state.vector_epoch != epoch {
                return;
            }
            drop(state);
            core.delete_vectors_except(keep, cancel)
        };
        let failure = match result {
            Ok(_) => {
                self.epoch = Some(epoch);
                None
            }
            Err(memnive_core::Error::Cancelled) => return,
            Err(error) => Some(crate::worker::storage::error_kind(&error)),
        };
        work.log_changed_failure(
            &mut self.last_failure,
            failure,
            "WORK_STORAGE_ERROR",
            "Could not delete Vectors of unselected targets",
        );
    }
}

pub(in crate::worker) struct QueryEmbedding {
    pub(in crate::worker) embedder: Arc<dyn Embedder>,
    pub(in crate::worker) provider: Provider,
    pub(in crate::worker) query_vector_cache: bool,
    persona_call_started: Option<Arc<AtomicBool>>,
    revision: i64,
}

impl QueryEmbedding {
    pub(in crate::worker) fn record(
        &self,
        work: &Work,
        semantic: SemanticSearch,
        cancel: &Cancel,
    ) -> Result<&'static str, &'static str> {
        match semantic {
            SemanticSearch::Used => {
                work.success(&self.provider, None);
                Ok("available")
            }
            SemanticSearch::Failed(error)
                if cancel.is_cancelled()
                    || self
                        .persona_call_started
                        .as_ref()
                        .is_some_and(|started| !started.load(Ordering::Acquire)) =>
            {
                Err(failure_code(error.kind))
            }
            SemanticSearch::Failed(error) => {
                Err(work.retry_provider(&self.provider, self.revision, error.kind, None))
            }
            SemanticSearch::Cached => Ok("available"),
            SemanticSearch::NotRequested => Ok("disabled"),
        }
    }
}

impl Work {
    pub(super) fn vector(
        &self,
        core: &Core,
        cancel: &Cancel,
        config: &Config,
        provider: &Provider,
        epoch: u64,
    ) -> memnive_core::Result<bool> {
        let Ok(embedder) = self.embedder(provider) else {
            return Ok(false);
        };
        let mut scopes = Capability::Vector.permitted_scopes(core, config, cancel)?;
        let backgrounds = self.lock().background_scopes.clone();
        if !backgrounds.is_empty() && self.local_personas() {
            scopes.extend(
                backgrounds
                    .iter()
                    .filter_map(|(&scope, id)| config.embeds(id).then_some(scope)),
            );
        }
        if scopes.is_empty() {
            return Ok(false);
        }
        let running = RefCell::new(None);
        let admission = Cell::new(None);
        let admit = |scope, subject| {
            let key = (scope, Kind::Vector(subject));
            // Wait for a concurrent selection to publish its epoch before sending.
            let _write = self.lock_writes();
            let admission_check = if let Some(id) = backgrounds.get(&scope) {
                let local = self.local_personas();
                self.admit_if(provider, cancel, Lane::Vector, |state, config| {
                    subject == VectorSubject::Memory
                        && state.vector_epoch == epoch
                        && state.background_scopes.get(&scope) == Some(id)
                        && config.embeds(id)
                        && local
                })
            } else {
                self.admit(key, provider, cancel, Lane::Vector, Some(epoch))
            };
            let Some(admitted) = admission_check else {
                return false;
            };
            running
                .borrow_mut()
                .get_or_insert_with(|| self.running(key));
            admission.set(Some(admitted));
            true
        };
        let policy = VectorPolicy {
            texts_per_call: provider.texts_per_call(),
            entity_min_similarity: provider.entity_min_similarity(),
        };
        let VectorStep::Ran(report) =
            core.run_vector_step(&scopes, embedder.as_ref(), &admit, &policy, cancel)?
        else {
            return Ok(false);
        };
        let key = (report.scope_id, Kind::Vector(report.subject));
        Ok(match report.outcome {
            VectorStepOutcome::Saved { marked, .. } => {
                if report.calls > 0 {
                    self.success(provider, admission.get().map(|admitted| admitted.at));
                }
                for (record, reason) in marked {
                    let message = match reason {
                        VectorMark::NotComparable => {
                            format!("{record:?} returned a non-comparable Vector")
                        }
                        VectorMark::InputRejected(status) => {
                            format!("Embedding input for {record:?} was rejected (HTTP {status})")
                        }
                        _ => format!("Embedding failed for {record:?}"),
                    };
                    self.log(Some(key), reason.code(), &message);
                }
                true
            }
            VectorStepOutcome::Stale => {
                if report.calls > 0 {
                    self.success(provider, admission.get().map(|admitted| admitted.at));
                }
                report.calls > 0
            }
            VectorStepOutcome::NotAdmitted => false,
            VectorStepOutcome::ApiFailed(error) => {
                if let Some(admitted) = admission.get() {
                    self.retry(key, provider, admitted, error.kind);
                }
                false
            }
        })
    }

    pub(in crate::worker) fn query_embedder_for(
        &self,
        scopes: &[ScopeId],
        cancel: &Cancel,
    ) -> Result<Option<QueryEmbedding>, &'static str> {
        let capability = Capability::Vector;
        // The first lookup may wait for the login shell, which must not happen under the lock.
        if let Ok(config) = self.read_config()
            && let Some(provider) = self.selected(capability, &config)
        {
            let _ = self.credential(&provider, &serde_json::Value::Null);
        }
        let _snapshot = self.publication.read().expect("configuration snapshot");
        let config = self.read_config().map_err(|_| "CONFIG_INVALID")?;
        if !scopes
            .iter()
            .any(|&scope| capability.permitted(&config, scope))
            || capability.selected(&config).is_none()
        {
            return Ok(None);
        }
        let provider = self
            .selected(capability, &config)
            .ok_or("PROVIDER_UNAVAILABLE")?;
        let embedder = self.query_embedder(&provider)?;
        self.lock().check_query(&provider, config.revision)?;
        cancel.check().map_err(|_| "CANCELLED")?;
        Ok(Some(QueryEmbedding {
            persona_call_started: None,
            provider,
            embedder,
            query_vector_cache: config.query_vector_cache_enabled(),
            revision: config.revision,
        }))
    }

    pub(in crate::worker) fn persona_query(
        self: &Arc<Self>,
        id: &str,
        config: &Config,
        provider: &Provider,
    ) -> Option<QueryEmbedding> {
        if !config.embeds(id) || !self.local_personas() {
            return None;
        }
        self.lock().check_query(provider, config.revision).ok()?;
        let started = Arc::new(AtomicBool::new(false));
        Some(QueryEmbedding {
            persona_call_started: Some(started.clone()),
            provider: provider.clone(),
            revision: config.revision,
            query_vector_cache: config.query_vector_cache_enabled(),
            embedder: Arc::new(PersonaQuery {
                started,
                work: self.clone(),
                id: id.to_owned(),
                provider: provider.clone(),
            }),
        })
    }
}

/// Recheck permission on a cache miss and share the search's cancellation flag.
struct PersonaQuery {
    started: Arc<AtomicBool>,
    work: Arc<Work>,
    id: String,
    provider: Provider,
}

impl Embedder for PersonaQuery {
    fn target(&self) -> VectorTarget {
        self.work.target(&self.provider)
    }

    fn embed(&self, texts: &[&str], cancel: &Cancel) -> Result<Vec<Vec<f32>>, ApiError> {
        let embedder = self
            .work
            .query_embedder(&self.provider)
            .map_err(|_| ApiErrorKind::Connection)?;
        {
            // Same call-start boundary as the Vector lane, after credential lookup.
            let _snapshot = self
                .work
                .publication
                .read()
                .expect("configuration snapshot");
            let config = self
                .work
                .read_config()
                .map_err(|_| ApiErrorKind::Connection)?;
            let permitted = config.embeds(&self.id)
                && self.work.local_personas()
                && self.work.selected(Capability::Vector, &config).as_ref() == Some(&self.provider);
            let state = self.work.lock();
            if state.draining
                || !permitted
                || state.check_query(&self.provider, config.revision).is_err()
                || cancel.is_cancelled()
            {
                return Err(ApiErrorKind::Timeout.into());
            }
        }
        self.started.store(true, Ordering::Release);
        embedder.embed(texts, cancel)
    }
}
