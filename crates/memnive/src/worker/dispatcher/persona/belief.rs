use super::super::{integer, reason};
use super::{
    CoreDispatcher, DispatchError, DispatchResult, Error, PARTNER_ID, ScopePurpose, SharedPersona,
    conflict, invalid, read::belief_summary,
};
use psynive_core::{AdminChange, AdminImpact, AdminOutcome, AdminRejection, BeliefId};
use serde_json::{Value, json};
use std::collections::HashMap;

fn accepted(outcome: Result<AdminOutcome, Error>) -> DispatchResult<(u64, AdminImpact)> {
    match outcome {
        Ok(AdminOutcome::Accepted {
            state_version,
            impact,
        }) => Ok((state_version, impact)),
        Ok(AdminOutcome::Rejected(rejection)) => Err(match rejection {
            AdminRejection::StaleVersion { .. } => {
                conflict("Persona state changed. Preview deletion again.")
            }
            AdminRejection::SeedBelief => {
                let mut error = invalid("Seed beliefs cannot be deleted");
                error.values = Some(Box::new(json!({"kind":"SeedBelief"})));
                error
            }
            AdminRejection::UnknownBelief => {
                DispatchError::new("NOT_FOUND", -32002, "Belief not found")
            }
            _ => DispatchError::internal_with_cause("Unexpected belief deletion rejection"),
        }),
        Err(Error::Leased) => {
            let mut error = reason(
                conflict("Wait for persona learning to finish and preview deletion again"),
                "PERSONA_BUSY",
            );
            error.values = Some(Box::new(json!({"kind":"PersonaBusy"})));
            Err(error)
        }
        Err(error) => Err(error.into()),
    }
}

impl CoreDispatcher<'_> {
    // Every learned belief originates in conversation turns. Their private
    // scope survives edits and is freshly allocated on recreation, even for
    // the same seed. Reading this binding creates no scope during preview.
    fn belief_generation(&self, persona: &SharedPersona) -> DispatchResult<String> {
        let epoch = self.restore_epoch()?;
        let scope = persona
            .scope_bindings(&self.cancel)?
            .into_iter()
            .find_map(|(scope, purpose)| {
                matches!(purpose, ScopePurpose::Conversation(p) if p == PARTNER_ID).then_some(scope)
            })
            .ok_or_else(|| conflict("No conversation scope. Preview deletion again."))?;
        Ok(epoch
            .generation(uuid::Uuid::from_bytes(*scope.as_bytes()))
            .to_string())
    }

    pub(in crate::worker::dispatcher) fn delete_belief(&self, input: &Value) -> DispatchResult {
        self.require_local_personas()?;
        let id = input["personaId"].as_str().expect("validated persona");
        let belief_id =
            BeliefId(integer(&input["beliefId"])?.ok_or_else(|| invalid("Missing belief ID"))?);
        let change = AdminChange::DeleteBelief { belief_id };
        let dry_run = input["dryRun"] == true;
        self.resume_forgetting(Some(id))?;
        self.with_persona(id, false, |persona| {
            // Let the SDK reject unknown and seed IDs even before the first turn.
            let preview = dry_run
                .then(|| accepted(persona.preview_admin_change(&change, &self.cancel)))
                .transpose()?;
            let generation = self.belief_generation(&persona)?;
            if !dry_run && input["expectedPersonaGeneration"] != generation {
                return Err(conflict("Persona instance changed. Preview deletion again."));
            }

            // The Worker serializes commits. Capture the statements before applying
            // and use the IDs from the SDK's version-checked transaction.
            let beliefs: HashMap<_, _> = persona
                .list_beliefs(PARTNER_ID)?
                .into_iter()
                .map(|belief| (belief.id, belief))
                .collect();
            let (version, impact) = if let Some(plan) = preview {
                plan
            } else {
                let expected = integer(&input["expectedStateVersion"])?
                    .ok_or_else(|| invalid("Missing state version"))?;
                accepted(persona.apply_admin_change(&change, expected, &self.cancel))?
            };
            let deleted = impact
                .beliefs
                .iter()
                .map(|key| {
                    beliefs.get(key).map(belief_summary).ok_or_else(|| {
                        DispatchError::internal_with_cause("Missing belief metadata")
                    })
                })
                .collect::<DispatchResult<Vec<_>>>()?;
            Ok(json!({
                "personaId":id, "beliefId":belief_id, "dryRun":dry_run,
                "stateVersion":version, "personaGeneration":generation, "deletedBeliefs":deleted,
                "links":impact.links, "replacements":impact.replacements, "exceptions":impact.exceptions
            }))
        })
    }
}
