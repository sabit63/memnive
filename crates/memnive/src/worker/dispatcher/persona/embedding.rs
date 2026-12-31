use super::{
    Cancel, CoreDispatcher, DispatchError, DispatchResult, ScopeId, ScopePurpose, SharedPersona,
    Value, context, creation, json,
    search::{Job, Phase, Precomputed, Probe, Search},
};
use crate::{providers::registry::Provider, worker::work::Capability};
use memnive_core::{ApiErrorKind, Embedder, LIMIT_RANGE, SemanticSearch, VectorSubject};
use psynive_core::{
    Embedding, SearchBackgroundsInput, SearchBackgroundsOutput, TurnContextInput, VectorMaterials,
};
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

const INSPECTION_TIME: Duration = Duration::from_secs(5);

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
        let follow_up = input["followUp"] == true;
        let prior = input.get("priorQueries").is_some();
        if follow_up && prior {
            return Err(super::invalid("followUp conflicts with priorQueries"));
        }
        let implied = prior || follow_up || input.get("directory").is_some();
        if implied && input["mode"] == "explicit" {
            return Err(super::invalid(
                "Hook parameters conflict with explicit mode",
            ));
        }
        request.simulation = input["mode"] == "hook" || implied;
        if !request.simulation {
            return self.render_inspection(input, request, &self.cancel);
        }
        // One deadline covers preparation, deferred work, replay and fallback.
        if matches!(request.phase, Phase::Initial) {
            request.deadline = Instant::now() + INSPECTION_TIME;
        }
        let remaining = request.deadline.saturating_duration_since(Instant::now());
        context::with_time_limit(remaining, &self.cancel, |cancel| {
            cancel.check()?;
            let result = self.render_inspection(input, request, cancel)?;
            if Instant::now() >= request.deadline {
                cancel.cancel();
            }
            cancel.check()?;
            Ok(result)
        })
    }

    fn render_inspection(
        &self,
        input: &Value,
        request: &mut Search,
        cancel: &Cancel,
    ) -> DispatchResult {
        let id = input["personaId"].as_str().expect("validated persona");
        let prior = input["priorQueries"].as_array();
        let follow_up = input["followUp"] == true;
        self.resume_forgetting(Some(id))?;
        let mut preferred_directory = None;
        if let Some(path) = input["directory"].as_str() {
            let path = crate::platform::resolve_directory(std::path::Path::new(path))
                .map_err(|_| super::invalid("Invalid inspection directory"))?;
            preferred_directory = self.persona_directory_key(&path)?;
        }
        let config = self.config()?;
        let work_boundary = config.work_boundary(id);
        let interval = prior.and(config.persona_full_context_interval);
        self.with_persona(id, false, |persona| {
            let seed = persona.seed()?;
            let mut result = json!({"personaId":id, "seed":seed, "workBoundary":work_boundary});
            let mut snapshot = None;
            let query = input["query"].as_str();
            // Semantic dedup can free space for a search that a lexical-only
            // preview would skip. Schedule every distinct replay query up front.
            if request.simulation
                && matches!(request.phase, Phase::Initial)
                && self.client.as_ref().is_some_and(|c| c.runtime.is_some())
            {
                let mut texts = Vec::new();
                // Prioritize the inspected query if the provider budget runs out.
                let history = prior.into_iter().flatten().filter_map(Value::as_str);
                for prompt in query.into_iter().chain(history) {
                    let text = crate::host::persona_query(prompt);
                    if !text.trim().is_empty() && !texts.contains(&text) {
                        texts.push(text);
                    }
                }
                if !texts.is_empty()
                    && let Some(job) =
                        self.simulation_job(id, &persona, texts, request.deadline, cancel)
                {
                    request.phase = Phase::Pending(job);
                    return Ok(Value::Null);
                }
            }
            let sessions = super::session::Sessions::default();
            let mut inspect = |index: usize, prompt: &str| -> DispatchResult<_> {
                let turn = sessions.start(
                    id,
                    None,
                    "inspect",
                    &index.to_string(),
                    interval,
                    work_boundary,
                );
                let retrieval = if request.simulation {
                    context::Retrieval::Hook {
                        history: &turn.before,
                        work_boundary,
                        preferred_directory,
                    }
                } else {
                    context::Retrieval::Explicit { work_boundary }
                };
                cancel.check()?;
                request.provider_timed_out = false;
                let (matches, mut rendered) =
                    context::with_time_limit(request.inspection_budget(), cancel, |search| {
                        context::matches(
                            retrieval,
                            &persona,
                            &seed,
                            prompt,
                            |input| {
                                self.background_search(
                                    id,
                                    &persona,
                                    input,
                                    search,
                                    &mut snapshot,
                                    request,
                                )
                            },
                            search,
                            cancel,
                        )
                    })?;
                if request.timed_out() {
                    rendered.metrics.mark_search_timed_out();
                }
                if request.simulation && rendered.text.is_some() {
                    sessions.record(turn, std::mem::take(&mut rendered.delivery));
                }
                Ok((matches, rendered))
            };
            let mut count = 0;
            if let Some(queries) = prior {
                let mut metrics = Vec::with_capacity(queries.len());
                for prompt in queries {
                    let (_, rendered) = inspect(count, prompt.as_str().expect("validated query"))?;
                    metrics.push(rendered.metrics);
                    count += 1;
                }
                result["priorTurns"] = json!(metrics);
            } else if follow_up {
                inspect(0, "")?;
                count = 1;
            }
            let (matches, rendered) = inspect(count, query.unwrap_or_default())?;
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
                self.backgrounds(id, &persona, provider.as_ref(), cancel)?
            };
            result["backgroundCount"] = json!(info.count);
            result["pendingEmbeddings"] = json!(info.pending);
            result["pendingAtLeast"] = json!(info.capped);
            result["failedEmbeddings"] = json!(info.failed);
            Ok(result)
        })
    }

    fn simulation_job(
        &self,
        id: &str,
        persona: &SharedPersona,
        texts: Vec<String>,
        deadline: Instant,
        cancel: &Cancel,
    ) -> Option<Box<Job>> {
        let config = self.config().ok()?;
        if !config.embeds(id) {
            return None;
        }
        let provider = self.work.selected(Capability::Vector, &config)?;
        if !self
            .backgrounds(id, persona, Some(&provider), cancel)
            .ok()?
            .ready()
        {
            return None;
        }
        let query = self.work.persona_query(id, &config, &provider)?;
        self.background_job(id, query, texts, config.revision, deadline)
    }

    fn background_job(
        &self,
        id: &str,
        query: crate::worker::work::QueryEmbedding,
        texts: Vec<String>,
        revision: i64,
        deadline: Instant,
    ) -> Option<Box<Job>> {
        let crate::worker::storage::Storage::Available { generation, .. } = &self.storage else {
            return None;
        };
        Some(Box::new(Job {
            texts_per_call: query.provider.texts_per_call() as usize,
            query,
            texts,
            persona: id.into(),
            generation: *generation,
            deletions: self.work.deletions(),
            cache_epoch: self.query_cache_epoch.get(),
            revision,
            deadline,
        }))
    }

    pub(super) fn background_search(
        &self,
        id: &str,
        persona: &SharedPersona,
        turn: &TurnContextInput,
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
                min_similarity: Some(provider.min_similarity()),
            };
            let input = SearchBackgroundsInput {
                partner_id: &turn.partner_id,
                query: &turn.query,
                query_vector_cache: !request.simulation && query.query_vector_cache,
                lexical_filter: turn.lexical_filter,
                min_similarity: embedding.min_similarity,
            };
            let result = persona.search_backgrounds(&input, Some(&embedding), cancel);
            self.background_search_result(result, cancel, request.simulation)
        };
        let (result, health) = match &mut request.phase {
            Phase::Initial if self.client.as_ref().is_none_or(|c| c.runtime.is_none()) => {
                (search(query.embedder.as_ref()), &query)
            }
            Phase::Pending(_) => return None,
            Phase::Initial if request.simulation => return None,
            Phase::Initial => {
                let probe = Probe {
                    target: query.embedder.target(),
                    miss: Default::default(),
                };
                let result = search(&probe);
                if let Some(text) = probe.miss.into_inner() {
                    request.phase = Phase::Pending(self.background_job(
                        id,
                        query,
                        vec![text],
                        config.revision,
                        request.deadline,
                    )?);
                    return None;
                }
                (result, &query)
            }
            Phase::Complete(job, results) => {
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
                let text = if request.simulation {
                    &turn.query
                } else {
                    job.texts.first()?
                };
                let result = results.get(text)?;
                request.provider_timed_out = result.is_none();
                let timeout = Err(ApiErrorKind::Timeout.into());
                let vectors = result.as_ref().unwrap_or(&timeout);
                if let Err(error) = vectors {
                    let semantic = SemanticSearch::Failed(*error);
                    if !request.simulation
                        && !request.provider_timed_out
                        && error.kind != ApiErrorKind::Cancelled
                    {
                        let _ = job.query.record(&self.work, semantic, cancel);
                    }
                    return Some(SearchBackgroundsOutput {
                        items: Vec::new(),
                        semantic,
                    });
                }
                let local = Precomputed {
                    target: query.embedder.target(),
                    query: text,
                    result: vectors,
                };
                (search(&local), &job.query)
            }
        };
        match result {
            Ok(extra) => {
                if !request.simulation {
                    let _ = health.record(&self.work, extra.semantic, cancel);
                }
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
        simulation: bool,
    ) -> Result<SearchBackgroundsOutput, ApiErrorKind> {
        result
            .inspect(|_| {
                if !simulation {
                    self.last_background_search_error.set(None);
                }
            })
            .map_err(|error| self.background_search_error(error, cancel, simulation))
    }

    fn background_search_error(
        &self,
        error: psynive_core::Error,
        cancel: &Cancel,
        simulation: bool,
    ) -> ApiErrorKind {
        if cancel.is_cancelled()
            || matches!(
                error,
                psynive_core::Error::Memory(memnive_core::Error::Cancelled)
            )
        {
            return ApiErrorKind::Timeout;
        }
        let variant = Some(std::mem::discriminant(&error));
        if !simulation && self.last_background_search_error.replace(variant) != variant {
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
    let report = |error| d.background_search_error(error, &cancel, false);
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
    d.background_search_result(Ok(success), &cancel, false)
        .unwrap();
    assert_eq!(report(database()), ApiErrorKind::InvalidResponse);
    let recovered = read_log();
    assert_eq!(recovered.matches(message).count(), 2);
    assert!(!recovered.contains("private data"));
    cancel.cancel();
    assert_eq!(report(failure()), ApiErrorKind::Timeout);
    assert_eq!(read_log(), recovered);
}
