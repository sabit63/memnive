//! Assumptions about psynive-core that affect prompt bytes and import diagnostics.
use psynive_core::{LevelLabel, Rigidity, Seed};

// Prompt labels are also used to budget the seed before importing it. Keep
// these exhaustive so SDK changes require an explicit choice of spelling.
pub(super) fn level_label(level: LevelLabel) -> &'static str {
    match level {
        LevelLabel::VeryLow => "VeryLow",
        LevelLabel::Low => "Low",
        LevelLabel::Neutral => "Neutral",
        LevelLabel::High => "High",
        LevelLabel::VeryHigh => "VeryHigh",
    }
}

pub(super) fn rigidity_label(rigidity: Rigidity) -> &'static str {
    match rigidity {
        Rigidity::HardBoundary => "HardBoundary",
        Rigidity::CoreValue => "CoreValue",
        Rigidity::Preference => "Preference",
    }
}

// Before import there are no IDs to read. The SDK assigns fixed beliefs
// consecutive IDs starting at one, before any revisable beliefs.
pub(super) fn fixed_beliefs(seed: &Seed) -> impl Iterator<Item = (i64, &str)> {
    (1..).zip(seed.beliefs.iter().map(String::as_str))
}

// BackgroundsJson reports the original zero-based index in the error prefix.
// Never forward the rest of the message, even field names can be private.
pub(super) fn background_index(error: &serde_json::Error) -> Option<usize> {
    let message = error.to_string();
    let (index, _) = message.strip_prefix("background[")?.split_once(']')?;
    index.parse().ok()
}

#[test]
fn prompt_labels_match_the_original_sdk_debug_spelling() {
    use LevelLabel::*;
    use Rigidity::*;
    for level in [VeryLow, Low, Neutral, High, VeryHigh] {
        assert_eq!(level_label(level), format!("{level:?}"));
    }
    for rigidity in [HardBoundary, CoreValue, Preference] {
        assert_eq!(rigidity_label(rigidity), format!("{rigidity:?}"));
    }
}

#[test]
fn background_errors_keep_the_input_index_including_duplicates() {
    use psynive_core::BackgroundsJson;
    let input = br#"[{"text":"ok"},{"text":"ok"},{"private":"bad"}]"#;
    assert_eq!(
        background_index(&BackgroundsJson::parse(input).unwrap_err()),
        Some(2)
    );
    assert_eq!(
        background_index(&BackgroundsJson::parse(b"{}").unwrap_err()),
        None
    );
}
