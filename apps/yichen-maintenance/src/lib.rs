mod cold;
#[cfg(windows)]
pub(crate) mod builtin_model_download;
pub mod optional_avatar_model;
mod data_scope;
pub mod activation;
pub mod builtin_models;
pub mod dependencies;
pub mod managed;
#[cfg(windows)]
pub mod repair;
pub mod updates;
pub mod cpu_companion;
mod install;
pub mod installer_program;
pub mod installer_upgrade;
pub mod release_platform;
#[cfg(windows)]
mod copy_security;
pub mod manifest;
mod tree;
mod transaction;
mod automatic_backup;
pub mod upgrade_backups;
#[cfg(windows)]
pub use transaction::{
    Local023To024RecoveryReceipt, P17RecoveryReceipt, recover_local_023_to_024, recover_p17_bootstrap,
};
#[cfg(windows)]
mod webview2_acl;

pub use cold::{DataWriterLease, installation_digest};
pub use install::{FreshInstallReceipt, FreshInstallRequest, install_fresh};
pub use transaction::{
    ActivationReceipt, BackupFormat, BackupRetentionApproval, BackupRetentionOffer, MaintenanceJournal,
    MaintenancePhase, MaintenancePreview, MaintenanceRequest,
    OwnerValidation, ProgramOnlyValidation,
    PriorBackupRetirement, PriorBackupRetirementDiagnostic, PriorBackupRetirementPhase,
    apply_update, apply_update_confirming_retention, complete_program_only_update, inspect_request,
    launch_helper, new_session_id, prior_backup_retirement, read_journal, read_pending, record_validation, rollback_update,
};

pub type MaintenanceResult<T> = Result<T, String>;

pub const PENDING_FILE: &str = "system/maintenance-pending.json";

#[cfg(test)]
mod tests;
