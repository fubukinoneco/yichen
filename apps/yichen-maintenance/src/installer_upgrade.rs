use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::activation::{self, ActiveRelease};
use crate::manifest::{HELPER_PATH, PortableRelease};
use crate::{
    MaintenanceJournal, MaintenancePhase, MaintenanceRequest, MaintenanceResult, inspect_request,
    new_session_id, read_journal, tree,
};

mod cli;
pub(crate) mod progress;
pub use cli::{is_installer_command, run_installer_command};

pub const INSTALLER_UPGRADE_SCOPE: &str = "whole_release_program_only";

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct InstallerUpgradeSelection {
    pub installation_root: PathBuf,
    pub candidate_root: PathBuf,
    #[serde(default)]
    pub backup_root: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct InstallerUpgradePlan {
    pub schema_version: u32,
    pub ready: bool,
    pub scope: String,
    pub installation_root: PathBuf,
    pub resource_root: PathBuf,
    pub data_root: PathBuf,
    pub candidate_root: PathBuf,
    pub backup_root: PathBuf,
    #[serde(default)]
    pub backup_mode: InstallerBackupMode,
    pub current_version: String,
    pub current_build_id: String,
    pub candidate_version: String,
    pub candidate_build_id: String,
    pub installation_layout: InstallerInstallationLayout,
    #[serde(deserialize_with = "required_nullable_activation")]
    pub activation: Option<ActiveRelease>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallerInstallationLayout {
    ManagedActivation,
    FlatDefaultData,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallerBackupMode { InstallationTemporary, #[default] ExternalRetained }

impl InstallerBackupMode {
    fn as_str(self) -> &'static str {
        match self { Self::InstallationTemporary => "installation_temporary", Self::ExternalRetained => "external_retained" }
    }
}

impl InstallerInstallationLayout {
    fn as_str(self) -> &'static str {
        match self {
            Self::ManagedActivation => "managed_activation",
            Self::FlatDefaultData => "flat_default_data",
        }
    }
}

fn required_nullable_activation<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<ActiveRelease>, D::Error> {
    Option::<ActiveRelease>::deserialize(deserializer)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallerUpgradeOutcome {
    Committed,
    CommittedWarning,
    RolledBack,
    Blocked,
    Uncertain,
    Rejected,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct InstallerUpgradeResult {
    pub schema_version: u32,
    pub outcome: InstallerUpgradeOutcome,
    pub phase: Option<MaintenancePhase>,
    pub session_id: Option<String>,
    pub journal_path: Option<PathBuf>,
    pub current_build_id: Option<String>,
    pub candidate_build_id: Option<String>,
    pub active_build_id: Option<String>,
    pub error_code: Option<String>,
    pub error: Option<String>,
    pub application_started: bool,
    pub authenticated_owner_readback_performed: bool,
    #[serde(default = "not_requested")]
    pub backup_cleanup: String,
    #[serde(default = "incomplete")]
    pub recovery_status: String,
    #[serde(default)]
    pub retained_result_path: Option<PathBuf>,
}

fn not_requested() -> String { "not_requested".into() }
fn incomplete() -> String { "incomplete".into() }
fn pending_absent(data: &Path) -> bool {
    matches!(std::fs::symlink_metadata(data.join(crate::PENDING_FILE)), Err(error) if error.kind() == std::io::ErrorKind::NotFound)
}

impl InstallerUpgradeResult {
    pub fn exit_code(&self) -> i32 {
        match self.outcome {
            InstallerUpgradeOutcome::Committed => 0,
            InstallerUpgradeOutcome::CommittedWarning => 10,
            InstallerUpgradeOutcome::RolledBack => 20,
            InstallerUpgradeOutcome::Blocked | InstallerUpgradeOutcome::Rejected => 2,
            InstallerUpgradeOutcome::Uncertain => 30,
        }
    }

    fn rejected(error: String) -> Self {
        Self {
            schema_version: 1,
            outcome: InstallerUpgradeOutcome::Rejected,
            phase: None,
            session_id: None,
            journal_path: None,
            current_build_id: None,
            candidate_build_id: None,
            active_build_id: None,
            error_code: Some(stable_error_code(&error)),
            error: Some(error),
            application_started: false,
            authenticated_owner_readback_performed: false,
            backup_cleanup: not_requested(), recovery_status: incomplete(), retained_result_path: None,
        }
    }
}

/// An OS-local program maintenance selection, not a desktop/person capability.
/// Only preparation can construct the request; caller JSON is never its Data authority.
pub struct PreparedInstallerUpgrade {
    plan: InstallerUpgradePlan,
    request: MaintenanceRequest,
}

impl PreparedInstallerUpgrade {
    pub fn initial_receipt(&self) -> InstallerUpgradeResult {
        InstallerUpgradeResult {
            schema_version: 1,
            outcome: InstallerUpgradeOutcome::Uncertain,
            phase: None,
            session_id: Some(self.request.session_id.clone()),
            journal_path: Some(self.request.journal_path()),
            current_build_id: Some(self.plan.current_build_id.clone()),
            candidate_build_id: Some(self.plan.candidate_build_id.clone()),
            active_build_id: Some(self.plan.current_build_id.clone()),
            error_code: Some("installer.update_not_completed".into()),
            error: None,
            application_started: false,
            authenticated_owner_readback_performed: false,
            backup_cleanup: if self.plan.backup_mode == InstallerBackupMode::InstallationTemporary { "retained".into() } else { not_requested() },
            recovery_status: incomplete(), retained_result_path: None,
        }
    }
}

pub fn installer_preview(
    selection: &InstallerUpgradeSelection,
) -> MaintenanceResult<InstallerUpgradePlan> {
    preview_with_executable(
        selection,
        &std::env::current_exe().map_err(|_| "installer.helper_unavailable")?,
    )
}

pub fn prepare_installer_upgrade(
    selection: &InstallerUpgradeSelection,
    confirmed: &InstallerUpgradePlan,
) -> MaintenanceResult<PreparedInstallerUpgrade> {
    prepare_with_executable(
        selection,
        confirmed,
        &std::env::current_exe().map_err(|_| "installer.helper_unavailable")?,
    )
}

fn preview_with_executable(
    selection: &InstallerUpgradeSelection,
    helper: &Path,
) -> MaintenanceResult<InstallerUpgradePlan> {
    for root in [&selection.installation_root, &selection.candidate_root] {
        crate::install::local_windows_absolute_path(root)?;
    }
    let installation_root = tree::canonical_root(&selection.installation_root)?;
    let candidate_root = tree::canonical_root(&selection.candidate_root)?;
    let backup_mode = if selection.backup_root.as_os_str().is_empty() { InstallerBackupMode::InstallationTemporary }
        else { InstallerBackupMode::ExternalRetained };
    let backup_root = if backup_mode == InstallerBackupMode::InstallationTemporary {
        crate::automatic_backup::prospective_root(&installation_root)?
    } else {
        crate::install::local_windows_absolute_path(&selection.backup_root)?;
        let root = tree::canonical_root(&selection.backup_root)?;
        if crate::automatic_backup::is_root(&installation_root, &root) { return Err("installer.explicit_backup_root_overlap".into()); }
        root
    };
    let activation = activation::read_active_release(&installation_root)?;
    let (installation_layout, resource_root, data_root) = match activation.as_ref() {
        Some(value) => {
            crate::install::local_windows_absolute_path(&value.data_root)?;
            (
                InstallerInstallationLayout::ManagedActivation,
                activation::resource_for(&installation_root, Some(value))?,
                value.data_root.clone(),
            )
        }
        None => (
            InstallerInstallationLayout::FlatDefaultData,
            installation_root.clone(),
            flat_default_data(&installation_root)?,
        ),
    };
    let current = PortableRelease::read(&resource_root)?;
    current.validate_previous_package()?;
    let expected_current = match activation.as_ref() {
        Some(value) => value.active_build_id.as_ref().unwrap_or(&value.base_build_id),
        None => current.build_id.as_ref().ok_or("maintenance.current_build_not_sealed")?,
    };
    if let Some(value) = &activation {
        activation::verify_selected_release(value, &current)?;
    } else if current.activation.is_none() {
        return Err("maintenance.activation_build_changed".into());
    }
    let candidate = PortableRelease::read(&candidate_root)?;
    candidate.validate_program_only_transition(&current)?;
    tree::safe_file(helper)?;
    let actual_helper = helper
        .canonicalize()
        .map_err(|_| "installer.helper_unavailable")?;
    let expected_helper = candidate_root.join(HELPER_PATH);
    tree::safe_file(&expected_helper)?;
    let member = candidate
        .program_files
        .iter()
        .find(|member| member.path == HELPER_PATH)
        .ok_or("installer.candidate_helper_required")?;
    if actual_helper != expected_helper
        || crate::manifest::sha256_file(&actual_helper)? != member.sha256
    {
        return Err("installer.candidate_helper_required".into());
    }
    let plan = InstallerUpgradePlan {
        schema_version: 1,
        ready: true,
        scope: INSTALLER_UPGRADE_SCOPE.into(),
        installation_root,
        resource_root,
        data_root,
        candidate_root,
        backup_root,
        backup_mode,
        current_version: current.version,
        current_build_id: expected_current.clone(),
        candidate_version: candidate.version,
        candidate_build_id: candidate
            .build_id
            .ok_or("installer.sealed_candidate_required")?,
        installation_layout,
        activation,
    };
    let preview = inspect_request(&request_for_plan(&plan))?;
    if preview.pending.is_some() {
        return Err("maintenance.previous_update_unresolved".into());
    }
    Ok(plan)
}

pub(crate) fn flat_default_data(installation: &Path) -> MaintenanceResult<PathBuf> {
    flat_default_data_with_override(installation, std::env::var_os("YICHEN_DATA_ROOT").as_deref())
}

fn flat_default_data_with_override(
    installation: &Path,
    explicit_data: Option<&std::ffi::OsStr>,
) -> MaintenanceResult<PathBuf> {
    // An inherited override is only a reason to refuse, never a Data selector.
    if explicit_data.is_some() {
        return Err("installer.external_data_locator_required".into());
    }
    activation::reject_unowned_slots(installation)?;
    let selected = installation.join("data");
    match std::fs::symlink_metadata(&selected) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err("installer.default_data_required".into());
        }
        Err(_) => return Err("maintenance.root_unavailable".into()),
    }
    crate::install::local_windows_absolute_path(&selected)?;
    let canonical = tree::canonical_root(&selected)?;
    if canonical != selected {
        return Err("installer.default_data_scope_invalid".into());
    }
    Ok(canonical)
}

fn prepare_with_executable(
    selection: &InstallerUpgradeSelection,
    confirmed: &InstallerUpgradePlan,
    helper: &Path,
) -> MaintenanceResult<PreparedInstallerUpgrade> {
    let plan = preview_with_executable(selection, helper)?;
    prepare_plan(plan, confirmed)
}

fn prepare_plan(
    plan: InstallerUpgradePlan,
    confirmed: &InstallerUpgradePlan,
) -> MaintenanceResult<PreparedInstallerUpgrade> {
    if &plan != confirmed {
        return Err("installer.upgrade_plan_changed".into());
    }
    let request = request_for_plan(&plan).normalize()?;
    Ok(PreparedInstallerUpgrade { plan, request })
}

fn request_for_plan(plan: &InstallerUpgradePlan) -> MaintenanceRequest {
    MaintenanceRequest {
        program_root: plan.resource_root.clone(),
        installation_root: Some(plan.installation_root.clone()),
        data_root: plan.data_root.clone(),
        candidate_root: plan.candidate_root.clone(),
        backup_root: plan.backup_root.clone(),
        session_id: new_session_id(),
        expected_build_id: plan.candidate_build_id.clone(),
    }
}

pub fn execute_installer_upgrade(
    prepared: PreparedInstallerUpgrade,
    timeout: Duration,
) -> InstallerUpgradeResult {
    execute_with(prepared, timeout, |request, expected, current_build, timeout| {
        crate::transaction::apply_installer_update(request, expected, current_build, timeout)
    })
}

fn execute_with(
    prepared: PreparedInstallerUpgrade,
    timeout: Duration,
    apply: impl FnOnce(
        &MaintenanceRequest,
        Option<&ActiveRelease>,
        &str,
        Duration,
    ) -> MaintenanceResult<MaintenanceJournal>,
) -> InstallerUpgradeResult {
    let mut result = prepared.initial_receipt();
    let applied = apply(
        &prepared.request,
        prepared.plan.activation.as_ref(),
        &prepared.plan.current_build_id,
        timeout,
    );
    let journal = read_journal(&prepared.request.journal_path());
    let error = applied.err();
    let Ok(journal) = journal else {
        result.error_code = Some("installer.update_outcome_uncertain".into());
        result.error = error;
        finish_automatic_backup(&prepared, &mut result);
        return result;
    };
    result.phase = Some(journal.phase.clone());
    result.error = error.or_else(|| journal.error_code.clone());
    result.error_code = result.error.as_deref().map(stable_error_code);
    let actual = activation::read_active_release(&prepared.plan.installation_root);
    result.active_build_id = actual
        .as_ref()
        .ok()
        .and_then(|value| value.as_ref())
        .map(|value| {
            value
                .active_build_id
                .as_ref()
                .unwrap_or(&value.base_build_id)
                .clone()
        });
    result.outcome = match journal.phase {
        MaintenancePhase::ActivatedWithoutDataMigration => {
            let candidate = journal
                .activation
                .as_ref()
                .map(|receipt| &receipt.candidate);
            if actual.as_ref().ok().and_then(|value| value.as_ref()) != candidate
                || candidate.is_none()
            {
                result.error_code = Some("installer.activation_result_uncertain".into());
                InstallerUpgradeOutcome::Uncertain
            } else if result.error.is_some() {
                InstallerUpgradeOutcome::CommittedWarning
            } else {
                result.application_started = true;
                InstallerUpgradeOutcome::Committed
            }
        }
        MaintenancePhase::RolledBack => {
            let previous_absent = journal.root_handoff.as_ref().is_some_and(|proof| proof.previously_absent());
            let previous = journal.activation.as_ref().filter(|_| !previous_absent).map(|receipt| &receipt.previous);
            if actual.as_ref().ok().and_then(|value| value.as_ref()) == previous
                && actual.is_ok() && (previous.is_some() || previous_absent) && pending_absent(&prepared.request.data_root)
            {
                if previous_absent { result.active_build_id = Some(prepared.plan.current_build_id.clone()); }
                InstallerUpgradeOutcome::RolledBack
            } else {
                result.error_code = Some("installer.activation_result_uncertain".into());
                InstallerUpgradeOutcome::Uncertain
            }
        }
        MaintenancePhase::Blocked
        | MaintenancePhase::Prepared
        | MaintenancePhase::WaitingForColdStop
        | MaintenancePhase::Staging
        | MaintenancePhase::DataInspected
        | MaintenancePhase::BackingUp
        | MaintenancePhase::BackupComplete => InstallerUpgradeOutcome::Blocked,
        _ => InstallerUpgradeOutcome::Uncertain,
    };
    result.recovery_status = match result.outcome {
        InstallerUpgradeOutcome::Committed | InstallerUpgradeOutcome::CommittedWarning => "committed",
        InstallerUpgradeOutcome::RolledBack => "rolled_back",
        InstallerUpgradeOutcome::Blocked if pending_absent(&prepared.request.data_root)
            && actual.as_ref().ok().is_some_and(|value| value.as_ref() == prepared.plan.activation.as_ref()
                || value.as_ref().is_some_and(|value| value.active_build_id.is_none()
                    && value.base_build_id == prepared.plan.current_build_id
                    && value.data_root == prepared.request.data_root
                    && value.previous_build_id.is_none() && value.session_id == prepared.request.session_id)) => "original_not_replaced",
        _ => "incomplete",
    }.into();
    finish_automatic_backup(&prepared, &mut result);
    result
}

fn finish_automatic_backup(prepared: &PreparedInstallerUpgrade, result: &mut InstallerUpgradeResult) {
    if prepared.plan.backup_mode != InstallerBackupMode::InstallationTemporary { return; }
    result.backup_cleanup = "retained".into();
    if result.outcome == InstallerUpgradeOutcome::Committed && result.application_started {
        progress::stage("cleaning_temporary_backup");
        match crate::automatic_backup::cleanup_payloads(&prepared.request) {
            Ok(()) => result.backup_cleanup = "cleaned".into(),
            Err(error) => {
                result.backup_cleanup = "cleanup_failed".into(); result.outcome = InstallerUpgradeOutcome::CommittedWarning;
                result.error_code = Some("installer.temporary_backup_cleanup_failed".into()); result.error = Some(error);
            }
        }
    }
    if let Err(error) = crate::automatic_backup::persist_result(&prepared.request, result) {
        if result.outcome == InstallerUpgradeOutcome::Committed { result.outcome = InstallerUpgradeOutcome::CommittedWarning; }
        result.error_code = Some("installer.result_preservation_failed".into()); result.error = Some(error);
    }
    progress::stage("completed");
}

fn stable_error_code(error: &str) -> String {
    error
        .split([':', ';', '\r', '\n'])
        .next()
        .unwrap_or("installer.error")
        .to_owned()
}

#[cfg(all(test, windows))]
mod tests;
