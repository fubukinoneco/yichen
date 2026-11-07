//! Signed whole-program acquisition. Activation remains owned by the existing maintenance transaction.
use std::path::Path;
use serde::{Deserialize, Serialize};
use crate::{MaintenanceResult, managed::ManagedContext};

pub mod github;
pub mod package;

pub const CONFIG_FILE: &str = "runtime/maintenance/update.json";
pub const OFFICIAL_IDS: [&str; 5] = ["beichen.sequence.authoring_guide", "beichen.hub.operating_guide",
    "yichen.framework.operating_guide", "beichen.data_chart.design", "beichen.media.reading"];

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateConfig {
    pub schema_version: u32,
    pub repository: String,
    pub repository_id: Option<u64>,
    pub app_id: Option<u64>,
    pub client_id: Option<String>,
    pub minisign_public_key: Option<String>,
}

impl UpdateConfig {
    pub fn read(context: &ManagedContext) -> MaintenanceResult<Self> {
        let config: Self = serde_json::from_slice(&context.sealed_file(CONFIG_FILE, 16 * 1024)?)
            .map_err(|_| "maintenance.update.config_invalid")?;
        config.validate()?;
        Ok(config)
    }
    pub fn validate(&self) -> MaintenanceResult<()> {
        if self.schema_version != 1 || self.repository != crate::managed::download::GITHUB_REPOSITORY
            || self.repository_id == Some(0) || self.app_id == Some(0)
            || self.client_id.as_ref().is_some_and(|id| !id.starts_with("Iv") || id.len() > 64 || !id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'.')) {
            return Err("maintenance.update.config_invalid".into());
        }
        if let Some(key) = &self.minisign_public_key {
            minisign_verify::PublicKey::from_base64(key).map_err(|_| "maintenance.update.public_key_invalid")?;
        }
        Ok(())
    }
    pub fn require_configured(&self) -> MaintenanceResult<()> {
        self.validate()?;
        if self.repository_id.is_none() || self.app_id.is_none() || self.client_id.is_none() || self.minisign_public_key.is_none() {
            return Err("maintenance.update.release_not_configured".into());
        }
        Ok(())
    }
}

pub fn offline_prepare(context: &ManagedContext, folder: &Path) -> MaintenanceResult<package::PreparedUpdate> {
    let config = UpdateConfig::read(context)?;
    let signed = crate::managed::read_bytes(&folder.join("update.json"), package::MAX_NOTE)?;
    let signature = crate::managed::read_bytes(&folder.join("update.json.minisig"), 4096)?;
    let note = package::verify_note(&config, &signed, &signature)?;
    package::prepare_local(context, &note, folder)
}

#[cfg(test)]
mod tests;
