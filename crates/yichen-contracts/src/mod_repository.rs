use serde::{Deserialize, Serialize};

use crate::ContractValidationError;

pub const MOD_REPOSITORY_SCHEMA_VERSION: u16 = 1;
pub const MOD_PACKAGE_MAX_DESCRIPTION_CHARS: usize = 512;
pub const MOD_PACKAGE_MAX_INSTALL_NOTES_CHARS: usize = 4_096;
pub const MOD_REPOSITORY_PACKAGE_MAX_RESULTS: usize = 128;
pub const MOD_REPOSITORY_SEARCH_MAX_CHARS: usize = 128;
pub const MOD_OFFICIAL_REPOSITORY_ID: &str = "official.default";
pub const MOD_OFFICIAL_REPOSITORY_DEFAULT_BASE_URL: &str = "";
pub const MOD_OFFICIAL_REPOSITORY_MAX_URL_CHARS: usize = 512;
pub const MOD_REPOSITORY_BACKUP_MAX_PACKAGES: usize = 2_048;
pub const MOD_REPOSITORY_DEFAULT_QUOTA_BYTES: u64 = 5_368_709_120;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ModRepositoryKind {
    Official,
    JoinedServer,
    LocalImport,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ModPackageKind {
    Component,
    ConversationPlugin,
    ComponentViewStyle,
    BeichenCapabilityProtocol,
    XingshiGraphDesign,
    SequencerProtocol,
    ResourceIndexData,
    ResourceAssociatedInfo,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ModPendingInstallStatus {
    Downloaded,
    NeedsLlmReview,
    AwaitingUserConfirmation,
    Installing,
    Installed,
    Rejected,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ModOfficialRepositoryHealthState {
    NotChecked,
    Reachable,
    Unreachable,
    Misconfigured,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ModRepositoryEntry {
    pub repository_id: String,
    pub kind: ModRepositoryKind,
    pub display_name: String,
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
}

impl ModRepositoryEntry {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("repository_id", &self.repository_id, 128)?;
        validate_visible("display_name", &self.display_name, 128)?;
        if self.kind == ModRepositoryKind::JoinedServer && self.workspace_id.is_none() {
            return Err(ContractValidationError::new(
                "workspace_id",
                "is required for joined server repositories",
            ));
        }
        if let Some(workspace_id) = &self.workspace_id {
            validate_identifier("workspace_id", workspace_id, 128)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ModOfficialRepositoryHealthRequest {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ModOfficialRepositoryHealthResult {
    pub schema_version: u16,
    pub repository_id: String,
    pub base_url: String,
    pub state: ModOfficialRepositoryHealthState,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked_at_unix_ms: Option<u64>,
    pub message_key: String,
}

impl ModOfficialRepositoryHealthResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.schema_version != MOD_REPOSITORY_SCHEMA_VERSION {
            return Err(ContractValidationError::new(
                "schema_version",
                "is not supported",
            ));
        }
        if self.repository_id != MOD_OFFICIAL_REPOSITORY_ID {
            return Err(ContractValidationError::new(
                "repository_id",
                "must be the official repository",
            ));
        }
        if !self.base_url.is_empty() {
            validate_official_repository_url(&self.base_url)?;
        } else if !matches!(self.state, ModOfficialRepositoryHealthState::NotChecked
            | ModOfficialRepositoryHealthState::Misconfigured) {
            return Err(ContractValidationError::new("base_url", "is required for a checked repository"));
        }
        validate_identifier("message_key", &self.message_key, 128)?;
        match self.state {
            ModOfficialRepositoryHealthState::NotChecked
            | ModOfficialRepositoryHealthState::Misconfigured => {
                if self.checked_at_unix_ms.is_some() {
                    return Err(ContractValidationError::new(
                        "checked_at_unix_ms",
                        "must be absent before a network check",
                    ));
                }
            }
            ModOfficialRepositoryHealthState::Reachable
            | ModOfficialRepositoryHealthState::Unreachable => {
                if self.checked_at_unix_ms.is_none() {
                    return Err(ContractValidationError::new(
                        "checked_at_unix_ms",
                        "is required after a network check",
                    ));
                }
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ModPackageManifest {
    pub schema_version: u16,
    pub package_id: String,
    pub package_kind: ModPackageKind,
    pub display_name: String,
    pub version_label: String,
    pub description: String,
    pub zip_sha256: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub zip_size_bytes: u64,
    pub install_handbook_ref: String,
}

impl ModPackageManifest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.schema_version != MOD_REPOSITORY_SCHEMA_VERSION {
            return Err(ContractValidationError::new(
                "schema_version",
                "is not supported",
            ));
        }
        validate_identifier("package_id", &self.package_id, 128)?;
        validate_visible("display_name", &self.display_name, 128)?;
        validate_identifier("version_label", &self.version_label, 64)?;
        validate_visible(
            "description",
            &self.description,
            MOD_PACKAGE_MAX_DESCRIPTION_CHARS,
        )?;
        validate_lower_hex("zip_sha256", &self.zip_sha256, 64)?;
        validate_identifier("install_handbook_ref", &self.install_handbook_ref, 256)?;
        if self.zip_size_bytes == 0 || self.zip_size_bytes > 536_870_912 {
            return Err(ContractValidationError::new(
                "zip_size_bytes",
                "must be bounded",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ModRepositoryPackageSummary {
    pub repository_id: String,
    pub package: ModPackageManifest,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub published_at_unix_ms: u64,
}

impl ModRepositoryPackageSummary {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("repository_id", &self.repository_id, 128)?;
        self.package.validate()?;
        if self.published_at_unix_ms == 0 {
            return Err(ContractValidationError::new(
                "published_at_unix_ms",
                "must be non-zero",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ModRepositoryPackageListRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package_kind: Option<ModPackageKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search_text: Option<String>,
    pub limit: u16,
}

impl ModRepositoryPackageListRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if let Some(repository_id) = &self.repository_id {
            validate_identifier("repository_id", repository_id, 128)?;
        }
        if let Some(search_text) = &self.search_text {
            validate_visible("search_text", search_text, MOD_REPOSITORY_SEARCH_MAX_CHARS)?;
        }
        if self.limit == 0 || usize::from(self.limit) > MOD_REPOSITORY_PACKAGE_MAX_RESULTS {
            return Err(ContractValidationError::new("limit", "must be bounded"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ModRepositoryPackageListResult {
    pub packages: Vec<ModRepositoryPackageSummary>,
}

impl ModRepositoryPackageListResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.packages.len() > MOD_REPOSITORY_PACKAGE_MAX_RESULTS {
            return Err(ContractValidationError::new(
                "packages",
                "must contain a bounded list",
            ));
        }
        for package in &self.packages {
            package.validate()?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ModRepositoryDownloadRequest {
    pub repository_id: String,
    pub package_id: String,
    pub expected_zip_sha256: String,
}

impl ModRepositoryDownloadRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("repository_id", &self.repository_id, 128)?;
        validate_identifier("package_id", &self.package_id, 128)?;
        validate_lower_hex("expected_zip_sha256", &self.expected_zip_sha256, 64)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ModRepositoryDownloadResult {
    pub pending_record: ModPendingInstallRecord,
    pub integrity_verified: bool,
}

impl ModRepositoryDownloadResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.pending_record.validate()?;
        if !self.integrity_verified {
            return Err(ContractValidationError::new(
                "integrity_verified",
                "must be true before entering pending install",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ModRepositoryDeleteRequest {
    pub repository_id: String,
    pub package_id: String,
}

impl ModRepositoryDeleteRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("repository_id", &self.repository_id, 128)?;
        validate_identifier("package_id", &self.package_id, 128)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ModRepositoryDeleteResult {
    pub deleted: bool,
}

impl ModRepositoryDeleteResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if !self.deleted {
            return Err(ContractValidationError::new(
                "deleted",
                "must be true for a successful delete result",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ModRepositoryMaintenanceRequest {
    pub repository_id: String,
}

impl ModRepositoryMaintenanceRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("repository_id", &self.repository_id, 128)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ModRepositoryBackupPackage {
    pub package_id: String,
    pub zip_sha256: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub zip_size_bytes: u64,
    pub deleted: bool,
}

impl ModRepositoryBackupPackage {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("package_id", &self.package_id, 128)?;
        validate_lower_hex("zip_sha256", &self.zip_sha256, 64)?;
        if self.zip_size_bytes == 0 {
            return Err(ContractValidationError::new(
                "zip_size_bytes",
                "must be non-zero",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ModRepositoryBackupManifest {
    pub schema_version: u16,
    pub repository_id: String,
    pub packages: Vec<ModRepositoryBackupPackage>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub total_zip_size_bytes: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub generated_at_unix_ms: u64,
}

impl ModRepositoryBackupManifest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.schema_version != MOD_REPOSITORY_SCHEMA_VERSION {
            return Err(ContractValidationError::new(
                "schema_version",
                "is not supported",
            ));
        }
        validate_identifier("repository_id", &self.repository_id, 128)?;
        if self.packages.len() > MOD_REPOSITORY_BACKUP_MAX_PACKAGES {
            return Err(ContractValidationError::new(
                "packages",
                "must contain a bounded list",
            ));
        }
        let mut last_package_id: Option<&str> = None;
        let mut total = 0_u64;
        for package in &self.packages {
            package.validate()?;
            if last_package_id.is_some_and(|last| last >= package.package_id.as_str()) {
                return Err(ContractValidationError::new(
                    "packages",
                    "must be sorted by package_id",
                ));
            }
            last_package_id = Some(package.package_id.as_str());
            if !package.deleted {
                total = total.saturating_add(package.zip_size_bytes);
            }
        }
        if total != self.total_zip_size_bytes {
            return Err(ContractValidationError::new(
                "total_zip_size_bytes",
                "must equal visible package bytes",
            ));
        }
        if self.generated_at_unix_ms == 0 {
            return Err(ContractValidationError::new(
                "generated_at_unix_ms",
                "must be non-zero",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ModRepositoryDiagnostics {
    pub schema_version: u16,
    pub repository_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub quota_limit_bytes: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub quota_used_bytes: u64,
    pub package_count: u32,
    pub visible_package_count: u32,
    pub blob_count: u32,
    pub missing_blob_count: u32,
    pub quota_exceeded: bool,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub generated_at_unix_ms: u64,
}

impl ModRepositoryDiagnostics {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.schema_version != MOD_REPOSITORY_SCHEMA_VERSION {
            return Err(ContractValidationError::new(
                "schema_version",
                "is not supported",
            ));
        }
        validate_identifier("repository_id", &self.repository_id, 128)?;
        if self.quota_limit_bytes == 0 || self.generated_at_unix_ms == 0 {
            return Err(ContractValidationError::new(
                "diagnostics",
                "must have quota and generation time",
            ));
        }
        if self.visible_package_count > self.package_count
            || self.blob_count > self.package_count
            || self.quota_exceeded != (self.quota_used_bytes > self.quota_limit_bytes)
        {
            return Err(ContractValidationError::new(
                "diagnostics",
                "contains inconsistent counters",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ModRepositoryRestoreDrillResult {
    pub schema_version: u16,
    pub repository_id: String,
    pub matched: bool,
    pub manifest_package_count: u32,
    pub current_package_count: u32,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub generated_at_unix_ms: u64,
}

impl ModRepositoryRestoreDrillResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.schema_version != MOD_REPOSITORY_SCHEMA_VERSION {
            return Err(ContractValidationError::new(
                "schema_version",
                "is not supported",
            ));
        }
        validate_identifier("repository_id", &self.repository_id, 128)?;
        if self.generated_at_unix_ms == 0 {
            return Err(ContractValidationError::new(
                "generated_at_unix_ms",
                "must be non-zero",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ModInstallRollbackActionKind {
    RemoveCreatedFile,
    RemoveCreatedDirectory,
    RestorePreviousFile,
    RestorePreviousDirectory,
    RevertRegistryEntry,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ModInstallRollbackAction {
    pub action_id: String,
    pub action_kind: ModInstallRollbackActionKind,
    pub target_ref: String,
    pub reverted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ModInstallFailureRollbackReport {
    pub pending_id: String,
    pub failure_code: String,
    pub actions: Vec<ModInstallRollbackAction>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub failed_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ModInstallCompleteRequest {
    pub pending_id: String,
    pub installed_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub completed_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ModInstalledPackageRecord {
    pub installed_id: String,
    pub package: ModPackageManifest,
    pub display_name: String,
    pub display_name_was_renamed: bool,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub installed_at_unix_ms: u64,
    pub active: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ModInstallCompleteResult {
    pub installed_record: ModInstalledPackageRecord,
    pub pending_zip_cleaned: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ModUninstallRequest {
    pub installed_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub requested_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ModUninstallResult {
    pub installed_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub uninstalled_at_unix_ms: u64,
    pub original_zip_required: bool,
}

impl ModInstallRollbackAction {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("action_id", &self.action_id, 128)?;
        validate_identifier("target_ref", &self.target_ref, 256)?;
        if !self.reverted {
            return Err(ContractValidationError::new(
                "reverted",
                "must be true before reporting rollback success",
            ));
        }
        Ok(())
    }
}

impl ModInstallFailureRollbackReport {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("pending_id", &self.pending_id, 128)?;
        validate_identifier("failure_code", &self.failure_code, 128)?;
        if self.failed_at_unix_ms == 0 || self.actions.len() > 256 {
            return Err(ContractValidationError::new(
                "rollback",
                "must be bounded and timestamped",
            ));
        }
        for action in &self.actions {
            action.validate()?;
        }
        Ok(())
    }
}

impl ModInstallCompleteRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("pending_id", &self.pending_id, 128)?;
        validate_identifier("installed_id", &self.installed_id, 128)?;
        if self.completed_at_unix_ms == 0 {
            return Err(ContractValidationError::new(
                "completed_at_unix_ms",
                "must be non-zero",
            ));
        }
        Ok(())
    }
}

impl ModInstalledPackageRecord {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("installed_id", &self.installed_id, 128)?;
        self.package.validate()?;
        validate_visible("display_name", &self.display_name, 128)?;
        if self.installed_at_unix_ms == 0 {
            return Err(ContractValidationError::new(
                "installed_at_unix_ms",
                "must be non-zero",
            ));
        }
        Ok(())
    }
}

impl ModInstallCompleteResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.installed_record.validate()?;
        if !self.pending_zip_cleaned {
            return Err(ContractValidationError::new(
                "pending_zip_cleaned",
                "must be true after successful install",
            ));
        }
        Ok(())
    }
}

impl ModUninstallRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("installed_id", &self.installed_id, 128)?;
        if self.requested_at_unix_ms == 0 {
            return Err(ContractValidationError::new(
                "requested_at_unix_ms",
                "must be non-zero",
            ));
        }
        Ok(())
    }
}

impl ModUninstallResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("installed_id", &self.installed_id, 128)?;
        if self.uninstalled_at_unix_ms == 0 || self.original_zip_required {
            return Err(ContractValidationError::new(
                "uninstall",
                "must not require the original ZIP",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ModPendingInstallRecord {
    pub pending_id: String,
    pub package: ModPackageManifest,
    pub zip_reference_id: String,
    pub status: ModPendingInstallStatus,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub imported_at_unix_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm_install_notes: Option<String>,
}

impl ModPendingInstallRecord {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("pending_id", &self.pending_id, 128)?;
        self.package.validate()?;
        validate_identifier("zip_reference_id", &self.zip_reference_id, 128)?;
        if self.imported_at_unix_ms == 0 {
            return Err(ContractValidationError::new(
                "imported_at_unix_ms",
                "must be non-zero",
            ));
        }
        if let Some(notes) = &self.llm_install_notes {
            validate_visible(
                "llm_install_notes",
                notes,
                MOD_PACKAGE_MAX_INSTALL_NOTES_CHARS,
            )?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ModInstallHandbook {
    pub package_kind: ModPackageKind,
    pub handbook_ref: String,
    pub requires_llm_review: bool,
    pub requires_user_confirmation: bool,
}

impl ModInstallHandbook {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("handbook_ref", &self.handbook_ref, 256)?;
        if !self.requires_llm_review || !self.requires_user_confirmation {
            return Err(ContractValidationError::new(
                "handbook",
                "must require LLM review and user confirmation",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ModPendingListRequest {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ModPendingListResult {
    pub records: Vec<ModPendingInstallRecord>,
}

impl ModPendingListResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.records.len() > 512 {
            return Err(ContractValidationError::new(
                "records",
                "must contain a bounded list",
            ));
        }
        for record in &self.records {
            record.validate()?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ModInstallHandbookListRequest {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ModInstallHandbookListResult {
    pub handbooks: Vec<ModInstallHandbook>,
}

impl ModInstallHandbookListResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.handbooks.len() > 32 {
            return Err(ContractValidationError::new(
                "handbooks",
                "must contain a bounded list",
            ));
        }
        for handbook in &self.handbooks {
            handbook.validate()?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ModInstallPlanDraftRequest {
    pub pending_id: String,
}

impl ModInstallPlanDraftRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("pending_id", &self.pending_id, 128)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ModInstallPlanDraft {
    pub pending_id: String,
    pub package_id: String,
    pub package_kind: ModPackageKind,
    pub handbook_ref: String,
    pub instruction_text: String,
    pub requires_user_confirmation: bool,
}

impl ModInstallPlanDraft {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("pending_id", &self.pending_id, 128)?;
        validate_identifier("package_id", &self.package_id, 128)?;
        validate_identifier("handbook_ref", &self.handbook_ref, 256)?;
        validate_visible("instruction_text", &self.instruction_text, 2_048)?;
        if !self.requires_user_confirmation {
            return Err(ContractValidationError::new(
                "requires_user_confirmation",
                "must remain true",
            ));
        }
        Ok(())
    }
}

fn validate_identifier(
    field: &'static str,
    value: &str,
    max_len: usize,
) -> Result<(), ContractValidationError> {
    if value.is_empty()
        || value.len() > max_len
        || !value.is_ascii()
        || value.bytes().any(|byte| {
            !(byte.is_ascii_lowercase()
                || byte.is_ascii_uppercase()
                || byte.is_ascii_digit()
                || byte == b'_'
                || byte == b'-'
                || byte == b'.'
                || byte == b'/')
        })
    {
        return Err(ContractValidationError::new(
            field,
            "must contain a bounded ASCII identifier",
        ));
    }
    Ok(())
}

fn validate_visible(
    field: &'static str,
    value: &str,
    max_chars: usize,
) -> Result<(), ContractValidationError> {
    let chars = value.chars().count();
    if chars == 0 || chars > max_chars || value.chars().any(char::is_control) {
        return Err(ContractValidationError::new(
            field,
            "must contain bounded visible text",
        ));
    }
    Ok(())
}

fn validate_lower_hex(
    field: &'static str,
    value: &str,
    expected_length: usize,
) -> Result<(), ContractValidationError> {
    if value.len() != expected_length
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(ContractValidationError::new(
            field,
            "must contain lowercase hexadecimal characters",
        ));
    }
    Ok(())
}

fn validate_official_repository_url(value: &str) -> Result<(), ContractValidationError> {
    if value.is_empty()
        || value.len() > MOD_OFFICIAL_REPOSITORY_MAX_URL_CHARS
        || value.chars().any(char::is_whitespace)
        || value.contains('@')
        || !value.starts_with("https://")
    {
        return Err(ContractValidationError::new(
            "base_url",
            "must be a bounded HTTPS URL",
        ));
    }
    let lower = value.to_ascii_lowercase();
    let without_scheme = lower.trim_start_matches("https://");
    let host = without_scheme
        .split(['/', ':', '?', '#'])
        .next()
        .unwrap_or_default();
    if host.is_empty()
        || host == "localhost"
        || host.ends_with(".localhost")
        || host == "127.0.0.1"
        || host.starts_with("127.")
        || host == "0.0.0.0"
        || host == "::1"
        || host.ends_with(".local")
    {
        return Err(ContractValidationError::new(
            "base_url",
            "must not point to a local placeholder",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn package() -> ModPackageManifest {
        ModPackageManifest {
            schema_version: MOD_REPOSITORY_SCHEMA_VERSION,
            package_id: "pkg.example".to_owned(),
            package_kind: ModPackageKind::XingshiGraphDesign,
            display_name: "示例设计图".to_owned(),
            version_label: "0.1.0".to_owned(),
            description: "只包含设计图，不包含个人数据。".to_owned(),
            zip_sha256: "a".repeat(64),
            zip_size_bytes: 1024,
            install_handbook_ref: "handbooks/xingshi_graph_design.md".to_owned(),
        }
    }

    #[test]
    fn pending_install_keeps_zip_reviewed_by_llm_before_user_confirmation() {
        let record = ModPendingInstallRecord {
            pending_id: "pending.01".to_owned(),
            package: package(),
            zip_reference_id: "file.ref.01".to_owned(),
            status: ModPendingInstallStatus::NeedsLlmReview,
            imported_at_unix_ms: 100,
            llm_install_notes: Some("等待 LLM 阅读手册并确认安装方案。".to_owned()),
        };
        record.validate().expect("valid pending install");
        let encoded = serde_json::to_string(&record).expect("json");
        assert!(!encoded.contains("source_workspace_id"));
        assert!(!encoded.contains("auto_update"));
    }

    #[test]
    fn every_handbook_requires_llm_and_user_confirmation() {
        let handbook = ModInstallHandbook {
            package_kind: ModPackageKind::Component,
            handbook_ref: "handbooks/component.md".to_owned(),
            requires_llm_review: true,
            requires_user_confirmation: true,
        };
        handbook.validate().expect("valid handbook");
    }

    #[test]
    fn plan_draft_is_instruction_only_and_still_requires_confirmation() {
        let draft = ModInstallPlanDraft {
            pending_id: "pending.01".to_owned(),
            package_id: "pkg.example".to_owned(),
            package_kind: ModPackageKind::Component,
            handbook_ref: "handbooks/component.md".to_owned(),
            instruction_text: "请读取待安装 ZIP 和组件安装手册，提出安装方案。".to_owned(),
            requires_user_confirmation: true,
        };
        draft.validate().expect("valid draft");
        let encoded = serde_json::to_string(&draft).expect("json");
        assert!(!encoded.contains("zip_bytes"));
        assert!(!encoded.contains("shell"));
    }

    #[test]
    fn repository_download_result_requires_integrity_before_pending_install() {
        let record = ModPendingInstallRecord {
            pending_id: "pending.01".to_owned(),
            package: package(),
            zip_reference_id: "zip.ref.01".to_owned(),
            status: ModPendingInstallStatus::NeedsLlmReview,
            imported_at_unix_ms: 100,
            llm_install_notes: None,
        };
        let result = ModRepositoryDownloadResult {
            pending_record: record,
            integrity_verified: true,
        };
        result.validate().expect("valid verified download");
    }

    #[test]
    fn package_list_request_is_bounded_and_filterable() {
        let request = ModRepositoryPackageListRequest {
            repository_id: Some("official.default".to_owned()),
            package_kind: Some(ModPackageKind::Component),
            search_text: Some("editor".to_owned()),
            limit: MOD_REPOSITORY_PACKAGE_MAX_RESULTS as u16,
        };
        request.validate().expect("valid bounded package query");
    }

    #[test]
    fn configured_repository_health_requires_https_not_local_fake() {
        let result = ModOfficialRepositoryHealthResult {
            schema_version: MOD_REPOSITORY_SCHEMA_VERSION,
            repository_id: MOD_OFFICIAL_REPOSITORY_ID.to_owned(),
            base_url: "https://repository.example.org/v1".to_owned(),
            state: ModOfficialRepositoryHealthState::Unreachable,
            checked_at_unix_ms: Some(100),
            message_key: "mod_store.official_unreachable".to_owned(),
        };
        result.validate().expect("valid official health result");

        let mut local = result;
        local.base_url = "https://127.0.0.1:9000".to_owned();
        assert!(local.validate().is_err());
    }

    #[test]
    fn repository_address_stays_unconfigured_without_claiming_network_evidence() {
        assert!(MOD_OFFICIAL_REPOSITORY_DEFAULT_BASE_URL.is_empty());
        let mut result = ModOfficialRepositoryHealthResult {
            schema_version: MOD_REPOSITORY_SCHEMA_VERSION,
            repository_id: MOD_OFFICIAL_REPOSITORY_ID.to_owned(),
            base_url: MOD_OFFICIAL_REPOSITORY_DEFAULT_BASE_URL.to_owned(),
            state: ModOfficialRepositoryHealthState::Misconfigured,
            checked_at_unix_ms: None,
            message_key: "mod_store.official_misconfigured".to_owned(),
        };
        result.validate().expect("unconfigured repository has no network claim");
        result.state = ModOfficialRepositoryHealthState::Reachable;
        result.checked_at_unix_ms = Some(100);
        assert!(result.validate().is_err());
    }

    #[test]
    fn repository_backup_manifest_is_sorted_metadata_not_zip_bytes() {
        let manifest = ModRepositoryBackupManifest {
            schema_version: MOD_REPOSITORY_SCHEMA_VERSION,
            repository_id: MOD_OFFICIAL_REPOSITORY_ID.to_owned(),
            packages: vec![ModRepositoryBackupPackage {
                package_id: "pkg.a".to_owned(),
                zip_sha256: "b".repeat(64),
                zip_size_bytes: 256,
                deleted: false,
            }],
            total_zip_size_bytes: 256,
            generated_at_unix_ms: 100,
        };
        manifest.validate().expect("valid backup manifest");
        let encoded = serde_json::to_string(&manifest).expect("json");
        assert!(!encoded.contains("zip_bytes"));
    }

    #[test]
    fn install_completion_cleans_pending_zip_and_uninstall_needs_no_original_zip() {
        let installed = ModInstalledPackageRecord {
            installed_id: "installed.01".to_owned(),
            package: package(),
            display_name: "示例设计图".to_owned(),
            display_name_was_renamed: false,
            installed_at_unix_ms: 101,
            active: true,
        };
        let completed = ModInstallCompleteResult {
            installed_record: installed,
            pending_zip_cleaned: true,
        };
        completed.validate().expect("valid completed install");

        let uninstall = ModUninstallResult {
            installed_id: "installed.01".to_owned(),
            uninstalled_at_unix_ms: 102,
            original_zip_required: false,
        };
        uninstall.validate().expect("valid uninstall");
    }

    #[test]
    fn failed_install_rollback_requires_reverted_bounded_actions() {
        let report = ModInstallFailureRollbackReport {
            pending_id: "pending.01".to_owned(),
            failure_code: "mod_store.malicious_path".to_owned(),
            actions: vec![ModInstallRollbackAction {
                action_id: "rollback.01".to_owned(),
                action_kind: ModInstallRollbackActionKind::RemoveCreatedFile,
                target_ref: "staging/file.01".to_owned(),
                reverted: true,
            }],
            failed_at_unix_ms: 101,
        };
        report.validate().expect("valid rollback report");

        let mut incomplete = report;
        incomplete.actions[0].reverted = false;
        assert!(incomplete.validate().is_err());
    }
}
