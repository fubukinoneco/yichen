//! Signed whole-program acquisition. Activation remains owned by the existing maintenance transaction.
use std::path::Path;
use serde::{Deserialize, Serialize};
use crate::{MaintenanceResult, managed::ManagedContext};

pub mod github;
pub mod network;
pub mod package;
mod delta_plan;
mod delta_acquire;
#[cfg(windows)]
pub mod desktop;
#[cfg(windows)]
mod desktop_stage;
#[cfg(windows)]
pub use desktop_stage::{stage_desktop_repair, stage_desktop_update};

pub const CONFIG_FILE: &str = "runtime/maintenance/update.json";
pub const OFFICIAL_IDS: [&str; 5] = ["beichen.sequence.authoring_guide", "beichen.hub.operating_guide",
    "yichen.framework.operating_guide", "beichen.data_chart.design", "beichen.media.reading"];

#[derive(Debug, Serialize)]
pub struct ForwardEdgeCheck {
    schema_version: u32,
    status: &'static str,
    source_version: String,
    source_build_id: String,
    source_manifest_sha256: String,
    source_updater_sha256: String,
    target_version: String,
    target_build_id: String,
    target_manifest_sha256: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    target_updater_sha256: Option<String>,
}

/// Run from the retained source updater, not the candidate updater. This
/// checks only the old reader's metadata verdict, without opening user data.
pub fn check_forward_edge(source_root: &Path, target_root: &Path) -> MaintenanceResult<ForwardEdgeCheck> {
    check_forward_edge_with_updater(source_root, target_root,
        &std::env::current_exe().map_err(|_| "maintenance.update.source_updater_unproved")?)
}

fn check_forward_edge_with_updater(source_root: &Path, target_root: &Path, updater: &Path) -> MaintenanceResult<ForwardEdgeCheck> {
    check_metadata(source_root, target_root, updater, false)
}

/// Only the new Setup reader can inspect this edge. No signing, installation
/// selection, data access, pending transaction or update token is involved.
pub fn check_local_setup_edge(source_root: &Path, target_root: &Path) -> MaintenanceResult<ForwardEdgeCheck> {
    let updater = std::env::current_exe().map_err(|_| "maintenance.update.target_updater_unproved")?;
    check_metadata(source_root, target_root, &updater, true)
}

fn check_metadata(source_root: &Path, target_root: &Path, updater: &Path, local_setup: bool) -> MaintenanceResult<ForwardEdgeCheck> {
    use crate::manifest::{HELPER_PATH, PortableRelease, sha256_file};

    let source = PortableRelease::read(source_root)?;
    let target = PortableRelease::read(target_root)?;
    source.validate_previous_package()?;
    let bound = source.program_files.iter().find(|row| row.path == HELPER_PATH)
        .ok_or("maintenance.update.source_updater_unproved")?;
    let (status, target_updater_sha256) = if local_setup {
        let reader = target.program_files.iter().find(|row| row.path == HELPER_PATH)
            .ok_or("maintenance.update.target_updater_unproved")?;
        if target.version != env!("CARGO_PKG_VERSION") || sha256_file(updater)? != reader.sha256 {
            return Err("maintenance.update.target_updater_unproved".into());
        }
        crate::manifest::check_local_setup_metadata(&target, &source)?;
        ("local_setup_target_reader_only", Some(reader.sha256.clone()))
    } else {
        if source.version != env!("CARGO_PKG_VERSION") || sha256_file(updater)? != bound.sha256 {
            return Err("maintenance.update.source_updater_unproved".into());
        }
        target.validate_program_only_transition(&source)?;
        ("metadata_compatible_only", None)
    };
    let identity = |release: &PortableRelease| -> MaintenanceResult<(String, String)> {
        Ok((release.build_id.clone().ok_or("maintenance.update.build_unproved")?,
            release.manifest_sha256().ok_or("maintenance.update.build_unproved")?.into()))
    };
    let (source_build_id, source_manifest_sha256) = identity(&source)?;
    let (target_build_id, target_manifest_sha256) = identity(&target)?;
    Ok(ForwardEdgeCheck { schema_version: 1, status, target_updater_sha256, source_build_id,
        source_manifest_sha256, source_updater_sha256: bound.sha256.clone(), source_version: source.version,
        target_version: target.version, target_build_id, target_manifest_sha256 })
}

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
    let authorization = package::authorize_signed_desktop(context, &note)?;
    package::prepare_local(context, &note, folder, authorization)
}

#[cfg(test)]
mod tests;
