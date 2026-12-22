use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::activation::{self, ActiveRelease};
use crate::manifest::{HELPER_PATH, PortableRelease, ProgramOnlyTransition};
use crate::transaction::{inspect_installer_request, prior_backup_retirement_status};
use crate::{
    BackupFormat, BackupRetentionApproval, BackupRetentionOffer, MaintenanceJournal, MaintenancePhase, MaintenanceRequest, MaintenanceResult,
    PriorBackupRetirement, PriorBackupRetirementDiagnostic, new_session_id, read_journal, tree,
};

mod cli;
pub(crate) mod progress;
#[cfg(windows)]
mod recovery;
pub use cli::{is_installer_command, report_installer_rejection, run_installer_command};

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retention_offer: Option<BackupRetentionOffer>,
    #[serde(default)]
    pub backup_format: BackupFormat,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    archive_source: Option<ArchiveSelection>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ArchiveSelection { staging_root: PathBuf, asset_root: PathBuf, descriptor_sha256: String }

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_cleanup_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_preservation_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_output_error: Option<String>,
    pub application_started: bool,
    pub authenticated_owner_readback_performed: bool,
    #[serde(default = "not_requested")]
    pub backup_cleanup: String,
    #[serde(default = "incomplete")]
    pub recovery_status: String,
    #[serde(default)]
    pub retained_result_path: Option<PathBuf>,
    #[serde(default)]
    pub prior_backup_retirement: PriorBackupRetirement,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prior_backup_retirement_error_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prior_backup_retirement_diagnostic: Option<PriorBackupRetirementDiagnostic>,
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
            backup_cleanup_error: None,
            result_preservation_error: None,
            result_output_error: None,
            application_started: false,
            authenticated_owner_readback_performed: false,
            backup_cleanup: not_requested(), recovery_status: incomplete(), retained_result_path: None,
            prior_backup_retirement: PriorBackupRetirement::NotRequested, prior_backup_retirement_error_code: None,
            prior_backup_retirement_diagnostic: None,
        }
    }

    fn rejected_selection(error: String, plan: &InstallerUpgradePlan) -> Self {
        let mut report = Self::rejected(error);
        report.current_build_id = Some(plan.current_build_id.clone());
        report.candidate_build_id = Some(plan.candidate_build_id.clone());
        report.active_build_id = Some(plan.current_build_id.clone());
        report.recovery_status = "original_not_replaced".into();
        report
    }
}

/// An OS-local program maintenance selection, not a desktop/person capability.
/// Only preparation can construct the request; caller JSON is never its Data authority.
pub struct PreparedInstallerUpgrade {
    plan: InstallerUpgradePlan,
    request: MaintenanceRequest,
    helper_proof: VerifiedCandidateHelper,
    retention_confirmation: Option<String>,
    waive_p17_recovery: bool,
}

// Only the candidate-helper path and inventory check can mint this proof.
#[derive(Clone, Debug)]
pub(crate) struct VerifiedCandidateHelper {
    candidate_manifest_sha256: String,
    archive_descriptor_sha256: Option<String>,
}

impl VerifiedCandidateHelper {
    pub(crate) fn classify(&self, candidate: &PortableRelease, current: &PortableRelease) -> MaintenanceResult<ProgramOnlyTransition> {
        self.require_manifest(candidate)?;
        if self.archive_descriptor_sha256.is_some() {
            crate::manifest::classify_verified_setup_transition(candidate, current)
        } else {
            candidate.classify_program_only_transition(current)
        }
    }

    pub(crate) fn require_manifest(&self, candidate: &PortableRelease) -> MaintenanceResult<()> {
        if candidate.manifest_sha256() != Some(self.candidate_manifest_sha256.as_str()) {
            return Err("installer.upgrade_plan_changed".into());
        }
        Ok(())
    }

    pub(crate) fn archive_descriptor_sha256(&self) -> Option<&str> {
        self.archive_descriptor_sha256.as_deref()
    }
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
            backup_cleanup_error: None,
            result_preservation_error: None,
            result_output_error: None,
            application_started: false,
            authenticated_owner_readback_performed: false,
            backup_cleanup: if self.plan.backup_mode == InstallerBackupMode::InstallationTemporary { "retained".into() } else { not_requested() },
            recovery_status: incomplete(), retained_result_path: None,
            prior_backup_retirement: PriorBackupRetirement::NotRequested, prior_backup_retirement_error_code: None,
            prior_backup_retirement_diagnostic: None,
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
    preview_with_archive(selection, helper, None, false, None).map(|(plan, _, _)| plan)
}

fn preview_with_archive(selection: &InstallerUpgradeSelection, helper: &Path, archive_source: Option<ArchiveSelection>,
    embedded_helper: bool, bound_installation: Option<&Path>)
    -> MaintenanceResult<(InstallerUpgradePlan, ProgramOnlyTransition, VerifiedCandidateHelper)> {
    if bound_installation.is_some_and(|bound| selection.installation_root != bound || !selection.backup_root.as_os_str().is_empty()) {
        return Err("installer.bound_installation_changed".into());
    }
    for root in [&selection.installation_root, &selection.candidate_root] {
        crate::install::local_windows_absolute_path(root)?;
    }
    let installation_root = tree::canonical_root(&selection.installation_root)?;
    let candidate_root = tree::canonical_root(&selection.candidate_root)?;
    let archive_source = archive_source.map(|mut source| -> MaintenanceResult<ArchiveSelection> {
        crate::install::local_windows_absolute_path(&source.staging_root)?;
        source.staging_root = tree::canonical_root(&source.staging_root)?;
        source.asset_root = tree::canonical_container(&source.asset_root)?;
        if candidate_root != source.staging_root.join("payload") || !crate::manifest::lower_hex(&source.descriptor_sha256, 64) {
            return Err("installer.program_staging_scope_invalid".into());
        }
        Ok(source)
    }).transpose()?;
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
    let required_data = bound_installation.map(|_| installation_root.join("data"));
    let activation = activation::read_active_record_in_scope(&installation_root, required_data.as_deref())?
        .map(|(descriptor, _)| descriptor);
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
    tree::safe_file(helper)?;
    let actual_helper = helper
        .canonicalize()
        .map_err(|_| "installer.helper_unavailable")?;
    let expected_helper = if embedded_helper {
        archive_source.as_ref().ok_or("installer.program_staging_scope_invalid")?.staging_root.join("yichen-updater.exe")
    } else { candidate_root.join(HELPER_PATH) };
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
    if let Some(source) = archive_source.as_ref() {
        crate::installer_program::bind_installer_preview(&source.staging_root, &source.asset_root, &source.descriptor_sha256, &candidate)?;
    }
    let helper_proof = VerifiedCandidateHelper {
        candidate_manifest_sha256: candidate.manifest_sha256().ok_or("installer.sealed_candidate_required")?.into(),
        archive_descriptor_sha256: archive_source.as_ref().map(|source| source.descriptor_sha256.clone()),
    };
    let mut plan = InstallerUpgradePlan {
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
        retention_offer: None,
        backup_format: BackupFormat::FullTreeV1,
        archive_source,
    };
    let preview = inspect_installer_request(&request_for_plan(&plan), &helper_proof)?;
    if preview.pending.is_some() {
        return Err("maintenance.previous_update_unresolved".into());
    }
    plan.retention_offer = preview.retention_offer;
    plan.backup_format = preview.backup_format;
    if plan.archive_source.is_some() && plan.backup_format != BackupFormat::DataOnlyV2 {
        return Err("maintenance.update.archive_apply_scope_invalid".into());
    }
    Ok((plan, preview.transition, helper_proof))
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
    let (plan, _, helper_proof) = preview_with_archive(selection, helper, None, false, None)?;
    prepare_plan_with_confirmation(plan, confirmed, helper_proof, None)
}

#[cfg(all(test, windows))]
pub(crate) fn verified_archive_fixture(selection: &InstallerUpgradeSelection, staging: &Path, assets: &Path, descriptor: &str)
    -> MaintenanceResult<VerifiedCandidateHelper> {
    let source = ArchiveSelection { staging_root: staging.to_owned(), asset_root: assets.to_owned(), descriptor_sha256: descriptor.into() };
    preview_with_archive(selection, &staging.join("yichen-updater.exe"), Some(source), true, None).map(|(_, _, proof)| proof)
}

#[cfg(all(test, windows))]
pub(crate) fn run_ordinary_archive_fixture(
    selection: &InstallerUpgradeSelection, staging: &Path, assets: &Path, descriptor: &str,
    apply: impl FnOnce(&MaintenanceRequest) -> MaintenanceJournal,
) -> MaintenanceJournal {
    // Exercise the real result classifier and persisted receipt, not a synthesized success.
    let source = ArchiveSelection { staging_root: staging.into(), asset_root: assets.into(), descriptor_sha256: descriptor.into() };
    let (plan, _, proof) = preview_with_archive(selection, &staging.join("yichen-updater.exe"), Some(source), true, None).unwrap();
    let prepared = prepare_plan_with_confirmation(plan.clone(), &plan, proof, None).unwrap();
    let result = execute_with(prepared, Duration::ZERO, |request, _, _, _| Ok(apply(request)));
    assert_eq!(result.outcome, InstallerUpgradeOutcome::Committed, "{result:?}");
    assert!(result.retained_result_path.unwrap().is_file());
    read_journal(&result.journal_path.unwrap()).unwrap()
}

fn prepare_plan_with_confirmation(plan: InstallerUpgradePlan, confirmed: &InstallerUpgradePlan,
    helper_proof: VerifiedCandidateHelper,
    confirmation: Option<BackupRetentionApproval<'_>>) -> MaintenanceResult<PreparedInstallerUpgrade> {
    if &plan != confirmed {
        if plan.retention_offer != confirmed.retention_offer { return Err("maintenance.retention_approval_changed".into()); }
        return Err("installer.upgrade_plan_changed".into());
    }
    crate::transaction::retention::require_confirmation(plan.retention_offer.as_ref(), confirmation)?;
    let request = request_for_plan(&plan).normalize()?;
    Ok(PreparedInstallerUpgrade { plan, request, helper_proof, retention_confirmation: confirmation.map(|value| value.confirmation_sha256.to_owned()),
        waive_p17_recovery: confirmation.is_some_and(|value| value.waive_p17_recovery) })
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
    execute_installer_upgrade_with_archive(prepared, timeout, None)
}

fn execute_installer_upgrade_with_archive(prepared: PreparedInstallerUpgrade, timeout: Duration,
    archive: Option<&mut crate::managed::archive::VerifiedProgramArchive>) -> InstallerUpgradeResult {
    let confirmation = prepared.retention_confirmation.clone();
    let waive_p17_recovery = prepared.waive_p17_recovery;
    let helper_proof = prepared.helper_proof.clone();
    execute_with(prepared, timeout, |request, expected, current_build, timeout| {
        let approval = confirmation.as_deref().map(|confirmation_sha256| BackupRetentionApproval { confirmation_sha256, waive_p17_recovery });
        crate::transaction::apply_installer_update(request, expected, current_build, &helper_proof, approval, timeout, archive)
    })
}

#[cfg(windows)]
fn confirmed_flat_rollback(prepared: &PreparedInstallerUpgrade, journal: &MaintenanceJournal,
    completed: &MaintenanceJournal) -> bool {
    let plan = &prepared.plan;
    plan.installation_layout == InstallerInstallationLayout::FlatDefaultData
        && plan.activation.is_none()
        && plan.backup_mode == InstallerBackupMode::InstallationTemporary
        && plan.backup_format == BackupFormat::DataOnlyV2
        && completed.request == prepared.request
        && journal.request == prepared.request
        && journal.previous_version == plan.current_version
        && journal.candidate_version == plan.candidate_version
        && journal.recovery_point.as_ref().is_some_and(|point|
            point.candidate_manifest_sha256 == prepared.helper_proof.candidate_manifest_sha256)
        && crate::transaction::retention::verify_flat_rollback_origin(journal, completed)
            .is_ok_and(|release| release.build_id.as_deref() == Some(plan.current_build_id.as_str())
                && release.version == plan.current_version)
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
    let error = applied.as_ref().err().cloned();
    let Ok(journal) = journal else {
        if let Some(error) = error.as_ref().filter(|error| is_retention_rejection(error)) {
            return InstallerUpgradeResult::rejected_selection(error.clone(), &prepared.plan);
        }
        result.error_code = Some("installer.update_outcome_uncertain".into());
        result.error = error;
        finish_automatic_backup(&prepared, &mut result);
        return result;
    };
    result.phase = Some(journal.phase.clone());
    result.error = error.or_else(|| journal.error_code.clone());
    result.error_code = result.error.as_deref().map(stable_error_code);
    let actual = activation::read_active_release_for_data(&prepared.plan.installation_root, &prepared.plan.data_root);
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
            #[cfg(windows)]
            let flat_restored = matches!(actual.as_ref(), Ok(None))
                && applied.as_ref().is_ok_and(|completed| confirmed_flat_rollback(&prepared, &journal, completed));
            #[cfg(not(windows))]
            let flat_restored = false;
            if flat_restored || (actual.as_ref().ok().and_then(|value| value.as_ref()) == previous
                && actual.is_ok() && (previous.is_some() || previous_absent) && pending_absent(&prepared.request.data_root))
            {
                if previous_absent || flat_restored { result.active_build_id = Some(prepared.plan.current_build_id.clone()); }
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
    if matches!(result.outcome, InstallerUpgradeOutcome::Committed | InstallerUpgradeOutcome::CommittedWarning) {
        (result.prior_backup_retirement, result.prior_backup_retirement_error_code, result.prior_backup_retirement_diagnostic)
            = prior_backup_retirement_status(&journal);
        if result.prior_backup_retirement == PriorBackupRetirement::RetainedWarning {
            result.outcome = InstallerUpgradeOutcome::CommittedWarning;
        }
    }
    finish_automatic_backup(&prepared, &mut result);
    result
}

fn finish_automatic_backup(prepared: &PreparedInstallerUpgrade, result: &mut InstallerUpgradeResult) {
    if prepared.plan.backup_mode != InstallerBackupMode::InstallationTemporary { return; }
    result.backup_cleanup = "retained".into();
    if let Err(error) = crate::automatic_backup::persist_result(&prepared.request, result) {
        if result.outcome == InstallerUpgradeOutcome::Committed { result.outcome = InstallerUpgradeOutcome::CommittedWarning; }
        result.result_preservation_error = Some(error);
    }
    progress::stage("completed");
}

fn is_retention_rejection(error: &str) -> bool {
    matches!(error, "maintenance.retention_approval_unexpected" | "maintenance.retention_confirmation_required"
        | "maintenance.retention_approval_changed" | "maintenance.retention_p17_waiver_required" | "maintenance.retention_p17_waiver_unexpected")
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
