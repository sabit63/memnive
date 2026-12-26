use super::DispatchResult;
use memnive_core::{ConversationId, SaveManyOutcome};
use serde_json::{Value, json};
use uuid::Uuid;

pub(super) fn conversation(identity: &str) -> DispatchResult<ConversationId> {
    let digest = identity.get(..32).ok_or_else(invalid_identity)?;
    let id = Uuid::parse_str(digest).map_err(|_| invalid_identity())?;
    let mut bytes = *id.as_bytes();
    bytes[6] = (bytes[6] & 0x0f) | 0x80;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Ok(ConversationId::from_bytes(bytes))
}

fn invalid_identity() -> super::DispatchError {
    super::invalid("Invalid conversation identity")
}

#[derive(Default)]
pub(super) struct Counts(pub(super) memnive_protocol::relay::ImportCounts);

impl Counts {
    pub(super) fn merge(&mut self, other: &memnive_protocol::relay::ImportCounts) {
        self.0.saved += other.saved;
        self.0.duplicates += other.duplicates;
        self.0.invalid += other.invalid;
        self.0.conflicts += other.conflicts;
    }

    pub(super) fn add_conflicts(&mut self, chunks: usize) {
        self.0.conflicts += chunks;
    }

    pub(super) fn add(&mut self, outcomes: Vec<SaveManyOutcome>) {
        for outcome in outcomes {
            self.add_one(&outcome);
        }
    }

    pub(super) fn add_one(&mut self, outcome: &SaveManyOutcome) {
        match outcome {
            SaveManyOutcome::Saved(_) => self.0.saved += 1,
            SaveManyOutcome::Duplicate(_) => self.0.duplicates += 1,
            SaveManyOutcome::Conflict => self.0.conflicts += 1,
            SaveManyOutcome::Invalid(_) => self.0.invalid += 1,
        }
    }

    pub(super) fn value(&self) -> Value {
        json!({"saved":self.0.saved,"duplicates":self.0.duplicates,"conflicts":self.0.conflicts,"invalid":self.0.invalid})
    }
}
