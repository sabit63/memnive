//! Provider edits change only the revision in config. The catalog rename is
//! the commit point, so recovery never needs to store another copy of a key.
use super::{Registry, Result, RuntimeError, revision};
use crate::platform::{
    self,
    config::{self, Config},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs,
    io::{self, Read},
    path::Path,
};

const JOURNAL: &str = "provider-update.v1.json";

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Recovery {
    None,
    RolledBack,
    Forward(i64),
    Quarantined,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct Update {
    catalog_before: i64,
    config_after: i64,
    config_digest: String,
}

fn invalid() -> RuntimeError {
    RuntimeError::Internal("PROVIDER_UPDATE_INCOMPLETE")
}

fn digest(config: &Config) -> String {
    crate::encoding::sha256_hex(crate::canonical::canonical_bytes(&config.value()))
}

impl Update {
    pub(crate) fn begin(root: &Path, document: &Value, next: &Config) -> Result<()> {
        let update = Self {
            catalog_before: revision(document).ok_or_else(invalid)?,
            config_after: next.revision,
            config_digest: digest(next),
        };
        let bytes = serde_json::to_vec(&update).map_err(|_| invalid())?;
        config::write_secure(&root.join(JOURNAL), &bytes)?;
        Ok(())
    }

    pub(crate) fn finish(root: &Path) -> Result<()> {
        fs::remove_file(root.join(JOURNAL))?;
        platform::sync_directory(root)?;
        Ok(())
    }

    // Run under the Worker lease, before any other config or catalog mutation.
    pub(crate) fn recover(root: &Path) -> Result<Recovery> {
        let file = match platform::read_private_file(&root.join(JOURNAL)) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Recovery::None),
            Err(e) => return Err(e.into()),
        };
        let mut bytes = Vec::new();
        file.take(1025).read_to_end(&mut bytes)?;
        let path = root.join("config.json");
        let mut config = config::read_optional(&path)
            .map_err(|_| invalid())?
            .unwrap_or_default();
        let Ok(update) = serde_json::from_slice::<Self>(&bytes) else {
            return Self::quarantine(root, config, "PROVIDER_UPDATE_INVALID");
        };
        if bytes.len() > 1024
            || !(1..=config::MAX_REVISION).contains(&update.config_after)
            || !(0..config::MAX_REVISION).contains(&update.catalog_before)
        {
            return Self::quarantine(root, config, "PROVIDER_UPDATE_INVALID");
        }
        let catalog = Registry::new(&root.join("providers.v1.json")).read()?;
        let current = revision(&catalog).ok_or_else(invalid)?;
        let before = config.revision;
        config.revision = update.config_after;
        let outcome = match (
            current - update.catalog_before,
            update.config_after - before,
        ) {
            (0, 1) if digest(&config) == update.config_digest => Recovery::RolledBack,
            (1, delta @ (0 | 1)) if digest(&config) == update.config_digest => {
                if delta == 1 {
                    config::prepare_save(&path, &config)
                        .and_then(config::PreparedConfig::commit)
                        .map_err(|_| invalid())?;
                }
                Recovery::Forward(config.revision)
            }
            _ => {
                config.revision = before.max(update.config_after);
                return Self::quarantine(root, config, "PROVIDER_UPDATE_MISMATCH");
            }
        };
        // A prior rename may have succeeded even if its directory sync failed.
        platform::sync_directory(root)?;
        Self::finish(root)?;
        Ok(outcome)
    }

    fn quarantine(root: &Path, mut config: Config, code: &str) -> Result<Recovery> {
        // Preserve manual edits. Fence off stale writers durably before removing
        // the recovery gate, even if the catalog was published by another version.
        config.revision = (config.revision + 1).min(config::MAX_REVISION);
        config::prepare_save(&root.join("config.json"), &config)
            .and_then(config::PreparedConfig::commit)
            .map_err(|_| invalid())?;
        let backup = format!("{JOURNAL}.{}.corrupt", uuid::Uuid::new_v4());
        fs::rename(root.join(JOURNAL), root.join(backup))?;
        let _ = crate::worker_logs::append(
            &root.join("logs"),
            "warning",
            code,
            "Set aside an inconsistent Provider update journal and preserved the current settings.",
            None,
        );
        platform::sync_directory(root)?;
        Ok(Recovery::Quarantined)
    }
}
