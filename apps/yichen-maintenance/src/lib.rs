mod cold;
pub mod activation;
pub mod dependencies;
pub mod managed;
pub mod updates;
pub mod cpu_companion;
mod install;
pub mod installer_program;
pub mod installer_upgrade;
#[cfg(windows)]
mod copy_security;
pub mod manifest;
mod tree;
mod transaction;
mod automatic_backup;
#[cfg(windows)]
mod webview2_acl;

pub use cold::{DataWriterLease, installation_digest};
pub use install::{FreshInstallReceipt, FreshInstallRequest, install_fresh};
pub use transaction::{
    ActivationReceipt, MaintenanceJournal, MaintenancePhase, MaintenancePreview, MaintenanceRequest,
    OwnerValidation, ProgramOnlyValidation,
    apply_update, complete_program_only_update, inspect_request, launch_helper, new_session_id,
    read_journal, read_pending, record_validation, rollback_update,
};

pub type MaintenanceResult<T> = Result<T, String>;

pub const PENDING_FILE: &str = "system/maintenance-pending.json";

#[cfg(test)]
mod tests;
