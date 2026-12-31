use super::super::{denied, integer, reason};
use super::{
    Connection, CoreDispatcher, DispatchResult, Error, PersonaBinding, SharedPersona, conflict,
    context, file_error, invalid, missing, persona, records::date,
};
use psynive_core::LearningDirectionOutcome;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

impl CoreDispatcher<'_> {
    pub(in crate::worker::dispatcher) fn admin_direction(&self, input: &Value) -> DispatchResult {
        let id = input["personaId"].as_str().expect("validated persona");
        self.with_bound_persona(
            &PersonaBinding {
                persona_id: id.into(),
            },
            |persona, _| {
                let mut result = self.direction(&persona, id, input)?;
                result["personaId"] = json!(id);
                Ok(result)
            },
        )
    }

    pub(in crate::worker::dispatcher) fn show_direction(
        &self,
        connection: &Connection,
    ) -> DispatchResult {
        let access = self
            .persona_read_access(connection, super::Inspection::Direction)?
            .ok_or_else(denied)?;
        let generation = self.direction_generation(&access.binding.persona_id)?;
        Ok(Self::direction_value(
            access.direction.as_ref().ok_or_else(denied)?,
            generation,
        ))
    }

    pub(in crate::worker::dispatcher) fn scoped_direction(
        &self,
        input: &Value,
        connection: &Connection,
    ) -> DispatchResult {
        let access = self.persona_access(connection)?.ok_or_else(denied)?;
        // Relay clients protect secrets at the origin. Local IPC callers
        // can bypass MCP, so also mask here before sizing and storing.
        let mut protected;
        let input = if connection.peer.is_none()
            && let Some(statement) = input["statement"].as_str()
        {
            let masked = self.redactor()?(statement);
            psynive_core::Psynive::validate_learning_direction(&masked)?;
            protected = input.clone();
            protected["statement"] = masked.into();
            &protected
        } else {
            input
        };
        self.direction(&access.persona, &access.binding.persona_id, input)
    }

    // A persona need not have any bound scopes yet. Use its creation receipt
    // throughout its lifetime, including after selection allocates a notes scope.
    pub(super) fn direction_generation(&self, id: &str) -> DispatchResult<Uuid> {
        let dir = self.paths.root.join("personas").join(id);
        let receipt = persona::read_creation(&dir)
            .map_err(file_error)?
            .ok_or_else(missing)?;
        let instance = receipt.instance_id.unwrap_or_else(|| {
            // Legacy receipts are immutable. Recreating even an identical seed
            // produces a new random instance ID, and restores rotate the epoch.
            let digest = Sha256::digest(format!("legacy-direction:{id}:{}", receipt.input_hash));
            Uuid::from_bytes(digest[..16].try_into().expect("UUID length"))
        });
        Ok(self.restore_epoch()?.generation(instance))
    }

    fn direction(&self, persona: &SharedPersona, id: &str, input: &Value) -> DispatchResult {
        let generation = self.direction_generation(id)?;
        let changed = if let Some(action) = input["action"].as_str() {
            if input["expectedPersonaGeneration"] != generation.to_string() {
                return Err(conflict(
                    "Persona instance changed. Read the learning direction again.",
                ));
            }
            let expected = integer(&input["expectedStateVersion"])?
                .ok_or_else(|| invalid("Missing state version"))?;
            if action != "clear" {
                let seed = persona.seed()?;
                let statement = if action == "set" {
                    input["statement"].as_str()
                } else {
                    seed.learning_direction.as_deref()
                };
                if statement.is_some()
                    && !context::context_fits(&seed, statement, self.config()?.work_boundary(id))
                {
                    let mut error = invalid(
                        "Learning direction exceeds the remaining Hook context budget. Shorten the direction.",
                    );
                    error.values = Some(Box::new(json!({"kind":"SeedContextTooLong"})));
                    return Err(error);
                }
            }
            let update = match action {
                "set" => persona.set_learning_direction(
                    input["statement"].as_str().expect("validated statement"),
                    expected,
                    &self.cancel,
                ),
                "clear" => persona.clear_learning_direction(expected, &self.cancel),
                "reset" => persona.reset_learning_direction(expected, &self.cancel),
                _ => return Err(invalid("Invalid direction action")),
            };
            match update {
                Ok(LearningDirectionOutcome::Accepted { changed, .. }) => Some(changed),
                Ok(LearningDirectionOutcome::StaleVersion { .. }) => {
                    return Err(conflict(
                        "Persona state changed. Read the learning direction again.",
                    ));
                }
                Err(Error::Leased) => {
                    return Err(reason(
                        conflict(
                            "Wait for persona learning to finish and read the direction again.",
                        ),
                        "PERSONA_BUSY",
                    ));
                }
                Err(error) => return Err(error.into()),
            }
        } else {
            None
        };
        let current = persona.effective_learning_direction()?;
        let mut result = Self::direction_value(&current, generation);
        if let Some(changed) = changed {
            result["changed"] = json!(changed);
        }
        Ok(result)
    }

    fn direction_value(
        current: &psynive_core::EffectiveLearningDirection,
        generation: Uuid,
    ) -> Value {
        json!({
            "stateVersion":current.state_version, "personaGeneration":generation,
            "statement":current.statement, "source":current.source.as_str(), "revision":current.revision,
            "updatedAt":current.updated_at.map(date),
        })
    }
}
