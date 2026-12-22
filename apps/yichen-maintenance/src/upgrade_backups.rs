//! Local desktop maintenance for superseded, installation-owned cold backups.
use serde::Serialize;

use crate::{DataWriterLease, MaintenanceResult, managed::ManagedContext};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BackupProtection {
    Deletable,
    LatestRecoveryPoint,
    SpecialRecoveryPoint,
    RetainedWarning,
    Incomplete,
    Unrecognized,
    NewerRecoveryUnproved,
    AlreadyRemoved,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct BackupRow {
    pub backup_id: Option<String>,
    pub version: Option<String>,
    pub created_at_ms: Option<u64>,
    pub size_bytes: Option<u64>,
    pub protection: BackupProtection,
}

#[derive(Debug, Serialize)]
pub struct BackupCatalog {
    pub rows: Vec<BackupRow>,
}

/// In-process, one-shot proof. Never takes a frontend-provided path and cannot
/// be serialized or minted by a caller. Keep it only through native confirmation.
pub struct BackupDeletePermit {
    #[cfg(windows)]
    pub(crate) proof: crate::automatic_backup::manual::DeletePermit,
    #[cfg(not(windows))]
    _private: (),
}

pub struct BackupDeletePreview {
    pub row: BackupRow,
    pub permit: BackupDeletePermit,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct BackupDeleteReceipt {
    pub backup_id: String,
    pub removed_size_bytes: u64,
}

/// Enumerate only the automatic backup namespace of this installation. Sizes
/// are logical data payload bytes, not physical disk usage or program bytes.
pub fn list(context: &ManagedContext) -> MaintenanceResult<BackupCatalog> {
    #[cfg(windows)]
    return crate::automatic_backup::manual::list(context);
    #[cfg(not(windows))]
    { let _ = context; Err("maintenance.automatic_backup_platform_unsupported".into()) }
}

pub fn preview(context: &ManagedContext, backup_id: &str) -> MaintenanceResult<BackupDeletePreview> {
    #[cfg(windows)]
    return crate::automatic_backup::manual::preview(context, backup_id);
    #[cfg(not(windows))]
    { let _ = (context, backup_id); Err("maintenance.automatic_backup_platform_unsupported".into()) }
}

/// The live desktop's writer lease excludes cold upgrades and recovery. The
/// native caller supplies a live owner admission guard. Hold it only through
/// the durable intent, never while displaying a dialog or removing the tree.
pub fn delete<G>(context: &ManagedContext, writer: &DataWriterLease, permit: BackupDeletePermit,
    authorize: impl FnOnce() -> MaintenanceResult<G>) -> MaintenanceResult<BackupDeleteReceipt> {
    #[cfg(windows)]
    return crate::automatic_backup::manual::delete(context, writer, permit.proof, authorize);
    #[cfg(not(windows))]
    { let _ = (context, writer, permit, authorize); Err("maintenance.automatic_backup_platform_unsupported".into()) }
}
