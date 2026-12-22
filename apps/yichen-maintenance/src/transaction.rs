use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use crate::cold::ColdLease;
use crate::data_scope::{BackupDataScope, LEGACY_BROWSER_DIRECTORIES, QUARANTINED_BROWSER_DIRECTORIES, RetainedWebviewMembers};
use crate::manifest::{PortableRelease, ProgramOnlyTransition, ReleaseFile, lower_hex, sha256_file, sha256_file_observed};
use crate::installer_upgrade::{VerifiedCandidateHelper, progress};
use crate::managed::archive::VerifiedProgramArchive;
use crate::{MaintenanceResult, PENDING_FILE, tree};
use crate::activation::{self, ActiveRelease};

pub(crate) const JOURNAL_FILE: &str = "maintenance-journal.json";
pub(crate) const INVENTORY_FILE: &str = "backup-inventory.json";
const PROGRAM_ONLY_SCOPE: &str = "whole_release_program_only_no_data_migration";
const DEFERRED_EMPTY_MEME_PROGRAM_SCOPE: &str = "whole_release_program_only_deferred_empty_meme_initialization";
const REVIEWED_A08_PROGRAM_SCOPE: &str = "whole_release_program_only_reviewed_a08_catalog_declaration";
const REVIEWED_MANAGED_PROGRAM_SCOPE: &str = "whole_release_program_only_reviewed_managed_state_declaration";
const REVIEWED_SHORT_PROGRAM_SCOPE: &str = "whole_release_program_only_reviewed_a09_short_slots";
const BROWSER_MODULE_V2_PROGRAM_SCOPE: &str = "whole_release_program_only_reviewed_browser_module_v2";
const LOCAL_021_PROGRAM_SCOPE: &str = "whole_release_program_only_reviewed_local_020_to_021";
const LOCAL_022_PROGRAM_SCOPE: &str = "whole_release_program_only_reviewed_local_021_to_022";
const LOCAL_024_PROGRAM_SCOPE: &str = "whole_release_program_only_reviewed_local_023_to_024";
const LOCAL_026_PROGRAM_SCOPE: &str = "whole_release_program_only_reviewed_local_026";
const P17_BOOTSTRAP_SCOPE: &str = "whole_release_program_only_deferred_p17_server_schema_35_to_36";
pub(crate) const SHORT_JOURNAL: u32 = 3;

mod deferred_memes;
pub(crate) mod handoff;
mod legacy_browser_cleanup;
pub(crate) mod retention;
pub use retention::{BackupFormat, BackupRetentionApproval, BackupRetentionOffer, PriorBackupRetirement,
    PriorBackupRetirementDiagnostic, PriorBackupRetirementPhase};
#[cfg(windows)]
mod p17_recovery;
#[cfg(windows)]
pub(crate) mod setup_recovery;
#[cfg(windows)]
pub use p17_recovery::{P17RecoveryReceipt, recover_p17_bootstrap};
#[cfg(windows)]
pub use p17_recovery::{Local023To024RecoveryReceipt, recover_local_023_to_024};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MaintenanceRequest {
    pub program_root: PathBuf, pub data_root: PathBuf,
    #[serde(default)]
    pub installation_root: Option<PathBuf>,
    pub candidate_root: PathBuf, pub backup_root: PathBuf,
    pub session_id: String, pub expected_build_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MaintenancePhase {
    Prepared, WaitingForColdStop, Staging, DataInspected, BackingUp, BackupComplete,
    ReplacingProgram, AwaitingOwnerValidation, Validated,
    ActivatedWithoutDataMigration,
    PreservingFailedState, Restoring, RolledBack, Blocked,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OwnerValidation {
    pub person_id: String, pub workspace_database_key: String,
    pub postgres_read_ok: bool, pub xingshi_formal_read_ok: bool,
    pub beichen_notebook_read_ok: bool, pub checked_at_ms: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MaintenanceJournal {
    pub schema_version: u32, pub request: MaintenanceRequest, pub phase: MaintenancePhase,
    pub updated_at_ms: u64, pub previous_version: String, pub candidate_version: String,
    pub inventory_sha256: Option<String>, pub read_only_inspection: Option<serde_json::Value>,
    pub owner_validation: Option<OwnerValidation>, pub error_code: Option<String>,
    #[serde(default)]
    pub activation: Option<ActivationReceipt>,
    #[serde(default)]
    pub program_only_validation: Option<ProgramOnlyValidation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) root_handoff: Option<handoff::RootHandoff>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) p17_bootstrap: Option<P17BootstrapBinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) recovery_point: Option<retention::RecoveryPointV2>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) setup_archive_descriptor_sha256: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DirectoryIdentity { volume: u64, file_id: [u8; 16], created: i64 }

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct P17BootstrapBinding {
    installation: DirectoryIdentity,
    data_root: DirectoryIdentity,
    backup_session: DirectoryIdentity,
    old_data: DirectoryIdentity,
    old_program: DirectoryIdentity,
    recovery_owner: DirectoryIdentity,
    old_data_members_dacl_sha256: String,
    live_data_root_dacl_sha256: String,
    identity_selection_sha256: String,
    candidate_manifest_sha256: String,
    original_activation_json: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Local023To024Binding {
    schema_version: u32,
    recovery_owner: DirectoryIdentity,
    old_data_members_dacl_sha256: String,
    live_data_root_dacl_sha256: String,
    helper_sha256: String,
}

impl MaintenanceJournal {
    pub(crate) fn retains_deferred_owner_backup(&self) -> bool {
        self.p17_bootstrap.is_some() || self.program_only_validation.as_ref()
            .is_some_and(|validation| matches!(validation.scope.as_str(), P17_BOOTSTRAP_SCOPE | LOCAL_024_PROGRAM_SCOPE))
            || self.recovery_point.as_ref().is_some_and(|point| point.local_023_to_024.is_some())
    }

    #[cfg(windows)]
    pub(crate) fn ordinary_data_backup(&self) -> bool {
        self.schema_version == SHORT_JOURNAL && !self.retains_deferred_owner_backup()
            && self.recovery_point.as_ref().is_some_and(|point| point.builtin_model_move.is_none())
            && self.owner_validation.is_none() && self.root_handoff.is_none()
            && self.program_only_validation.as_ref().is_some_and(|validation|
                validation.scope == PROGRAM_ONLY_SCOPE && validation.owner_contracts_unchanged
                    && validation.data_snapshot_unchanged && validation.legacy_browser_cleanup.is_none())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActivationReceipt {
    pub previous: ActiveRelease,
    pub candidate: ActiveRelease,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProgramOnlyValidation {
    pub scope: String,
    pub data_snapshot_unchanged: bool,
    pub owner_contracts_unchanged: bool,
    pub authenticated_owner_readback_performed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub legacy_browser_cleanup: Option<LegacyBrowserCleanupReceipt>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LegacyBrowserCleanupReceipt {
    outcome: LegacyBrowserCleanupOutcome,
    pending_profile_roots: usize,
    pending_service_roots: usize,
    removed_roots: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    retained_profile_roots: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    retained_service_roots: usize,
}

fn is_zero(value: &usize) -> bool { *value == 0 }

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum LegacyBrowserCleanupOutcome { PendingNativeCleanup, ObservedAbsent, RetainedNotMigrated }

#[derive(Clone, Debug, Serialize)]
pub struct MaintenancePreview {
    pub request: MaintenanceRequest, pub current_release: PortableRelease,
    pub candidate_release: PortableRelease, pub postgres_major_version: Option<u32>,
    pub pending: Option<MaintenanceJournal>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retention_offer: Option<BackupRetentionOffer>,
    pub backup_format: BackupFormat,
    #[serde(skip)]
    data_scope: BackupDataScope,
    #[serde(skip)]
    pub(crate) transition: ProgramOnlyTransition,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct UpdateBackupPlan { format: BackupFormat, scope: BackupDataScope }

impl UpdateBackupPlan {
    fn for_transition(format: BackupFormat, transition: ProgramOnlyTransition) -> Self {
        let scope = if transition.uses_browser_module_v2_scope() {
            if format == BackupFormat::DataOnlyV2 {
                BackupDataScope::IdentityBrowserModuleV2AndComponentWebviewRetainedV1
            } else { BackupDataScope::IdentityBrowserModuleV2RetainedV1 }
        } else if format == BackupFormat::DataOnlyV2 { BackupDataScope::IdentityWebviewLocalExceptionsV3 }
        else { BackupDataScope::Full };
        Self { format, scope }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct BackupInventory {
    #[serde(skip)]
    data_scope: BackupDataScope,
    program: Vec<ReleaseFile>, data: Vec<ReleaseFile>,
    program_directories: Vec<String>, data_directories: Vec<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ScopedBackupInventory<T> {
    schema_version: u32,
    data_scope: BackupDataScope,
    inventory: T,
}
#[derive(Serialize, Deserialize)]
struct PendingUpdate { schema_version: u32, journal: PathBuf, session_id: String, build_id: String }

pub fn new_session_id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("{:x}", Sha256::digest(format!("{}:{}:{sequence}", std::process::id(), now_ms()).as_bytes()))
}
fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default()
        .as_millis().try_into().unwrap_or(u64::MAX)
}

impl MaintenanceRequest {
    pub fn installation_root(&self) -> &Path {
        self.installation_root.as_deref().unwrap_or(&self.program_root)
    }
    pub fn normalize(&self) -> MaintenanceResult<Self> {
        self.normalize_scopes(true)
    }
    fn normalize_scopes(&self, require_candidate: bool) -> MaintenanceResult<Self> {
        if !lower_hex(&self.session_id, 64) || !lower_hex(&self.expected_build_id, 64) {
            return Err("maintenance.request_invalid".into());
        }
        let value = Self {
            program_root: tree::canonical_root(&self.program_root)?, data_root: tree::canonical_root(&self.data_root)?,
            installation_root: self.installation_root.as_ref().map(|root| tree::canonical_root(root)).transpose()?,
            candidate_root: if require_candidate { tree::canonical_root(&self.candidate_root)? } else { self.candidate_root.clone() },
            backup_root: crate::automatic_backup::canonical_backup(&tree::canonical_root(self.installation_root())?, &self.backup_root)?,
            session_id: self.session_id.clone(), expected_build_id: self.expected_build_id.clone(),
        };
        let automatic = crate::automatic_backup::is_root(value.installation_root(), &value.backup_root);
        if !automatic {
            for (left, right) in [(value.installation_root(), &value.backup_root), (&value.data_root, &value.backup_root)] {
                if tree::overlaps(left, right)? { return Err("maintenance.roots_overlap".into()); }
            }
        }
        if require_candidate {
            for root in [value.installation_root(), value.data_root.as_path()].into_iter().chain((!automatic).then_some(value.backup_root.as_path())) {
                if tree::overlaps(root, &value.candidate_root)? { return Err("maintenance.roots_overlap".into()); }
            }
        }
        if tree::overlaps(value.installation_root(), &value.data_root)? && value.data_root != value.installation_root().join("data") {
            return Err("maintenance.nested_data_root_not_supported".into());
        }
        if value.data_root != value.installation_root().join("data") && value.installation_root().join("data").exists() {
            return Err("maintenance.ambiguous_data_root".into());
        }
        Ok(value)
    }
    pub fn journal_path(&self) -> PathBuf {
        self.backup_root.join(crate::automatic_backup::session_name(self)).join(JOURNAL_FILE)
    }
}

pub fn inspect_request(request: &MaintenanceRequest) -> MaintenanceResult<MaintenancePreview> {
    inspect_start(request, UpdateEntry::Generic)
}

pub(crate) fn inspect_installer_request(request: &MaintenanceRequest,
    helper: &VerifiedCandidateHelper) -> MaintenanceResult<MaintenancePreview> {
    inspect_start(request, UpdateEntry::Installer(helper))
}

pub(crate) fn inspect_signed_desktop_request(request: &MaintenanceRequest,
    authorization: &crate::updates::package::DesktopUpgradeAuthorization) -> MaintenanceResult<MaintenancePreview> {
    inspect_start(request, UpdateEntry::SignedDesktop(authorization))
}

#[derive(Clone, Copy)]
enum UpdateEntry<'a> {
    Generic,
    Installer(&'a VerifiedCandidateHelper),
    SignedDesktop(&'a crate::updates::package::DesktopUpgradeAuthorization),
}

fn classify_new_transaction(candidate: &PortableRelease, current: &PortableRelease,
    entry: UpdateEntry<'_>) -> MaintenanceResult<ProgramOnlyTransition> {
    use crate::manifest::p17_bootstrap::formal_upgrade;
    let transition = match entry {
        UpdateEntry::Installer(helper) => helper.classify(candidate, current),
        _ => candidate.classify_program_only_transition(current),
    }?;
    if transition == ProgramOnlyTransition::ReviewedBrowserModuleV2OwnerForward && !matches!(entry, UpdateEntry::Installer(_)) {
        return Err("maintenance.reviewed_owner_forward_requires_installer".into());
    }
    if transition == ProgramOnlyTransition::ReviewedLocal023To024 && !matches!(entry, UpdateEntry::Installer(_)) {
        return Err("maintenance.local_023_to_024_verified_setup_required".into());
    }
    if transition == ProgramOnlyTransition::ReviewedLocal026 && !matches!(entry, UpdateEntry::Installer(_)) {
        return Err("maintenance.local_026_verified_setup_required".into());
    }
    let formal_desktop = formal_upgrade::targets(&candidate.version)
        && transition == ProgramOnlyTransition::SameBrowserModuleV2Contract;
    match entry {
        UpdateEntry::SignedDesktop(authorization) => authorization.require_manifests(current, candidate)?,
        _ if formal_desktop => return Err(crate::updates::package::DESKTOP_REQUIRED.into()),
        UpdateEntry::Installer(_) => {},
        UpdateEntry::Generic if [current, candidate].into_iter().any(formal_upgrade::needs_verified_entry) =>
            return Err(crate::updates::package::DESKTOP_REQUIRED.into()),
        UpdateEntry::Generic => {}
    }
    Ok(transition)
}

fn inspect_start(request: &MaintenanceRequest, entry: UpdateEntry<'_>) -> MaintenanceResult<MaintenancePreview> {
    let request = request.normalize()?;
    #[cfg(windows)]
    {
        crate::repair::require_resolved(request.installation_root())?;
        crate::repair::require_models_resolved(request.installation_root())?;
    }
    tree::reject_resource_payload(&request.candidate_root)?;
    let active = activation::verify_resource_scope(request.installation_root(), &request.program_root, &request.data_root)?;
    let current_release = PortableRelease::read(&request.program_root)?;
    let candidate_release = PortableRelease::read(&request.candidate_root)?;
    candidate_release.validate_update_package()?;
    let transition = classify_new_transaction(&candidate_release, &current_release, entry)?;
    let backup_format = retention::format(&request, &current_release, &candidate_release)?;
    require_local_024_backup_plan(transition, backup_format, &current_release, &candidate_release)?;
    if candidate_release.build_id.as_deref() != Some(&request.expected_build_id) {
        return Err("maintenance.selected_build_changed".into());
    }
    let plan = validate_activation_plan(&request, active.as_ref(), &current_release, &candidate_release, transition, backup_format)?;
    let postgres_major_version = postgres_major(&request.data_root)?;
    if postgres_major_version.is_some_and(|major| candidate_release.maintenance.as_ref()
        .is_none_or(|support| support.postgres_major_version != major)) {
        return Err("maintenance.postgres_major_not_supported".into());
    }
    Ok(MaintenancePreview { pending: read_pending(&request.program_root, &request.data_root)?,
        request, current_release, candidate_release, postgres_major_version, retention_offer: plan.retention_offer().cloned(),
        backup_format, data_scope: UpdateBackupPlan::for_transition(backup_format, transition).scope, transition })
}

fn require_local_024_backup_plan(transition: ProgramOnlyTransition, format: BackupFormat,
    current: &PortableRelease, candidate: &PortableRelease) -> MaintenanceResult<()> {
    if transition == ProgramOnlyTransition::ReviewedLocal026 && format != BackupFormat::DataOnlyV2 {
        return Err("maintenance.local_026_native_cold_backup_required".into());
    }
    if transition == ProgramOnlyTransition::ReviewedLocal023To024 {
        if format != BackupFormat::DataOnlyV2 {
            return Err("maintenance.local_023_to_024_native_cold_backup_required".into());
        }
        if candidate.has_detached_builtin_models() != current.has_detached_builtin_models() {
            return Err("maintenance.local_023_to_024_model_storage_transition_not_reviewed".into());
        }
    }
    Ok(())
}

struct ActivationPlan {
    old_base: Option<PortableRelease>,
    #[cfg(windows)]
    retirement: Option<retention::Plan>,
}

impl ActivationPlan {
    fn retention_offer(&self) -> Option<&BackupRetentionOffer> {
        #[cfg(windows)]
        { self.retirement.as_ref().map(|plan| &plan.offer) }
        #[cfg(not(windows))]
        { None }
    }
}

fn validate_activation_plan(request: &MaintenanceRequest, active: Option<&ActiveRelease>, current: &PortableRelease,
    candidate: &PortableRelease, transition: ProgramOnlyTransition, backup_format: BackupFormat) -> MaintenanceResult<ActivationPlan> {
    if let Some(active) = active { activation::verify_selected_release(active, current)?; }
    let installation = request.installation_root();
    let short = candidate.startup_protocol() == Some(activation::SHORT_STARTUP_PROTOCOL);
    let slots = if short { activation::inspect_short_slot(installation, &request.expected_build_id, active) } else { Ok(()) };
    #[cfg(windows)]
    let retirement = match slots {
        Ok(()) => None,
        Err(error) if error == "maintenance.release_retention_action_required" && backup_format == BackupFormat::DataOnlyV2 => {
            // Only an exact live inactive slot can require inspecting an old
            // session. A free slot never depends on historical backup material.
            let Some(active) = active else { return Err(error); };
            let Some(build) = active.previous_build_id.as_deref() else { return Err(error); };
            let inactive = activation::slot_path(installation, activation::SHORT_STARTUP_PROTOCOL, build)?;
            match activation::inspect_short_slot_with_retention(installation, &request.expected_build_id, Some(active), Some(&inactive)) {
                Err(slot_error) if slot_error == "maintenance.retention_approval_changed" => return Err(error),
                result => result?,
            }
            Some(retention::observe(request, active, inactive, current, candidate, transition)?.ok_or(error)?)
        }
        Err(error) => return Err(error),
    };
    #[cfg(not(windows))]
    { let _ = backup_format; slots?; }
    let old_base = if short && transition == ProgramOnlyTransition::ReviewedA09ShortSlots {
        #[cfg(not(windows))]
        return Err("maintenance.legacy_root_handoff_platform_unsupported".into());
        #[cfg(windows)]
        {
            if active.is_none() && request.data_root != installation.join("data") {
                return Err("installer.external_data_locator_required".into());
            }
            Some(handoff::admit_layout(installation, active)?)
        }
    } else { None };
    Ok(ActivationPlan { old_base, #[cfg(windows)] retirement })
}

fn postgres_major(data: &Path) -> MaintenanceResult<Option<u32>> {
    let path = data.join("postgres/cluster/PG_VERSION");
    if !path.exists() { return Ok(None); }
    tree::safe_file(&path)?;
    if fs::metadata(&path).map_err(|_| "maintenance.postgres_version_unavailable")?.len() > 32 {
        return Err("maintenance.postgres_version_invalid".into());
    }
    let value = fs::read_to_string(path).map_err(|_| "maintenance.postgres_version_unavailable")?;
    Ok(Some(value.trim().parse().map_err(|_| "maintenance.postgres_version_invalid")?))
}

fn save_journal(path: &Path, journal: &mut MaintenanceJournal, phase: MaintenancePhase) -> MaintenanceResult<()> {
    let mut updated = journal.clone();
    updated.phase = phase; updated.updated_at_ms = now_ms().max(journal.updated_at_ms.saturating_add(1));
    let previous = path.with_extension("previous.json");
    let next = path.with_extension("next.json");
    if next.exists() {
        tree::safe_file(&next)?;
        let retained = path.with_extension(format!("interrupted-{}.json", now_ms()));
        if retained.exists() { return Err("maintenance.interrupted_journal_requires_preservation".into()); }
        fs::rename(&next, retained).map_err(|error| tree::journal_io_error("preserve_interrupted", &error))?;
    }
    if path.exists() {
        tree::safe_file(path)?;
        if previous.exists() { tree::safe_file(&previous)?; }
        fs::copy(path, &previous).map_err(|error| tree::journal_io_error("copy_previous", &error))?;
    }
    if updated.schema_version == SHORT_JOURNAL { tree::durable_write_json(path, &updated)?; }
    else { tree::atomic_write_json(path, &updated)?; }
    if updated.phase != MaintenancePhase::WaitingForColdStop {
        if let Ok(serde_json::Value::String(stage)) = serde_json::to_value(&updated.phase) {
            crate::installer_upgrade::progress::stage(&stage);
        }
    }
    *journal = updated;
    Ok(())
}

pub fn read_journal(path: &Path) -> MaintenanceResult<MaintenanceJournal> {
    let parent = path.parent().ok_or("maintenance.journal_path_invalid")?;
    let parent = tree::canonical_root(parent)?;
    let mut candidates = Vec::new();
    for candidate in [path.to_path_buf(), path.with_extension("previous.json")] {
        if !candidate.exists() { continue; }
        tree::safe_file(&candidate)?;
        if fs::metadata(&candidate).map_err(|_| "maintenance.journal_unreadable")?.len() > 2 * 1024 * 1024 {
            return Err("maintenance.journal_too_large".into());
        }
        if let Ok(bytes) = fs::read(candidate) {
            if let Ok(journal) = serde_json::from_slice::<MaintenanceJournal>(&bytes) { candidates.push(journal); }
        }
    }
    let journal = candidates.into_iter().max_by_key(|journal| journal.updated_at_ms)
        .ok_or("maintenance.journal_invalid")?;
    validate_journal_location(journal, &parent)
}

pub(crate) fn validate_journal_location(mut journal: MaintenanceJournal, parent: &Path) -> MaintenanceResult<MaintenanceJournal> {
    journal.request = journal.request.normalize_scopes(false)?;
    validate_journal_binding(&journal, parent)?;
    Ok(journal)
}

// History can retain this exact activation evidence even after a known program
// slot has been retired. Effectful transaction readers still normalize the live
// scope above; history consumers must independently bind installation and Data.
pub(crate) fn validate_journal_binding(journal: &MaintenanceJournal, parent: &Path) -> MaintenanceResult<()> {
    if !matches!(journal.schema_version, 1 | 2 | SHORT_JOURNAL) || journal.request.journal_path() != parent.join(JOURNAL_FILE)
        || journal.schema_version != SHORT_JOURNAL && journal.root_handoff.is_some() {
        return Err("maintenance.journal_path_invalid".into());
    }
    if journal.schema_version == 1 && crate::automatic_backup::is_root(journal.request.installation_root(), &journal.request.backup_root) {
        return Err("maintenance.automatic_backup_legacy_recovery_not_supported".into());
    }
    if journal.schema_version >= 2 {
        if let Some(receipt) = &journal.activation {
            let installation = journal.request.installation_root();
            let previous_resource = activation::resource_path(installation, Some(&receipt.previous))?;
            let candidate_protocol = if journal.schema_version == SHORT_JOURNAL { activation::SHORT_STARTUP_PROTOCOL } else { 1 };
            if receipt.previous.installation_root != installation || receipt.candidate.installation_root != installation
                || receipt.previous.data_root != journal.request.data_root || receipt.candidate.data_root != journal.request.data_root
                || receipt.candidate.session_id != journal.request.session_id
                || receipt.candidate.active_build_id.as_deref() != Some(journal.request.expected_build_id.as_str())
                || receipt.candidate.previous_build_id != receipt.previous.active_build_id
                || receipt.candidate.base_build_id != receipt.previous.base_build_id
                || receipt.candidate.schema_version != candidate_protocol
                || !matches!(receipt.previous.schema_version, 1 | activation::SHORT_STARTUP_PROTOCOL)
                || journal.schema_version == 2 && receipt.previous.schema_version != 1
                || previous_resource != journal.request.program_root {
                return Err("maintenance.activation_receipt_scope_mismatch".into());
            }
            if let Some(proof) = &journal.root_handoff {
                proof.validate(&receipt.previous, &journal.request.session_id)?;
            } else if journal.schema_version == SHORT_JOURNAL && receipt.previous.schema_version == 1
                && matches!(journal.phase, MaintenancePhase::ReplacingProgram | MaintenancePhase::PreservingFailedState
                    | MaintenancePhase::Restoring | MaintenancePhase::RolledBack | MaintenancePhase::ActivatedWithoutDataMigration)
            {
                return Err("maintenance.activation_receipt_scope_mismatch".into());
            }
            if journal.schema_version == SHORT_JOURNAL {
                activation::validate_descriptor(installation, &receipt.previous)?;
                activation::validate_descriptor(installation, &receipt.candidate)?;
            }
        } else if journal.root_handoff.is_some() {
            return Err("maintenance.activation_receipt_scope_mismatch".into());
        }
    }
    retention::validate_layout(journal)
}

pub fn read_pending(program: &Path, data: &Path) -> MaintenanceResult<Option<MaintenanceJournal>> {
    let path = data.join(PENDING_FILE);
    if !path.exists() { return Ok(None); }
    tree::safe_file(&path)?;
    if fs::metadata(&path).map_err(|_| "maintenance.pending_unreadable")?.len() > 16 * 1024 {
        return Err("maintenance.pending_invalid".into());
    }
    let pending: PendingUpdate = serde_json::from_slice(&fs::read(path)
        .map_err(|_| "maintenance.pending_unreadable")?).map_err(|_| "maintenance.pending_invalid")?;
    let journal = read_journal(&pending.journal)?;
    if pending.schema_version != 1 || pending.session_id != journal.request.session_id
        || pending.build_id != journal.request.expected_build_id
        || ![journal.request.program_root.as_path(), journal.request.installation_root()].contains(&tree::canonical_root(program)?.as_path())
        || tree::canonical_root(data)? != journal.request.data_root {
        return Err("maintenance.pending_scope_mismatch".into());
    }
    Ok(Some(journal))
}

fn inspect_owner_data(staged: &Path, data: &Path, transition: ProgramOnlyTransition) -> MaintenanceResult<serde_json::Value> {
    let mut command = Command::new(staged.join("runtime/beichen-sidecar/beichen-sidecar.exe"));
    command.arg("--maintenance-inspect").arg(data).current_dir(staged)
        .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    if transition == ProgramOnlyTransition::DeferredEmptyMemeInitialization {
        command.arg("--deferred-empty-memes-a07");
    } else if transition == ProgramOnlyTransition::ReviewedLocal021To022 {
        command.arg("--local-021-to-022");
    }
    #[cfg(windows)]
    { use std::os::windows::process::CommandExt; command.creation_flags(0x0800_0000); }
    let mut child = command.spawn().map_err(|_| "maintenance.data_inspector_unavailable")?;
    let output = child.stdout.take().ok_or("maintenance.data_inspector_unavailable")?;
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new(); output.take(1024 * 1024 + 1).read_to_end(&mut bytes).map(|_| bytes)
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    let status = loop {
        if let Some(status) = child.try_wait().map_err(|_| "maintenance.data_inspection_failed")? { break status; }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill(); let _ = child.wait(); let _ = reader.join();
            return Err("maintenance.data_inspection_timeout".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let bytes = reader.join().map_err(|_| "maintenance.data_inspection_failed")?
        .map_err(|_| "maintenance.data_inspection_failed")?;
    if bytes.len() > 1024 * 1024 { return Err("maintenance.data_inspection_too_large".into()); }
    let report: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| "maintenance.data_inspection_invalid")?;
    if report["read_only"] != true || report["schema_version"] != 1 {
        return Err("maintenance.data_inspection_invalid".into());
    }
    if !status.success() && report["supported"] == true { return Err("maintenance.data_inspection_failed".into()); }
    Ok(report)
}

#[cfg(test)]
fn hash_snapshot(root: &Path, data: bool) -> MaintenanceResult<Vec<ReleaseFile>> {
    hash_inventory_files(root, tree::inventory(root, data)?.files)
}

fn hash_inventory_files(root: &Path, files: Vec<tree::TreeFile>) -> MaintenanceResult<Vec<ReleaseFile>> {
    if let Some(bytes) = files.iter().try_fold(0u64, |sum, entry| sum.checked_add(entry.size_bytes)) {
        progress::work(files.len() as u64, bytes);
    }
    files.into_iter().map(|entry| {
        let sha256 = sha256_file_observed(&root.join(&entry.path), |bytes| progress::advance(0, bytes))?;
        progress::advance(1, 0);
        Ok(ReleaseFile { sha256, path: entry.path, size_bytes: entry.size_bytes })
    }).collect()
}

fn verify_snapshot(session: &Path, journal: &MaintenanceJournal) -> MaintenanceResult<BackupInventory> {
    let inventory = read_verified_inventory(session, journal)?;
    verify_snapshot_inventory(session, journal, &inventory)?;
    Ok(inventory)
}

#[cfg(windows)]
pub(crate) fn inspect_catalog_inventory(bytes: &[u8], journal: &MaintenanceJournal) -> MaintenanceResult<u64> {
    if journal.inventory_sha256.as_deref() != Some(format!("{:x}", Sha256::digest(bytes)).as_str()) {
        return Err("maintenance.backup_inventory_changed".into());
    }
    let context = if journal.schema_version != SHORT_JOURNAL { InventoryContext::Legacy }
        else if journal.recovery_point.is_some() { InventoryContext::DataOnly }
        else { InventoryContext::ShortFullProgram };
    let inventory = decode_backup_inventory(bytes, context)?;
    inventory.data.iter().try_fold(0u64, |total, file| total.checked_add(file.size_bytes)
        .ok_or_else(|| "maintenance.backup_invalid".into()))
}

#[cfg(windows)]
pub(crate) fn verify_catalog_recovery(session: &Path, journal: &MaintenanceJournal,
    verify_survivor_for: Option<&PortableRelease>) -> MaintenanceResult<()> {
    let previous = retention::read_previous(session, journal)?;
    if let Some(selected) = verify_survivor_for {
        // A fast Setup may have checked only startup members before recording
        // NTFS stamps. A stamp cannot rule out older same-length corruption.
        previous.verify_installed_program_for_update(&journal.request.program_root,
            journal.request.installation_root(), selected.has_detached_builtin_models())?;
        verify_snapshot(session, journal)?;
    }
    Ok(())
}

fn verify_snapshot_inventory(session: &Path, journal: &MaintenanceJournal, inventory: &BackupInventory) -> MaintenanceResult<()> {
    for (name, files, directories, data) in [("old-program", &inventory.program, &inventory.program_directories, false),
        ("old-data", &inventory.data, &inventory.data_directories, true)] {
        if !data && journal.recovery_point.is_some() {
            if !files.is_empty() || !directories.is_empty() { return Err("maintenance.recovery_point_invalid".into()); }
            retention::read_previous(session, journal)?;
            continue;
        }
        let root = session.join(name);
        let actual = if data { tree::snapshot_data_inventory(&root, inventory.data_scope)? } else { tree::inventory(&root, false)? };
        if files.len() != actual.files.len() || *directories != actual.directories {
            return Err("maintenance.backup_tree_changed".into());
        }
        for (expected, actual) in files.iter().zip(actual.files) {
            if expected.path != actual.path || expected.size_bytes != actual.size_bytes
                || expected.sha256 != sha256_file(&root.join(actual.path))? {
                return Err("maintenance.backup_file_changed".into());
            }
        }
    }
    Ok(())
}

fn read_verified_inventory(session: &Path, journal: &MaintenanceJournal) -> MaintenanceResult<BackupInventory> {
    const MAX_BYTES: u64 = 128 * 1024 * 1024;
    let path = session.join(INVENTORY_FILE);
    let read_ordinary = || -> MaintenanceResult<Vec<u8>> {
        tree::safe_file(&path)?;
        let mut bytes = Vec::new();
        fs::File::open(&path).map_err(|_| "maintenance.backup_unreadable")?.take(MAX_BYTES + 1)
            .read_to_end(&mut bytes).map_err(|_| "maintenance.backup_unreadable")?;
        Ok(bytes)
    };
    #[cfg(windows)]
    let bytes = if journal.retains_deferred_owner_backup() || journal.recovery_point.is_some() { p17_recovery::read(&path, MAX_BYTES)? } else { read_ordinary()? };
    #[cfg(not(windows))]
    let bytes = read_ordinary()?;
    if bytes.len() as u64 > MAX_BYTES
        || journal.inventory_sha256.as_deref() != Some(format!("{:x}", Sha256::digest(&bytes)).as_str()) {
        return Err("maintenance.backup_inventory_changed".into());
    }
    let context = if journal.schema_version != SHORT_JOURNAL { InventoryContext::Legacy }
        else if journal.recovery_point.is_some() { InventoryContext::DataOnly }
        else { InventoryContext::ShortFullProgram };
    decode_backup_inventory(&bytes, context)
}

#[derive(Clone, Copy)]
enum InventoryContext { Legacy, DataOnly, ShortFullProgram }

fn decode_backup_inventory(bytes: &[u8], context: InventoryContext) -> MaintenanceResult<BackupInventory> {
    if let Ok(inventory) = serde_json::from_slice::<BackupInventory>(bytes) { return Ok(inventory); }
    let scoped: ScopedBackupInventory<BackupInventory> = serde_json::from_slice(bytes)
        .map_err(|_| "maintenance.backup_invalid")?;
    let mut inventory = scoped.inventory;
    let envelope_valid = match (scoped.schema_version, context) {
        (2, InventoryContext::DataOnly) => !scoped.data_scope.is_full()
            && inventory.program.is_empty() && inventory.program_directories.is_empty(),
        (3, InventoryContext::ShortFullProgram) => scoped.data_scope == BackupDataScope::IdentityBrowserModuleV2RetainedV1
            && !inventory.program.is_empty(),
        _ => false,
    };
    if !envelope_valid
        || inventory.data.iter().any(|file| !scoped.data_scope.admits_snapshot_member(&file.path, false))
        || inventory.data_directories.iter().any(|directory| !scoped.data_scope.admits_snapshot_member(directory, true)) {
        return Err("maintenance.backup_invalid".into());
    }
    inventory.data_scope = scoped.data_scope;
    Ok(inventory)
}

fn require_browser_backup_scope(scope: BackupDataScope, transition: ProgramOnlyTransition) -> MaintenanceResult<()> {
    if scope.retains_browser_module_v2() != transition.uses_browser_module_v2_scope() {
        return Err("maintenance.backup_scope_mismatch".into());
    }
    Ok(())
}

pub fn apply_update(request: &MaintenanceRequest, timeout: Duration) -> MaintenanceResult<MaintenanceJournal> {
    apply_update_confirming_retention(request, None, timeout)
}

pub fn apply_update_confirming_retention(request: &MaintenanceRequest, confirmation: Option<BackupRetentionApproval<'_>>,
    timeout: Duration) -> MaintenanceResult<MaintenanceJournal> {
    apply_program_update(request, confirmation, timeout, None)
}

pub(crate) fn apply_program_update(request: &MaintenanceRequest, confirmation: Option<BackupRetentionApproval<'_>>,
    timeout: Duration, archive: Option<&mut VerifiedProgramArchive>) -> MaintenanceResult<MaintenanceJournal> {
    apply_program_update_with_launch(request, confirmation, timeout, archive, UpdateEntry::Generic, || Ok(()),
        |request| launch_updated_application(request, false))
}

pub(crate) fn apply_signed_program_update(request: &MaintenanceRequest, confirmation: Option<BackupRetentionApproval<'_>>,
    timeout: Duration, archive: &mut VerifiedProgramArchive,
    authorization: &crate::updates::package::DesktopUpgradeAuthorization) -> MaintenanceResult<MaintenanceJournal> {
    apply_program_update_with_launch(request, confirmation, timeout, Some(archive), UpdateEntry::SignedDesktop(authorization),
        || Ok(()), |request| launch_updated_application(request, false))
}

#[cfg(windows)]
pub(crate) fn apply_program_update_deferred(request: &MaintenanceRequest, confirmation: Option<BackupRetentionApproval<'_>>,
    timeout: Duration, archive: &mut VerifiedProgramArchive,
    authorization: Option<&crate::updates::package::DesktopUpgradeAuthorization>,
    check_original: impl Fn() -> MaintenanceResult<()>) -> MaintenanceResult<MaintenanceJournal> {
    let entry = authorization.map_or(UpdateEntry::Generic, UpdateEntry::SignedDesktop);
    apply_program_update_with_launch(request, confirmation, timeout, Some(archive), entry, check_original, |_| Ok(()))
}

fn apply_program_update_with_launch(request: &MaintenanceRequest, confirmation: Option<BackupRetentionApproval<'_>>,
    timeout: Duration, archive: Option<&mut VerifiedProgramArchive>, entry: UpdateEntry<'_>, check_original: impl Fn() -> MaintenanceResult<()>,
    launch: impl FnOnce(&MaintenanceRequest) -> MaintenanceResult<()>) -> MaintenanceResult<MaintenanceJournal> {
    apply_with_runtime_checks(request, confirmation, timeout, archive, entry, check_original,
        inspect_owner_data, inspect_core_dependencies, launch)
}

fn apply_with_runtime_checks(request: &MaintenanceRequest, confirmation: Option<BackupRetentionApproval<'_>>,
    timeout: Duration, archive: Option<&mut VerifiedProgramArchive>, entry: UpdateEntry<'_>, check_original: impl Fn() -> MaintenanceResult<()>,
    inspect: impl FnOnce(&Path, &Path, ProgramOnlyTransition) -> MaintenanceResult<serde_json::Value>,
    dependencies: impl FnOnce(&Path) -> MaintenanceResult<()>,
    launch: impl FnOnce(&MaintenanceRequest) -> MaintenanceResult<()>) -> MaintenanceResult<MaintenanceJournal> {
    apply_update_with_approval(request, confirmation, timeout, entry, |path, journal, timeout, format| {
        apply_cold_with_precommit_approval(path, journal, timeout, Some(format), confirmation, None, archive,
            |candidate, current| { check_original()?; classify_new_transaction(candidate, current, entry) },
            inspect, dependencies, |_| Ok(()), remove_pending_update, launch)
    })
}

#[cfg(all(test, windows))]
pub(crate) fn apply_signed_fixture(request: &MaintenanceRequest, confirmation: Option<BackupRetentionApproval<'_>>,
    archive: &mut VerifiedProgramArchive, authorization: &crate::updates::package::DesktopUpgradeAuthorization,
    before_commit: impl FnOnce(&MaintenanceRequest) -> MaintenanceResult<()>) -> MaintenanceResult<MaintenanceJournal> {
    // Fixture program members cannot run the external inspector or launch a desktop.
    let entry = UpdateEntry::SignedDesktop(authorization);
    apply_update_with_approval(request, confirmation, Duration::ZERO, entry, |path, journal, timeout, format| {
        apply_cold_with_precommit_approval(path, journal, timeout, Some(format), confirmation, None, Some(archive),
            |candidate, current| classify_new_transaction(candidate, current, entry), |_, _, _| Ok(serde_json::json!({
                "schema_version":1,"read_only":true,"supported":true,"fixture_only":true,
                "block_reasons":[],"supported_design_layout":5,"database_validation":"authenticated_owner_startup",
                "custom_sql_schema_matching_required":false})), |_| Ok(()), before_commit, remove_pending_update, |_| Ok(()))
    })
}

pub fn prior_backup_retirement(journal: &MaintenanceJournal) -> (PriorBackupRetirement, Option<String>) {
    let (outcome, error, _) = prior_backup_retirement_status(journal);
    (outcome, error)
}

pub(crate) fn prior_backup_retirement_status(journal: &MaintenanceJournal)
    -> (PriorBackupRetirement, Option<String>, Option<PriorBackupRetirementDiagnostic>) {
    #[cfg(windows)]
    { retention::status(journal) }
    #[cfg(not(windows))]
    { let _ = journal; (PriorBackupRetirement::NotRequested, None, None) }
}

#[cfg(test)]
fn apply_update_with(request: &MaintenanceRequest, timeout: Duration,
    apply: impl FnOnce(&Path, &mut MaintenanceJournal, Duration) -> MaintenanceResult<()>) -> MaintenanceResult<MaintenanceJournal> {
    apply_update_with_approval(request, None, timeout, UpdateEntry::Generic, |path, journal, timeout, _| apply(path, journal, timeout))
}

fn apply_update_with_approval(request: &MaintenanceRequest, confirmation: Option<BackupRetentionApproval<'_>>, timeout: Duration,
    entry: UpdateEntry<'_>,
    apply: impl FnOnce(&Path, &mut MaintenanceJournal, Duration, UpdateBackupPlan) -> MaintenanceResult<()>) -> MaintenanceResult<MaintenanceJournal> {
    let preview = inspect_start(request, entry)?;
    if preview.pending.is_some() { return Err("maintenance.previous_update_unresolved".into()); }
    retention::require_confirmation(preview.retention_offer.as_ref(), confirmation)?;
    let request = preview.request; let path = request.journal_path();
    let session = path.parent().ok_or("maintenance.session_invalid")?;
    if session.exists() { return Err("maintenance.session_already_exists".into()); }
    let automatic = crate::automatic_backup::create_session(&request)?;
    if automatic.is_none() { fs::create_dir(session).map_err(|_| "maintenance.backup_directory_unavailable")?; }
    let journal_schema = if preview.candidate_release.startup_protocol() == Some(activation::SHORT_STARTUP_PROTOCOL) {
        SHORT_JOURNAL
    } else { 2 };
    let mut journal = MaintenanceJournal { schema_version: journal_schema, request: request.clone(), phase: MaintenancePhase::Prepared,
        updated_at_ms: now_ms(), previous_version: preview.current_release.version, candidate_version: preview.candidate_release.version,
        inventory_sha256: None, read_only_inspection: None, owner_validation: None, error_code: None,
        activation: None, program_only_validation: None, root_handoff: None, p17_bootstrap: None, recovery_point: None,
        setup_archive_descriptor_sha256: match entry {
            UpdateEntry::Installer(proof) => proof.archive_descriptor_sha256().map(str::to_owned),
            _ => None,
        } };
    save_journal(&path, &mut journal, MaintenancePhase::WaitingForColdStop)?;
    if let Err(error) = apply(&path, &mut journal, timeout, UpdateBackupPlan { format: preview.backup_format, scope: preview.data_scope }) {
        journal.error_code = Some(error.clone());
        // Durable commits retain their terminal rollback prohibition even when
        // pending cleanup or the first application launch fails afterward.
        let phase = if matches!(journal.phase, MaintenancePhase::ReplacingProgram | MaintenancePhase::AwaitingOwnerValidation
            | MaintenancePhase::ActivatedWithoutDataMigration | MaintenancePhase::Validated) {
            journal.phase.clone()
        } else { MaintenancePhase::Blocked };
        let _ = save_journal(&path, &mut journal, phase);
        if matches!(journal.phase, MaintenancePhase::ReplacingProgram | MaintenancePhase::AwaitingOwnerValidation) {
            match rollback_update(&path, timeout) {
                Ok(restored) => return Ok(restored),
                Err(rollback_error) => return Err(format!("{error}; rollback_incomplete={rollback_error}; journal={}", path.display())),
            }
        }
        return Err(format!("{error}; journal={}", path.display()));
    }
    Ok(journal)
}

fn inspect_core_dependencies(staged: &Path) -> MaintenanceResult<()> {
    let report = crate::dependencies::inspect_dependencies(staged, crate::dependencies::DependencyProfile::CoreOnly)?;
    if report.core_ready { Ok(()) } else { Err("maintenance.core_dependencies_not_ready".into()) }
}

fn launch_updated_application(request: &MaintenanceRequest, isolate_stdio: bool) -> MaintenanceResult<()> {
    crate::installer_upgrade::progress::stage("launching");
    let mut command = Command::new(request.installation_root().join("yichen.exe"));
    command.current_dir(request.installation_root()).env("YICHEN_DATA_ROOT", &request.data_root);
    if isolate_stdio { command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()); }
    command.spawn().map_err(|_| "maintenance.new_app_launch_failed")?;
    Ok(())
}

pub(crate) fn apply_installer_update(request: &MaintenanceRequest, expected: Option<&ActiveRelease>,
    expected_current_build: &str, helper: &VerifiedCandidateHelper, confirmation: Option<BackupRetentionApproval<'_>>,
    timeout: Duration, archive: Option<&mut VerifiedProgramArchive>) -> MaintenanceResult<MaintenanceJournal> {
    apply_installer_update_with_approval(request, expected, expected_current_build, Some(helper), confirmation, timeout, archive,
        inspect_owner_data, inspect_core_dependencies,
        |request| launch_updated_application(request, true))
}

#[cfg(test)]
pub(crate) fn apply_installer_update_with(request: &MaintenanceRequest, expected: Option<&ActiveRelease>,
    expected_current_build: &str,
    timeout: Duration,
    inspect: impl FnOnce(&Path, &Path, ProgramOnlyTransition) -> MaintenanceResult<serde_json::Value>,
    dependencies: impl FnOnce(&Path) -> MaintenanceResult<()>,
    launch: impl FnOnce(&MaintenanceRequest) -> MaintenanceResult<()>) -> MaintenanceResult<MaintenanceJournal> {
    apply_installer_update_with_approval(request, expected, expected_current_build, None, None, timeout, None, inspect, dependencies, launch)
}

fn apply_installer_update_with_approval(request: &MaintenanceRequest, expected: Option<&ActiveRelease>,
    expected_current_build: &str, helper: Option<&VerifiedCandidateHelper>,
    confirmation: Option<BackupRetentionApproval<'_>>, timeout: Duration,
    archive: Option<&mut VerifiedProgramArchive>,
    inspect: impl FnOnce(&Path, &Path, ProgramOnlyTransition) -> MaintenanceResult<serde_json::Value>,
    dependencies: impl FnOnce(&Path) -> MaintenanceResult<()>,
    launch: impl FnOnce(&MaintenanceRequest) -> MaintenanceResult<()>) -> MaintenanceResult<MaintenanceJournal> {
    if archive.is_some() != helper.and_then(VerifiedCandidateHelper::archive_descriptor_sha256).is_some() {
        return Err("maintenance.update.archive_apply_scope_invalid".into());
    }
    let entry = helper.map_or(UpdateEntry::Generic, UpdateEntry::Installer);
    apply_update_with_approval(request, confirmation, timeout, entry, |path, journal, timeout, format| {
        apply_cold_with_precommit_approval(path, journal, timeout, Some(format), confirmation, Some((expected, expected_current_build)), archive,
            |candidate, current| classify_new_transaction(candidate, current, entry), inspect, dependencies, |_| Ok(()), remove_pending_update, launch)
    })
}

#[cfg(test)]
fn apply_cold_with(path: &Path, journal: &mut MaintenanceJournal, timeout: Duration,
    inspect: impl FnOnce(&Path, &Path, ProgramOnlyTransition) -> MaintenanceResult<serde_json::Value>,
    dependencies: impl FnOnce(&Path) -> MaintenanceResult<()>,
    launch: impl FnOnce(&MaintenanceRequest) -> MaintenanceResult<()>) -> MaintenanceResult<()> {
    apply_cold_with_finalization(path, journal, timeout, inspect, dependencies, remove_pending_update, launch)
}

fn remove_pending_update(request: &MaintenanceRequest) -> MaintenanceResult<()> {
    #[cfg(windows)]
    {
        use yichen_file_native::NativeDirectory;
        let unavailable = "maintenance.pending_cleanup_failed";
        let path = request.data_root.join(PENDING_FILE);
        let parent = NativeDirectory::open_trusted(path.parent().ok_or(unavailable)?).map_err(|_| unavailable)?;
        let name = path.file_name().ok_or(unavailable)?;
        let mut file = parent.open_file(name, false).map_err(|_| unavailable)?;
        let stamp = file.snapshot().map_err(|_| unavailable)?;
        let pending: PendingUpdate = serde_json::from_slice(&p17_recovery::read_pinned(&mut file, 16 * 1024)?)
            .map_err(|_| unavailable)?;
        if pending.schema_version != 1 || pending.journal != request.journal_path() || pending.session_id != request.session_id
            || pending.build_id != request.expected_build_id { return Err("maintenance.pending_scope_mismatch".into()); }
        drop(file);
        parent.remove_owned_child(name, stamp).map_err(|_| unavailable.into())
    }
    #[cfg(not(windows))]
    fs::remove_file(request.data_root.join(PENDING_FILE)).map_err(|_| "maintenance.pending_cleanup_failed".into())
}

#[cfg(test)]
fn apply_cold_with_finalization(path: &Path, journal: &mut MaintenanceJournal, timeout: Duration,
    inspect: impl FnOnce(&Path, &Path, ProgramOnlyTransition) -> MaintenanceResult<serde_json::Value>,
    dependencies: impl FnOnce(&Path) -> MaintenanceResult<()>,
    cleanup_pending: impl FnOnce(&MaintenanceRequest) -> MaintenanceResult<()>,
    launch: impl FnOnce(&MaintenanceRequest) -> MaintenanceResult<()>) -> MaintenanceResult<()> {
    apply_cold_with_precommit(path, journal, timeout, PortableRelease::classify_program_only_transition,
        inspect, dependencies, |_| Ok(()), cleanup_pending, launch)
}

#[cfg(test)]
fn apply_cold_with_precommit(path: &Path, journal: &mut MaintenanceJournal, timeout: Duration,
    classify: impl Fn(&PortableRelease, &PortableRelease) -> MaintenanceResult<ProgramOnlyTransition>,
    inspect: impl FnOnce(&Path, &Path, ProgramOnlyTransition) -> MaintenanceResult<serde_json::Value>,
    dependencies: impl FnOnce(&Path) -> MaintenanceResult<()>,
    before_commit: impl FnOnce(&MaintenanceRequest) -> MaintenanceResult<()>,
    cleanup_pending: impl FnOnce(&MaintenanceRequest) -> MaintenanceResult<()>,
    launch: impl FnOnce(&MaintenanceRequest) -> MaintenanceResult<()>) -> MaintenanceResult<()> {
    apply_cold_with_precommit_approval(path, journal, timeout, None, None, None, None, classify, inspect, dependencies,
        before_commit, cleanup_pending, launch)
}

fn apply_cold_with_precommit_approval(path: &Path, journal: &mut MaintenanceJournal, timeout: Duration, expected_backup: Option<UpdateBackupPlan>,
    confirmation: Option<BackupRetentionApproval<'_>>,
    expected_installer: Option<(Option<&ActiveRelease>, &str)>, mut archive: Option<&mut VerifiedProgramArchive>,
    classify: impl Fn(&PortableRelease, &PortableRelease) -> MaintenanceResult<ProgramOnlyTransition>,
    inspect: impl FnOnce(&Path, &Path, ProgramOnlyTransition) -> MaintenanceResult<serde_json::Value>,
    dependencies: impl FnOnce(&Path) -> MaintenanceResult<()>,
    before_commit: impl FnOnce(&MaintenanceRequest) -> MaintenanceResult<()>,
    cleanup_pending: impl FnOnce(&MaintenanceRequest) -> MaintenanceResult<()>,
    launch: impl FnOnce(&MaintenanceRequest) -> MaintenanceResult<()>) -> MaintenanceResult<()> {
    let request = journal.request.clone(); let session = path.parent().ok_or("maintenance.session_invalid")?;
    progress::range(49, 51);
    #[cfg(windows)]
    {
        crate::repair::require_resolved(request.installation_root())?;
        crate::repair::require_models_resolved(request.installation_root())?;
    }
    let cold = if expected_backup.is_some_and(|plan| plan.format == BackupFormat::DataOnlyV2) {
        ColdLease::wait_for_program_update(request.installation_root(), &request.program_root, &request.data_root, timeout)?
    } else {
        ColdLease::wait_for_whole_program(request.installation_root(), &request.data_root, timeout,
            expected_backup.map_or(BackupDataScope::Full, |plan| plan.scope))?
    };
    #[cfg(windows)]
    crate::repair::require_resolved(request.installation_root())?;
    request.normalize()?;
    tree::reject_resource_payload(&request.candidate_root)?;
    save_journal(path, journal, MaintenancePhase::Staging)?;
    let installation = request.installation_root();
    let active = activation::verify_resource_scope(installation, &request.program_root, &request.data_root)?;
    activation::require_no_pending(&request.data_root)?;
    let current = PortableRelease::read(&request.program_root)?;
    if let Some((expected, current_build)) = expected_installer {
        if active.as_ref() != expected || current.build_id.as_deref() != Some(current_build)
            || expected.is_none() && (request.program_root != installation
                || crate::installer_upgrade::flat_default_data(installation)? != request.data_root) {
            return Err("installer.upgrade_plan_changed".into());
        }
    }
    let candidate_manifest = PortableRelease::read(&request.candidate_root)?;
    let transition = classify(&candidate_manifest, &current)?;
    let format = retention::format(&request, &current, &candidate_manifest)?;
    require_local_024_backup_plan(transition, format, &current, &candidate_manifest)?;
    let backup = UpdateBackupPlan::for_transition(format, transition);
    if expected_backup.is_some_and(|expected| expected != backup) {
        return Err("maintenance.backup_format_changed".into());
    }
    let data_only = format == BackupFormat::DataOnlyV2;
    let data_scope = backup.scope;
    let local_024 = transition == ProgramOnlyTransition::ReviewedLocal023To024;
    if local_024 && (expected_installer.is_none() || archive.is_none()) {
        return Err("maintenance.local_023_to_024_verified_setup_required".into());
    }
    let detached_models = candidate_manifest.has_detached_builtin_models();
    if detached_models && (archive.is_none() || !data_only) {
        return Err("maintenance.builtin_models.verified_archive_update_required".into());
    }
    if let Some(source) = archive.as_ref() {
        if !data_only || !source.release().same_manifest(&candidate_manifest) {
            return Err("maintenance.update.archive_apply_scope_invalid".into());
        }
    }
    progress::range(51, 55);
    progress::stage("verifying_program");
    if local_024 {
        // This exact predecessor is also the only runnable recovery program.
        // A critical-only check would allow a bad noncritical member through.
        current.verify_installed_program_for_update(&request.program_root, installation, detached_models)
    } else if archive.is_some() {
        crate::manifest::fast_program::verify_previous_critical_program_for_update(&current, &request.program_root, installation, detached_models)
    } else { current.verify_installed_program(&request.program_root) }
        .map_err(|_| "maintenance.program_extensions_require_manual_preservation")?;
    let protocol = candidate_manifest.startup_protocol().ok_or("maintenance.activation_contract_missing")?;
    if (journal.schema_version == SHORT_JOURNAL) != (protocol == activation::SHORT_STARTUP_PROTOCOL) {
        return Err("maintenance.activation_receipt_scope_mismatch".into());
    }
    if candidate_manifest.build_id.as_deref() != Some(&request.expected_build_id) {
        return Err("maintenance.selected_build_changed".into());
    }
    let plan = validate_activation_plan(&request, active.as_ref(), &current, &candidate_manifest, transition, format)?;
    retention::require_confirmation(plan.retention_offer(), confirmation)?;
    let old_base = plan.old_base;
    #[cfg(windows)]
    let retirement = plan.retirement;
    prove_space_budget(&request, old_base.as_ref(), &candidate_manifest, data_only, data_scope,
        archive.as_ref().map(|source| source.framework_size_bytes()), local_024)?;
    let p17 = transition == ProgramOnlyTransition::ReviewedP17DeferredServerMigration;
    #[cfg(not(windows))]
    if p17 || !data_scope.is_full() { return Err("maintenance.p17_recovery_platform_unsupported".into()); }
    let mut inspect_program = Some((dependencies, inspect));
    let staged = session.join("new-program");
    let meme_evidence = if !data_only {
        fs::create_dir(&staged).map_err(|_| "maintenance.staging_unavailable")?;
        progress::range(55, 60);
        progress::stage("staging");
        tree::copy_tree(&request.candidate_root, &staged, false)?;
        tree::reject_resource_payload(&request.candidate_root)?;
        let release = PortableRelease::read(&staged)?;
        progress::range(60, 64);
        progress::stage("verifying_copy");
        release.verify_program(&staged)?;
        if !release.same_manifest(&candidate_manifest) || classify(&release, &current)? != transition {
            return Err("maintenance.selected_build_changed".into());
        }
        let (dependencies, inspect) = inspect_program.take().ok_or("maintenance.data_inspection_invalid")?;
        dependencies(&staged)?;
        if let Some((expected, build)) = expected_installer { recheck_installer_selection(&request, expected, build)?; }
        journal.read_only_inspection = Some(inspect(&staged, &request.data_root, transition)?);
        save_journal(path, journal, MaintenancePhase::DataInspected)?;
        validate_inspection(journal, transition)?
    } else { None };
    let release = candidate_manifest;
    save_journal(path, journal, MaintenancePhase::BackingUp)?;
    #[cfg(windows)]
    let pending_storage = data_only.then(|| retention::prepare_pending_storage(&request)).transpose()?;
    #[cfg(windows)]
    let mut recovery_dacl_sha256 = None;
    for (name, source, data) in [("old-program", &request.program_root, false), ("old-data", &request.data_root, true)] {
        if !data && data_only { continue; }
        let target = session.join(name);
        if data {
            progress::range(70, 76);
            progress::stage("backing_up_data");
        } else {
            progress::range(64, 70);
            progress::stage("backing_up_program");
        }
        if data {
            #[cfg(windows)]
            {
                let private = tree::create_private_copy_target(&target)?;
                if p17 || !data_scope.is_full() {
                    let digest = if !data_scope.is_full() { tree::copy_scoped_cold_data(source, &target, &private, data_scope)? }
                        else { tree::copy_cold_data_for_p17(source, &target, &private)? };
                    if p17 || local_024 { recovery_dacl_sha256 = Some(digest); }
                } else { tree::copy_cold_data(source, &target, &private)?; }
            }
            #[cfg(not(windows))]
            {
                fs::create_dir(&target).map_err(|_| "maintenance.backup_directory_unavailable")?;
                tree::copy_tree(source, &target, true)?;
            }
        } else {
            fs::create_dir(&target).map_err(|_| "maintenance.backup_directory_unavailable")?;
            tree::copy_payload_tree(source, &target)?;
        }
    }
    let (program_backup, program_directories) = if data_only { (Vec::new(), Vec::new()) } else {
        progress::range(76, 82);
        progress::stage("verifying_backup");
        current.verified_previous_snapshot(&session.join("old-program"))?
    };
    progress::range(if data_only { 76 } else { 82 }, 84);
    progress::stage("verifying_backup");
    let backup_data = session.join("old-data");
    let data_contents = tree::snapshot_data_inventory(&backup_data, data_scope)?;
    let data_backup = hash_inventory_files(&backup_data, data_contents.files)?;
    let inventory = BackupInventory { data_scope, program: program_backup,
        data: data_backup,
        program_directories,
        data_directories: data_contents.directories };
    if let Some(evidence) = &meme_evidence {
        evidence.verify_backup(&session.join("old-data"), &inventory)?;
    }
    if !data_scope.is_full() {
        tree::write_json(&session.join(INVENTORY_FILE), &ScopedBackupInventory {
            schema_version: if data_only { 2 } else { 3 }, data_scope, inventory: &inventory,
        })?;
    } else { tree::write_json(&session.join(INVENTORY_FILE), &inventory)?; }
    journal.inventory_sha256 = Some(sha256_file(&session.join(INVENTORY_FILE))?);
    let active_record = activation::read_active_record_for_data(installation, &request.data_root)?;
    if active_record.as_ref().map(|(descriptor, _)| descriptor) != active.as_ref() {
        return Err("maintenance.activation_scope_mismatch".into());
    }
    #[cfg(windows)]
    let original = active_record.as_ref().map(|(_, bytes)| bytes.as_slice());
    let previous = active.clone().unwrap_or(ActiveRelease {
        schema_version: current.startup_protocol().ok_or("maintenance.activation_contract_missing")?,
        installation_root: installation.to_path_buf(), data_root: request.data_root.clone(),
        base_build_id: current.build_id.clone().ok_or("maintenance.current_build_not_sealed")?,
        active_build_id: None, previous_build_id: None, session_id: request.session_id.clone(),
    });
    let mut candidate = previous.clone();
    candidate.schema_version = protocol;
    candidate.previous_build_id = previous.active_build_id.clone();
    candidate.active_build_id = Some(request.expected_build_id.clone());
    candidate.session_id = request.session_id.clone();
    journal.activation = Some(ActivationReceipt { previous, candidate });
    #[cfg(windows)]
    {
        if data_only {
            let moves = if detached_models && !current.has_detached_builtin_models() {
                Some(crate::builtin_models::prepare_model_move(installation, &request.program_root, &current)?)
            } else { None };
            journal.recovery_point = Some(retention::capture_point(&request, session, &current, &release, original,
                archive.as_ref().map(|source| source.manifest_bytes()), retirement.as_ref(), moves)?);
            if local_024 {
                let binding = p17_recovery::create_local_024_binding(&request, session, &release, &inventory,
                    recovery_dacl_sha256.take().ok_or("maintenance.local_023_to_024_recovery_dacl_unproved")?)
                    .map_err(p17_recovery::local_024_error)?;
                journal.recovery_point.as_mut().ok_or("maintenance.recovery_point_invalid")?.local_023_to_024 = Some(binding);
            }
            retention::validate_layout(journal)?;
        }
        if p17 {
            p17_recovery::validate_restore_names(&inventory)?;
            journal.p17_bootstrap = Some(p17_recovery::create_binding(&request, session, &retention::program_path(session, journal),
                &release, recovery_dacl_sha256.ok_or("maintenance.p17_recovery_dacl_unproved")?, original)?);
        }
    }
    save_journal(path, journal, MaintenancePhase::BackupComplete)?;
    let pending_path = request.data_root.join(PENDING_FILE);
    let pending = PendingUpdate { schema_version: 1, journal: path.to_path_buf(),
        session_id: request.session_id.clone(), build_id: request.expected_build_id.clone() };
    #[cfg(windows)]
    let (prior_slot, reservation) = if let Some(point) = &journal.recovery_point {
        verify_unchanged_data_against(&request.data_root, &inventory, true)?;
        let qualified = retirement.as_ref().map(|plan| retention::qualify_inactive(plan, &current)).transpose()?;
        retention::require_original_selection(&request, point)?;
        if let Some(plan) = &retirement { retention::begin(session, &request, plan)?; }
        let reservation = retention::reserve_candidate(session, journal, archive.is_none(), &pending,
            pending_storage.ok_or("maintenance.pending_storage_unavailable")?)?;
        save_journal(path, journal, MaintenancePhase::ReplacingProgram)?;
        reservation.publish_pending(session, journal, &pending)?;
        #[cfg(test)]
        setup_recovery::fixture_stop_after_pending();
        if let Some(plan) = &retirement { retention::park_inactive(session, plan)?; }
        (qualified, Some(reservation))
    } else { (None, None) };
    if active.is_none() && old_base.is_none() {
        retention::write_selection(session, journal, &journal.activation.as_ref().ok_or("maintenance.activation_receipt_missing")?.previous)?;
    }
    #[cfg(windows)]
    let prepared_slot = reservation.map(|value| retention::prepare_candidate(session, journal, value)).transpose()?;
    let slot = {
        #[cfg(windows)]
        if let Some((path, _identity_handle)) = &prepared_slot { path.clone() }
        else { activation::prepare_release_slot(installation, protocol, &request.expected_build_id)? }
        #[cfg(not(windows))]
        { activation::prepare_release_slot(installation, protocol, &request.expected_build_id)? }
    };
    progress::range(84, 89);
    progress::stage("copying_program");
    if let Some(source) = archive.as_mut() { source.extract_framework_into(&slot)?; }
    else { tree::copy_tree(if data_only { &request.candidate_root } else { &staged }, &slot, false)?; }
    progress::range(89, 94);
    progress::stage("verifying_installation");
    if let Some(source) = archive.as_ref() { source.verify_extracted(&slot)?; }
    else { release.verify_program(&slot)?; }
    let installed = PortableRelease::read(&slot)?;
    if !installed.same_manifest(&release) {
        return Err("maintenance.selected_build_changed".into());
    }
    #[cfg(windows)]
    if data_only {
        retention::verify_candidate(session, journal, &slot, &installed)?;
        let (dependencies, inspect) = inspect_program.take().ok_or("maintenance.data_inspection_invalid")?;
        dependencies(&slot)?;
        retention::require_precommit_selection(session, journal)?;
        journal.read_only_inspection = Some(inspect(&slot, &request.data_root, transition)?);
        if let Some(evidence) = validate_inspection(journal, transition)? {
            evidence.verify_backup(&session.join("old-data"), &inventory)?;
        }
        save_journal(path, journal, MaintenancePhase::ReplacingProgram)?;
    }
    #[cfg(windows)]
    crate::webview2_acl::prepare_managed_runtime(&slot, &release)?;
    #[cfg(windows)]
    if let Some(base) = &old_base {
        journal.root_handoff = Some(handoff::stage(installation, &slot, session, base, &release,
            active_record.as_ref().map(|(_, bytes)| bytes.as_slice()))?);
    }
    progress::range(94, 96);
    if journal.schema_version == SHORT_JOURNAL {
        if !data_only {
            save_journal(path, journal, MaintenancePhase::ReplacingProgram)?;
            activation::require_no_pending(&request.data_root)?;
            tree::durable_write_json(&pending_path, &pending)?;
        }
    } else {
        tree::atomic_write_json(&pending_path, &pending)?;
        save_journal(path, journal, MaintenancePhase::ReplacingProgram)?;
    }
    #[cfg(windows)]
    if let (Some(base), Some(proof)) = (&old_base, &journal.root_handoff) {
        if activation::read_active_record_for_data(installation, &request.data_root)? != active_record {
            return Err("maintenance.activation_scope_mismatch".into());
        }
        handoff::publish(installation, &slot, base, &release, proof)?;
    }
    #[cfg(windows)]
    if data_only {
        retention::require_precommit_selection(session, journal)?;
        if local_024 {
            crate::automatic_backup::verify_data_snapshot_identity(&request)?;
            p17_recovery::verify_local_024_binding(journal, session, &installed, &inventory).map_err(p17_recovery::local_024_error)?;
        }
        if let Some(movement) = journal.recovery_point.as_ref().and_then(|point| point.builtin_model_move.as_ref()) {
            progress::stage("preserving_builtin_models");
            movement.move_to_stable(installation, &request.program_root)?;
        }
    }
    #[cfg(all(test, windows))]
    setup_recovery::fixture_stop_before_selection();
    retention::write_selection(session, journal, &journal.activation.as_ref().ok_or("maintenance.activation_receipt_missing")?.candidate)?;
    if journal.schema_version == SHORT_JOURNAL {
        let selected = journal.activation.as_ref().ok_or("maintenance.activation_receipt_missing")?;
        if activation::read_active_release_for_data(installation, &request.data_root)?.as_ref() != Some(&selected.candidate)
            || activation::resource_for(installation, Some(&selected.candidate))? != slot
        {
            return Err("maintenance.activation_scope_mismatch".into());
        }
    }
    let retained = verify_unchanged_data(session, journal)?;
    journal.program_only_validation = Some(ProgramOnlyValidation {
        scope: match transition {
            ProgramOnlyTransition::SameContract | ProgramOnlyTransition::SameBrowserModuleV2Contract => PROGRAM_ONLY_SCOPE,
            ProgramOnlyTransition::DeferredEmptyMemeInitialization => DEFERRED_EMPTY_MEME_PROGRAM_SCOPE,
            ProgramOnlyTransition::ReviewedA08CatalogDeclaration => REVIEWED_A08_PROGRAM_SCOPE,
            ProgramOnlyTransition::ReviewedManagedStateDeclaration => REVIEWED_MANAGED_PROGRAM_SCOPE,
            ProgramOnlyTransition::ReviewedA09ShortSlots => REVIEWED_SHORT_PROGRAM_SCOPE,
            ProgramOnlyTransition::ReviewedBrowserModuleV2 | ProgramOnlyTransition::ReviewedBrowserModuleV2OwnerForward => BROWSER_MODULE_V2_PROGRAM_SCOPE,
            ProgramOnlyTransition::ReviewedLocal020To021 => LOCAL_021_PROGRAM_SCOPE,
            ProgramOnlyTransition::ReviewedLocal021To022 => LOCAL_022_PROGRAM_SCOPE,
            ProgramOnlyTransition::ReviewedLocal023To024 => LOCAL_024_PROGRAM_SCOPE,
            ProgramOnlyTransition::ReviewedLocal026 => LOCAL_026_PROGRAM_SCOPE,
            ProgramOnlyTransition::ReviewedP17DeferredServerMigration => P17_BOOTSTRAP_SCOPE,
        }.into(), data_snapshot_unchanged: true,
        owner_contracts_unchanged: matches!(transition, ProgramOnlyTransition::SameContract | ProgramOnlyTransition::SameBrowserModuleV2Contract),
        authenticated_owner_readback_performed: false,
        legacy_browser_cleanup: transition.is_browser_module_v2_first_switch()
            .then(|| legacy_browser_cleanup::retained_receipt(data_scope, &retained, &cold)).flatten(),
    });
    if p17 || local_024 || matches!(transition, ProgramOnlyTransition::ReviewedLocal026 | ProgramOnlyTransition::ReviewedBrowserModuleV2OwnerForward
        | ProgramOnlyTransition::ReviewedLocal020To021 | ProgramOnlyTransition::ReviewedLocal021To022) {
        validate_program_only_receipt(journal, transition)?;
    }
    before_commit(&request)?;
    #[cfg(windows)]
    let checkpoint = if let (Some(plan), Some(proof)) = (&retirement, &prior_slot) {
        retention::publish_retention_checkpoint(session, journal, plan, proof)?
    } else { None };
    save_journal(path, journal, MaintenancePhase::ActivatedWithoutDataMigration)?;
    cleanup_pending(&request).map_err(|error| format!("maintenance.committed_pending_cleanup_failed:{error}"))?;
    #[cfg(windows)]
    if let (Some(plan), Some(qualified), Some(checkpoint)) = (&retirement, prior_slot, checkpoint) {
        retention::finish(session, journal, plan, qualified, checkpoint);
    }
    drop(cold);
    launch(&request).map_err(|error| format!("maintenance.committed_launch_failed:{error}"))
}

fn recheck_installer_selection(request: &MaintenanceRequest, expected: Option<&ActiveRelease>, build: &str) -> MaintenanceResult<()> {
    let installation = request.installation_root();
    let active = activation::read_active_release_for_data(installation, &request.data_root).map_err(|error| {
        if error == "maintenance.activation_scope_mismatch" { "installer.upgrade_plan_changed".into() } else { error }
    })?;
    if active.as_ref() != expected
        || PortableRelease::read(&request.program_root)?.build_id.as_deref() != Some(build) {
        return Err("installer.upgrade_plan_changed".into());
    }
    if expected.is_none() && (request.program_root != installation
        || crate::installer_upgrade::flat_default_data(installation)? != request.data_root) {
        return Err("installer.upgrade_plan_changed".into());
    }
    if read_pending(installation, &request.data_root)?.is_some() { return Err("maintenance.previous_update_unresolved".into()); }
    Ok(())
}

fn validate_inspection(journal: &MaintenanceJournal, transition: ProgramOnlyTransition) -> MaintenanceResult<Option<deferred_memes::DeferredEmptyMemeEvidence>> {
    let report = journal.read_only_inspection.as_ref().ok_or("maintenance.data_inspection_invalid")?;
    match report["supported"].as_bool() {
        Some(true) => {},
        Some(false) => {
            // Only known codes may leave the private inspector report in the public result.
            const PUBLIC_CODES: &[&str] = &[
                "maintenance.identity_catalog_missing",
                "maintenance.identity_catalog_invalid",
                "maintenance.identity_catalog_requires_relocation",
                "maintenance.identity_catalog_too_large",
                "maintenance.metadata_unreadable",
                "maintenance.local_021_to_022_owner_metadata_unreadable",
            ];
            let reasons = report["block_reasons"].as_array();
            let code = PUBLIC_CODES.iter().copied().find(|code| {
                reasons.is_some_and(|reasons| reasons.iter().any(|reason| reason.as_str() == Some(*code)))
            }).unwrap_or("maintenance.data_compatibility_unconfirmed");
            return Err(code.into());
        }
        None => return Err("maintenance.data_inspection_invalid".into()),
    }
    if reviewed_declaration(transition) { validate_reviewed_a08_inspection(report)?; }
    if transition == ProgramOnlyTransition::ReviewedP17DeferredServerMigration { validate_p17_inspection(report)?; }
    if transition == ProgramOnlyTransition::ReviewedBrowserModuleV2OwnerForward { validate_owner_forward_inspection(report)?; }
    if transition == ProgramOnlyTransition::ReviewedLocal020To021 { validate_local_021_inspection(report)?; }
    if transition == ProgramOnlyTransition::ReviewedLocal021To022 { validate_local_022_inspection(report)?; }
    if transition == ProgramOnlyTransition::ReviewedLocal023To024 { validate_local_024_inspection(report)?; }
    if transition == ProgramOnlyTransition::ReviewedLocal026 { validate_local_026_inspection(report)?; }
    deferred_memes::inspect_evidence(report, transition)
}

fn prove_space_budget(request: &MaintenanceRequest, old_base: Option<&PortableRelease>, next: &PortableRelease,
    data_only: bool, data_scope: BackupDataScope, expanded_archive_bytes: Option<u64>, retain_independent_helper: bool) -> MaintenanceResult<()> {
    let total = |inventory: tree::TreeInventory| inventory.files.into_iter()
        .try_fold(0u64, |sum, entry| sum.checked_add(entry.size_bytes).ok_or("maintenance.space_budget_overflow"));
    let candidate = match expanded_archive_bytes { Some(bytes) => bytes, None => total(tree::inventory(&request.candidate_root, false)?)? };
    let program = if data_only { 0 } else { total(tree::payload_inventory(&request.program_root)?)? };
    let data = total(if !data_scope.is_full() { tree::live_data_shape(&request.data_root, data_scope)? }
        else { tree::inventory(&request.data_root, true)? })?;
    // Reserve candidate staging, both full snapshots, a retained failure scene and metadata headroom.
    let extra = |release: &PortableRelease| release.program_files.iter()
        .filter(|entry| entry.path == "yichen.exe" || activation::ROOT_SCRIPTS.contains(&entry.path.as_str()))
        .try_fold(0u64, |sum, entry| sum.checked_add(entry.size_bytes).ok_or("maintenance.space_budget_overflow"));
    let old_entrypoints = old_base.map(extra).transpose()?.unwrap_or(0);
    let new_entrypoints = if old_base.is_some() { extra(next)? } else { 0 };
    let recovery_helper = if retain_independent_helper {
        next.program_files.iter().find(|entry| entry.path == crate::manifest::HELPER_PATH)
            .ok_or("maintenance.local_023_to_024_recovery_helper_unproved")?.size_bytes
    } else { 0 };
    let backup = program.checked_add(data).and_then(|bytes| bytes.checked_mul(2))
        .and_then(|bytes| bytes.checked_add(old_entrypoints))
        .and_then(|bytes| bytes.checked_add(recovery_helper))
        .and_then(|bytes| bytes.checked_add(if data_only { 0 } else { candidate })).and_then(|bytes| bytes.checked_add(64 * 1024 * 1024))
        .ok_or("maintenance.space_budget_overflow")?;
    let installation = candidate.checked_add(old_entrypoints).and_then(|bytes| bytes.checked_add(new_entrypoints))
        .and_then(|bytes| bytes.checked_add(64 * 1024 * 1024)).ok_or("maintenance.space_budget_overflow")?;
    #[cfg(windows)]
    {
        use yichen_file_native::{NativeDirectory, WindowsCapacityNamespace};
        let install = NativeDirectory::open_trusted(request.installation_root())
            .and_then(|directory| directory.available_to_caller_space()).map_err(|_| "maintenance.available_space_unproved")?;
        if !matches!(&install.namespace, WindowsCapacityNamespace::LocalVolume { .. }) {
            return Err("maintenance.atomic_activation_requires_local_volume".into());
        }
        let backup_space = NativeDirectory::open_trusted(&request.backup_root)
            .and_then(|directory| directory.available_to_caller_space()).map_err(|_| "maintenance.available_space_unproved")?;
        if install.namespace == backup_space.namespace {
            let required = installation.checked_add(backup).ok_or("maintenance.space_budget_overflow")?;
            if install.available_to_caller.min(backup_space.available_to_caller) < required {
                return Err("maintenance.insufficient_space_for_protected_update".into());
            }
        } else if install.available_to_caller < installation || backup_space.available_to_caller < backup {
            return Err("maintenance.insufficient_space_for_protected_update".into());
        }
        Ok(())
    }
    #[cfg(not(windows))]
    { let _ = (backup, installation); Err("maintenance.available_space_platform_not_supported".into()) }
}

fn verify_unchanged_data(session: &Path, journal: &MaintenanceJournal) -> MaintenanceResult<RetainedWebviewMembers> {
    let inventory = read_verified_inventory(session, journal)?;
    verify_unchanged_data_against(&journal.request.data_root, &inventory, journal.recovery_point.is_some())
}

fn verify_unchanged_data_against(data: &Path, inventory: &BackupInventory, prove_cold: bool) -> MaintenanceResult<RetainedWebviewMembers> {
    let (actual, retained) = if prove_cold { tree::live_cold_data_inventory(data, inventory.data_scope)? }
        else if inventory.data_scope.is_full() { (tree::inventory(data, true)?, RetainedWebviewMembers::default()) }
        else { tree::live_data_inventory(data, inventory.data_scope)? };
    let files = actual.files.iter().filter(|entry| entry.path != PENDING_FILE).collect::<Vec<_>>();
    if files.len() != inventory.data.len() || actual.directories != inventory.data_directories {
        return Err("maintenance.data_changed_during_program_only_update".into());
    }
    for (expected, actual) in inventory.data.iter().zip(files) {
        if expected.path != actual.path || expected.size_bytes != actual.size_bytes
            || expected.sha256 != sha256_file(&data.join(&actual.path))? {
            return Err("maintenance.data_changed_during_program_only_update".into());
        }
    }
    Ok(retained)
}

pub fn record_validation(program: &Path, data: &Path, validation: OwnerValidation) -> MaintenanceResult<MaintenanceJournal> {
    let mut journal = read_pending(program, data)?.ok_or("maintenance.no_pending_update")?;
    if journal.schema_version != 1 { return Err("maintenance.program_only_update_has_no_owner_migration_validation".into()); }
    if journal.phase != MaintenancePhase::AwaitingOwnerValidation || validation.person_id.is_empty()
        || validation.workspace_database_key.is_empty() || !validation.postgres_read_ok
        || !validation.xingshi_formal_read_ok || !validation.beichen_notebook_read_ok
        || PortableRelease::read(program)?.build_id.as_deref() != Some(journal.request.expected_build_id.as_str()) {
        return Err("maintenance.owner_validation_incomplete".into());
    }
    let path = journal.request.journal_path(); journal.owner_validation = Some(validation);
    save_journal(&path, &mut journal, MaintenancePhase::Validated)?;
    let pending = data.join(PENDING_FILE); tree::safe_file(&pending)?;
    fs::remove_file(pending).map_err(|_| "maintenance.pending_cleanup_failed")?;
    Ok(journal)
}

pub fn rollback_update(path: &Path, timeout: Duration) -> MaintenanceResult<MaintenanceJournal> {
    rollback_update_with(path, timeout, |_| Ok(()))
}

fn require_rollback_available(journal: &MaintenanceJournal) -> MaintenanceResult<()> {
    if journal.inventory_sha256.is_none() || matches!(journal.phase, MaintenancePhase::Validated | MaintenancePhase::ActivatedWithoutDataMigration)
        || (journal.phase == MaintenancePhase::RolledBack && journal.schema_version == 1)
        || (journal.phase == MaintenancePhase::RolledBack
            && !journal.request.data_root.join(PENDING_FILE).exists()) {
        return Err("maintenance.rollback_not_available".into());
    }
    Ok(())
}

fn rollback_update_with(path: &Path, timeout: Duration,
    before_cold: impl FnOnce(&Path) -> MaintenanceResult<()>) -> MaintenanceResult<MaintenanceJournal> {
    let observed = read_journal(path)?;
    require_rollback_available(&observed)?;
    let request = &observed.request; let path = request.journal_path();
    let session = path.parent().ok_or("maintenance.session_invalid")?;
    before_cold(&path)?;
    #[cfg(windows)]
    crate::repair::require_resolved(request.installation_root())?;
    let admitted_inventory = (observed.schema_version == SHORT_JOURNAL)
        .then(|| read_verified_inventory(session, &observed)).transpose()?;
    let _cold = if observed.recovery_point.is_some() {
        ColdLease::wait_for_selected_program(request.installation_root(), &request.data_root, timeout)?
    } else {
        ColdLease::wait_for_whole_program(request.installation_root(), &request.data_root, timeout,
            admitted_inventory.as_ref().map_or(BackupDataScope::Full, |inventory| inventory.data_scope))?
    };
    #[cfg(windows)]
    crate::repair::require_resolved(request.installation_root())?;
    let mut journal = read_journal(&path)?;
    if &journal.request != request || journal.schema_version != observed.schema_version
        || journal.inventory_sha256 != observed.inventory_sha256 || journal.recovery_point != observed.recovery_point {
        return Err("maintenance.pending_scope_mismatch".into());
    }
    require_rollback_available(&journal)?;
    #[cfg(windows)]
    if journal.recovery_point.is_some() { retention::require_primary(&path, &journal)?; }
    request.normalize_scopes(false)?;
    let inventory = if let Some(inventory) = admitted_inventory {
        verify_snapshot_inventory(session, &journal, &inventory)?;
        inventory
    } else { verify_snapshot(session, &journal)? };
    if journal.schema_version == SHORT_JOURNAL {
        return rollback_short_update(&path, &mut journal, &inventory);
    }
    if journal.schema_version == 2 {
        return rollback_program_only(&path, &mut journal, &inventory);
    }
    let mut known_program_paths = std::collections::BTreeSet::new();
    for root in [session.join("old-program"), session.join("new-program")] {
        let known = tree::inventory(&root, false)?;
        known_program_paths.extend(known.files.into_iter().map(|file| file.path.to_lowercase()));
        known_program_paths.extend(known.directories.into_iter().map(|directory| directory.to_lowercase()));
    }
    let active = tree::inventory(&request.program_root, false)?;
    if active.files.into_iter().map(|file| file.path.to_lowercase())
        .chain(active.directories.into_iter().map(|directory| directory.to_lowercase()))
        .any(|path| !known_program_paths.contains(&path)) {
        return Err("maintenance.program_extensions_require_manual_preservation".into());
    }
    // Explicit recovery preserves the failed scene; directory rollback cannot undo external effects.
    if journal.phase != MaintenancePhase::Restoring {
        let continuing_preservation = journal.phase == MaintenancePhase::PreservingFailedState;
        #[cfg(windows)]
        match fs::symlink_metadata(session.join("failed-data")) {
            // A previous attempt may already have written data or restored
            // some original DACLs. Preserve that tree; do not replay DAT.
            Ok(_) => return Err("maintenance.failed_scene_already_exists_inspect_journal".into()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
            Err(_) => return Err("maintenance.backup_directory_unavailable".into()),
        }
        save_journal(&path, &mut journal, MaintenancePhase::PreservingFailedState)?;
        for (name, source, data) in [("failed-program", &request.program_root, false), ("failed-data", &request.data_root, true)] {
            let target = session.join(name);
            if target.exists() && !continuing_preservation {
                return Err("maintenance.failed_scene_already_exists_inspect_journal".into());
            }
            #[cfg(windows)]
            if data {
                let private = tree::create_private_copy_target(&target)?;
                tree::copy_cold_data(source, &target, &private)?;
                continue;
            }
            if !target.exists() { fs::create_dir(&target).map_err(|_| "maintenance.backup_directory_unavailable")?; }
            tree::copy_tree(source, &target, data)?;
        }
        save_journal(&path, &mut journal, MaintenancePhase::Restoring)?;
    }
    tree::clear_tree(&request.program_root, false)?;
    tree::copy_tree(&session.join("old-program"), &request.program_root, false)?;
    tree::clear_tree(&request.data_root, true)?;
    tree::copy_tree(&session.join("old-data"), &request.data_root, true)?;
    save_journal(&path, &mut journal, MaintenancePhase::RolledBack)?;
    // Do not automatically start the old App: a copied identity may be unsupported.
    Ok(journal)
}

pub fn complete_program_only_update(path: &Path, timeout: Duration) -> MaintenanceResult<MaintenanceJournal> {
    let journal = read_journal(path)?;
    require_program_only_commit_available(&journal)?;
    let request = &journal.request;
    #[cfg(windows)]
    crate::repair::require_resolved(request.installation_root())?;
    let journal_path = request.journal_path();
    let session = journal_path.parent().ok_or("maintenance.session_invalid")?;
    let admitted_inventory = (journal.schema_version == SHORT_JOURNAL)
        .then(|| read_verified_inventory(session, &journal)).transpose()?;
    let _cold = if journal.recovery_point.is_some() {
        ColdLease::wait_for_selected_program(request.installation_root(), &request.data_root, timeout)?
    } else {
        ColdLease::wait_for_whole_program(request.installation_root(), &request.data_root, timeout,
            admitted_inventory.as_ref().map_or(BackupDataScope::Full, |inventory| inventory.data_scope))?
    };
    complete_program_only_update_cold(journal, admitted_inventory, remove_pending_update)
}

fn require_program_only_commit_available(journal: &MaintenanceJournal) -> MaintenanceResult<()> {
    if !matches!(journal.schema_version, 2 | SHORT_JOURNAL) || journal.phase != MaintenancePhase::ActivatedWithoutDataMigration
        || journal.program_only_validation.as_ref().is_none_or(|validation|
            !validation.data_snapshot_unchanged || validation.authenticated_owner_readback_performed) {
        return Err("maintenance.program_only_commit_not_available".into());
    }
    Ok(())
}

fn complete_program_only_update_cold(mut journal: MaintenanceJournal, admitted_inventory: Option<BackupInventory>,
    cleanup_pending: impl FnOnce(&MaintenanceRequest) -> MaintenanceResult<()>) -> MaintenanceResult<MaintenanceJournal> {
    require_program_only_commit_available(&journal)?;
    let request = &journal.request;
    let journal_path = request.journal_path();
    let session = journal_path.parent().ok_or("maintenance.session_invalid")?;
    #[cfg(windows)]
    crate::repair::require_resolved(request.installation_root())?;
    require_owned_pending(&journal)?;
    let receipt = journal.activation.as_ref().ok_or("maintenance.activation_receipt_missing")?;
    if activation::read_active_release_for_data(request.installation_root(), &request.data_root)?.as_ref() != Some(&receipt.candidate) {
        return Err("maintenance.activation_scope_mismatch".into());
    }
    let resource = activation::resource_for(request.installation_root(), Some(&receipt.candidate))?;
    let candidate = PortableRelease::read(&resource)?;
    activation::verify_selected_release(&receipt.candidate, &candidate)?;
    // A sealed historical candidate can now be the installed predecessor.
    // Full byte verification still applies when finishing its original commit.
    candidate.verify_previous_program(&resource)?;
    #[cfg(windows)]
    if journal.recovery_point.is_some() {
        retention::require_primary(&journal_path, &journal)?;
        retention::verify_candidate(session, &journal, &resource, &candidate)?;
    }
    let inventory = if let Some(inventory) = admitted_inventory {
        verify_snapshot_inventory(session, &journal, &inventory)?;
        inventory
    } else { verify_snapshot(session, &journal)? };
    let previous = retention::read_previous(session, &journal)?;
    let transition = if journal.recovery_point.is_some() {
        crate::manifest::classify_verified_setup_transition(&candidate, &previous)?
    } else {
        candidate.classify_program_only_transition(&previous)?
    };
    require_browser_backup_scope(inventory.data_scope, transition)?;
    verify_unchanged_data_against(&request.data_root, &inventory, journal.recovery_point.is_some())?;
    validate_program_only_receipt(&journal, transition)?;
    if transition == ProgramOnlyTransition::ReviewedP17DeferredServerMigration {
        #[cfg(not(windows))]
        return Err("maintenance.p17_recovery_platform_unsupported".into());
        #[cfg(windows)]
        p17_recovery::verify_cold_binding(request, session, &retention::program_path(session, &journal), &candidate, receipt, inventory.data_scope,
            journal.p17_bootstrap.as_ref().ok_or("maintenance.p17_recovery_evidence_missing")?)?;
    }
    if transition == ProgramOnlyTransition::ReviewedLocal023To024 {
        #[cfg(not(windows))]
        return Err("maintenance.local_023_to_024_recovery_platform_unsupported".into());
        #[cfg(windows)]
        p17_recovery::verify_local_024_binding(&journal, session, &candidate, &inventory).map_err(p17_recovery::local_024_error)?;
    }
    if let Some(base) = handoff_base(&journal, transition)? {
        #[cfg(windows)]
        handoff::verify(request.installation_root(), &base, &candidate,
            journal.root_handoff.as_ref().ok_or("maintenance.activation_receipt_missing")?, true)?;
        #[cfg(not(windows))]
        let _ = base;
    }
    if transition == ProgramOnlyTransition::DeferredEmptyMemeInitialization {
        let evidence = deferred_memes::inspect_evidence(journal.read_only_inspection.as_ref()
            .ok_or("maintenance.empty_meme_inspection_invalid")?, transition)?
            .ok_or("maintenance.empty_meme_inspection_invalid")?;
        evidence.verify_backup(&session.join("old-data"), &inventory)?;
    }
    // Terminal activation is never downgraded. Cleanup only reopens this same committed version.
    cleanup_pending(request)?;
    if journal.error_code.as_deref().is_some_and(|error| error.starts_with("maintenance.committed_pending_cleanup_failed:")) {
        journal.error_code = None;
        save_journal(&journal_path, &mut journal, MaintenancePhase::ActivatedWithoutDataMigration)
            .map_err(|error| format!("maintenance.committed_status_update_failed:{error}"))?;
    }
    Ok(journal)
}

fn validate_program_only_receipt(journal: &MaintenanceJournal, transition: ProgramOnlyTransition) -> MaintenanceResult<()> {
    let receipt = journal.program_only_validation.as_ref().ok_or("maintenance.program_only_commit_not_available")?;
    let (scope, unchanged) = match transition {
        ProgramOnlyTransition::SameContract | ProgramOnlyTransition::SameBrowserModuleV2Contract => (PROGRAM_ONLY_SCOPE, true),
        ProgramOnlyTransition::DeferredEmptyMemeInitialization => (DEFERRED_EMPTY_MEME_PROGRAM_SCOPE, false),
        ProgramOnlyTransition::ReviewedA08CatalogDeclaration => (REVIEWED_A08_PROGRAM_SCOPE, false),
        ProgramOnlyTransition::ReviewedManagedStateDeclaration => (REVIEWED_MANAGED_PROGRAM_SCOPE, false),
        ProgramOnlyTransition::ReviewedA09ShortSlots => (REVIEWED_SHORT_PROGRAM_SCOPE, false),
        ProgramOnlyTransition::ReviewedBrowserModuleV2 | ProgramOnlyTransition::ReviewedBrowserModuleV2OwnerForward =>
            (BROWSER_MODULE_V2_PROGRAM_SCOPE, false),
        ProgramOnlyTransition::ReviewedLocal020To021 => (LOCAL_021_PROGRAM_SCOPE, false),
        ProgramOnlyTransition::ReviewedLocal021To022 => (LOCAL_022_PROGRAM_SCOPE, false),
        ProgramOnlyTransition::ReviewedLocal023To024 => (LOCAL_024_PROGRAM_SCOPE, false),
        ProgramOnlyTransition::ReviewedLocal026 => (LOCAL_026_PROGRAM_SCOPE, false),
        ProgramOnlyTransition::ReviewedP17DeferredServerMigration => (P17_BOOTSTRAP_SCOPE, false),
    };
    if receipt.scope != scope || receipt.owner_contracts_unchanged != unchanged || !receipt.data_snapshot_unchanged
        || receipt.authenticated_owner_readback_performed || receipt.legacy_browser_cleanup.as_ref().is_some_and(|cleanup| {
            !transition.is_browser_module_v2_first_switch()
                || !legacy_browser_cleanup::valid_receipt(cleanup)
        }) {
        return Err("maintenance.program_only_commit_not_available".into());
    }
    if transition == ProgramOnlyTransition::DeferredEmptyMemeInitialization {
        deferred_memes::inspect_evidence(journal.read_only_inspection.as_ref()
            .ok_or("maintenance.empty_meme_inspection_invalid")?, transition)?;
    }
    if transition == ProgramOnlyTransition::ReviewedBrowserModuleV2OwnerForward {
        if receipt.legacy_browser_cleanup.as_ref().is_none_or(|cleanup| cleanup.outcome != LegacyBrowserCleanupOutcome::RetainedNotMigrated) {
            return Err("maintenance.program_only_commit_not_available".into());
        }
        validate_owner_forward_inspection(journal.read_only_inspection.as_ref().ok_or("maintenance.data_inspection_invalid")?)?;
    }
    if transition == ProgramOnlyTransition::ReviewedLocal020To021 {
        if journal.recovery_point.is_none() { return Err("maintenance.program_only_commit_not_available".into()); }
        validate_local_021_inspection(journal.read_only_inspection.as_ref().ok_or("maintenance.data_inspection_invalid")?)?;
    }
    if transition == ProgramOnlyTransition::ReviewedLocal021To022 {
        if journal.recovery_point.is_none() || journal.owner_validation.is_some() {
            return Err("maintenance.program_only_commit_not_available".into());
        }
        validate_local_022_inspection(journal.read_only_inspection.as_ref().ok_or("maintenance.data_inspection_invalid")?)?;
    }
    if transition == ProgramOnlyTransition::ReviewedLocal023To024 {
        if journal.recovery_point.as_ref().and_then(|point| point.local_023_to_024.as_ref()).is_none()
            || journal.owner_validation.is_some() || journal.p17_bootstrap.is_some() {
            return Err("maintenance.local_023_to_024_recovery_evidence_missing".into());
        }
        validate_local_024_inspection(journal.read_only_inspection.as_ref().ok_or("maintenance.data_inspection_invalid")?)?;
    }
    if transition == ProgramOnlyTransition::ReviewedLocal026 {
        if journal.schema_version != SHORT_JOURNAL || journal.owner_validation.is_some() || journal.p17_bootstrap.is_some()
            || journal.recovery_point.as_ref().is_none_or(|point| point.local_023_to_024.is_some())
            || journal.setup_archive_descriptor_sha256.as_deref().is_none_or(|id| !crate::manifest::lower_hex(id, 64)) {
            return Err("maintenance.local_026_setup_binding_missing".into());
        }
        validate_local_026_inspection(journal.read_only_inspection.as_ref().ok_or("maintenance.data_inspection_invalid")?)?;
    }
    if reviewed_declaration(transition) {
        validate_reviewed_a08_inspection(journal.read_only_inspection.as_ref().ok_or("maintenance.data_inspection_invalid")?)?;
    }
    if transition == ProgramOnlyTransition::ReviewedP17DeferredServerMigration {
        if journal.schema_version != SHORT_JOURNAL || journal.p17_bootstrap.is_none() || journal.root_handoff.is_some()
            || journal.owner_validation.is_some() {
            return Err("maintenance.p17_recovery_evidence_missing".into());
        }
        validate_p17_inspection(journal.read_only_inspection.as_ref().ok_or("maintenance.data_inspection_invalid")?)?;
    }
    Ok(())
}

fn validate_p17_inspection(inspection: &serde_json::Value) -> MaintenanceResult<()> {
    validate_reviewed_a08_inspection(inspection)?;
    if inspection["supported_design_layout"] != 5 || inspection["database_validation"] != "authenticated_owner_startup"
        || inspection["custom_sql_schema_matching_required"] != false {
        return Err("maintenance.p17_inert_inspection_unproved".into());
    }
    Ok(())
}

fn validate_owner_forward_inspection(inspection: &serde_json::Value) -> MaintenanceResult<()> {
    if inspection["supported_design_layout"] != 5 || inspection["database_validation"] != "authenticated_owner_startup"
        || inspection["custom_sql_schema_matching_required"] != false {
        return Err("maintenance.owner_forward_inert_inspection_unproved".into());
    }
    Ok(())
}

fn validate_local_021_inspection(inspection: &serde_json::Value) -> MaintenanceResult<()> {
    validate_reviewed_a08_inspection(inspection)?;
    if inspection["supported_design_layout"] != 5 || inspection["database_validation"] != "authenticated_owner_startup"
        || inspection["custom_sql_schema_matching_required"] != false {
        return Err("maintenance.local_020_to_021_read_only_inspection_unproved".into());
    }
    Ok(())
}

fn validate_local_022_inspection(inspection: &serde_json::Value) -> MaintenanceResult<()> {
    validate_reviewed_a08_inspection(inspection)?;
    let metadata = &inspection["local_021_to_022"];
    if inspection["supported_design_layout"] != 5 || inspection["database_validation"] != "authenticated_owner_startup"
        || inspection["custom_sql_schema_matching_required"] != false
        || metadata["schema_version"] != 1 || metadata["scope"] != "registered_owner_metadata_envelopes_only"
        || metadata["authenticated_owner_readback_performed"] != false
        || metadata["checked_files"].as_object().is_none_or(|files| files.len() != 4 ||
            ["directory", "schedules", "plugin_catalog", "compaction"].iter().any(|name| {
                files.get(*name).and_then(serde_json::Value::as_u64).is_none_or(|count| count > 1024)
            })) {
        return Err("maintenance.local_021_to_022_read_only_inspection_unproved".into());
    }
    Ok(())
}

fn validate_local_024_inspection(inspection: &serde_json::Value) -> MaintenanceResult<()> {
    validate_reviewed_a08_inspection(inspection)?;
    if inspection["supported_design_layout"] != 5 || inspection["database_validation"] != "authenticated_owner_startup"
        || inspection["custom_sql_schema_matching_required"] != false {
        return Err("maintenance.local_023_to_024_read_only_inspection_unproved".into());
    }
    Ok(())
}

fn validate_local_026_inspection(inspection: &serde_json::Value) -> MaintenanceResult<()> {
    validate_local_024_inspection(inspection)
        .map_err(|_| "maintenance.local_026_read_only_inspection_unproved".into())
}

fn reviewed_declaration(transition: ProgramOnlyTransition) -> bool {
    matches!(transition, ProgramOnlyTransition::ReviewedA08CatalogDeclaration
        | ProgramOnlyTransition::ReviewedManagedStateDeclaration | ProgramOnlyTransition::ReviewedA09ShortSlots
        | ProgramOnlyTransition::ReviewedBrowserModuleV2 | ProgramOnlyTransition::ReviewedBrowserModuleV2OwnerForward)
}

fn validate_reviewed_a08_inspection(inspection: &serde_json::Value) -> MaintenanceResult<()> {
    if inspection["schema_version"] != 1 || inspection["read_only"] != true || inspection["supported"] != true
        || inspection["block_reasons"].as_array().is_none_or(|reasons| !reasons.is_empty()) {
        return Err("maintenance.data_inspection_invalid".into());
    }
    Ok(())
}

#[cfg(all(test, windows))]
mod activation_tests;
#[cfg(all(test, windows))]
pub(crate) use activation_tests::{seal_rolling_program, with_protected_026_setup};

#[cfg(all(test, windows))]
mod retained_018_tests;

fn require_owned_pending(journal: &MaintenanceJournal) -> MaintenanceResult<()> {
    let request = &journal.request;
    let pending = read_pending(request.installation_root(), &request.data_root)?.ok_or("maintenance.no_pending_update")?;
    if pending.request != *request || pending.schema_version != journal.schema_version {
        return Err("maintenance.pending_scope_mismatch".into());
    }
    Ok(())
}

fn handoff_base(journal: &MaintenanceJournal, transition: ProgramOnlyTransition) -> MaintenanceResult<Option<PortableRelease>> {
    let expected = transition == ProgramOnlyTransition::ReviewedA09ShortSlots;
    if journal.root_handoff.is_some() != expected { return Err("maintenance.activation_receipt_scope_mismatch".into()); }
    if !expected { return Ok(None); }
    #[cfg(not(windows))]
    return Err("maintenance.legacy_root_handoff_platform_unsupported".into());
    #[cfg(windows)]
    {
        let receipt = journal.activation.as_ref().ok_or("maintenance.activation_receipt_missing")?;
        let base = PortableRelease::read(journal.request.installation_root())?;
        if !crate::manifest::short_reviewed::legacy_base(&base)
            || base.build_id.as_ref() != Some(&receipt.previous.base_build_id)
        {
            return Err("maintenance.legacy_root_handoff_unproved".into());
        }
        Ok(Some(base))
    }
}

fn rollback_short_update(path: &Path, journal: &mut MaintenanceJournal, inventory: &BackupInventory) -> MaintenanceResult<MaintenanceJournal> {
    require_owned_pending(journal)?;
    let request = journal.request.clone();
    let installation = request.installation_root();
    let session = path.parent().ok_or("maintenance.session_invalid")?;
    let receipt = journal.activation.clone().ok_or("maintenance.activation_receipt_missing")?;
    verify_unchanged_data_against(&request.data_root, inventory, journal.recovery_point.is_some())?;
    #[cfg(windows)]
    if let Some(restored) = retention::rollback(path, journal, inventory.data_scope, retention::RollbackSelectorStage::ExistingContract,
        remove_pending_update)? { return Ok(restored); }
    let previous = PortableRelease::read(&session.join("old-program"))?;
    let candidate = PortableRelease::read(&session.join("new-program"))?;
    let slot = activation::resource_for(installation, Some(&receipt.candidate))?;
    activation::verify_selected_release(&receipt.candidate, &candidate)?;
    activation::verify_selected_release(&receipt.candidate, &PortableRelease::read(&slot)?)?;
    let transition = candidate.classify_program_only_transition(&previous)?;
    require_browser_backup_scope(inventory.data_scope, transition)?;
    let old_base = handoff_base(journal, transition)?;
    let root_handoff = journal.root_handoff.clone();
    let previous_bytes = match &root_handoff {
        Some(proof) => proof.original_descriptor(session, &receipt.previous)?,
        None => Some(serde_json::to_vec_pretty(&receipt.previous).map_err(|_| "maintenance.activation_invalid")?),
    };
    let active = activation::read_active_record_for_data(installation, &request.data_root)?;
    let is_previous = match (&active, &previous_bytes) {
        (None, None) => true,
        (Some((descriptor, bytes)), Some(expected)) => *descriptor == receipt.previous
            && (root_handoff.is_none() || bytes == expected),
        _ => false,
    };
    let candidate_bytes = serde_json::to_vec_pretty(&receipt.candidate).map_err(|_| "maintenance.activation_invalid")?;
    if !is_previous && active.as_ref().is_none_or(|(descriptor, bytes)| *descriptor != receipt.candidate || bytes != &candidate_bytes) {
        return Err("maintenance.activation_scope_mismatch".into());
    }
    let pointer = installation.join(activation::ACTIVE_RELEASE_FILE);
    let next = pointer.with_extension("next.json");
    let has_next = match fs::symlink_metadata(&next) {
        Ok(_) => {
            tree::safe_file(&next)?;
            let mut bytes = Vec::new();
            fs::File::open(&next).map_err(|_| "maintenance.activation_unreadable")?
                .take(activation::DESCRIPTOR_LIMIT + 1).read_to_end(&mut bytes).map_err(|_| "maintenance.activation_unreadable")?;
            if bytes != candidate_bytes && previous_bytes.as_ref() != Some(&bytes) {
                return Err("maintenance.failed_activation_preservation_conflict".into());
            }
            true
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(_) => return Err("maintenance.activation_unreadable".into()),
    };
    save_journal(path, journal, MaintenancePhase::PreservingFailedState)?;
    let failed = session.join("failed-activation.json");
    if !failed.exists() {
        tree::durable_write_json(&failed, &serde_json::json!({ "active_release": active.as_ref().map(|(value, _)| value),
            "expected_candidate": receipt.candidate, "program_and_data_retained_in_place": true }))?;
    } else { tree::safe_file(&failed)?; }
    save_journal(path, journal, MaintenancePhase::Restoring)?;
    let restore_pointer = || -> MaintenanceResult<()> {
        if has_next { retain_failed_pointer(&next, &slot, "next")?; }
        if !is_previous {
            match &previous_bytes {
                Some(bytes) => tree::durable_write_bytes(&pointer, bytes)?,
                None => retain_failed_pointer(&pointer, &slot, "active")?,
            }
        }
        Ok(())
    };
    match (old_base, root_handoff) {
        #[cfg(windows)]
        (Some(base), Some(proof)) => handoff::restore(installation, &slot, session, &base, &candidate, &proof, restore_pointer)?,
        (None, None) => restore_pointer()?,
        _ => return Err("maintenance.activation_receipt_scope_mismatch".into()),
    }
    let restored = activation::read_active_record_for_data(installation, &request.data_root)?;
    if previous_bytes.is_none() != restored.is_none()
        || restored.as_ref().is_some_and(|(descriptor, bytes)| *descriptor != receipt.previous
            || journal.root_handoff.is_some() && previous_bytes.as_ref() != Some(bytes))
    {
        return Err("maintenance.activation_scope_mismatch".into());
    }
    if !PortableRelease::read(&request.program_root)?.same_manifest(&previous) {
        return Err("maintenance.activation_build_changed".into());
    }
    previous.verify_installed_program(&request.program_root)?;
    save_journal(path, journal, MaintenancePhase::RolledBack)?;
    require_owned_pending(journal)?;
    remove_pending_update(&request)?;
    Ok(journal.clone())
}

fn retain_failed_pointer(path: &Path, slot: &Path, label: &str) -> MaintenanceResult<()> {
    let nonce = new_session_id();
    let target = slot.join(format!(".f-{label}-{}", &nonce[..16]));
    #[cfg(windows)]
    { yichen_webview_native::durable_move(path, &target, false).map_err(|_| "maintenance.failed_activation_preservation_failed".into()) }
    #[cfg(not(windows))]
    { let _ = (path, target); Err("maintenance.legacy_root_handoff_platform_unsupported".into()) }
}

fn rollback_program_only(path: &Path, journal: &mut MaintenanceJournal, inventory: &BackupInventory) -> MaintenanceResult<MaintenanceJournal> {
    let request = journal.request.clone();
    let session = path.parent().ok_or("maintenance.session_invalid")?;
    let receipt = journal.activation.clone().ok_or("maintenance.activation_receipt_missing")?;
    // No owner is started while pending. Refuse data restoration rather than overwrite any unexpected write.
    verify_unchanged_data_against(&request.data_root, inventory, false)?;
    save_journal(path, journal, MaintenancePhase::PreservingFailedState)?;
    let failed = session.join("failed-activation.json");
    if !failed.exists() {
        let active = request.installation_root().join(activation::ACTIVE_RELEASE_FILE);
        if active.exists() {
            tree::safe_file(&active)?;
            fs::copy(&active, session.join("failed-active-release.json"))
                .map_err(|_| "maintenance.failed_activation_preservation_failed")?;
        }
        tree::write_json(&failed, &serde_json::json!({ "active_release": activation::read_active_release_for_data(request.installation_root(), &request.data_root).ok(),
            "expected_candidate": receipt.candidate, "program_and_data_retained_in_place": true }))?;
    }
    save_journal(path, journal, MaintenancePhase::Restoring)?;
    let next = request.installation_root().join(activation::ACTIVE_RELEASE_FILE).with_extension("next.json");
    if next.exists() {
        tree::safe_file(&next)?;
        let retained = session.join("failed-next-activation.json");
        if retained.exists() && sha256_file(&retained)? != sha256_file(&next)? {
            return Err("maintenance.failed_activation_preservation_conflict".into());
        }
        if !retained.exists() {
            fs::copy(&next, &retained).map_err(|_| "maintenance.failed_activation_preservation_failed")?;
        }
        if sha256_file(&retained)? != sha256_file(&next)? {
            return Err("maintenance.failed_activation_preservation_failed".into());
        }
        fs::remove_file(next).map_err(|_| "maintenance.failed_activation_preservation_failed")?;
    }
    activation::write_active_release(request.installation_root(), &receipt.previous)?;
    save_journal(path, journal, MaintenancePhase::RolledBack)?;
    if request.data_root.join(PENDING_FILE).exists() {
        tree::safe_file(&request.data_root.join(PENDING_FILE))?;
        fs::remove_file(request.data_root.join(PENDING_FILE)).map_err(|_| "maintenance.pending_cleanup_failed")?;
    }
    Ok(journal.clone())
}

#[derive(Serialize)]
pub struct HelperLaunch { pub launcher_root: PathBuf, pub journal_path: PathBuf }

pub fn launch_helper(request: &MaintenanceRequest, rollback: bool) -> MaintenanceResult<HelperLaunch> {
    let request = request.normalize_scopes(!rollback)?;
    let launcher = request.backup_root.join(format!(".yichen-helper-{}", request.session_id));
    let executable = launcher.join("yichen-updater.exe");
    if !launcher.exists() {
        if rollback { return Err("maintenance.independent_helper_missing".into()); }
        fs::create_dir(&launcher).map_err(|_| "maintenance.helper_staging_failed")?;
        let source = request.program_root.join(crate::manifest::HELPER_PATH);
        tree::safe_file(&source)?;
        fs::copy(source, &executable).map_err(|_| "maintenance.helper_staging_failed")?;
    }
    tree::canonical_root(&launcher)?; tree::safe_file(&executable)?;
    let argument = if rollback { request.journal_path() } else {
        let path = launcher.join("request.json");
        if path.exists() { return Err("maintenance.helper_already_prepared".into()); }
        tree::write_json(&path, &request)?; path
    };
    let mut command = Command::new(executable);
    command.arg(if rollback { "rollback" } else { "apply" }).arg(argument).current_dir(&launcher);
    let log_path = launcher.join(if rollback { "rollback-helper.log" } else { "apply-helper.log" });
    if log_path.exists() { tree::safe_file(&log_path)?; }
    let log = fs::OpenOptions::new().create(true).append(true).open(log_path)
        .map_err(|_| "maintenance.helper_log_unavailable")?;
    command.stdin(Stdio::null()).stdout(log.try_clone().map_err(|_| "maintenance.helper_log_unavailable")?).stderr(log);
    #[cfg(windows)]
    { use std::os::windows::process::CommandExt; command.creation_flags(0x0800_0000); }
    command.spawn().map_err(|_| "maintenance.helper_launch_failed")?;
    Ok(HelperLaunch { launcher_root: launcher, journal_path: request.journal_path() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maintenance_session_ids_remain_unique_across_concurrent_calls() {
        let ids = std::thread::scope(|scope| {
            let workers = (0..8).map(|_| scope.spawn(|| (0..128).map(|_| new_session_id()).collect::<Vec<_>>()))
                .collect::<Vec<_>>();
            workers.into_iter().flat_map(|worker| worker.join().unwrap()).collect::<Vec<_>>()
        });
        assert!(ids.iter().all(|id| lower_hex(id, 64)));
        assert_eq!(ids.iter().collect::<std::collections::BTreeSet<_>>().len(), ids.len());
    }

    #[test]
    fn internal_modern_v2_inventory_scope_is_explicit_and_fail_closed() {
        let legacy = serde_json::json!({"program": [], "data": [], "program_directories": [], "data_directories": []});
        let read = |value: &serde_json::Value, scoped_allowed| {
            decode_backup_inventory(&serde_json::to_vec(value).unwrap(),
                if scoped_allowed { InventoryContext::DataOnly } else { InventoryContext::Legacy })
                .map(|inventory| inventory.data_scope)
        };
        assert_eq!(read(&legacy, true).unwrap(), BackupDataScope::Full);
        assert_eq!(read(&legacy, false).unwrap(), BackupDataScope::Full);
        for (token, scope) in [("identity_webview_local_exceptions_v1", BackupDataScope::IdentityWebviewLocalExceptionsV1),
            ("identity_webview_local_exceptions_v2", BackupDataScope::IdentityWebviewLocalExceptionsV2),
            ("identity_webview_local_exceptions_v3", BackupDataScope::IdentityWebviewLocalExceptionsV3)] {
            let scoped = serde_json::json!({"schema_version": 2, "data_scope": token, "inventory": legacy});
            assert_eq!(read(&scoped, true).unwrap(), scope);
            assert_eq!(read(&scoped, false).unwrap_err(), "maintenance.backup_invalid");
            for key in ["schema_version", "data_scope", "program", "inventory.data_scope", "inventory.program_directories"] {
                let mut malformed = scoped.clone();
                match key {
                    "schema_version" => malformed[key] = 3.into(),
                    "data_scope" => malformed[key] = "full".into(),
                    "program" => malformed[key] = serde_json::json!([]),
                    "inventory.data_scope" => malformed["inventory"]["data_scope"] = "full".into(),
                    "inventory.program_directories" => malformed["inventory"]["program_directories"] = serde_json::json!(["program"]),
                    _ => unreachable!(),
                }
                assert_eq!(read(&malformed, true).unwrap_err(), "maintenance.backup_invalid", "{token}: {key}");
            }
        }
        let unknown_scope = serde_json::json!({"schema_version": 2, "data_scope": "identity_webview_local_exceptions_v4", "inventory": legacy});
        assert_eq!(read(&unknown_scope, true).unwrap_err(), "maintenance.backup_invalid");
        let mut legacy_with_scope = legacy;
        legacy_with_scope["data_scope"] = "identity_webview_local_exceptions_v1".into();
        assert_eq!(read(&legacy_with_scope, true).unwrap_err(), "maintenance.backup_invalid");
    }

    #[test]
    fn browser_module_v2_and_special_snapshot_envelopes_are_separate() {
        use InventoryContext::{DataOnly, Legacy, ShortFullProgram};
        let person = format!("identities/{}", "a".repeat(64));
        let special = BackupDataScope::IdentityWebviewProfileRetainedV1;
        let next = BackupDataScope::IdentityBrowserModuleV2RetainedV1;
        let component = BackupDataScope::IdentityBrowserModuleV2AndComponentWebviewRetainedV1;
        let inventory = serde_json::json!({"program": [], "program_directories": [], "data": [],
            "data_directories": ["identities", &person, &format!("{person}/browser-module-v2/browser-service")]});
        let decode = |version, scope, contents: &serde_json::Value, context| {
            let bytes = serde_json::to_vec(&serde_json::json!({"schema_version": version, "data_scope": scope, "inventory": contents})).unwrap();
            decode_backup_inventory(&bytes, context).map(|value| value.data_scope)
        };
        assert_eq!(decode(2, special, &inventory, DataOnly), Ok(special));
        assert_eq!(decode(2, next, &inventory, DataOnly), Ok(next));
        assert_eq!(decode(2, component, &inventory, DataOnly), Ok(component));
        assert!(decode(2, special, &inventory, Legacy).is_err());
        assert!(decode(2, next, &inventory, ShortFullProgram).is_err());
        assert!(decode(2, component, &inventory, Legacy).is_err());
        let mut external = inventory.clone();
        external["program"] = serde_json::json!([{"path":"yichen.exe", "size_bytes":1, "sha256":"0".repeat(64)}]);
        assert_eq!(decode(3, next, &external, ShortFullProgram), Ok(next));
        assert!(decode(3, component, &external, ShortFullProgram).is_err());
        assert!(decode(3, next, &external, DataOnly).is_err());
        assert!(decode(3, special, &external, ShortFullProgram).is_err());
        assert!(decode(3, next, &inventory, ShortFullProgram).is_err());
        for path in ["browser-profile", "browser-profile/Cookies", "Browser-Profile", "browser-profile.", "../identities"] {
            let mut malformed = inventory.clone();
            malformed["data_directories"].as_array_mut().unwrap().push(format!("{person}/{path}").into());
            assert!(decode(2, special, &malformed, DataOnly).is_err(), "{path}");
        }
        for path in ["browser-service", "browser-module-v2/profile", ".browser-profile-retired-v1/x"] {
            let mut malformed = inventory.clone();
            malformed["data_directories"].as_array_mut().unwrap().push(format!("{person}/{path}").into());
            assert_eq!(decode(2, special, &malformed, DataOnly), Ok(special), "{path}");
            assert!(decode(2, next, &malformed, DataOnly).is_err(), "{path}");
            assert!(decode(2, component, &malformed, DataOnly).is_err(), "{path}");
        }
    }

    #[test]
    fn internal_modern_v2_inventory_preserves_historical_no_vary_search_members() {
        let directory = format!("identities/{}/browser-profile/EBWebView/Default/Cache/No_Vary_Search", "a".repeat(64));
        let member = format!("{directory}/entry.bin");
        let data_directories = directory.match_indices('/').map(|(separator, _)| directory[..separator].to_owned())
            .chain([directory.clone()]).collect();
        let mut inventory = BackupInventory { data_scope: BackupDataScope::Full, program: Vec::new(),
            data: vec![ReleaseFile { path: member.clone(), size_bytes: 1, sha256: "0".repeat(64) }],
            program_directories: Vec::new(), data_directories };
        let full = decode_backup_inventory(&serde_json::to_vec(&inventory).unwrap(), InventoryContext::DataOnly).unwrap();
        assert_eq!(full.data_scope, BackupDataScope::Full);
        assert_eq!(full.data[0].path, member);
        let read_scoped = |inventory: &BackupInventory, data_scope| {
            decode_backup_inventory(&serde_json::to_vec(&ScopedBackupInventory {
                schema_version: 2, data_scope, inventory,
            }).unwrap(), InventoryContext::DataOnly)
        };
        let v1 = read_scoped(&inventory, BackupDataScope::IdentityWebviewLocalExceptionsV1).unwrap();
        assert_eq!(v1.data_scope, BackupDataScope::IdentityWebviewLocalExceptionsV1);
        assert_eq!(v1.data[0].path, member);
        assert_eq!(v1.data_directories, inventory.data_directories);
        let v2 = BackupDataScope::IdentityWebviewLocalExceptionsV2;
        assert!(matches!(read_scoped(&inventory, v2), Err(error) if error == "maintenance.backup_invalid"));

        inventory.data_directories.pop();
        inventory.data[0].path = directory.clone();
        let scoped = read_scoped(&inventory, v2).unwrap();
        assert_eq!(scoped.data_scope, v2);
        assert_eq!(scoped.data[0].path, directory, "an ordinary file with that name is still protected");
    }

    #[test]
    fn internal_modern_v2_inventory_preserves_historical_shared_dictionary_members() {
        use crate::data_scope::tests::{SHARED_DICTIONARY_DB_FILES, profile_root};
        use BackupDataScope::{Full, IdentityWebviewLocalExceptionsV1 as V1,
            IdentityWebviewLocalExceptionsV2 as V2, IdentityWebviewLocalExceptionsV3 as V3};
        let profile = profile_root(Path::new(""));
        let directory = profile.join("Shared Dictionary").to_str().unwrap().replace('\\', "/");
        let data_directories: Vec<_> = directory.match_indices('/').map(|(separator, _)| directory[..separator].to_owned())
            .chain([directory.clone()]).collect();
        let data = SHARED_DICTIONARY_DB_FILES.map(|name| ReleaseFile {
            path: profile.join(name).to_str().unwrap().replace('\\', "/"), size_bytes: 1, sha256: "0".repeat(64),
        }).into();
        let mut inventory = BackupInventory { data_scope: Full, program: Vec::new(), data,
            program_directories: Vec::new(), data_directories };
        let read_scoped = |inventory: &BackupInventory, data_scope| {
            decode_backup_inventory(&serde_json::to_vec(&ScopedBackupInventory {
                schema_version: 2, data_scope, inventory,
            }).unwrap(), InventoryContext::DataOnly)
        };
        let full = decode_backup_inventory(&serde_json::to_vec(&inventory).unwrap(), InventoryContext::DataOnly).unwrap();
        assert_eq!(full.data_scope, Full);
        let members = serde_json::to_value(&inventory.data).unwrap();
        assert_eq!(serde_json::to_value(full.data).unwrap(), members);
        for scope in [V1, V2] {
            let historical = read_scoped(&inventory, scope).unwrap();
            assert_eq!(historical.data_scope, scope);
            assert_eq!(serde_json::to_value(historical.data).unwrap(), members);
        }
        assert!(matches!(read_scoped(&inventory, V3), Err(error) if error == "maintenance.backup_invalid"));

        inventory.data.clear();
        inventory.data_directories.push(format!("{directory}/db"));
        let scoped = read_scoped(&inventory, V3).unwrap();
        assert_eq!(scoped.data_scope, V3);
        assert_eq!(scoped.data_directories, inventory.data_directories, "a directory named db is still protected");
    }

    #[cfg(windows)]
    fn dacl_fingerprint(path: &Path) -> [u8; 32] {
        let parent = yichen_file_native::NativeDirectory::open_trusted(path.parent().expect("member parent"))
            .expect("owned no-reparse parent");
        parent.capture_child_copy_security(path.file_name().expect("member name"), path.is_dir())
            .expect("owned member DACL").dacl_fingerprint()
    }

    #[cfg(windows)]
    #[test]
    fn security_stage_failure_preserves_active_program_and_data_before_any_clear() {
        let boundary = tree::canonical_root(Path::new(env!("CARGO_MANIFEST_DIR"))).expect("owned boundary");
        let root = boundary.join(format!("yichen-security-stop-{}-{}", std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_nanos()));
        fs::create_dir(&root).expect("exclusive fixture root");
        assert!(tree::canonical_root(&root).expect("fixture boundary").starts_with(&boundary));
        for name in ["program/data/system", "backup", "candidate"] {
            fs::create_dir_all(root.join(name)).expect("fixture directory");
        }
        let request = MaintenanceRequest { program_root: root.join("program"), installation_root: None, data_root: root.join("program/data"),
            backup_root: root.join("backup"), candidate_root: root.join("candidate"),
            session_id: "a".repeat(64), expected_build_id: "b".repeat(64) }.normalize().expect("request");
        let path = request.journal_path(); let session = path.parent().expect("session");
        for name in ["old-program", "old-data/system", "new-program"] {
            fs::create_dir_all(session.join(name)).expect("retained snapshot directory");
        }
        fs::write(session.join("old-program/old.exe"), b"old program").expect("cold backup");
        fs::write(session.join("old-data/owner.bin"), b"old owner").expect("cold data");
        fs::write(session.join("new-program/partial.exe"), b"new program").expect("known staged program");
        fs::write(request.program_root.join("partial.exe"), b"active failed program").expect("active program");
        fs::write(request.data_root.join("owner.bin"), b"active failed data").expect("active data");
        let program_dacl = dacl_fingerprint(&request.program_root.join("partial.exe"));
        let data_dacl = dacl_fingerprint(&request.data_root.join("owner.bin"));
        let inventory = BackupInventory { data_scope: BackupDataScope::Full,
            program: hash_snapshot(&session.join("old-program"), false).expect("program backup"),
            data: hash_snapshot(&session.join("old-data"), true).expect("data backup"),
            program_directories: tree::inventory(&session.join("old-program"), false).expect("directories").directories,
            data_directories: tree::inventory(&session.join("old-data"), true).expect("directories").directories };
        tree::write_json(&session.join(INVENTORY_FILE), &inventory).expect("backup inventory");
        let mut journal = MaintenanceJournal { schema_version: 1, request: request.clone(), phase: MaintenancePhase::ReplacingProgram,
            updated_at_ms: 1, previous_version: "0.1.0".into(), candidate_version: "0.1.0".into(),
            inventory_sha256: Some(sha256_file(&session.join(INVENTORY_FILE)).expect("backup digest")),
            read_only_inspection: None, owner_validation: None, error_code: None, activation: None, program_only_validation: None,
            root_handoff: None, p17_bootstrap: None, recovery_point: None, setup_archive_descriptor_sha256: None };
        save_journal(&path, &mut journal, MaintenancePhase::ReplacingProgram).expect("journal");
        let error = crate::copy_security::with_security_failure(|| rollback_update(&path, Duration::ZERO))
            .expect_err("mandatory S failure must stop rollback before clear");
        assert_eq!(error, "maintenance.copy_failed:dacl_apply:injected_test_failure");
        assert_eq!(read_journal(&path).expect("interruption journal").phase, MaintenancePhase::PreservingFailedState);
        // The real DAT tool succeeded; the required security stage did not.
        assert_eq!(fs::read(session.join("failed-program/partial.exe")).expect("DAT copy reached the failed scene"),
            b"active failed program");
        assert_eq!(fs::read(request.program_root.join("partial.exe")).expect("active program untouched"), b"active failed program");
        assert_eq!(fs::read(request.data_root.join("owner.bin")).expect("active data untouched"), b"active failed data");
        assert!(!request.program_root.join("old.exe").exists());
        assert_eq!(dacl_fingerprint(&request.program_root.join("partial.exe")), program_dacl);
        assert_eq!(dacl_fingerprint(&request.data_root.join("owner.bin")), data_dacl);
        assert!(tree::canonical_root(&root).expect("cleanup boundary").starts_with(&boundary));
        fs::remove_dir_all(root).expect("only owned fixture cleanup");
    }

    #[test]
    fn interrupted_replacement_restores_entire_program_and_data_and_preserves_failure() {
        let boundary = tree::canonical_root(Path::new(env!("CARGO_MANIFEST_DIR")))
            .expect("owned workspace fixture boundary");
        let root = boundary.join(format!("yichen-full-rollback-{}-{}", std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_nanos()));
        fs::create_dir(&root).expect("exclusive workspace fixture root");
        assert!(tree::canonical_root(&root).expect("fixture path").starts_with(&boundary));
        for name in ["program/data/system", "backup", "candidate"] {
            fs::create_dir_all(root.join(name)).expect("fixture directory");
        }
        let request = MaintenanceRequest { program_root: root.join("program"), installation_root: None, data_root: root.join("program/data"),
            backup_root: root.join("backup"), candidate_root: root.join("candidate"),
            session_id: "c".repeat(64), expected_build_id: "d".repeat(64) }.normalize().expect("request");
        let path = request.journal_path(); let session = path.parent().expect("session");
        for name in ["old-program/runtime", "old-data/system", "old-data/empty-owner-directory", "new-program"] {
            fs::create_dir_all(session.join(name)).expect("backup directory");
        }
        fs::write(session.join("old-program/runtime/old.exe"), b"old program").expect("old program");
        let long_relative = PathBuf::from("runtime").join(format!("owned {}", "a".repeat(140)))
            .join(format!("{} {}", "b".repeat(140), "\u{526f}\u{672c}")).join("payload.bin");
        let long_backup = session.join("old-program").join(&long_relative);
        fs::create_dir_all(long_backup.parent().expect("long parent")).expect("long backup directory");
        fs::write(&long_backup, b"long path owner material").expect("long path backup");
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            assert!(request.program_root.join(&long_relative).as_os_str().encode_wide().count() > 260);
        }
        fs::write(session.join("old-data/owner.sqlite3"), b"old owner data").expect("old data");
        fs::write(request.program_root.join("partial-new.exe"), b"failed program").expect("failure");
        fs::write(session.join("new-program/partial-new.exe"), b"new program").expect("new program");
        fs::write(request.data_root.join("owner.sqlite3"), b"failed migrated data").expect("failure");
        fs::write(request.data_root.join("new-only-material"), b"new").expect("failure");
        let resources = request.installation_root().join(tree::RESOURCE_DATA_DIRECTORY);
        fs::create_dir_all(resources.join("empty")).expect("independent user resources");
        let exported = resources.join("ordinary.docx");
        fs::write(&exported, b"user file newer than the retained data snapshot").expect("user resource");
        #[cfg(windows)]
        let saved_dacls = [session.join("old-program/runtime/old.exe"), long_backup.clone(),
            session.join("old-data/owner.sqlite3"), session.join("old-data/empty-owner-directory")]
            .map(|path| dacl_fingerprint(&path));
        let inventory = BackupInventory { data_scope: BackupDataScope::Full,
            program: hash_snapshot(&session.join("old-program"), false).expect("program inventory"),
            data: hash_snapshot(&session.join("old-data"), true).expect("data inventory"),
            program_directories: tree::inventory(&session.join("old-program"), false).expect("directories").directories,
            data_directories: tree::inventory(&session.join("old-data"), true).expect("directories").directories };
        tree::write_json(&session.join(INVENTORY_FILE), &inventory).expect("backup descriptor");
        let mut journal = MaintenanceJournal { schema_version: 1, request: request.clone(), phase: MaintenancePhase::ReplacingProgram,
            updated_at_ms: 1, previous_version: "0.1.0".into(), candidate_version: "0.1.0".into(),
            inventory_sha256: Some(sha256_file(&session.join(INVENTORY_FILE)).expect("inventory digest")),
            read_only_inspection: None, owner_validation: None, error_code: None, activation: None, program_only_validation: None,
            root_handoff: None, p17_bootstrap: None, recovery_point: None, setup_archive_descriptor_sha256: None };
        save_journal(&path, &mut journal, MaintenancePhase::ReplacingProgram).expect("journal");
        // Original selected package need not survive: rollback uses the retained cold snapshot.
        fs::remove_dir(&request.candidate_root).expect("candidate removed");
        let restored = rollback_update(&path, Duration::ZERO).expect("whole rollback");
        assert_eq!(restored.phase, MaintenancePhase::RolledBack);
        assert_eq!(fs::read(request.data_root.join("owner.sqlite3")).expect("restored data"), b"old owner data");
        assert_eq!(fs::read(request.program_root.join("runtime/old.exe")).expect("restored program"), b"old program");
        assert_eq!(fs::read(request.program_root.join(&long_relative)).expect("restored long path"),
            b"long path owner material");
        assert!(!request.program_root.join("partial-new.exe").exists());
        assert!(!request.data_root.join("new-only-material").exists());
        assert!(request.data_root.join("empty-owner-directory").is_dir());
        #[cfg(windows)]
        assert_eq!([request.program_root.join("runtime/old.exe"), request.program_root.join(&long_relative),
            request.data_root.join("owner.sqlite3"), request.data_root.join("empty-owner-directory")]
            .map(|path| dacl_fingerprint(&path)), saved_dacls);
        assert_eq!(fs::read(session.join("failed-data/owner.sqlite3")).expect("failure preserved"), b"failed migrated data");
        assert_eq!(fs::read(&exported).expect("resources are not rolled back with Data"),
            b"user file newer than the retained data snapshot");
        assert!(resources.join("empty").is_dir());
        assert!(!session.join("failed-program/resource-data").exists());
        assert!(!session.join("failed-data/resource-data").exists());
        // A second interrupted restoration is recoverable without overwriting the failed scene.
        save_journal(&path, &mut journal, MaintenancePhase::Restoring).expect("interruption phase");
        fs::write(request.data_root.join("owner.sqlite3"), b"partial restore").expect("partial restore");
        fs::write(&exported, b"later independent user edit").expect("new user resource revision");
        rollback_update(&path, Duration::ZERO).expect("resume restoration");
        assert_eq!(fs::read(request.data_root.join("owner.sqlite3")).expect("restored again"), b"old owner data");
        assert_eq!(fs::read(&exported).expect("resumed restoration never rewinds resources"), b"later independent user edit");
        assert_eq!(fs::read(request.program_root.join(&long_relative)).expect("long path restored again"),
            b"long path owner material");
        #[cfg(windows)]
        assert_eq!([request.program_root.join("runtime/old.exe"), request.program_root.join(&long_relative),
            request.data_root.join("owner.sqlite3"), request.data_root.join("empty-owner-directory")]
            .map(|path| dacl_fingerprint(&path)), saved_dacls);
        assert!(tree::canonical_root(&root).expect("cleanup boundary").starts_with(&boundary));
        fs::remove_dir_all(root).expect("fixture cleanup");
    }
}
