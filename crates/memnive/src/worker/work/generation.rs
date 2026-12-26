use super::{Capability, EMBEDDING_REQUIRED, Kind, Lane, Work};
use crate::{platform::config::Config, providers::registry::Provider};
use memnive_core::{
    Cancel, Core, LlmMarkReason, LlmPolicy, LlmStep, LlmStepOutcome, LlmWorkQuery, ScopeId, Stage,
};
use std::{
    cell::{Cell, RefCell},
    collections::HashSet,
};

const MAX_INVALID: u32 = 3;
const RESPONSE_REJECTED: &str = "RESPONSE_REJECTED";

pub(in crate::worker) fn plan_wait_ms(config: &Config) -> i64 {
    let wait = i64::try_from(config.plan_wait_hours()).unwrap_or(i64::MAX);
    wait.saturating_mul(3_600_000)
}

/// When Plan may start after the last pending Memory save in its input range.
/// A zero wait has no scheduled retry.
pub(in crate::worker) fn plan_ready_at(last_saved_at: i64, config: &Config) -> Option<i64> {
    let wait = plan_wait_ms(config);
    (wait > 0).then(|| last_saved_at.saturating_add(wait))
}

impl Work {
    /// Runs the first stage that has work. `contents` comes before `plan` so a
    /// conversation is published before this thread starts another plan. Only
    /// the first lane tries `entity`, after both found nothing.
    pub(in crate::worker) fn generate(
        &self,
        core: &Core,
        cancel: &Cancel,
        config: &Config,
        provider: &Provider,
        lane: Lane,
        generator: &dyn memnive_core::Generator,
    ) -> memnive_core::Result<bool> {
        let scopes = Capability::Generation.permitted_scopes(core, config, cancel)?;
        if scopes.is_empty() {
            self.lock().embedding_required.clear();
            return Ok(false);
        }
        // The core holds back judgment work until the Scope's Vectors for this
        // target are saved or marked failed.
        let judgment = matches!(lane, Lane::Generation(0))
            .then(|| {
                let vector_provider = self.selected(Capability::Vector, config);
                let judged = self.judgment_scopes(config, &scopes, vector_provider.as_ref());
                vector_provider
                    .map(|provider| (LlmWorkQuery::Entity(self.target(&provider)), judged))
            })
            .flatten();
        let mut steps: Vec<(Stage, LlmWorkQuery, &[ScopeId])> = vec![
            (Stage::Contents, LlmWorkQuery::Contents, &scopes),
            (Stage::Plan, LlmWorkQuery::Plan, &scopes),
        ];
        if let Some((query, judged)) = &judgment {
            steps.push((Stage::Entity, *query, judged));
        }
        let policy = LlmPolicy {
            max_invalid: MAX_INVALID,
            plan_quiet_ms: plan_wait_ms(config),
        };
        for (stage, query, stage_scopes) in steps {
            let kind = Kind::Llm(stage);
            if stage_scopes.is_empty() {
                continue;
            }
            let running = RefCell::new(None);
            let admission = Cell::new(None);
            let admit = |scope: ScopeId| {
                let key = (scope, kind);
                running
                    .borrow_mut()
                    .get_or_insert_with(|| self.running(key));
                // The target was chosen from this configuration; a judgment
                // call must not run after the Vector selection changed.
                let admitted = self
                    .admit(key, provider, cancel, lane, None)
                    .filter(|admitted| {
                        !kind.requires_embedding() || admitted.revision == config.revision
                    });
                // A refused retry sends nothing. Keep the admission of the last
                // call sent, so its reply cannot end another thread's wait.
                if admitted.is_some() {
                    admission.set(admitted);
                }
                admitted.is_some()
            };
            let step =
                core.run_llm_step(query, stage_scopes, generator, &admit, &policy, cancel)?;
            let report = match step {
                LlmStep::Idle { .. } | LlmStep::NotYet { .. } => continue,
                LlmStep::Ran(report) => report,
            };
            let key = (report.scope_id, kind);
            if !report.rejections.is_empty() {
                let codes = report
                    .rejections
                    .iter()
                    .map(|rejection| rejection.code())
                    .collect::<Vec<_>>()
                    .join(", ");
                let message = format!("AI responses could not be saved: {codes}");
                self.log(Some(key), RESPONSE_REJECTED, &message);
            }
            if report.responded {
                self.success(provider, admission.get().map(|admitted| admitted.at));
            }
            return Ok(match report.outcome {
                LlmStepOutcome::Saved | LlmStepOutcome::Published => true,
                // Poll again at once only after a call; otherwise wait so a
                // listing that keeps going stale does not spin.
                LlmStepOutcome::Stale => report.calls > 0,
                LlmStepOutcome::Marked(reason) => {
                    let message = match reason {
                        LlmMarkReason::InputTooLarge => "AI input exceeds the configured limit",
                        LlmMarkReason::InputRejected(status) => {
                            &format!("AI input was rejected (HTTP {status})")
                        }
                        LlmMarkReason::InvalidResponse => {
                            "Three consecutive AI responses could not be saved"
                        }
                        _ => "AI processing failed",
                    };
                    self.log(Some(key), reason.code(), message);
                    true
                }
                LlmStepOutcome::NotAdmitted => false,
                LlmStepOutcome::ApiFailed(error) => {
                    if let Some(admitted) = admission.get() {
                        self.retry(key, provider, admitted, error.kind);
                    }
                    false
                }
            });
        }
        Ok(false)
    }

    fn judgment_scopes(
        &self,
        config: &Config,
        scopes: &[ScopeId],
        vector_provider: Option<&Provider>,
    ) -> Vec<ScopeId> {
        let mut blocked = HashSet::new();
        let mut candidates = Vec::new();
        for &scope in scopes {
            if vector_provider.is_none() || !Capability::Vector.permitted(config, scope) {
                blocked.insert(scope);
                self.log_embedding_required(scope);
                continue;
            }
            candidates.push(scope);
        }
        self.lock()
            .embedding_required
            .retain(|(scope, _)| blocked.contains(scope));
        candidates
    }

    fn log_embedding_required(&self, scope: ScopeId) {
        let key = (scope, Kind::Llm(Stage::Entity));
        if self.lock().embedding_required.insert(key) {
            self.log(
                Some(key),
                EMBEDDING_REQUIRED,
                "Entity work needs a Vector Provider for the Scope",
            );
        }
    }
}
