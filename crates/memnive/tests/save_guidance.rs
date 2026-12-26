use super::{Agent, adapters, skills};
use serde_json::Value;

#[test]
fn shared_save_guidance_distinguishes_work_and_persona_requests() {
    let instructions = adapters::instructions();
    let files = skills::files(Agent::ClaudeCode);
    let skill = &files
        .iter()
        .find(|(name, _)| name == "memnive-save/SKILL.md")
        .unwrap()
        .1;
    for text in [instructions.as_str(), skill, crate::hook::NUDGE_MESSAGE] {
        assert!(text.contains(save_criteria!()));
        assert!(text.contains("only to work Scopes"));
        assert!(text.contains("persona notes Scope only when the user explicitly asks"));
        assert!(text.contains("changes and withdrawals"));
        assert!(text.contains("without asking"));
    }
}

// Run explicitly when the installed instructions change. Use the same renderer
// as the installer and preserve the rest of the migration fixture byte for byte.
#[test]
#[ignore = "regenerates the installed instruction snapshots"]
fn regenerate_host_instructions() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../test/fixtures/rust-migration/integration-adapters.json"
    );
    let source = std::fs::read_to_string(path).unwrap();
    let fixture: Value = serde_json::from_str(&source).unwrap();
    let old = fixture["cases"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|case| case["result"]["changes"].as_array())
        .flatten()
        .find(|change| change["component"] == "instructions")
        .unwrap()["managedContent"]
        .as_str()
        .unwrap();
    let escaped = |s: &str| {
        serde_json::to_string(s)
            .unwrap()
            .trim_matches('"')
            .to_owned()
    };
    std::fs::write(
        path,
        source.replace(&escaped(old), &escaped(&adapters::instructions())),
    )
    .unwrap();
}
