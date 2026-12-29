use super::{
    cli_admin,
    cli_args::{Config, ConfigKey},
};
use serde_json::{Value, json};
use std::path::Path;

pub(super) async fn run(home: &Path, config: Config) -> u8 {
    cli_admin::run(cli_admin::invocation::config(home, config.action)).await
}

pub(super) fn config_patch(
    key: ConfigKey,
    value: &str,
) -> std::result::Result<Value, &'static str> {
    match key {
        ConfigKey::PersonaFullContextInterval => value
            .parse::<u32>()
            .map(|interval| json!({"personaFullContextInterval":interval}))
            .map_err(|_| "personaFullContextInterval must be an integer from 0 to 4294967295."),
        ConfigKey::WaitHours => value
            .parse::<u64>()
            .map(|hours| json!({"waitHours":hours}))
            .map_err(|_| "waitHours must be a nonnegative integer."),
        // The Worker checks the range against its configuration schema.
        ConfigKey::GenerationConcurrency => value
            .parse::<u64>()
            .map(|concurrency| json!({"generationConcurrency":concurrency}))
            .map_err(|_| "generationConcurrency must be an integer from 1 to 8."),
        ConfigKey::QueryVectorCache => value
            .parse::<bool>()
            .map(|enabled| json!({"queryVectorCache":enabled}))
            .map_err(|_| "queryVectorCache must be true or false."),
    }
}
