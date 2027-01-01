//! Creation-time copy. The Worker serializes persona access within each request.
//! The two requests share only a generation and a digest, never a live handle.
mod material;

use super::super::reason;
use super::{
    BeliefScope, CoreDispatcher, DispatchError, DispatchResult, PARTNER_ID, SharedPersona, Store,
    check_seed_name, conflict, context,
    creation::{self, Destination},
    invalid, validate_note,
};
use crate::encoding::sha256_hex;
use material::Item;
use psynive_core::{LearningDirectionOutcome, NewNote, Seed};
use serde::Serialize;
use serde_json::{Value, json};
use uuid::Uuid;

const POLICY: &str = "memnive-persona-fork-v1";
const MAX_BYTES: usize = 8 * 1024 * 1024;

fn changed() -> DispatchError {
    conflict("The source or fork inputs changed. Review a new preview.")
}

fn busy() -> DispatchError {
    reason(
        conflict("Wait for persona learning to finish before forking."),
        "PERSONA_BUSY",
    )
}

#[derive(Serialize)]
struct Direction {
    source: &'static str,
    statement: Option<String>,
}

impl Direction {
    fn resolve(&self, policy: &str, seed: &Seed) -> DispatchResult<Self> {
        let seed_text = &seed.learning_direction;
        let (source, statement) = match policy {
            "effective" if self.source == "cleared" => ("cleared", None),
            "effective" if self.source == "override" && self.statement != *seed_text => {
                ("override", self.statement.clone())
            }
            "none" if seed_text.is_some() => ("cleared", None),
            "effective" | "new-seed" | "none" => ("seed", seed_text.clone()),
            _ => return Err(invalid("Invalid direction policy")),
        };
        Ok(Self { source, statement })
    }

    fn install(
        &self,
        persona: &SharedPersona,
        cancel: &psynive_core::Cancel,
    ) -> DispatchResult<()> {
        let current = persona.effective_learning_direction()?;
        if current.source.as_str() == self.source && current.statement == self.statement {
            return Ok(());
        }
        let version = current.state_version;
        let outcome = match self.source {
            "cleared" => persona.clear_learning_direction(version, cancel)?,
            "override" => persona.set_learning_direction(
                self.statement.as_deref().expect("override"),
                version,
                cancel,
            )?,
            _ => return Err(conflict("Unexpected direction in incomplete persona")),
        };
        match outcome {
            LearningDirectionOutcome::Accepted { .. } => Ok(()),
            LearningDirectionOutcome::StaleVersion { .. } => {
                Err(conflict("Destination persona changed"))
            }
        }
    }
}

#[derive(Serialize)]
struct Source {
    generation: Uuid,
    #[serde(skip)]
    icon: Option<Vec<u8>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    icon_sha256: Option<String>,
    direction: Direction,
    state_version: u64,
    boundary: bool,
    changes: Vec<Value>,
    notes: Vec<Item>,
    backgrounds: Vec<Item>,
}

// Follow persona creation's normalization, including nested seed voice fields.
// Arrays retain order and duplicates. Typed timestamps are Unix milliseconds.
fn canonical(value: impl Serialize) -> DispatchResult<Vec<u8>> {
    let mut normalized = serde_json::to_value(value)?;
    normalized.sort_all_objects();
    Ok(serde_json::to_vec(&normalized)?)
}

fn digest(value: impl Serialize) -> DispatchResult<String> {
    Ok(sha256_hex(canonical(value)?))
}

fn receipt(request: &str, generation: &str, snapshot: &str) -> DispatchResult<String> {
    digest((POLICY, "receipt", request, generation, snapshot))
}

fn binding(input: &Value, generation: &str, snapshot: &str, dest: &Destination) -> Value {
    json!({
        "sourcePersonaId":input["sourcePersonaId"], "personaId":input["personaId"],
        "sourceGeneration":generation, "snapshotDigest":snapshot,
        "expectedSourceGeneration":generation, "expectedSnapshotDigest":snapshot,
        "creationState":dest.status(), "backgroundCount":dest.state.background_count
    })
}

impl CoreDispatcher<'_> {
    fn check_fork_forgetting(&self, id: &str) -> DispatchResult<()> {
        if !matches!(self.resume_forgetting(Some(id)), Ok(false))
            || !Store::local(self.paths)
                .and_then(|store| store.permits_learning(id))
                .unwrap_or(false)
        {
            return Err(conflict(
                "Resolve pending or damaged forgetting records before forking.",
            ));
        }
        Ok(())
    }

    fn fork_source(&self, id: &str) -> DispatchResult<Source> {
        self.check_fork_forgetting(id)?;
        self.with_persona(id, false, |persona| {
            if persona.has_active_learning_lease()? {
                return Err(busy());
            }
            check_seed_name(&persona.seed()?.name)?;
            persona.finish_forgetting(PARTNER_ID, &self.cancel)?;
            let current = persona.effective_learning_direction()?;
            let changes = persona.list_values()?.into_iter().filter(|v| v.seed_level != v.level)
                .map(|v| json!({"valueId":v.id, "statement":v.statement, "seedLevel":v.seed_level, "level":v.level})).collect();
            let notes = persona.export_notes(PARTNER_ID, &self.cancel)?.into_iter().map(|n| Item {
                input_id: Some(n.input_id.to_string()), text: n.text, occurred_at: n.occurred_at,
                saved_at: Some(n.saved_at), partner_id: Some(PARTNER_ID.into()),
            }).collect();
            let backgrounds = persona.export_backgrounds(PARTNER_ID, &self.cancel)?.into_iter().map(|b| Item {
                input_id: Some(b.input_id.to_string()), text: b.text, occurred_at: b.occurred_at,
                saved_at: Some(b.saved_at), partner_id: match b.scope {
                    BeliefScope::Partner(id) => Some(id),
                    BeliefScope::Global => None,
                },
            }).collect();
            let icon = super::icon::stored(persona.icon());
            Ok(Source {
                icon_sha256: icon.as_ref().map(sha256_hex),
                icon,
                generation: self.direction_generation(id)?,
                direction: Direction { source: current.source.as_str(), statement: current.statement },
                state_version: current.state_version,
                boundary: self.config()?.work_boundary(id),
                changes, notes, backgrounds,
            })
        })
    }

    pub(in crate::worker::dispatcher) fn fork_persona(&self, input: &Value) -> DispatchResult {
        self.require_local_personas()?;
        self.check_persona_archive()?;
        let source_id = input["sourcePersonaId"].as_str().expect("validated source");
        let id = input["personaId"].as_str().expect("validated destination");
        if source_id == id {
            return Err(invalid("Choose a different destination persona ID"));
        }
        let apply = input["dryRun"] == false;
        let boundary = input["workBoundary"] == true;
        let copy_icon = input["copyIcon"] == true;
        let policy = input["directionPolicy"].as_str().expect("validated policy");
        let seed: Seed = serde_json::from_str(input["seedJson"].as_str().expect("validated seed"))
            .map_err(|_| invalid("Invalid seed JSON"))?;
        creation::validate_seed(&seed)?;
        let (extra_notes, extra_backgrounds) = material::additions(input)?;
        let added_notes = extra_notes.len();
        let added_backgrounds = extra_backgrounds.len();
        // Bind caller inputs separately so completed retries can be authenticated
        // from the compact receipt even when the source no longer exists.
        let request = digest((
            POLICY,
            "request",
            source_id,
            id,
            &seed,
            policy,
            boundary,
            &input["notes"],
            &input["backgrounds"],
            &extra_notes,
            &extra_backgrounds,
            input["allowGlobalAdditionalBackgrounds"] == true,
        ))?;
        // Bind opt-in separately so existing requests without an icon keep their digest.
        let request = if copy_icon {
            digest((&request, "copyIcon"))?
        } else {
            request
        };
        let expected_generation = input["expectedSourceGeneration"]
            .as_str()
            .unwrap_or_default();
        let expected_digest = input["expectedSnapshotDigest"].as_str().unwrap_or_default();
        let existing = if apply {
            if expected_generation.is_empty() || expected_digest.is_empty() {
                return Err(invalid("Apply requires a reviewed fork preview"));
            }
            let hash = receipt(&request, expected_generation, expected_digest)?;
            let dest = Destination::plan(self.paths, id, hash, None)?;
            if dest.state.complete {
                return Ok(binding(input, expected_generation, expected_digest, &dest));
            }
            Some(dest)
        } else {
            None
        };

        let mut source = self.fork_source(source_id).map_err(|e| {
            if apply && e.code == "NOT_FOUND" {
                changed()
            } else {
                e
            }
        })?;
        let source_icon_sha256 = source.icon_sha256.clone();
        if !copy_icon {
            source.icon_sha256 = None;
        }
        let generation = source.generation.to_string();
        if apply && generation != expected_generation {
            return Err(changed());
        }
        let target = source.direction.resolve(policy, &seed)?;
        // Notes and backgrounds can change independently of the SDK state version.
        let inventory = digest((
            source.notes.iter().map(|n| &n.input_id).collect::<Vec<_>>(),
            source
                .backgrounds
                .iter()
                .map(|b| &b.input_id)
                .collect::<Vec<_>>(),
        ))?;
        material::select(&mut source.notes, &input["notes"], apply)?;
        material::select(&mut source.backgrounds, &input["backgrounds"], apply)?;
        source.notes.extend(extra_notes);
        let redact = self.redactor()?;
        for mut doc in extra_backgrounds {
            self.cancel.check()?;
            doc.text = redact(&doc.text);
            if doc.text.chars().count() > 1_048_576 {
                return Err(invalid("Masked background exceeds the character limit"));
            }
            source.backgrounds.push(doc);
        }
        let notes = &mut source.notes;
        let backgrounds = &source.backgrounds;
        material::check_counts(notes.len(), backgrounds.len())?;
        if notes
            .iter()
            .chain(backgrounds)
            .map(|item| item.text.len())
            .sum::<usize>()
            > MAX_BYTES
        {
            return Err(invalid("Expanded fork exceeds 8 MiB"));
        }
        for note in notes.iter_mut() {
            self.cancel.check()?;
            note.text = redact(&note.text);
            validate_note(&note.text)?;
        }
        let preview = context::fork_preview(
            &seed,
            target.statement.as_deref(),
            boundary,
            &notes.iter().map(|n| n.text.as_str()).collect::<Vec<_>>(),
        )
        .ok_or_else(creation::context_too_long)?;
        let expanded = canonical((
            POLICY, &request, &inventory, &source, &seed, policy, &target, boundary,
        ))?;
        let notes = &source.notes;
        if expanded.len() > MAX_BYTES {
            return Err(invalid("Expanded fork exceeds 8 MiB"));
        }
        let total_bytes = expanded.len();
        let snapshot = sha256_hex(expanded);
        let mut dest = match existing {
            Some(dest) if snapshot == expected_digest => dest,
            Some(_) => return Err(changed()),
            None => Destination::plan(
                self.paths,
                id,
                receipt(&request, &generation, &snapshot)?,
                None,
            )?,
        };
        if !dest.new && dest.state.background_count != backgrounds.len() {
            return Err(conflict("Inconsistent fork receipt"));
        }
        dest.state.background_count = backgrounds.len();
        let global = backgrounds
            .iter()
            .filter(|b| b.partner_id.is_none())
            .count();
        let mut result = json!({
            "totalBytes":total_bytes, "noteCount":notes.len(), "additionalNoteCount":added_notes,
            "additionalBackgroundCount":added_backgrounds, "globalBackgroundCount":global,
            "privateBackgroundCount":backgrounds.len()-global,
            "directionPolicy":policy, "sourceDirection":source.direction, "targetDirection":target,
            "copyIcon":copy_icon, "sourceIconPresent":source.icon.is_some(), "sourceIconSha256":source_icon_sha256,
            "sourceWorkBoundary":source.boundary, "targetWorkBoundary":boundary,
            "learning":false, "embedding":false, "valueChanges":source.changes, "contextPreview":preview
        });
        if let Value::Object(fields) = binding(input, &generation, &snapshot, &dest) {
            result.as_object_mut().expect("fork summary").extend(fields);
        }
        if apply {
            let layers = Layers {
                seed,
                direction: target,
                icon: source.icon.filter(|_| copy_icon),
                notes: source.notes,
                backgrounds: source.backgrounds,
                boundary,
            };
            self.install_fork(id, &snapshot, dest, layers)?;
        }
        Ok(result)
    }

    fn install_fork(
        &self,
        id: &str,
        snapshot: &str,
        mut dest: Destination,
        layers: Layers,
    ) -> DispatchResult<()> {
        let Layers {
            seed,
            direction,
            icon,
            notes,
            backgrounds,
            boundary,
        } = layers;
        let instance = dest.state.instance_id.ok_or_else(changed)?;
        let (seconds, nanos) = instance.get_timestamp().ok_or_else(changed)?.to_unix();
        let created = (seconds * 1000 + u64::from(nanos / 1_000_000)) as i64;
        self.begin_persona_creation(id, &dest)?;
        self.with_persona(id, true, |persona| {
            persona.import_seed(&seed)?;
            if let Some(icon) = icon {
                persona.set_icon(&icon)?;
            }
            direction.install(&persona, &self.cancel)?;
            for (ordinal, doc) in backgrounds.iter().enumerate() {
                let key = format!("fork:{instance}:{snapshot}:background:{ordinal}");
                persona.record_background(
                    &doc.scope(),
                    &doc.text,
                    doc.occurred_at,
                    Some(&key),
                    &self.cancel,
                )?;
            }
            let batch: Vec<_> = notes
                .into_iter()
                .enumerate()
                .map(|(ordinal, n)| NewNote {
                    text: n.text,
                    occurred_at: n.occurred_at.or(n.saved_at).unwrap_or(created),
                    dedupe_key: format!("fork:{instance}:{snapshot}:note:{ordinal}"),
                })
                .collect();
            persona.record_notes(PARTNER_ID, &batch, &self.cancel)?;
            Ok(())
        })?;
        if boundary {
            let mut config = self.config()?;
            if !config.work_boundary(id) {
                config.persona_work_boundary.insert(id.into(), true);
                drop(self.commit_persona_config(Some(&mut config))?);
            }
        }
        dest.complete(self.paths)
    }
}

struct Layers {
    seed: Seed,
    icon: Option<Vec<u8>>,
    direction: Direction,
    notes: Vec<Item>,
    backgrounds: Vec<Item>,
    boundary: bool,
}
