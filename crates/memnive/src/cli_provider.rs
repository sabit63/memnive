use super::{
    cli_admin,
    cli_args::{
        Confirm, KeyInput, Output, ProviderAdd, ProviderRegistration, ProviderSettings,
        ProviderUpdate, admin::Input,
    },
    cli_setup::{self, Error, Result, ask, request},
    cli_ui,
};
use memnive_core::GenerationModel;
use serde_json::{Map, Value, json};
use std::{
    collections::HashMap,
    io::{self, IsTerminal, Read},
    path::Path,
};

const MODELS: [GenerationModel; 2] = [GenerationModel::Gpt6Luna, GenerationModel::ClaudeHaiku55];
const ADD: &str = "provider add";
const SELECT: &str = "admin.provider.select";
const UPDATE: &str = "admin.provider.update";
pub(super) const LEARNING_NOTICE: &str = "Conversations and thoughts for personas with learning enabled will also be sent to the new generation provider.";
pub(super) const EMBEDDING_NOTICE: &str = "Background texts and every message for personas with embedding enabled will also be sent to the new Vector provider.";
const MAX_KEY_BYTES: usize = 16_384;

impl KeyInput {
    fn read(&self) -> Result<Option<String>> {
        if self.api_key_prompt {
            if !io::stdin().is_terminal() || !io::stderr().is_terminal() {
                return Err(Error::usage(
                    "Use --api-key-stdin for non-interactive input.",
                ));
            }
            let key = cliclack::password("API key to save").interact()?;
            validate_key(key).map(Some)
        } else if self.api_key_stdin {
            if io::stdin().is_terminal() {
                return Err(Error::usage(
                    "Use --api-key-prompt for masked terminal input.",
                ));
            }
            read_key_line(io::stdin()).map(Some)
        } else {
            Ok(None)
        }
    }
}

fn read_key_line(reader: impl Read) -> Result<String> {
    // Allow a trailing CRLF and read one extra byte to detect overflow.
    let mut key = String::new();
    reader
        .take(MAX_KEY_BYTES as u64 + 3)
        .read_to_string(&mut key)
        .map_err(|_| Error::usage("Cannot read API key."))?;
    if key.ends_with('\n') {
        key.pop();
        if key.ends_with('\r') {
            key.pop();
        }
    }
    validate_key(key)
}

fn validate_key(key: String) -> Result<String> {
    if key.is_empty() || key.len() > MAX_KEY_BYTES || !key.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(Error::usage(format!(
            "Supply one API key (1-{MAX_KEY_BYTES} visible ASCII characters, no spaces).",
        )));
    }
    Ok(key)
}

pub(super) fn attach_states(page: &mut Value, credentials: &Value) {
    let states: HashMap<_, _> = credentials["providers"]
        .as_array()
        .expect("validated credentials")
        .iter()
        .map(|row| (&row["providerId"], &row["credentialState"]))
        .collect();
    for item in page["items"]
        .as_array_mut()
        .expect("validated provider page")
    {
        item["credentialState"] = states
            .get(&item["providerId"])
            .map_or_else(|| json!("none"), |&state| state.clone());
    }
}

pub(super) async fn update(home: &Path, args: ProviderUpdate) -> u8 {
    let mode = args.change.confirm;
    cli_setup::finish("provider update", mode, update_provider(home, args).await)
}

async fn update_input(
    id: &str,
    changes: Map<String, Value>,
    key: &KeyChange,
    mut worker: impl AsyncFnMut(&'static str, Value) -> Result<Value>,
) -> Result<(Value, bool)> {
    // Read the revision before the first page so a concurrent edit invalidates the merge.
    let revision = worker("admin.config.get", json!({"key":"revision"})).await?;
    let mut query = json!({"limit":100});
    let (mut input, selected) = loop {
        let mut page = worker("admin.provider.list", query).await?;
        if let Some(item) = page["items"]
            .as_array_mut()
            .expect("validated provider page")
            .iter_mut()
            .find(|item| item["providerId"] == id)
        {
            break (
                item.take(),
                page["selection"]["generation"] == id || page["selection"]["vector"] == id,
            );
        }
        let Some(cursor) = page.get("nextCursor") else {
            return Err(Error::usage(
                "Unknown provider ID. Run memnive provider ls.",
            ));
        };
        query = json!({"limit":100,"cursor":cursor});
    };
    let changed = memnive::provider_credentials::credential_destination_changed(&input, &changes);
    let notify = selected
        && (changed
            || (input["kind"] == "http_embedding"
                && ["endpoint", "modelId"].iter().any(|&field| {
                    changes
                        .get(field)
                        .is_some_and(|value| *value != input[field])
                })));
    let fields = input.as_object_mut().expect("validated provider");
    for field in ["state", "observation", "createdAt"] {
        fields.remove(field);
    }
    fields.extend(changes);
    input["expectedConfigRevision"] = revision["value"].clone();
    if !memnive_protocol::contract::operation_input(UPDATE, &input) {
        return Err(Error::usage(
            "Invalid settings for this provider kind. Run memnive provider update --help.",
        ));
    }
    // A preview must not promise to keep a key the Worker would refuse to reuse.
    if changed && matches!(key, KeyChange::Keep) {
        let credentials = worker("admin.provider.credentials", json!({})).await?;
        if credentials["providers"]
            .as_array()
            .expect("validated credentials")
            .iter()
            .any(|row| row["providerId"] == id && row["credentialState"] == "saved")
        {
            return Err(Error::usage(
                "The destination changed. Supply --api-key-prompt, --api-key-stdin or --remove-api-key.",
            ));
        }
    }
    Ok((input, notify))
}

enum KeyChange {
    Keep,
    Save(String),
    Remove,
}

impl KeyChange {
    fn action(&self) -> &'static str {
        match self {
            Self::Keep => "keep",
            Self::Save(_) => "save",
            Self::Remove => "remove",
        }
    }

    fn apply(self, input: &mut Value) {
        match self {
            Self::Keep => (),
            Self::Save(key) => input["apiKey"] = Value::String(key),
            Self::Remove => input["apiKey"] = Value::Null,
        }
    }
}

async fn update_provider(home: &Path, args: ProviderUpdate) -> Result<Value> {
    let mut changes = Map::new();
    apply_settings(&mut changes, args.settings)?;
    let key = if args.remove_api_key {
        KeyChange::Remove
    } else {
        args.key.read()?.map_or(KeyChange::Keep, KeyChange::Save)
    };
    if changes.is_empty() && matches!(key, KeyChange::Keep) {
        return Err(Error::usage(
            "Specify at least one setting or API key change.",
        ));
    }
    let mode = args.change.confirm;
    let plan = (args.change.dry_run || mode.interactive()).then(|| {
        json!({"status":"planned","providerId":args.id,"changes":changes,"savedKey":key.action()})
    });
    let (mut input, destination_changed) =
        update_input(&args.id, changes, &key, async |method, input| {
            request(home, method, input, None).await
        })
        .await?;
    if let Some(plan) = plan {
        if args.change.dry_run {
            return Ok(plan);
        }
        eprintln!("{}", cli_admin::format_data(&plan, ""));
        if matches!(key, KeyChange::Save(_)) {
            eprintln!("The supplied API key will be saved locally in plaintext.");
        }
        if destination_changed {
            let notice = if input["kind"] == "http_embedding" {
                EMBEDDING_NOTICE
            } else {
                LEARNING_NOTICE
            };
            eprintln!("{notice}");
        }
        if input["kind"] == "http_embedding" {
            eprintln!(
                "Changing the selected Vector target removes previous Vectors. Check the endpoint before sending credentials."
            );
        }
    }
    if !cli_setup::confirm(mode, "Update this provider?", false)? {
        return Ok(json!({"outcome":"cancelled"}));
    }
    key.apply(&mut input);
    request(home, UPDATE, input, None).await
}

pub(super) async fn add(home: &Path, args: ProviderAdd) -> u8 {
    let mode = args.change.confirm;
    match configure(home, args, mode).await {
        Ok(status) => status,
        Err(error) => cli_setup::finish(ADD, mode, Err(error)),
    }
}

async fn configure(home: &Path, mut args: ProviderAdd, mode: Confirm) -> Result<u8> {
    cli_ui::start(ADD, mode)?;
    let interactive = mode.interactive();
    let kind = if args.kind.generation {
        "generation"
    } else if args.kind.vector {
        "http_embedding"
    } else if interactive {
        cli_ui::select(
            "Provider kind",
            &[
                ("generation", "Generation".into(), String::new()),
                (
                    "http_embedding",
                    "HTTP Embedding (Vector)".into(),
                    String::new(),
                ),
            ],
            None,
        )?
    } else {
        return Err(Error::usage("Specify --generation or --vector."));
    };
    if interactive {
        registration_wizard(&mut args.registration, kind, args.key.api_key_prompt)?;
    }
    let mut input = registration_input(args.registration, kind)?;
    let key = args.key.read()?;
    if args.change.dry_run {
        return Ok(cli_setup::finish(
            ADD,
            mode,
            Ok(json!({"status":"planned","provider":input,"saveApiKey":key.is_some()})),
        ));
    }
    let summary = interactive.then(|| {
        let mut lines = registration_summary(&input);
        if key.is_some() {
            lines.push("Save the supplied API key locally in plaintext.".into());
        }
        lines
    });
    if let Some(lines) = &summary {
        cli_ui::note_lines("Provider registration", lines)?;
    }
    if !cli_setup::confirm(mode, "Register this provider?", true)? {
        return Ok(cli_setup::finish(
            ADD,
            mode,
            Ok(json!({"outcome":"cancelled"})),
        ));
    }
    if let Some(key) = key {
        input["apiKey"] = Value::String(key);
    }
    let worker = async |method, input| request(home, method, input, None).await;
    let (provider, warnings) = register(input, worker).await?;
    let Some(lines) = summary else {
        return Ok(cli_setup::finish_with_warnings(
            ADD,
            mode,
            Ok(provider),
            warnings,
        ));
    };
    cli_ui::note_lines("Registered provider", &lines)?;
    if !warnings.is_empty() {
        cli_ui::note("Issues", &Value::Array(warnings))?;
    }
    let (capability, permission) = if kind == "generation" {
        ("generation", "--allow-generation")
    } else {
        ("vector", "--allow-embedding")
    };
    cli_ui::info(&format!(
        "Scopes use this provider only when allowed: memnive admin scope update <scope> {permission} true"
    ))?;
    let id = provider["providerId"]
        .as_str()
        .expect("validated provider ID");
    let quoted = cli_ui::shell_quote(&cli_admin::text(id));
    let label = if capability == "vector" {
        "Vector"
    } else {
        capability
    };
    let next = match select_provider(&json!({(capability):id}), false, worker, |preview| {
        let previous = preview["previous"][capability].as_str().unwrap_or("none");
        let next = preview["selection"][capability].as_str().unwrap_or("none");
        cli_ui::note_lines(
            "Provider selection preview",
            &[format!("{label}: {previous} → {next}")],
        )?;
        if capability == "generation" {
            cli_ui::warning(LEARNING_NOTICE)?;
        }
        if capability == "vector" {
            cli_ui::warning(EMBEDDING_NOTICE)?;
        }
        if capability == "vector" && !preview["previous"]["vector"].is_null() {
            cli_ui::warning("Changing the Vector target removes its previous Vectors.")?;
        }
        cli_setup::confirm(
            mode,
            &format!("Select {id} for {label} and run a connection test?"),
            false,
        )
    })
    .await?
    {
        Some(result) if result["status"] == "already_selected" => {
            cli_ui::info("Provider is already selected.")?;
            format!("memnive provider test {quoted}")
        }
        None => format!("memnive provider select --{capability} {quoted}"),
        Some(_) => {
            cliclack::outro(format!(
                "Selected {}. Running the connection test.",
                cli_admin::text(id)
            ))?;
            return Ok(cli_admin::run(cli_admin::invocation::provider_test(
                home,
                Some(id.into()),
                Input {
                    input: None,
                    output: Output { json: false },
                },
            ))
            .await);
        }
    };
    cliclack::outro(format!("Done. Next: {next}"))?;
    Ok(0)
}

async fn register(
    input: Value,
    mut worker: impl AsyncFnMut(&'static str, Value) -> Result<Value>,
) -> Result<(Value, Vec<Value>)> {
    let saved = input.get("apiKey").is_some();
    let custom_name = input["credential"]["variableName"]
        .as_str()
        .map(str::to_owned);
    let provider = worker("admin.provider.add", input).await?;
    if saved {
        return Ok((provider, Vec::new()));
    }
    let name = custom_name
        .as_deref()
        .or_else(|| default_env(provider["model"].as_str()));
    let mut warnings = Vec::new();
    if let Some(name) = name {
        match worker(
            "admin.provider.credential.check",
            json!({"kind":"environment","variableName":name}),
        ).await {
            Ok(result) if result["state"] == "missing" => warnings.push(json!({
                "severity":"warning", "code":"CREDENTIAL_MISSING", "category":"FAILED_PRECONDITION",
                "message":format!("The Worker cannot read {name}. Set it in your shell and run memnive worker restart, which restarts the Worker with this command's environment.")
            })),
            Ok(_) => (),
            Err(_) => warnings.push(json!({
                "severity":"warning", "code":"CREDENTIAL_CHECK_UNAVAILABLE", "category":"INTERNAL",
                "message":format!("The provider was registered, but the Worker could not confirm whether {name} is available.")
            })),
        }
    }
    Ok((provider, warnings))
}

async fn selection_preview(
    changes: &Value,
    mut worker: impl AsyncFnMut(&'static str, Value) -> Result<Value>,
) -> Result<Value> {
    let revision = worker("admin.config.get", json!({"key":"revision"})).await?;
    let current = worker("admin.provider.list", json!({"limit":1})).await?;
    let mut input = json!({"mode":"preview","expectedConfigRevision":revision["value"]});
    for capability in ["generation", "vector"] {
        input[capability] = changes
            .get(capability)
            .unwrap_or(&current["selection"][capability])
            .clone();
    }
    worker(SELECT, input).await
}

fn selection_apply(preview: &Value) -> Value {
    json!({
        "mode":"apply",
        "generation":preview["selection"]["generation"],
        "vector":preview["selection"]["vector"],
        "expectedConfigRevision":preview["configRevision"],
        "confirmedPlanHash":preview["previewPlanHash"],
    })
}

pub(super) async fn select_provider(
    changes: &Value,
    dry_run: bool,
    mut worker: impl AsyncFnMut(&'static str, Value) -> Result<Value>,
    confirm: impl FnOnce(&Value) -> Result<bool>,
) -> Result<Option<Value>> {
    let mut preview = selection_preview(changes, &mut worker).await?;
    if preview["previous"] == preview["selection"] {
        preview["status"] = json!("already_selected");
        return Ok(Some(preview));
    }
    if dry_run {
        return Ok(Some(preview));
    }
    if !confirm(&preview)? {
        return Ok(None);
    }
    worker(SELECT, selection_apply(&preview)).await.map(Some)
}

pub(super) fn registration_input(args: ProviderRegistration, kind: &str) -> Result<Value> {
    let mut input = Map::new();
    input.insert("kind".into(), json!(kind));
    if let Some(id) = args.provider_id {
        input.insert("providerId".into(), Value::String(id));
    }
    apply_settings(&mut input, args.settings)?;
    validate_registration(Value::Object(input), kind)
}

fn apply_settings(input: &mut Map<String, Value>, args: ProviderSettings) -> Result<()> {
    for (field, value) in [
        ("model", args.model),
        ("modelId", args.model_id),
        ("endpoint", args.endpoint),
    ] {
        if let Some(value) = value {
            input.insert(field.into(), Value::String(value));
        }
    }
    for (field, value) in [
        ("dimensions", args.dimensions),
        ("maxChars", args.max_chars),
        ("textsPerCall", args.texts_per_call),
        ("timeoutSeconds", args.timeout_seconds),
    ] {
        if let Some(value) = value {
            let value = value
                .parse::<u64>()
                .map_err(|_| Error::usage(format!("{field} must be an integer.")))?;
            input.insert(field.into(), value.into());
        }
    }
    for (field, flag, value) in [
        ("minSimilarity", "--min-similarity", args.min_similarity),
        (
            "entityMinSimilarity",
            "--entity-min-similarity",
            args.entity_min_similarity,
        ),
    ] {
        if let Some(value) = value {
            let value = value
                .parse::<f64>()
                .map_err(|_| Error::usage(format!("{flag} must be a number.")))?;
            input.insert(field.into(), value.into());
        }
    }
    if let Some(name) = args.credential_env {
        input.insert(
            "credential".into(),
            json!({"kind":"environment","variableName":name}),
        );
    }
    Ok(())
}

fn validate_registration(input: Value, kind: &str) -> Result<Value> {
    if !memnive_protocol::contract::operation_input("admin.provider.add", &input) {
        return Err(Error::usage(if kind == "generation" {
            match (input.get("providerId"), input.get("model")) {
                (None, None) => "Specify --provider-id and --model for the generation provider.",
                (None, Some(_)) => "Specify --provider-id for the generation provider.",
                (Some(_), None) => "Specify --model for the generation provider.",
                (Some(_), Some(_)) => "Invalid generation provider settings.",
            }
        } else {
            "Specify --provider-id, --endpoint, --model-id, --dimensions and --max-chars for the HTTP Embedding provider."
        }));
    }
    Ok(input)
}

fn default_env(model: Option<&str>) -> Option<&'static str> {
    MODELS
        .into_iter()
        .find(|m| Some(m.model_id()) == model)
        .map(GenerationModel::default_api_key_env)
}

fn registration_summary(input: &Value) -> Vec<String> {
    let mut lines = Vec::new();
    for (key, label) in [
        ("providerId", "Provider ID"),
        ("kind", "Kind"),
        ("model", "Model"),
        ("modelId", "Model ID"),
        ("endpoint", "Endpoint"),
        ("dimensions", "Dimensions"),
        ("maxChars", "Max characters"),
        ("textsPerCall", "Texts per call"),
        ("timeoutSeconds", "Timeout seconds"),
        ("minSimilarity", "Minimum similarity"),
        ("entityMinSimilarity", "Entity minimum similarity"),
    ] {
        if let Some(value) = input.get(key) {
            lines.push(format!("{label}: {}", cli_admin::format_data(value, "")));
        }
    }
    if let Some(name) = input["credential"]["variableName"]
        .as_str()
        .or_else(|| default_env(input["model"].as_str()))
    {
        lines.push(format!("API key environment variable: {name}"));
    }
    lines
}

fn registration_wizard(
    registration: &mut ProviderRegistration,
    kind: &str,
    saving_key: bool,
) -> Result<()> {
    let options = &mut registration.settings;
    if kind == "generation" && options.model.is_none() {
        let models = MODELS.map(GenerationModel::model_id);
        options.model = Some(ask("Generation model", Some(models[0]), &models)?);
    }
    let default_id = options.model.clone().unwrap_or_else(|| "embedding".into());
    if registration.provider_id.is_none() {
        registration.provider_id = Some(ask("Provider ID", Some(&default_id), &[])?);
    }
    if kind == "http_embedding" {
        for (field, prompt, default, numeric) in [
            (
                &mut options.endpoint,
                "HTTP Embedding endpoint (e.g. http://127.0.0.1:8000/v1/embeddings)",
                None,
                false,
            ),
            (&mut options.model_id, "Embedding model ID", None, false),
            (&mut options.dimensions, "Vector dimensions", None, true),
            (
                &mut options.max_chars,
                "Maximum characters per Embedding input",
                Some("1500"),
                true,
            ),
        ] {
            while field.is_none() {
                let value = ask(prompt, default, &[])?;
                let error = if numeric && !value.parse::<u64>().is_ok_and(|n| n > 0) {
                    "Enter a positive integer."
                } else if value.is_empty() {
                    "This field cannot be empty."
                } else {
                    *field = Some(value);
                    break;
                };
                if cli_ui::enabled() {
                    cli_ui::warning(error)?;
                } else {
                    eprintln!("{error}");
                }
            }
        }
    }
    if !saving_key && options.credential_env.is_none() {
        let (prompt, default) = if kind == "generation" {
            (
                "API key environment variable",
                default_env(options.model.as_deref()),
            )
        } else {
            ("API key environment variable (empty for none)", None)
        };
        let name = ask(prompt, default, &[])?;
        if !name.is_empty() && Some(name.as_str()) != default {
            options.credential_env = Some(name);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn key_input_accepts_one_line_with_an_optional_line_ending() {
        let key = "x".repeat(MAX_KEY_BYTES);
        for ending in ["", "\n", "\r\n"] {
            assert_eq!(
                read_key_line(format!("{key}{ending}").as_bytes()).unwrap(),
                key
            );
        }
        for invalid in [
            "",
            "\r\n",
            "a b",
            "a\rb",
            "a\nb",
            "a\n\n",
            "あ",
            &format!("{key}x"),
        ] {
            assert!(read_key_line(invalid.as_bytes()).is_err());
        }
    }

    #[tokio::test]
    async fn persona_embedding_notice_follows_the_selected_vector_provider() {
        for selected in [true, false] {
            let changes = Map::from_iter([("modelId".into(), json!("new-model"))]);
            let (_, notify) = update_input(
                "target",
                changes,
                &KeyChange::Keep,
                async |method, _| match method {
                    "admin.config.get" => Ok(json!({"value":7})),
                    "admin.provider.list" => Ok(json!({
                        "selection":{"vector":selected.then_some("target")},
                        "items":[{"providerId":"target","kind":"http_embedding",
                            "endpoint":"http://127.0.0.1:40321/v1","modelId":"old-model",
                            "dimensions":2,"maxChars":40,"minSimilarity":0.8}]
                    })),
                    _ => panic!("unexpected {method}"),
                },
            )
            .await
            .unwrap();
            assert_eq!(notify, selected);
        }
    }

    #[tokio::test]
    async fn update_merges_a_later_page_with_the_revision_from_before_listing() {
        let mut calls = Vec::new();
        let changes = Map::from_iter([("model".into(), json!("claude-haiku-5-5"))]);
        let (input, changed) = update_input("target", changes, &KeyChange::Keep, async |method, query| {
            calls.push(method);
            match method {
                "admin.config.get" => Ok(json!({"value":7})),
                "admin.provider.credentials" => Ok(json!({"providers":[]})),
                "admin.provider.list" if query.get("cursor").is_none() => {
                    Ok(json!({"items":[{"providerId":"first"}],"nextCursor":"next"}))
                }
                "admin.provider.list" => {
                    assert_eq!(query["cursor"], "next");
                    Ok(json!({"selection":{"generation":"target"},"items":[{
                        "providerId":"target","kind":"generation","model":"gpt-6-luna",
                        "state":"ready","observation":{"state":"ok"},"createdAt":"2026-01-01T00:00:00Z"
                    }]}))
                }
                _ => panic!("unexpected {method}"),
            }
        }).await.unwrap();
        assert!(changed);
        assert_eq!(
            calls,
            [
                "admin.config.get",
                "admin.provider.list",
                "admin.provider.list",
                "admin.provider.credentials"
            ]
        );
        assert_eq!(
            input,
            json!({
                "providerId":"target","kind":"generation","model":"claude-haiku-5-5",
                "expectedConfigRevision":7
            })
        );
    }

    #[tokio::test]
    async fn registration_checks_the_workers_credential_and_preserves_success() {
        for (input, name, state) in [
            (
                json!({"kind":"generation","model":"gpt-6-luna"}),
                Some("OPENAI_API_KEY"),
                "missing",
            ),
            (
                json!({"kind":"generation","model":"claude-haiku-5-5"}),
                Some("ANTHROPIC_API_KEY"),
                "available",
            ),
            (
                json!({"kind":"generation","model":"gpt-6-luna","credential":{"kind":"environment","variableName":"CUSTOM_KEY"}}),
                Some("CUSTOM_KEY"),
                "available",
            ),
            (
                json!({"kind":"http_embedding","credential":{"kind":"environment","variableName":"VECTOR_KEY"}}),
                Some("VECTOR_KEY"),
                "missing",
            ),
            (json!({"kind":"http_embedding"}), None, ""),
        ] {
            let mut calls = Vec::new();
            let mut registered = input.clone();
            registered.as_object_mut().unwrap().remove("credential");
            registered["providerId"] = json!("fixture");
            let (provider, issues) = register(input.clone(), async |method, payload| {
                calls.push(method);
                match method {
                    "admin.provider.add" => {
                        assert_eq!(payload, input);
                        Ok(registered.clone())
                    }
                    "admin.provider.credential.check" => {
                        assert_eq!(
                            payload,
                            json!({"kind":"environment","variableName":name.unwrap()})
                        );
                        Ok(json!({"state":state}))
                    }
                    _ => panic!("unexpected {method}"),
                }
            })
            .await
            .unwrap();
            assert_eq!(provider, registered);
            if let Some(name) = name {
                assert_eq!(
                    calls,
                    ["admin.provider.add", "admin.provider.credential.check"]
                );
                if state == "missing" {
                    assert_eq!(issues.len(), 1);
                    assert_eq!(issues[0]["severity"], "warning");
                    assert_eq!(issues[0]["code"], "CREDENTIAL_MISSING");
                    let message = issues[0]["message"].as_str().unwrap();
                    assert!(message.contains(name) && message.contains("memnive worker restart"));
                    continue;
                }
            } else {
                assert_eq!(calls, ["admin.provider.add"]);
            }
            assert!(issues.is_empty());
        }
    }

    #[tokio::test]
    async fn an_unavailable_worker_after_registration_keeps_the_registered_provider() {
        let provider = json!({"providerId":"fixture","model":"gpt-6-luna","kind":"generation"});
        let (data, issues) = register(provider.clone(), async |method, _| match method {
            "admin.provider.add" => Ok(provider.clone()),
            "admin.provider.credential.check" => {
                Err(std::io::Error::other("connection closed").into())
            }
            _ => panic!("unexpected {method}"),
        })
        .await
        .unwrap();
        assert_eq!(data, provider);
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0]["severity"], "warning");
        assert_eq!(issues[0]["code"], "CREDENTIAL_CHECK_UNAVAILABLE");
    }

    #[tokio::test]
    async fn offer_applies_only_the_confirmed_preview() {
        for (capability, response) in [
            ("vector", Some(true)),
            ("generation", Some(false)),
            ("generation", None),
        ] {
            let id = "new-provider";
            let mut previous = json!({"generation":"gen","vector":"vec"});
            if response.is_none() {
                previous[capability] = json!(id);
            }
            let mut selection = previous.clone();
            selection[capability] = json!(id);
            let preview = json!({
                "previous":previous,"selection":selection,"configRevision":7,"previewPlanHash":"worker-plan",
                "status":"planned"
            });
            let mut calls = Vec::new();
            let asked = Cell::new(false);
            let applied = Cell::new(false);
            let worker = async |method: &'static str, payload: Value| {
                calls.push(method);
                match method {
                    "admin.config.get" => {
                        assert_eq!(payload, json!({"key":"revision"}));
                        Ok(json!({"value":7}))
                    }
                    "admin.provider.list" => {
                        assert_eq!(payload, json!({"limit":1}));
                        Ok(json!({"selection":previous}))
                    }
                    SELECT if payload["mode"] == "preview" => {
                        assert_eq!(
                            payload,
                            json!({
                                "mode":"preview","expectedConfigRevision":7,
                                "generation":selection["generation"],"vector":selection["vector"]
                            })
                        );
                        Ok(preview.clone())
                    }
                    SELECT => {
                        assert!(asked.get());
                        assert_eq!(response, Some(true));
                        assert_eq!(
                            payload,
                            json!({
                                "mode":"apply","expectedConfigRevision":7,"confirmedPlanHash":"worker-plan",
                                "generation":selection["generation"],"vector":selection["vector"]
                            })
                        );
                        applied.set(true);
                        Ok(json!({"status":"applied"}))
                    }
                    _ => panic!("unexpected {method}"),
                }
            };
            let confirm = |shown: &Value| {
                assert_eq!(shown, &preview);
                asked.set(true);
                Ok(response.expect("already-selected providers skip the prompt"))
            };
            let offer = select_provider(&json!({(capability):id}), false, worker, confirm)
                .await
                .unwrap();
            let accepted = response == Some(true);
            let mut expected_calls = vec!["admin.config.get", "admin.provider.list", SELECT];
            if accepted {
                expected_calls.push(SELECT);
            }
            assert_eq!(calls, expected_calls);
            assert_eq!(asked.get(), response.is_some());
            assert_eq!(applied.get(), accepted);
            assert_eq!(
                offer.as_ref().and_then(|v| v["status"].as_str()),
                match response {
                    None => Some("already_selected"),
                    Some(false) => None,
                    Some(true) => Some("applied"),
                }
            );
        }
    }
}
