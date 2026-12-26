use super::{Change, Error, Result, cli_ui, confirm, persona, read_json, request};
use chrono::Datelike;
use psynive_core::{BackgroundsJson, BeliefScope};
use serde::Deserialize;
use serde_json::{Value, json, value::RawValue};
use std::{fs, io, path::Path};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Template<'a> {
    format_version: u32,
    kind: String,
    #[serde(borrow)]
    seed: &'a RawValue,
    #[serde(borrow)]
    backgrounds: &'a RawValue,
}

pub(super) fn create_input(id: &str, path: &Path) -> Result<Value> {
    let source = read_json(path, "persona template")?;
    let invalid = || {
        Error::usage(
            "Invalid persona template. Expected formatVersion 1, kind seed, a seed object and an array of shared backgrounds without partner_id.",
        )
    };
    let template: Template<'_> = serde_json::from_str(&source).map_err(|_| invalid())?;
    // Serde also accepts positional arrays for structs. Require JSON objects.
    if !source.trim_start().starts_with('{')
        || template.format_version != 1
        || template.kind != "seed"
        || !template.seed.get().starts_with('{')
    {
        return Err(invalid());
    }

    // Keep the original JSON through both SDK parsers. Converting to Value
    // before validation would silently drop duplicate keys, including in voice.
    let backgrounds = template.backgrounds.get();
    let parsed = BackgroundsJson::parse(backgrounds.as_bytes()).map_err(|_| invalid())?;
    if parsed
        .backgrounds
        .iter()
        .any(|b| b.scope != BeliefScope::Global)
    {
        return Err(invalid());
    }
    // The SDK accepts sub-millisecond precision and truncates it. Check every
    // original entry, including those deduplicated by the SDK.
    drop(parsed);
    let entries: Vec<Value> = serde_json::from_str(backgrounds).map_err(|_| invalid())?;
    for entry in entries {
        if entry.get("partner_id").is_some() {
            return Err(invalid());
        }
        if let Some(time) = entry["occurred_at"].as_str() {
            let date = chrono::DateTime::parse_from_rfc3339(time).map_err(|_| invalid())?;
            // A leap second or an offset crossing into year 10000 cannot
            // round-trip through the SDK's Unix milliseconds and UTC RFC 3339.
            if date.to_utc().year() > 9999
                || date.timestamp_subsec_nanos() >= 1_000_000_000
                || time.split_once('.').is_some_and(|(_, fraction)| {
                    fraction
                        .bytes()
                        .take_while(u8::is_ascii_digit)
                        .skip(3)
                        .any(|digit| digit != b'0')
                })
            {
                return Err(Error::usage(
                    "Background times must be representable in UTC RFC 3339 with millisecond precision.",
                ));
            }
        }
    }
    Ok(
        json!({"personaId":id,"seedJson":template.seed.get(),"backgroundsJson":backgrounds,"dryRun":false}),
    )
}

pub(super) async fn export(home: &Path, id: &str, output: &Path, change: Change) -> Result<Value> {
    let exists = || Error::usage("The output path already exists. Choose a new file.");
    match fs::symlink_metadata(output) {
        Ok(_) => return Err(exists()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    if let Some(parent) = output.parent().filter(|p| !p.as_os_str().is_empty())
        && !parent.is_dir()
    {
        return Err(Error::usage("Choose an existing output directory."));
    }
    let reply = request(home, "admin.persona.export", json!({"personaId":id})).await?;
    // Only the file may receive the template. Never pass the RPC reply to the UI.
    let data = json!({
        "output":output.display().to_string(),
        "backgroundCount":reply["backgroundCount"],
        "totalBytes":reply["totalBytes"]
    });
    if change.dry_run {
        return Ok(data);
    }
    if change.confirm.interactive() {
        cli_ui::note("Persona export", &data)?;
    }
    if !confirm(
        change.confirm,
        "Export this template? It includes only the seed and shared backgrounds. Any private text copied there is written verbatim. Partner-specific backgrounds, conversations and learned beliefs are excluded. Background order and timestamps are normalized. Only the owner can read and write the file. Export may fail on non-POSIX filesystems that cannot enforce these permissions.",
        false,
    )? {
        return Ok(json!({"outcome":"cancelled"}));
    }
    let template = reply["templateJson"]
        .as_str()
        .ok_or_else(|| Error::state("Missing persona template."))?;
    persona::write_template(output, template.as_bytes()).map_err(|e| {
        if e.kind() == io::ErrorKind::AlreadyExists {
            exists()
        } else {
            e.into()
        }
    })?;
    Ok(data)
}
