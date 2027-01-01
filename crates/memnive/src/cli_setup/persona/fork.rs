use super::{Error, Result, cli_ui, confirm, encode_frame, read_json, request, too_large};
use crate::cli_args::ForkArgs;
use serde_json::{Value, json};
use std::path::Path;

const METHOD: &str = "admin.persona.fork";

fn selector(text: &str) -> Value {
    match text {
        "all" | "none" => json!(text),
        _ => Value::Array(text.split(',').map(|id| json!(id.trim())).collect()),
    }
}

pub(super) async fn run(home: &Path, args: ForkArgs) -> Result<Value> {
    let change = args.change;
    if args.allow_global_additional_backgrounds
        && !change.dry_run
        && (args.expected_source_generation.is_none() || args.expected_snapshot_digest.is_none())
    {
        return Err(Error::usage(
            "Review global additions with --dry-run, then supply --yes, --expected-source-generation and --expected-snapshot-digest.",
        ));
    }
    let mut input = json!({
        "sourcePersonaId":args.source, "personaId":args.new_id,
        "seedJson":read_json(&args.seed,"seed")?,
        "notes":selector(&args.notes), "backgrounds":selector(&args.backgrounds),
        "copyIcon":args.copy_icon, "directionPolicy":args.direction_policy, "workBoundary":args.work_boundary,
        "allowGlobalAdditionalBackgrounds":args.allow_global_additional_backgrounds,
        "dryRun":false
    });
    if let Some(path) = args.additional_notes {
        input["additionalNotesJson"] = read_json(&path, "additional notes")?.into();
    }
    if let Some(path) = args.additional_backgrounds {
        input["additionalBackgroundsJson"] = read_json(&path, "additional backgrounds")?.into();
    }
    let pinned = args.expected_source_generation.is_some();
    input["expectedSourceGeneration"] = json!(
        args.expected_source_generation
            .unwrap_or_else(|| uuid::Uuid::nil().to_string())
    );
    input["expectedSnapshotDigest"] = json!(
        args.expected_snapshot_digest
            .unwrap_or_else(|| "0".repeat(64))
    );
    if !memnive_protocol::contract::operation_input(METHOD, &input) {
        return Err(Error::usage(
            "Invalid persona IDs, fork selectors or preview identifiers.",
        ));
    }
    let id = uuid::Uuid::nil();
    encode_frame(&json!({"jsonrpc":"2.0","id":id,"requestId":id,"method":METHOD,"params":input}))
        .map_err(|_| too_large())?;

    // A pinned --yes can replay a completed request even after source deletion.
    // Otherwise release the preview Worker and its locks before prompting.
    if !pinned {
        let mut preview = input.clone();
        let fields = preview.as_object_mut().unwrap();
        fields.remove("expectedSourceGeneration");
        fields.remove("expectedSnapshotDigest");
        preview["dryRun"] = json!(true);
        let mut plan = request(home, METHOD, preview).await?;
        if !change.confirm.json {
            let fields = plan.as_object_mut().expect("fork preview");
            fields.remove("snapshotDigest");
            fields.remove("sourceGeneration");
        }
        plan["warning"] = json!(
            "Values reset to the new seed's initial levels. Forgetting is independent. Delete sensitive copies separately in each persona. Global backgrounds appear in persona export. Enabling embedding later sends background text, including private memnive-user backgrounds, to the configured embedding provider."
        );
        if change.dry_run || plan["creationState"] == "alreadyComplete" {
            plan["outcome"] = json!(if change.dry_run {
                "planned"
            } else {
                "unchanged"
            });
            return Ok(plan);
        }
        if change.confirm.interactive() {
            cli_ui::note("Persona fork preview", &plan)?;
        }
        if !confirm(
            change.confirm,
            "Create this independent persona with the reviewed memories?",
            false,
        )? {
            return Ok(json!({"outcome":"cancelled"}));
        }
        input["expectedSourceGeneration"] = plan["expectedSourceGeneration"].take();
        input["expectedSnapshotDigest"] = plan["expectedSnapshotDigest"].take();
    }
    let mut data = request(home, METHOD, input).await?;
    data["outcome"] = json!(if data["creationState"] == "alreadyComplete" {
        "unchanged"
    } else {
        "applied"
    });
    Ok(data)
}
