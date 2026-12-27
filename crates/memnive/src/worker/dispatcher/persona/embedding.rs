use super::{
    Cancel, CoreDispatcher, DispatchError, DispatchResult, ScopeId, ScopePurpose, SharedPersona,
    Value, context, creation, json,
    search::{Job, Phase, Precomputed, Probe, Search},
};
use crate::{providers::registry::Provider, worker::work::Capability};
use memnive_core::{ApiErrorKind, Embedder, LIMIT_RANGE, SemanticSearch, VectorSubject};
use psynive_core::{Embedding, SearchBackgroundsInput, SearchBackgroundsOutput, VectorMaterials};
use std::collections::HashMap;

fn scopes(persona: &SharedPersona, cancel: &Cancel) -> DispatchResult<Vec<ScopeId>> {
    Ok(persona
        .scope_bindings(cancel)?
        .into_iter()
        .filter_map(|(scope, purpose)| {
            matches!(purpose, ScopePurpose::Background(_)).then_some(scope)
        })
        .collect())
}

pub(super) struct Backgrounds {
    scopes: Vec<ScopeId>,
    count: u64,
    pending: u64,
    capped: bool,
    failed: u64,
}

impl Backgrounds {
    fn ready(&self) -> bool {
        self.pending == 0 && self.count > self.failed
    }
}

impl CoreDispatcher<'_> {
    // Backgrounds are immutable after creation. Resolve their SDK bindings on
    // open and on grant so the Vector thread never needs to open a persona.
    pub(in crate::worker::dispatcher) fn load_background_scopes(&self) {
        let mut bindings = HashMap::new();
        if self.require_local_personas().is_ok()
            && let Ok(config) = self.config()
        {
            for (id, enabled) in config.persona_embedding {
                if enabled
                    && let Ok(ids) = self.with_persona(&id, false, |p| scopes(&p, &Cancel::new()))
                {
                    bindings.extend(ids.into_iter().map(|scope| (scope, id.clone())));
                }
            }
        }
        self.work.lock().background_scopes = bindings;
    }

    fn backgrounds(
        &self,
        id: &str,
        persona: &SharedPersona,
        provider: Option<&Provider>,
        cancel: &Cancel,
    ) -> DispatchResult<Backgrounds> {
        let count = creation::count(&self.paths.root.join("personas").join(id))? as u64;
        let scopes = scopes(persona, cancel)?;
        let mut failed = 0;
        let mut pending = count;
        let mut capped = false;
        if let Some(provider) = provider {
            let target = self.work.target(provider);
            let core = self.core()?;
            let limit = *LIMIT_RANGE.end();
            pending = 0;
            for &scope in &scopes {
                let missing = core.count_missing_vectors(
                    &target,
                    VectorSubject::Memory,
                    &[scope],
                    limit,
                    cancel,
                )?;
                capped |= missing == limit;
                pending += u64::from(missing);
                failed += core
                    .vector_failure_summary(target.id, VectorSubject::Memory, scope, cancel)?
                    .count;
            }
        }
        Ok(Backgrounds {
            scopes,
            count,
            pending,
            capped: capped && pending + failed < count,
            failed,
        })
    }

    pub(in crate::worker::dispatcher) fn persona_embedding(&self, input: &Value) -> DispatchResult {
        self.require_local_personas()?;
        let id = input["personaId"].as_str().expect("validated persona");
        super::Home::resolve(Some(&self.paths.root)).and_then(|home| home.persona_dir(id))?;
        let action = input["action"].as_str().expect("validated action");
        let apply = input["dryRun"] == false && action != "status";
        let mut config = self.persona_config(input, apply)?;
        let provider = self.work.selected(Capability::Vector, &config);
        let details = provider
            .as_ref()
            .map_or(Value::Null, |p| p.summary(Value::Null));
        let snapshot = self.with_persona(id, false, |p| {
            self.backgrounds(id, &p, provider.as_ref(), &self.cancel)
        });
        // A damaged or missing persona must not prevent revocation.
        let info = if action == "off" {
            snapshot.ok()
        } else {
            Some(snapshot?)
        };
        let changed = apply && config.embeds(id) != (action == "on");
        if changed {
            if action == "on" {
                config.persona_embedding.insert(id.into(), true);
            } else {
                config.persona_embedding.remove(id);
            }
        }
        if apply || (action == "status" && input["dryRun"] == false && config.embeds(id)) {
            let mut state = self.commit_persona_config(changed.then_some(&mut config))?;
            // An unavailable persona may have been skipped during startup.
            state.background_scopes.retain(|_, owner| owner != id);
            if config.embeds(id)
                && let Some(info) = &info
            {
                state
                    .background_scopes
                    .extend(info.scopes.iter().map(|&scope| (scope, id.to_owned())));
            }
            drop(state);
            self.work.wake_lanes();
        }
        let info = info.as_ref();
        Ok(json!({
            "personaId":id, "configRevision":config.revision, "enabled":config.embeds(id),
            "providerId":details["providerId"], "endpoint":details["endpoint"], "model":details["modelId"],
            "backgroundCount":info.map(|b| b.count), "pendingEmbeddings":info.map(|b| b.pending),
            "pendingAtLeast":info.is_some_and(|b| b.capped), "failedEmbeddings":info.map(|b| b.failed),
        }))
    }

    pub(in crate::worker::dispatcher) fn inspect_persona(
        &self,
        input: &Value,
        request: &mut Search,
    ) -> DispatchResult {
        let id = input["personaId"].as_str().expect("validated persona");
        self.resume_forgetting(Some(id))?;
        self.with_persona(id, false, |persona| {
            let seed = persona.seed()?;
            let mut result = json!({"personaId":id, "seed":seed});
            let mut snapshot = None;
            let query = input["query"].as_str();
            let (matches, mut rendered) =
                context::with_time_limit(request.inspection_budget(), &self.cancel, |search| {
                    context::matches(
                        &persona,
                        &seed,
                        query.unwrap_or_default(),
                        |text| {
                            self.background_search(
                                id,
                                &persona,
                                text,
                                search,
                                &mut snapshot,
                                request,
                            )
                        },
                        search,
                        &self.cancel,
                    )
                })?;
            rendered.metrics.search_timed_out |= request.timed_out();
            result["context"] = json!(rendered.metrics);
            result["personaText"] = json!(
                rendered
                    .text
                    .as_deref()
                    .map(|text| &text[..rendered.persona_len])
            );
            result["text"] = rendered.text.into();
            if query.is_some() {
                result["matches"] = Value::Array(matches);
                result["backgroundSemantic"] = json!(match rendered.semantic {
                    SemanticSearch::Used | SemanticSearch::Cached => "used",
                    SemanticSearch::Failed(_) => "failed",
                    SemanticSearch::NotRequested => "notRequested",
                });
            }
            let info = if let Some(info) = snapshot {
                info
            } else {
                let provider = self.work.selected(Capability::Vector, &self.config()?);
                self.backgrounds(id, &persona, provider.as_ref(), &self.cancel)?
            };
            result["backgroundCount"] = json!(info.count);
            result["pendingEmbeddings"] = json!(info.pending);
            result["pendingAtLeast"] = json!(info.capped);
            result["failedEmbeddings"] = json!(info.failed);
            Ok(result)
        })
    }

    pub(super) fn background_search(
        &self,
        id: &str,
        persona: &SharedPersona,
        text: &str,
        cancel: &Cancel,
        snapshot: &mut Option<Backgrounds>,
        request: &mut Search,
    ) -> Option<SearchBackgroundsOutput> {
        let config = self.config().ok()?;
        if !config.embeds(id) {
            return None;
        }
        let provider = self.work.selected(Capability::Vector, &config)?;
        let info = self
            .backgrounds(id, persona, Some(&provider), cancel)
            .ok()?;
        // Inspection reports the same counts used to decide whether to search.
        if !snapshot.insert(info).ready() {
            return None;
        }
        let query = self.work.persona_query(id, &config, &provider)?;
        let search = |embedder: &dyn Embedder| {
            let embedding = Embedding {
                embedder,
                materials: VectorMaterials {
                    background: true,
                    conversation: false,
                },
                texts_per_call: provider.texts_per_call(),
                min_similarity: None,
            };
            let input = SearchBackgroundsInput {
                partner_id: super::PARTNER_ID,
                query: text,
                query_vector_cache: query.query_vector_cache,
                min_similarity: None,
            };
            let result = persona.search_backgrounds(&input, Some(&embedding), cancel);
            self.background_search_result(result, cancel)
        };
        let (result, health) = match &request.phase {
            Phase::Initial if self.client.as_ref().is_none_or(|c| c.runtime.is_none()) => {
                (search(query.embedder.as_ref()), &query)
            }
            Phase::Initial => {
                let probe = Probe {
                    target: query.embedder.target(),
                    miss: Default::default(),
                };
                let result = search(&probe);
                if let Some(text) = probe.miss.into_inner() {
                    let crate::worker::storage::Storage::Available { generation, .. } =
                        &self.storage
                    else {
                        return None;
                    };
                    request.phase = Phase::Pending(Box::new(Job {
                        query,
                        text,
                        persona: id.into(),
                        generation: *generation,
                        deletions: self.work.deletions(),
                        cache_epoch: self.query_cache_epoch.get(),
                        revision: config.revision,
                        deadline: request.deadline,
                    }));
                    return None;
                }
                (result, &query)
            }
            Phase::Complete(job, vectors) => {
                // Recheck the live grant, provider and target before handing
                // any result back to Core. A clear or deletion must also
                // invalidate an in-flight cache fill.
                if job.persona != id
                    || job.query.provider != provider
                    || job.query.embedder.target() != query.embedder.target()
                    || job.revision != config.revision
                    || job.deletions != self.work.deletions()
                    || job.cache_epoch != self.query_cache_epoch.get()
                {
                    return None;
                }
                if let Err(error) = vectors {
                    let semantic = SemanticSearch::Failed(*error);
                    if !request.timed_out() && error.kind != ApiErrorKind::Cancelled {
                        let _ = job.query.record(&self.work, semantic, cancel);
                    }
                    return Some(SearchBackgroundsOutput {
                        items: Vec::new(),
                        semantic,
                    });
                }
                let local = Precomputed {
                    target: query.embedder.target(),
                    text: &job.text,
                    result: vectors,
                };
                (search(&local), &job.query)
            }
            Phase::Pending(_) => unreachable!("one background search per render"),
        };
        match result {
            Ok(extra) => {
                let _ = health.record(&self.work, extra.semantic, cancel);
                Some(extra)
            }
            // Keep the lexical hits without charging a search or store error to the provider.
            Err(kind) => Some(SearchBackgroundsOutput {
                items: Vec::new(),
                semantic: SemanticSearch::Failed(kind.into()),
            }),
        }
    }

    fn background_search_result(
        &self,
        result: Result<SearchBackgroundsOutput, psynive_core::Error>,
        cancel: &Cancel,
    ) -> Result<SearchBackgroundsOutput, ApiErrorKind> {
        result
            .inspect(|_| self.last_background_search_error.set(None))
            .map_err(|error| self.background_search_error(error, cancel))
    }

    fn background_search_error(&self, error: psynive_core::Error, cancel: &Cancel) -> ApiErrorKind {
        if cancel.is_cancelled()
            || matches!(
                error,
                psynive_core::Error::Memory(memnive_core::Error::Cancelled)
            )
        {
            return ApiErrorKind::Timeout;
        }
        let variant = Some(std::mem::discriminant(&error));
        if self.last_background_search_error.replace(variant) != variant {
            let mut error = DispatchError::from(error);
            error
                .log_cause
                .get_or_insert_with(|| error.message.as_ref().into());
            self.log_error("persona.search_backgrounds", &error);
        }
        ApiErrorKind::InvalidResponse
    }
}

#[test]
fn background_search_logs_redacted_sdk_errors_but_skips_cancellation() {
    use crate::{platform::PlatformPaths, worker::storage::Storage};
    use psynive_core::Error;

    let home = tempfile::tempdir().unwrap();
    let paths = PlatformPaths::for_home(home.path()).unwrap();
    crate::platform::ensure_private_directory(&paths.root).unwrap();
    let d = CoreDispatcher::new(&paths, Storage::open(&paths));
    let cancel = Cancel::new();
    let failure = || Error::Io(std::io::Error::other("private data"));
    let database = || Error::Sqlite(rusqlite::Error::InvalidColumnName("private data".into()));
    let report = |error| d.background_search_error(error, &cancel);
    assert_eq!(report(failure()), ApiErrorKind::InvalidResponse);
    let log = paths.root.join("logs/worker.v1.jsonl");
    let read_log = || std::fs::read_to_string(&log).unwrap();
    let first = read_log();
    assert!(first.contains("persona.search_backgrounds: Persona SDK: I/O"));
    assert_eq!(report(failure()), ApiErrorKind::InvalidResponse);
    assert_eq!(read_log(), first);

    assert_eq!(report(database()), ApiErrorKind::InvalidResponse);
    let changed = read_log();
    let message = "persona.search_backgrounds: Persona SDK: database";
    assert_eq!(changed.matches(message).count(), 1);
    assert_eq!(
        report(Error::Memory(memnive_core::Error::Cancelled)),
        ApiErrorKind::Timeout
    );
    assert_eq!(report(database()), ApiErrorKind::InvalidResponse);
    assert_eq!(read_log(), changed);

    let success = SearchBackgroundsOutput {
        items: Vec::new(),
        semantic: SemanticSearch::Used,
    };
    d.background_search_result(Ok(success), &cancel).unwrap();
    assert_eq!(report(database()), ApiErrorKind::InvalidResponse);
    let recovered = read_log();
    assert_eq!(recovered.matches(message).count(), 2);
    assert!(!recovered.contains("private data"));
    cancel.cancel();
    assert_eq!(report(failure()), ApiErrorKind::Timeout);
    assert_eq!(read_log(), recovered);
}
