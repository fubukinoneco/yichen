use super::*;
use crate::automatic_backup;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackupRetentionOffer {
    pub backup_session: PathBuf,
    pub backup_version: String,
    pub backup_build_id: String,
    pub inactive_slot: Option<PathBuf>,
    #[serde(default)]
    pub removes_p17_recovery: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub preserves_local_023_to_024_recovery: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub preserves_unresolved_cleanup: bool,
    pub confirmation_sha256: String,
}

impl BackupRetentionOffer {
    pub(crate) fn preserved_program_path(&self) -> Option<PathBuf> {
        let slot = self.inactive_slot.as_deref()?.file_name()?;
        (self.preserves_local_023_to_024_recovery || self.preserves_unresolved_cleanup).then(|| {
            self.backup_session.join("old-program").join(activation::SHORT_RELEASES_DIRECTORY).join(slot)
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BackupRetentionApproval<'a> {
    pub confirmation_sha256: &'a str,
    pub waive_p17_recovery: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackupFormat {
    #[default]
    FullTreeV1,
    DataOnlyV2,
}

impl BackupFormat {
    pub(crate) fn as_str(self) -> &'static str {
        match self { Self::FullTreeV1 => "full_tree_v1", Self::DataOnlyV2 => "data_only_v2" }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RecoveryPointV2 {
    schema_version: u32,
    installation: DirectoryIdentity,
    data: DirectoryIdentity,
    session: DirectoryIdentity,
    data_snapshot: DirectoryIdentity,
    previous_program: DirectoryIdentity,
    previous_manifest_sha256: String,
    pub(crate) previous_program_certificate_sha256: Option<String>,
    pub(crate) candidate_manifest_sha256: String,
    original_activation_json: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    retirement_approval_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) builtin_model_move: Option<crate::builtin_models::ModelMove>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) local_023_to_024: Option<Local023To024Binding>,
}

#[cfg(windows)]
impl RecoveryPointV2 {
    pub(super) fn original_activation_json(&self) -> Option<&str> { self.original_activation_json.as_deref() }
}

pub(crate) const CANDIDATE_MANIFEST: &str = "candidate-manifest.json";

pub(super) fn program_path(session: &Path, journal: &MaintenanceJournal) -> PathBuf {
    if journal.recovery_point.is_some() { journal.request.program_root.clone() } else { session.join("old-program") }
}

pub(super) fn validate_layout(journal: &MaintenanceJournal) -> MaintenanceResult<()> {
    let Some(point) = &journal.recovery_point else { return Ok(()); };
    let request = &journal.request;
    let previous = &journal.activation.as_ref().ok_or("maintenance.recovery_point_invalid")?.previous;
    if point.schema_version != 2 || journal.schema_version != SHORT_JOURNAL || journal.root_handoff.is_some()
        || !automatic_backup::is_root(request.installation_root(), &request.backup_root)
        || previous.schema_version != activation::SHORT_STARTUP_PROTOCOL
        || !lower_hex(&point.previous_manifest_sha256, 64) || !lower_hex(&point.candidate_manifest_sha256, 64)
        || (previous.active_build_id.is_some() != point.previous_program_certificate_sha256.is_some())
        || point.previous_program_certificate_sha256.as_deref().is_some_and(|digest| !lower_hex(digest, 64))
        || point.retirement_approval_sha256.as_deref().is_some_and(|digest| !lower_hex(digest, 64))
        || match &point.original_activation_json {
            Some(raw) => activation::decode_descriptor(raw.as_bytes())? != *previous,
            None => previous.active_build_id.is_some() || previous.previous_build_id.is_some(),
        } {
        return Err("maintenance.recovery_point_invalid".into());
    }
    if let Some(movement) = &point.builtin_model_move {
        movement.validate(point.installation.volume)?;
    }
    if let Some(binding) = &point.local_023_to_024 {
        if journal.previous_version != "0.2.3" || journal.candidate_version != "0.2.4"
            || journal.p17_bootstrap.is_some() || point.builtin_model_move.is_some()
            || binding.schema_version != 1 || binding.recovery_owner.volume != point.session.volume
            || binding.recovery_owner.file_id == [0; 16] || binding.recovery_owner.created <= 0
            || [&binding.old_data_members_dacl_sha256, &binding.live_data_root_dacl_sha256, &binding.helper_sha256]
                .into_iter().any(|digest| !lower_hex(digest, 64)) {
            return Err("maintenance.local_023_to_024_recovery_evidence_invalid".into());
        }
    }
    Ok(())
}

pub(super) fn read_previous(session: &Path, journal: &MaintenanceJournal) -> MaintenanceResult<PortableRelease> {
    let Some(point) = &journal.recovery_point else { return PortableRelease::read(&session.join("old-program")); };
    #[cfg(windows)]
    { windows::read_reference(session, journal, point) }
    #[cfg(not(windows))]
    { let _ = point; Err("maintenance.recovery_point_platform_unsupported".into()) }
}

pub(super) fn format(request: &MaintenanceRequest, current: &PortableRelease, candidate: &PortableRelease) -> MaintenanceResult<BackupFormat> {
    if automatic_backup::is_root(request.installation_root(), &request.backup_root)
        && current.startup_protocol() == Some(activation::SHORT_STARTUP_PROTOCOL)
        && candidate.startup_protocol() == Some(activation::SHORT_STARTUP_PROTOCOL) {
        #[cfg(windows)]
        windows::validate_volume(request)?;
        return Ok(BackupFormat::DataOnlyV2);
    }
    Ok(BackupFormat::FullTreeV1)
}

pub(super) fn write_selection(_session: &Path, journal: &MaintenanceJournal, selected: &ActiveRelease) -> MaintenanceResult<()> {
    let installation = journal.request.installation_root();
    #[cfg(windows)]
    if journal.recovery_point.is_some() {
        activation::validate_descriptor(installation, selected)?;
        let bytes = serde_json::to_vec_pretty(selected).map_err(|_| "maintenance.activation_invalid")?;
        return windows::publish_selection(_session, journal, &bytes);
    }
    activation::write_active_release(installation, selected)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PriorBackupRetirement {
    #[default]
    NotRequested,
    Retired,
    RetainedProtected,
    RetainedWarning,
}

impl PriorBackupRetirement {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::NotRequested => "not_requested",
            Self::Retired => "retired",
            Self::RetainedProtected => "retained_protected",
            Self::RetainedWarning => "retained_warning",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PriorBackupRetirementPhase {
    VerifyCommittedSelection,
    VerifyCandidate,
    VerifyNewRecoveryPoint,
    QualifyPriorBackup,
    RecheckApproval,
    RemovePriorBackup,
    RemoveParkedProgram,
    PublishRetirementResult,
    VerifyRetirementResult,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PriorBackupRetirementDiagnostic {
    pub phase: PriorBackupRetirementPhase,
    pub error_code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os_error: Option<i32>,
}

impl PriorBackupRetirementDiagnostic {
    pub(crate) fn write_to(&self, mut writer: impl std::io::Write) {
        let _ = writeln!(writer, "prior_backup_retirement_diagnostic={}", serde_json::json!(self));
    }
}

#[cfg(all(test, windows))]
#[test]
fn internal_retirement_diagnostic_output_failure_does_not_propagate() {
    struct ClosedOutput;
    impl std::io::Write for ClosedOutput {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::ErrorKind::BrokenPipe.into())
        }
        fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
    }
    let detail = PriorBackupRetirementDiagnostic::new(
        PriorBackupRetirementPhase::PublishRetirementResult, "maintenance.p17_recovery_record_publish_failed", None);
    detail.write_to(ClosedOutput);
    let mut output = Vec::new();
    detail.write_to(&mut output);
    let line = std::str::from_utf8(&output).unwrap();
    assert_eq!(serde_json::from_str::<PriorBackupRetirementDiagnostic>(
        line.strip_prefix("prior_backup_retirement_diagnostic=").unwrap()).unwrap(), detail);
}

#[cfg(windows)]
impl PriorBackupRetirementDiagnostic {
    fn new(phase: PriorBackupRetirementPhase, code: &str, os_error: Option<i32>) -> Self {
        let code = code.split([':', ';', '\r', '\n']).next().unwrap_or_default();
        Self {
            phase,
            error_code: if Self::safe_code(code) { code } else { "maintenance.retention_detail_unavailable" }.into(),
            os_error,
        }
    }

    fn safe_code(code: &str) -> bool {
        code.len() <= 100 && code.split_once('.').is_some_and(|(domain, name)|
            matches!(domain, "maintenance" | "native_file") && !name.is_empty()
                && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_'))
    }
}

pub(crate) fn require_confirmation(offer: Option<&BackupRetentionOffer>, supplied: Option<BackupRetentionApproval<'_>>) -> MaintenanceResult<()> {
    match (offer, supplied) {
        (None, None) => Ok(()),
        (None, Some(approval)) if approval.waive_p17_recovery => Err("maintenance.retention_p17_waiver_unexpected".into()),
        (None, Some(_)) => Err("maintenance.retention_approval_unexpected".into()),
        (Some(_), None) => Err("maintenance.retention_confirmation_required".into()),
        (Some(offer), Some(approval)) if approval.confirmation_sha256 != offer.confirmation_sha256 =>
            Err("maintenance.retention_approval_changed".into()),
        (Some(offer), Some(approval)) if offer.removes_p17_recovery && !approval.waive_p17_recovery =>
            Err("maintenance.retention_p17_waiver_required".into()),
        (Some(offer), Some(approval)) if !offer.removes_p17_recovery && approval.waive_p17_recovery =>
            Err("maintenance.retention_p17_waiver_unexpected".into()),
        _ => Ok(()),
    }
}

#[cfg(windows)]
pub(super) use windows::{Plan, begin, capture_point, finish, observe, park_inactive, prepare_candidate, prepare_pending_storage,
    qualify_inactive, reserve_candidate,
    publish_retention_checkpoint, require_original_selection, require_precommit_selection, require_primary, rollback, status, verify_candidate};
#[cfg(windows)]
pub(crate) use windows::verify_flat_rollback_origin;
#[cfg(windows)]
pub(super) use windows::{RollbackSelectorStage, review_rollback_inactive};

#[cfg(all(test, windows))]
std::thread_local! {
    pub(super) static INTERRUPT_CONTROL_WRITE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(windows)]
mod windows {
    use std::ffi::OsStr;

    use yichen_file_native::{NativeDirectory, NativeFile, ObjectSnapshot, WindowsApiEvidence, WindowsSourceProvider};

    use super::*;
    use crate::automatic_backup::{self, CleanupFailure, OwnedTree};
    use super::PriorBackupRetirementPhase as Phase;
    use crate::manifest::{MAX_MANIFEST_BYTES, RELEASE_MANIFEST};
    use crate::transaction::p17_recovery::{create_control, create_control_json, directory_identity, read, read_pinned,
        require_unused_local_024_recovery, unused_recovery_owner, verify_local_024_binding};

    const INTENT: &str = "retention-intent.json";
    const CANDIDATE_STAMP: &str = "retention-candidate.json";
    const RESULT: &str = "retention-result.json";
    const PARKED: &str = "retiring-slot";
    const FAILED: &str = "retention-failed-candidate";
    const RECORD_LIMIT: u64 = 64 * 1024;
    const UNPROVED: &str = "maintenance.retention_scope_invalid";
    const RECONCILE: &str = "maintenance.retention_reconciliation_required";
    const CLEANUP_INCOMPLETE: &str = "maintenance.retention_prior_cleanup_incomplete";
    const PARKED_CHANGED: &str = "maintenance.retention_parked_slot_changed";

    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct InactiveSlot { path: PathBuf, identity: DirectoryIdentity, manifest_sha256: String }

    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    pub(in crate::transaction) struct Plan {
        pub(in crate::transaction) offer: BackupRetentionOffer,
        prior_request: MaintenanceRequest,
        prior_evidence_sha256: String,
        raw_active: String,
        installation: DirectoryIdentity,
        data: DirectoryIdentity,
        current_manifest_sha256: String,
        candidate_build_id: String,
        candidate_manifest_sha256: String,
        inactive: Option<InactiveSlot>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        protected_backup_session: Option<DirectoryIdentity>,
    }

    impl Plan {
        fn parked_path(&self, session: &Path) -> PathBuf {
            self.offer.preserved_program_path().unwrap_or_else(|| session.join(PARKED))
        }
    }

    #[derive(Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Intent { schema_version: u32, new_session_id: String, human_explicit_waiver: bool, plan: Plan }

    #[derive(PartialEq, Eq, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct CandidateStamp {
        schema_version: u32, session_id: String, manifest_sha256: String, directory: DirectoryIdentity,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        copied_creation_time: Option<i64>,
    }

    impl CandidateStamp {
        fn matches(&self, actual: &DirectoryIdentity) -> bool {
            actual.volume == self.directory.volume && actual.file_id == self.directory.file_id
                && (actual.created == self.directory.created || Some(actual.created) == self.copied_creation_time)
        }
    }

    #[derive(Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct RetirementResult {
        schema_version: u32,
        new_session_id: String,
        confirmation_sha256: String,
        outcome: PriorBackupRetirement,
        error_code: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        diagnostic: Option<PriorBackupRetirementDiagnostic>,
    }

    enum RecordedRetirement {
        NotRequested,
        Retired,
        RetainedProtected { digest: String },
        RetainedWarning { digest: String, diagnostic: Option<PriorBackupRetirementDiagnostic> },
    }

    impl RecordedRetirement {
        fn bind_prior_evidence(&self, source: String) -> String {
            let (domain, outcome) = match self {
                Self::RetainedWarning { digest, .. } => (b"yichen.backup-retention-prior-warning.v1\0".as_slice(), digest),
                Self::RetainedProtected { digest } => (b"yichen.backup-retention-prior-protected.v1\0".as_slice(), digest),
                _ => return source,
            };
            let mut digest = Sha256::new();
            digest.update(domain);
            digest.update(source.as_bytes());
            digest.update(outcome.as_bytes());
            format!("{:x}", digest.finalize())
        }
    }

    pub(in crate::transaction) struct Qualified { prior: MaintenanceJournal, inactive: OwnedTree }

    fn present(path: &Path) -> MaintenanceResult<bool> {
        match fs::symlink_metadata(path) {
            Ok(_) => Ok(true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(_) => Err(UNPROVED.into()),
        }
    }

    fn directory(path: &Path) -> MaintenanceResult<NativeDirectory> {
        if tree::canonical_root(path)? != path { return Err(UNPROVED.into()); }
        NativeDirectory::open_trusted(path).map_err(|_| UNPROVED.into())
    }

    fn id(path: &Path) -> MaintenanceResult<DirectoryIdentity> { directory_identity(&directory(path)?) }

    fn protected_container(plan: &Plan, create: bool) -> MaintenanceResult<Option<NativeDirectory>> {
        let session = &plan.offer.backup_session;
        let expected = plan.protected_backup_session.as_ref().ok_or(UNPROVED)?;
        let owner = directory(session)?;
        let name = activation::SHORT_RELEASES_DIRECTORY;
        let pointer = session.join(activation::ACTIVE_RELEASE_FILE);
        if directory_identity(&owner)? != *expected || present(&pointer)? || present(&pointer.with_extension("next.json"))?
            || present(&session.join(name))? {
            return Err(UNPROVED.into());
        }
        // Stay inside the original installer-backup old-program footprint.
        // On retry only our empty slot layout may be present; a selector here
        // would make the archived executable appear launchable.
        let backup = session.join("old-program");
        let program = if present(&backup)? {
            owner.open_directory(OsStr::new("old-program"))
        } else if create { owner.create_directory("old-program") }
        else { return Ok(None); }.map_err(|_| UNPROVED)?;
        check_local_slot(&program)?;
        if directory_identity(&program)?.volume != expected.volume
            || fs::read_dir(&backup).map_err(|_| UNPROVED)?.any(|entry| entry.map_or(true, |item| item.file_name() != name)) {
            return Err("maintenance.retention_prior_recovery_material_requires_preservation".into());
        }
        let container = if present(&backup.join(name))? {
            program.open_directory(OsStr::new(name))
        } else if create {
            program.create_directory(name)
        } else { return Ok(None); }.map_err(|_| UNPROVED)?;
        check_local_slot(&container)?;
        if directory_identity(&container)?.volume != expected.volume { return Err(UNPROVED.into()); }
        let slot = plan.inactive.as_ref().and_then(|item| item.path.file_name()).ok_or(UNPROVED)?;
        if fs::read_dir(backup.join(name)).map_err(|_| UNPROVED)?.any(|entry| entry.map_or(true, |item| item.file_name() != slot)) {
            return Err("maintenance.retention_prior_recovery_material_requires_preservation".into());
        }
        Ok(Some(container))
    }

    fn require_unused_protected_container(plan: &Plan, create: bool) -> MaintenanceResult<Option<NativeDirectory>> {
        let container = protected_container(plan, create)?;
        if container.is_some() && fs::read_dir(plan.offer.backup_session.join("old-program").join(activation::SHORT_RELEASES_DIRECTORY))
            .map_err(|_| UNPROVED)?.next().is_some() {
            return Err("maintenance.retention_prior_recovery_material_requires_preservation".into());
        }
        Ok(container)
    }

    fn read_record<T: for<'de> Deserialize<'de>>(path: &Path) -> MaintenanceResult<T> {
        serde_json::from_slice(&read(path, RECORD_LIMIT)?).map_err(|_| UNPROVED.into())
    }

    fn manifest_digest(release: &PortableRelease) -> MaintenanceResult<String> {
        release.manifest_sha256().map(str::to_owned).ok_or_else(|| UNPROVED.into())
    }

    fn confirmation(plan: &Plan) -> MaintenanceResult<String> {
        let mut binding = plan.clone();
        binding.offer.confirmation_sha256.clear();
        let bytes = serde_json::to_vec(&binding).map_err(|_| UNPROVED)?;
        let mut digest = Sha256::new();
        digest.update(b"yichen.backup-retention-approval.v2\0");
        if plan.protected_backup_session.is_some() {
            digest.update(b"old-program/.r/\0");
        }
        digest.update(bytes);
        Ok(format!("{:x}", digest.finalize()))
    }

    fn exact_prior(source: &automatic_backup::RetainedSource) -> MaintenanceResult<MaintenanceJournal> {
        let path = source.request.journal_path();
        let value = serde_json::from_slice(&source.journal_bytes).map_err(|_| UNPROVED)?;
        let journal = validate_journal_location(value, path.parent().ok_or(UNPROVED)?)?;
        if journal.request != source.request || journal.schema_version != SHORT_JOURNAL
            || journal.phase != MaintenancePhase::ActivatedWithoutDataMigration
            || journal.inventory_sha256.as_deref().is_none_or(|sha| !lower_hex(sha, 64)) {
            return Err("maintenance.retention_prior_not_committed".into());
        }
        Ok(journal)
    }

    // A Q1 point can protect 023 while its *earlier* 022 retirement is unresolved.
    // Both obligations bind the same session. A warning never substitutes for
    // the local recovery contract or authorizes a deferred P17 waiver.
    fn local_recovery(prior: &MaintenanceJournal, warning: bool) -> MaintenanceResult<Option<&Local023To024Binding>> {
        let local = prior.recovery_point.as_ref().and_then(|point| point.local_023_to_024.as_ref());
        if local.is_some() {
            validate_program_only_receipt(prior, ProgramOnlyTransition::ReviewedLocal023To024)?;
        } else if warning && prior.retains_deferred_owner_backup() {
            return Err(RECONCILE.into());
        }
        Ok(local)
    }

    fn check_local_slot(directory: &NativeDirectory) -> MaintenanceResult<()> {
        let evidence = directory.continuity_evidence().map_err(|_| UNPROVED)?;
        if !matches!(evidence.profile.provider, WindowsSourceProvider::LocalKernelVolume)
            || !matches!(evidence.profile.volume, WindowsApiEvidence::Available(volume)
                if volume.filesystem_name.to_string_lossy().eq_ignore_ascii_case("NTFS")) {
            return Err("maintenance.retention_requires_local_ntfs".into());
        }
        Ok(())
    }

    pub(super) fn validate_volume(request: &MaintenanceRequest) -> MaintenanceResult<()> {
        let installation = directory(request.installation_root())?;
        check_local_slot(&installation)?;
        // An orphan from an adjacent (older or cross-volume) publication is
        // not authority to remove it, nor a reason to start another backup.
        let pending = request.data_root.join(PENDING_FILE);
        let system = pending.parent().ok_or(UNPROVED)?;
        if present(system)? {
            let _system = directory(system)?;
            if present(&pending.with_extension("next.json"))? { return Err(RECONCILE.into()); }
        }
        let expected = directory_identity(&installation)?.volume;
        for path in [&request.backup_root, &request.installation_root().join(activation::SHORT_RELEASES_DIRECTORY)] {
            if present(path)? {
                let dir = directory(path)?;
                check_local_slot(&dir)?;
                if directory_identity(&dir)?.volume != expected { return Err("maintenance.retention_requires_local_ntfs".into()); }
            }
        }
        Ok(())
    }

    pub(in crate::transaction) fn capture_point(request: &MaintenanceRequest, session: &Path, current: &PortableRelease,
        candidate: &PortableRelease, original: Option<&[u8]>, trusted_manifest: Option<&[u8]>, prior: Option<&Plan>,
        builtin_model_move: Option<crate::builtin_models::ModelMove>) -> MaintenanceResult<RecoveryPointV2> {
        automatic_backup::verify_retained_session(request)?;
        let fallback;
        let bytes = match trusted_manifest {
            Some(bytes) => bytes,
            None => { fallback = read(&request.candidate_root.join(RELEASE_MANIFEST), MAX_MANIFEST_BYTES)?; &fallback }
        };
        if candidate.manifest_sha256() != Some(format!("{:x}", Sha256::digest(bytes)).as_str()) {
            return Err("maintenance.selected_build_changed".into());
        }
        if let Some(movement) = &builtin_model_move { movement.validate_pair(current, candidate)?; }
        let point = RecoveryPointV2 { schema_version: 2, installation: id(request.installation_root())?, data: id(&request.data_root)?,
            session: id(session)?, data_snapshot: id(&session.join("old-data"))?, previous_program: id(&request.program_root)?,
            previous_manifest_sha256: manifest_digest(current)?, candidate_manifest_sha256: manifest_digest(candidate)?,
            previous_program_certificate_sha256: automatic_backup::record_program_reference(request, current,
                candidate.has_detached_builtin_models(), builtin_model_move.as_ref())?,
            retirement_approval_sha256: prior.map(|plan| plan.offer.confirmation_sha256.clone()),
            original_activation_json: original.map(|value| std::str::from_utf8(value).map(str::to_owned)).transpose().map_err(|_| UNPROVED)?,
            builtin_model_move, local_023_to_024: None };
        create_control(&session.join(CANDIDATE_MANIFEST), bytes)?;
        Ok(point)
    }

    pub(super) fn read_reference(session: &Path, journal: &MaintenanceJournal, point: &RecoveryPointV2) -> MaintenanceResult<PortableRelease> {
        validate_layout(journal)?;
        let request = &journal.request;
        automatic_backup::verify_retained_session(request)?;
        if id(request.installation_root())? != point.installation || id(&request.data_root)? != point.data
            || id(session)? != point.session || id(&session.join("old-data"))? != point.data_snapshot
            || id(&request.program_root)? != point.previous_program {
            return Err("maintenance.recovery_point_identity_changed".into());
        }
        let release = PortableRelease::read(&request.program_root)?;
        if release.manifest_sha256() != Some(point.previous_manifest_sha256.as_str()) {
            return Err("maintenance.recovery_point_manifest_changed".into());
        }
        activation::verify_selected_release(&journal.activation.as_ref().ok_or(UNPROVED)?.previous, &release)?;
        Ok(release)
    }

    pub(in crate::transaction) fn require_original_selection(request: &MaintenanceRequest, point: &RecoveryPointV2) -> MaintenanceResult<()> {
        let actual = activation::read_active_record_for_data(request.installation_root(), &request.data_root)?;
        if actual.as_ref().map(|(_, bytes)| bytes.as_slice()) != point.original_activation_json.as_deref().map(str::as_bytes)
            || id(request.installation_root())? != point.installation || id(&request.data_root)? != point.data
            || id(&request.program_root)? != point.previous_program {
            return Err("maintenance.retention_approval_changed".into());
        }
        Ok(())
    }

    pub(in crate::transaction) fn require_precommit_selection(session: &Path, journal: &MaintenanceJournal) -> MaintenanceResult<()> {
        read_previous(session, journal)?;
        require_owned_pending(journal)?;
        let point = journal.recovery_point.as_ref().ok_or(UNPROVED)?;
        let previous = &journal.activation.as_ref().ok_or(UNPROVED)?.previous;
        let raw = if let Some(value) = &point.original_activation_json { value.as_bytes().to_vec() }
            else { serde_json::to_vec_pretty(previous).map_err(|_| UNPROVED)? };
        if activation::read_active_record_for_data(journal.request.installation_root(), &journal.request.data_root)?
            != Some((previous.clone(), raw)) {
            return Err("maintenance.activation_scope_mismatch".into());
        }
        Ok(())
    }

    pub(in crate::transaction) fn observe(request: &MaintenanceRequest, active: &ActiveRelease, inactive: PathBuf,
        current: &PortableRelease, candidate: &PortableRelease, transition: ProgramOnlyTransition) -> MaintenanceResult<Option<Plan>> {
        let installation = request.installation_root();
        let (Some(active_build), Some(previous_build)) = (&active.active_build_id, &active.previous_build_id) else { return Ok(None); };
        // Missing or unusable historical controls cannot authorize parking a
        // live slot. The caller reports the independent two-slot capacity limit.
        let Ok(Some(source)) = automatic_backup::retained_source(installation, &active.session_id) else { return Ok(None); };
        let Ok(prior) = exact_prior(&source) else { return Ok(None); };
        let retirement = recorded_retirement(&prior).map_err(|_| RECONCILE)?;
        if prior.recovery_point.is_none() && candidate.version != "0.1.4"
            && transition != ProgramOnlyTransition::ReviewedP17DeferredServerMigration {
            return Ok(None);
        }
        let Some(receipt) = prior.activation.as_ref() else { return Ok(None); };
        let warning = matches!(retirement, RecordedRetirement::RetainedWarning { .. });
        let local_024 = local_recovery(&prior, warning)?;
        if &receipt.candidate != active || &prior.request.expected_build_id != active_build
            || prior.request.data_root != request.data_root || inactive != prior.request.program_root
            || inactive == request.program_root
            || prior.retains_deferred_owner_backup() && prior.p17_bootstrap.is_none() && local_024.is_none() {
            return Ok(None);
        }
        let (_, raw_active) = activation::read_active_record_for_data(installation, &request.data_root)?
            .filter(|(actual, _)| actual == active).ok_or(UNPROVED)?;
        let prior_path = prior.request.journal_path();
        let prior_session = prior_path.parent().ok_or(UNPROVED)?;
        if let Some(binding) = &prior.p17_bootstrap { unused_recovery_owner(prior_session, binding)?; }
        if let Some(binding) = local_024 {
            require_unused_local_024_recovery(prior_session, binding)?;
        }
        let slot = PortableRelease::read(&inactive)?;
        activation::verify_selected_release(&receipt.previous, &slot)?;
        if slot.build_id.as_ref() != Some(previous_build) || slot.version != prior.previous_version {
            return Err("maintenance.retention_inactive_manifest_changed".into());
        }
        let inactive = InactiveSlot { identity: id(&inactive)?, path: inactive, manifest_sha256: manifest_digest(&slot)? };
        let installation = id(installation)?;
        let data = id(&request.data_root)?;
        if let Some(point) = &prior.recovery_point {
            if point.installation != installation || point.data != data || point.session != id(prior_session)?
                || point.previous_program != inactive.identity || point.previous_manifest_sha256 != inactive.manifest_sha256 {
                return Err("maintenance.retention_inactive_manifest_changed".into());
            }
        }
        let current_manifest_sha256 = manifest_digest(current)?;
        let protected_backup_session = if local_024.is_some() || warning {
            let point = prior.recovery_point.as_ref().ok_or(UNPROVED)?;
            if current.version != prior.candidate_version || current_manifest_sha256 != point.candidate_manifest_sha256 {
                return Err("maintenance.recovery_point_candidate_changed".into());
            }
            Some(point.session.clone())
        } else { None };
        let mut plan = Plan {
            offer: BackupRetentionOffer { backup_session: prior_session.to_path_buf(), backup_version: slot.version,
                backup_build_id: previous_build.clone(), inactive_slot: Some(inactive.path.clone()), removes_p17_recovery: prior.p17_bootstrap.is_some(),
                preserves_local_023_to_024_recovery: local_024.is_some(),
                preserves_unresolved_cleanup: warning,
                confirmation_sha256: String::new() },
            prior_request: source.request, prior_evidence_sha256: retirement.bind_prior_evidence(source.evidence_sha256),
            raw_active: String::from_utf8(raw_active).map_err(|_| UNPROVED)?,
            installation, data, current_manifest_sha256,
            candidate_build_id: request.expected_build_id.clone(), candidate_manifest_sha256: manifest_digest(candidate)?, inactive: Some(inactive),
            protected_backup_session,
        };
        if plan.protected_backup_session.is_some() { require_unused_protected_container(&plan, false)?; }
        plan.offer.confirmation_sha256 = confirmation(&plan)?;
        Ok(Some(plan))
    }

    fn approved_source(plan: &Plan) -> MaintenanceResult<automatic_backup::RetainedSource> {
        let source = automatic_backup::retained_source(plan.prior_request.installation_root(), &plan.prior_request.session_id)?
            .ok_or("maintenance.retention_approval_changed")?;
        if source.request != plan.prior_request { return Err("maintenance.retention_approval_changed".into()); }
        Ok(source)
    }

    fn require_source_evidence(plan: &Plan, prior: &MaintenanceJournal, evidence: String) -> MaintenanceResult<()> {
        let retirement = recorded_retirement(prior).map_err(|_| RECONCILE)?;
        let warning = matches!(retirement, RecordedRetirement::RetainedWarning { .. });
        if prior.request != plan.prior_request || retirement.bind_prior_evidence(evidence) != plan.prior_evidence_sha256
            || warning != plan.offer.preserves_unresolved_cleanup
            || local_recovery(prior, warning)?.is_some() != plan.offer.preserves_local_023_to_024_recovery {
            return Err("maintenance.retention_approval_changed".into());
        }
        Ok(())
    }

    fn require_approved_source(plan: &Plan) -> MaintenanceResult<MaintenanceJournal> {
        let source = approved_source(plan)?;
        let prior = exact_prior(&source)?;
        require_source_evidence(plan, &prior, source.evidence_sha256)?;
        Ok(prior)
    }

    pub(in crate::transaction) fn qualify_inactive(plan: &Plan, current: &PortableRelease) -> MaintenanceResult<Qualified> {
        let prior = require_approved_source(plan)?;
        let session = &plan.offer.backup_session;
        if prior.p17_bootstrap.is_some() != plan.offer.removes_p17_recovery { return Err(UNPROVED.into()); }
        if let Some(binding) = &prior.p17_bootstrap { unused_recovery_owner(session, binding)?; }
        if let Some(owner) = &plan.protected_backup_session {
            let point = prior.recovery_point.as_ref().filter(|point| &point.session == owner).ok_or(UNPROVED)?;
            let receipt = prior.activation.as_ref().ok_or(UNPROVED)?;
            let resource = activation::resource_for(prior.request.installation_root(), Some(&receipt.candidate))?;
            verify_candidate(session, &prior, &resource, current)?;
            let manifest = read(&session.join(CANDIDATE_MANIFEST), MAX_MANIFEST_BYTES)?;
            if format!("{:x}", Sha256::digest(&manifest)) != point.candidate_manifest_sha256 {
                return Err("maintenance.recovery_point_candidate_changed".into());
            }
            let inventory = verify_snapshot(session, &prior)?;
            automatic_backup::verify_data_snapshot_identity(&prior.request)?;
            if plan.offer.preserves_local_023_to_024_recovery {
                let binding = point.local_023_to_024.as_ref().ok_or(UNPROVED)?;
                require_unused_local_024_recovery(session, binding)?;
                verify_local_024_binding(&prior, session, current, &inventory).map_err(p17_recovery::local_024_error)?;
            } else if !plan.offer.preserves_unresolved_cleanup || prior.retains_deferred_owner_backup() {
                return Err(RECONCILE.into());
            }
        }
        let slot = plan.inactive.as_ref().ok_or(UNPROVED)?;
        if id(&slot.path)? != slot.identity || PortableRelease::read(&slot.path)?.manifest_sha256() != Some(&slot.manifest_sha256) {
            return Err("maintenance.retention_inactive_manifest_changed".into());
        }
        let inactive = if let Some(point) = &prior.recovery_point {
            automatic_backup::qualify_program_reference(&prior.request,
                point.previous_program_certificate_sha256.as_deref().ok_or(UNPROVED)?, &slot.path)?
        } else {
            let inventory = read_verified_inventory(session, &prior)?;
            automatic_backup::qualify_program_tree(&slot.path, &inventory.program, &inventory.program_directories)?
        };
        Ok(Qualified { prior, inactive })
    }

    pub(in crate::transaction) fn begin(session: &Path, request: &MaintenanceRequest, plan: &Plan) -> MaintenanceResult<()> {
        for name in [PARKED, FAILED, RESULT, CANDIDATE_STAMP] {
            if present(&session.join(name))? { return Err(UNPROVED.into()); }
        }
        create_control_json(&session.join(INTENT), &Intent { schema_version: 2, new_session_id: request.session_id.clone(),
            human_explicit_waiver: plan.offer.removes_p17_recovery, plan: plan.clone() })
    }

    fn move_known(source: &Path, expected: &DirectoryIdentity, destination: &Path) -> MaintenanceResult<()> {
        let source_parent = directory(source.parent().ok_or(UNPROVED)?)?;
        let target_parent = directory(destination.parent().ok_or(UNPROVED)?)?;
        let name = source.file_name().ok_or(UNPROVED)?;
        let target = destination.file_name().and_then(OsStr::to_str).ok_or(UNPROVED)?;
        move_known_directory(&source_parent, name, expected, &target_parent, target)
    }

    fn move_known_directory(source: &NativeDirectory, name: &OsStr, expected: &DirectoryIdentity,
        target: &NativeDirectory, destination: &str) -> MaintenanceResult<()> {
        let child = source.open_directory(name).map_err(|_| UNPROVED)?;
        if directory_identity(&child)? != *expected { return Err(UNPROVED.into()); }
        let snapshot = child.snapshot().map_err(|_| UNPROVED)?;
        drop(child);
        source.move_child_write_through(name, snapshot, target, destination)
            .map_err(|_| "maintenance.retention_slot_publication_unproved")?;
        let actual = target.open_directory(OsStr::new(destination)).map_err(|_| UNPROVED)?;
        if directory_identity(&actual)? != *expected { return Err(UNPROVED.into()); }
        Ok(())
    }

    fn move_inactive(session: &Path, plan: &Plan, restore: bool) -> MaintenanceResult<()> {
        let inactive = plan.inactive.as_ref().ok_or(UNPROVED)?;
        if plan.protected_backup_session.is_some() {
            let retained = if restore { protected_container(plan, false)? }
                else { require_unused_protected_container(plan, true)? }.ok_or(UNPROVED)?;
            let live = directory(inactive.path.parent().ok_or(UNPROVED)?)?;
            let name = inactive.path.file_name().and_then(OsStr::to_str).ok_or(UNPROVED)?;
            let (source, target) = if restore { (&retained, &live) } else { (&live, &retained) };
            move_known_directory(source, OsStr::new(name), &inactive.identity, target, name)
        } else {
            let parked = session.join(PARKED);
            let (source, target) = if restore { (parked.as_path(), inactive.path.as_path()) }
                else { (inactive.path.as_path(), parked.as_path()) };
            move_known(source, &inactive.identity, target)
        }
    }

    pub(in crate::transaction) fn park_inactive(session: &Path, plan: &Plan) -> MaintenanceResult<()> {
        move_inactive(session, plan, false)
    }

    pub(in crate::transaction) struct CandidateReservation {
        stamp: CandidateStamp,
        storage: PendingStorage,
        pending_stage: ObjectSnapshot,
        matching_parent_dacl: Option<[u8; 32]>,
    }

    const CONTROL_STAGING: &str = "maintenance-control-staging";

    pub(in crate::transaction) struct PendingStorage {
        data: NativeDirectory,
        system: NativeDirectory,
        alternate: Option<NativeDirectory>,
        name: String,
    }

    // The cold inventory must include the staging directory and every prior
    // interrupted attempt. Never filter it out of the Data comparison.
    pub(in crate::transaction) fn prepare_pending_storage(request: &MaintenanceRequest) -> MaintenanceResult<PendingStorage> {
        let data = directory(&request.data_root)?;
        let pending = request.data_root.join(PENDING_FILE);
        let system = directory(pending.parent().ok_or(UNPROVED)?)?;
        let installation = directory(request.installation_root())?;
        let local = directory_identity(&data)?.volume == directory_identity(&installation)?.volume
            && installation.same_new_file_security(&system).map_err(|_| INHERITANCE_UNPROVED)?;
        let (alternate, name) = if local {
            (None, pending.file_name().and_then(OsStr::to_str).ok_or(UNPROVED)?.to_owned())
        } else {
            let stage = if present(&request.data_root.join(CONTROL_STAGING))? {
                data.open_directory(OsStr::new(CONTROL_STAGING)).map_err(|_| UNPROVED)?
            } else {
                data.create_directory(CONTROL_STAGING).map_err(|_| "maintenance.control_stage_unavailable")?
            };
            if !data.matches_new_directory_security(&stage).map_err(|_| INHERITANCE_UNPROVED)?
                || !stage.same_new_file_security(&system).map_err(|_| INHERITANCE_UNPROVED)? {
                return Err(INHERITANCE_MISMATCH.into());
            }
            (Some(stage), format!("{}.next.json", new_session_id()))
        };
        Ok(PendingStorage { data, system, alternate, name })
    }

    impl PendingStorage {
        fn recheck(&self, journal: &MaintenanceJournal) -> MaintenanceResult<()> {
            let root = &journal.request.data_root;
            let target = root.join(PENDING_FILE);
            let expected = &journal.recovery_point.as_ref().ok_or(UNPROVED)?.data;
            if directory_identity(&self.data)? != *expected || id(root)? != *expected
                || directory_identity(&self.system)? != id(target.parent().ok_or(UNPROVED)?)? {
                return Err(RECONCILE.into());
            }
            if let Some(stage) = &self.alternate {
                if directory_identity(stage)? != id(&root.join(CONTROL_STAGING))?
                    || !self.data.matches_new_directory_security(stage).map_err(|_| INHERITANCE_UNPROVED)? {
                    return Err(RECONCILE.into());
                }
            }
            Ok(())
        }
    }

    fn parent_security(path: &Path) -> MaintenanceResult<[u8; 32]> {
        directory(path.parent().ok_or(UNPROVED)?)?.capture_child_copy_security(path.file_name().ok_or(UNPROVED)?, true)
            .map(|security| security.dacl_fingerprint()).map_err(|_| UNPROVED.into())
    }

    const INHERITANCE_UNPROVED: &str = "maintenance.release_slot_inheritance_unproved";
    const INHERITANCE_MISMATCH: &str = "maintenance.release_slot_inheritance_mismatch";

    fn require_candidate_inheritance(session: &Path, owner: &NativeDirectory, slot_root: &Path,
        slot_parent: Option<&NativeDirectory>) -> MaintenanceResult<Option<[u8; 32]>> {
        if slot_parent.is_some() {
            let source = parent_security(session).map_err(|_| INHERITANCE_UNPROVED)?;
            if source == parent_security(slot_root).map_err(|_| INHERITANCE_UNPROVED)? {
                return Ok(Some(source));
            }
        }
        let equivalent = if let Some(parent) = slot_parent {
            owner.same_new_directory_security(parent, false)
        } else {
            let installation = directory(slot_root.parent().ok_or(UNPROVED)?)?;
            owner.same_new_directory_security(&installation, true)
        }.map_err(|_| INHERITANCE_UNPROVED)?;
        if !equivalent { return Err(INHERITANCE_MISMATCH.into()); }
        Ok(None)
    }

    fn require_candidate_access(parent: &NativeDirectory, candidate: &NativeDirectory) -> MaintenanceResult<()> {
        if !parent.matches_new_directory_security(candidate).map_err(|_| INHERITANCE_UNPROVED)? {
            return Err(INHERITANCE_MISMATCH.into());
        }
        Ok(())
    }

    fn verified_stage(source: &NativeDirectory, name: &OsStr, destination: &NativeDirectory,
        bytes: &[u8]) -> MaintenanceResult<ObjectSnapshot> {
        let mut file = source.open_file(name, false).map_err(|_| UNPROVED)?;
        if read_pinned(&mut file, bytes.len() as u64)? != bytes
            || !destination.matches_new_file_security(&file).map_err(|_| INHERITANCE_UNPROVED)? {
            return Err(RECONCILE.into());
        }
        file.snapshot().map_err(|_| UNPROVED.into())
    }

    fn stage_control(source: &NativeDirectory, name: &str, destination: &NativeDirectory,
        bytes: &[u8]) -> MaintenanceResult<ObjectSnapshot> {
        let mut file = source.create_file(name).map_err(|_| "maintenance.control_stage_unavailable")?;
        let created = file.snapshot().map_err(|_| UNPROVED)?;
        if created.length != 0 || !destination.matches_new_file_security(&file).map_err(|_| INHERITANCE_UNPROVED)? {
            return Err(RECONCILE.into());
        }
        #[cfg(test)]
        if INTERRUPT_CONTROL_WRITE.replace(false) {
            file.write_range(0, &bytes[..1]).map_err(|_| "maintenance.control_stage_write_failed")?;
            return Err("fixture.interrupted_control_write".into());
        }
        file.write_range(0, bytes).map_err(|_| "maintenance.control_stage_write_failed")?;
        drop(file);
        // The last writer close can change timestamps, never the file identity.
        let expected = verified_stage(source, OsStr::new(name), destination, bytes)?;
        if expected.identity != created.identity || expected.creation_time != created.creation_time {
            return Err(RECONCILE.into());
        }
        Ok(expected)
    }

    // Keep partial selector writes in the uncommitted session. Rollback and
    // previous helpers only understand a complete previous/candidate .next.
    pub(super) fn publish_selection(session: &Path, journal: &MaintenanceJournal, bytes: &[u8]) -> MaintenanceResult<()> {
        let point = journal.recovery_point.as_ref().ok_or(UNPROVED)?;
        let installation = journal.request.installation_root();
        let owner = directory(session)?;
        let destination = directory(installation)?;
        if directory_identity(&owner)? != point.session || directory_identity(&destination)? != point.installation
            || bytes.len() as u64 > activation::DESCRIPTOR_LIMIT {
            return Err(RECONCILE.into());
        }
        require_owned_pending(journal)?;
        let path = installation.join(activation::ACTIVE_RELEASE_FILE);
        let next = path.with_extension("next.json");
        if present(&next)? { return Err(RECONCILE.into()); }
        if present(&path)? { tree::safe_file(&path)?; }
        let root = "new-program";
        let restoring = journal.phase == MaintenancePhase::Restoring;
        let preserved = restoring && present(&session.join(root))?;
        let source = if preserved {
            // Keep every preceding attempt intact. Only use a new, exclusive
            // child of the pinned session directory, never the old file.
            owner.open_directory(OsStr::new(root)).map_err(|_| RECONCILE)?
        } else {
            owner.create_directory(root).map_err(|_| "maintenance.control_stage_unavailable")?
        };
        if !source.same_new_file_security(&destination).map_err(|_| INHERITANCE_UNPROVED)? {
            return Err(INHERITANCE_MISMATCH.into());
        }
        let next_name = next.file_name().ok_or(UNPROVED)?;
        let name = next_name.to_str().ok_or(UNPROVED)?;
        let retry = preserved.then(|| format!("restore-{}.next", &new_session_id()[..16]));
        let stage_name = retry.as_deref().unwrap_or(name);
        let expected = stage_control(&source, stage_name, &destination, bytes)?;
        let published = source.move_child_write_through(OsStr::new(stage_name), expected, &destination, name)
            .map_err(|_| "maintenance.activation_publication_unproved")?;
        if !preserved {
            let snapshot = source.snapshot().map_err(|_| RECONCILE)?;
            drop(source);
            owner.remove_owned_child(OsStr::new(root), snapshot).map_err(|_| RECONCILE)?;
        }
        if verified_stage(&destination, next_name, &destination, bytes)? != published { return Err(RECONCILE.into()); }
        yichen_webview_native::durable_move(&next, &path, true)
            .map_err(|error| tree::journal_io_error("atomic_replace", &error))
    }

    // Reserve and stamp the empty candidate in the backup session *before*
    // installing pending or moving a live slot. Its quarantine name is already
    // understood by rollback on either side of the no-replace rename.
    pub(in crate::transaction) fn reserve_candidate(session: &Path, journal: &MaintenanceJournal,
        copy_from_directory: bool, pending: &PendingUpdate, storage: PendingStorage) -> MaintenanceResult<CandidateReservation> {
        let point = journal.recovery_point.as_ref().ok_or(UNPROVED)?;
        let request = &journal.request;
        let owner = directory(session)?;
        if directory_identity(&owner)? != point.session { return Err(UNPROVED.into()); }
        let slot_root = request.installation_root().join(activation::SHORT_RELEASES_DIRECTORY);
        let slot_parent = present(&slot_root)?.then(|| directory(&slot_root)).transpose()?;
        let matching_parent_dacl = require_candidate_inheritance(session, &owner, &slot_root, slot_parent.as_ref())?;
        let created = owner.create_directory(FAILED).map_err(|_| "maintenance.release_slot_unavailable")?;
        // Both stage directories inherit directly from the bound session.
        // Prove selector publication is supportable before pending or parking.
        let installation = directory(request.installation_root())?;
        if directory_identity(&installation)? != point.installation { return Err(RECONCILE.into()); }
        if !created.same_new_file_security(&installation).map_err(|_| INHERITANCE_UNPROVED)? {
            return Err(INHERITANCE_MISMATCH.into());
        }
        if let Some(parent) = slot_parent.as_ref().filter(|_| matching_parent_dacl.is_none()) {
            require_candidate_access(parent, &created)?;
        }
        // Robocopy /DCOPY:DAT can apply the source creation time to the same target ID.
        let copied_creation_time = if copy_from_directory { Some(id(&request.candidate_root)?.created) } else { None };
        let stamp = CandidateStamp { schema_version: 2, session_id: request.session_id.clone(),
            manifest_sha256: point.candidate_manifest_sha256.clone(), directory: directory_identity(&created)?, copied_creation_time };
        create_control_json(&session.join(CANDIDATE_STAMP), &stamp)?;
        storage.recheck(journal)?;
        let source = storage.alternate.as_ref().unwrap_or(&created);
        if !source.same_new_file_security(&storage.system).map_err(|_| INHERITANCE_UNPROVED)? {
            return Err(INHERITANCE_MISMATCH.into());
        }
        let bytes = serde_json::to_vec_pretty(pending).map_err(|_| UNPROVED)?;
        if bytes.len() > 16 * 1024 { return Err(UNPROVED.into()); }
        let pending_stage = stage_control(source, &storage.name, &storage.system, &bytes)?;
        Ok(CandidateReservation { stamp, storage, pending_stage, matching_parent_dacl })
    }

    impl CandidateReservation {
        pub(in crate::transaction) fn publish_pending(&self, session: &Path, journal: &MaintenanceJournal,
            pending: &PendingUpdate) -> MaintenanceResult<()> {
            let path = journal.request.data_root.join(PENDING_FILE);
            if present(&path.with_extension("next.json"))? { return Err(RECONCILE.into()); }
            self.storage.recheck(journal)?;
            let reserved = directory(&session.join(FAILED))?;
            let source = self.storage.alternate.as_ref().unwrap_or(&reserved);
            let destination = &self.storage.system;
            let stage = OsStr::new(&self.storage.name);
            let name = path.file_name().ok_or(UNPROVED)?;
            let bytes = serde_json::to_vec_pretty(pending).map_err(|_| UNPROVED)?;
            if directory_identity(&reserved)? != self.stamp.directory
                || verified_stage(source, stage, destination, &bytes)? != self.pending_stage {
                return Err(RECONCILE.into());
            }
            let published = source.move_child_write_through(stage, self.pending_stage, destination, name.to_str().ok_or(UNPROVED)?)
                .map_err(|_| "maintenance.pending_publication_unproved")?;
            if verified_stage(destination, name, destination, &bytes)? != published { return Err(RECONCILE.into()); }
            require_owned_pending(journal)
        }
    }

    pub(in crate::transaction) fn prepare_candidate(session: &Path, journal: &MaintenanceJournal,
        reservation: CandidateReservation) -> MaintenanceResult<(PathBuf, NativeDirectory)> {
        let request = &journal.request;
        let installation = request.installation_root();
        let point = journal.recovery_point.as_ref().ok_or(UNPROVED)?;
        let previous = activation::read_active_release_for_data(installation, &request.data_root)?;
        activation::inspect_short_slot(installation, &request.expected_build_id, previous.as_ref())?;
        let slot = activation::slot_path(installation, activation::SHORT_STARTUP_PROTOCOL, &request.expected_build_id)?;
        let root = slot.parent().ok_or(UNPROVED)?;
        let parent = if present(root)? { directory(root)? } else {
            directory(installation)?.create_directory(activation::SHORT_RELEASES_DIRECTORY).map_err(|_| UNPROVED)?
        };
        let name = slot.file_name().and_then(OsStr::to_str).ok_or(UNPROVED)?;
        let owner = directory(session)?;
        let record = session.join(CANDIDATE_STAMP);
        if directory_identity(&owner)? != point.session || present(&record.with_extension("next.json"))?
            || read_record::<CandidateStamp>(&record)? != reservation.stamp
            || fs::read_dir(session.join(FAILED)).map_err(|_| UNPROVED)?.next().is_some() {
            return Err(RECONCILE.into());
        }
        let matching_parent_dacl = require_candidate_inheritance(session, &owner, root, Some(&parent))?;
        // Only the unchanged exact-parent fast path can reuse the stage's
        // original inheritance. Otherwise prove the actual child on both sides.
        let verify_child = matching_parent_dacl.is_none() || matching_parent_dacl != reservation.matching_parent_dacl;
        if verify_child {
            let staged = owner.open_directory(OsStr::new(FAILED)).map_err(|_| UNPROVED)?;
            require_candidate_access(&parent, &staged)?;
        }
        move_known_directory(&owner, OsStr::new(FAILED), &reservation.stamp.directory, &parent, name)?;
        let created = parent.open_directory(OsStr::new(name)).map_err(|_| UNPROVED)?;
        if directory_identity(&created)? != reservation.stamp.directory { return Err(RECONCILE.into()); }
        if verify_child { require_candidate_access(&parent, &created)?; }
        Ok((slot, created))
    }

    pub(in crate::transaction) fn verify_candidate(session: &Path, journal: &MaintenanceJournal, slot: &Path,
        candidate: &PortableRelease) -> MaintenanceResult<()> {
        let stamp: CandidateStamp = read_record(&session.join(CANDIDATE_STAMP))?;
        let point = journal.recovery_point.as_ref().ok_or(UNPROVED)?;
        if stamp.schema_version != 2 || stamp.session_id != journal.request.session_id || stamp.manifest_sha256 != point.candidate_manifest_sha256
            || !stamp.matches(&id(slot)?) || candidate.manifest_sha256() != Some(point.candidate_manifest_sha256.as_str()) {
            return Err("maintenance.recovery_point_candidate_changed".into());
        }
        Ok(())
    }

    fn require_parked_slot(session: &Path, plan: &Plan)
        -> MaintenanceResult<(NativeDirectory, NativeDirectory, PathBuf, PortableRelease)> {
        let inactive = plan.inactive.as_ref().ok_or(UNPROVED)?;
        let parent = if plan.protected_backup_session.is_some() { protected_container(plan, false)?.ok_or(PARKED_CHANGED)? }
            else { directory(session)? };
        let parked_path = plan.parked_path(session);
        let name = parked_path.file_name().ok_or(PARKED_CHANGED)?;
        let parked = parent.open_directory(name).map_err(|_| PARKED_CHANGED)?;
        if directory_identity(&parked)? != inactive.identity || tree::canonical_root(&parked_path)? != parked_path {
            return Err(PARKED_CHANGED.into());
        }
        let release = {
            let mut manifest = parked.open_file(OsStr::new(RELEASE_MANIFEST), false).map_err(|_| PARKED_CHANGED)?;
            PortableRelease::decode_manifest(&read_pinned(&mut manifest, MAX_MANIFEST_BYTES)?)?
        };
        if release.manifest_sha256() != Some(inactive.manifest_sha256.as_str()) {
            return Err(PARKED_CHANGED.into());
        }
        Ok((parent, parked, parked_path, release))
    }

    fn recheck_parked_approval(session: &Path, journal: &MaintenanceJournal, plan: &Plan, proof: &Qualified)
        -> Result<(NativeDirectory, NativeDirectory), CleanupFailure> {
        let approved = intent(session, journal)?.ok_or(RECONCILE)?;
        if approved.plan != *plan || journal.request.journal_path().parent() != Some(session) {
            return Err("maintenance.retention_approval_changed".into());
        }
        let point = journal.recovery_point.as_ref().ok_or(UNPROVED)?;
        let inactive = plan.inactive.as_ref().ok_or(UNPROVED)?;
        if present(&inactive.path)? { return Err(PARKED_CHANGED.into()); }
        let (parent, parked, parked_path, release) = require_parked_slot(session, plan)?;
        let session_id = if plan.protected_backup_session.is_some() { id(session)? } else { directory_identity(&parent)? };
        if session_id != point.session { return Err(PARKED_CHANGED.into()); }
        activation::verify_selected_release(&proof.prior.activation.as_ref().ok_or(UNPROVED)?.previous, &release)?;
        proof.inactive.verify_at(&parked, &parked_path)?;

        // The original path was validated before our rename. Rebind the exact
        // raw prior controls (including the journal bytes), not a new path.
        let source = approved_source(plan)?;
        require_source_evidence(plan, &proof.prior, source.evidence_sha256)?;
        Ok((parent, parked))
    }

    pub(in crate::transaction) struct RetirementCheckpoint {
        stamp: ObjectSnapshot,
        bytes: Vec<u8>,
    }

    fn pin_checkpoint(session: &Path, journal: &MaintenanceJournal, expected: &[u8])
        -> MaintenanceResult<(NativeFile, ObjectSnapshot)> {
        let dir = directory(session)?;
        if directory_identity(&dir)? != journal.recovery_point.as_ref().ok_or(UNPROVED)?.session
            || present(&session.join(RESULT).with_extension("next.json"))? {
            return Err(RECONCILE.into());
        }
        let mut file = dir.open_file(OsStr::new(RESULT), false).map_err(|_| RECONCILE)?;
        let stamp = file.snapshot().map_err(|_| RECONCILE)?;
        if read_pinned(&mut file, RECORD_LIMIT)? != expected { return Err(RECONCILE.into()); }
        Ok((file, stamp))
    }

    fn checkpoint_bytes(journal: &MaintenanceJournal, plan: &Plan) -> MaintenanceResult<Vec<u8>> {
        let protected = plan.protected_backup_session.is_some();
        let result = RetirementResult { schema_version: 1, new_session_id: journal.request.session_id.clone(),
            confirmation_sha256: plan.offer.confirmation_sha256.clone(),
            outcome: if protected { PriorBackupRetirement::RetainedProtected } else { PriorBackupRetirement::RetainedWarning },
            error_code: (!protected).then(|| CLEANUP_INCOMPLETE.into()),
            diagnostic: (!protected).then(|| PriorBackupRetirementDiagnostic::new(
                Phase::VerifyCommittedSelection, "maintenance.retention_cleanup_unconfirmed", None)) };
        serde_json::to_vec_pretty(&result).map_err(|_| UNPROVED.into())
    }

    pub(in crate::transaction) fn publish_retention_checkpoint(session: &Path, journal: &MaintenanceJournal,
        plan: &Plan, proof: &Qualified) -> MaintenanceResult<Option<RetirementCheckpoint>> {
        if journal.phase != MaintenancePhase::ReplacingProgram || activation::read_active_release_for_data(
            journal.request.installation_root(), &journal.request.data_root)?.as_ref()
            != journal.activation.as_ref().map(|receipt| &receipt.candidate) {
            return Err(RECONCILE.into());
        }
        require_owned_pending(journal)?;
        let protected = plan.protected_backup_session.is_some();
        if protected {
            progress::stage("preserving_prior_backup");
            recheck_parked_approval(session, journal, plan, proof)?;
            automatic_backup::verify_data_snapshot_identity(&journal.request)?;
        }
        // Committed launches must always have a conservative outcome, including
        // a stop between clearing pending and the first or last destructive step.
        // This is not a retry ticket. Only this live transaction can refine it.
        let bytes = checkpoint_bytes(journal, plan)?;
        create_control(&session.join(RESULT), &bytes)?;
        let (_, stamp) = pin_checkpoint(session, journal, &bytes)?;
        Ok((!protected).then_some(RetirementCheckpoint { stamp, bytes }))
    }

    pub(in crate::transaction) fn finish(session: &Path, journal: &MaintenanceJournal, plan: &Plan,
        proof: Qualified, checkpoint: RetirementCheckpoint) {
        let Ok((pinned, stamp)) = pin_checkpoint(session, journal, &checkpoint.bytes) else { return; };
        if stamp != checkpoint.stamp || plan.protected_backup_session.is_some() { return; }
        progress::stage("retiring_prior_backup");
        let mut phase = Phase::VerifyCommittedSelection;
        let retirement = (|| -> Result<PriorBackupRetirement, CleanupFailure> {
            let request = &journal.request;
            require_primary(&request.journal_path(), journal)?;
            if journal.phase != MaintenancePhase::ActivatedWithoutDataMigration { return Err(RECONCILE.into()); }
            activation::require_no_pending(&request.data_root)?;
            let candidate = &journal.activation.as_ref().ok_or(UNPROVED)?.candidate;
            if activation::read_active_release_for_data(request.installation_root(), &request.data_root)?.as_ref()
                != Some(candidate) { return Err(RECONCILE.into()); }
            phase = Phase::VerifyCandidate;
            let resource = activation::resource_for(request.installation_root(), Some(candidate))?;
            verify_candidate(session, journal, &resource, &PortableRelease::read(&resource)?)?;
            phase = Phase::VerifyNewRecoveryPoint;
            read_previous(session, journal)?;
            automatic_backup::verify_data_snapshot_identity(request)?;
            phase = Phase::QualifyPriorBackup;
            let prior_session = &plan.offer.backup_session;
            if let Some(point) = &proof.prior.recovery_point {
                if id(&prior_session.join("old-data"))? != point.data_snapshot { return Err(UNPROVED.into()); }
            }
            let unused = proof.prior.p17_bootstrap.as_ref().map(|binding| unused_recovery_owner(prior_session, binding)).transpose()?;
            let backup = automatic_backup::qualify_cleanup(&plan.prior_request, &proof.prior, unused)?;
            phase = Phase::RecheckApproval;
            let (parent, parked) = recheck_parked_approval(session, journal, plan, &proof)?;
            phase = Phase::RemovePriorBackup;
            automatic_backup::settle_cleanup(backup)?;
            phase = Phase::RemoveParkedProgram;
            drop(parked);
            automatic_backup::retire_tree(&parent, OsStr::new(PARKED), proof.inactive)?;
            Ok(PriorBackupRetirement::Retired)
        })();
        let (outcome, diagnostic) = match retirement {
            Ok(outcome) => (outcome, None),
            Err(error) => (PriorBackupRetirement::RetainedWarning,
                Some(PriorBackupRetirementDiagnostic::new(phase, &error.error_code, error.os_error))),
        };
        let result = RetirementResult { schema_version: 1, new_session_id: journal.request.session_id.clone(),
            confirmation_sha256: plan.offer.confirmation_sha256.clone(),
            outcome, error_code: (outcome == PriorBackupRetirement::RetainedWarning).then(|| CLEANUP_INCOMPLETE.into()), diagnostic };
        // Keep the original control pinned against writes and deletion through
        // cleanup. Publish by durable replacement, never by deleting it first.
        if pinned.snapshot().ok() != Some(stamp) { return; }
        drop(pinned);
        if let Err(error) = tree::durable_write_json(&session.join(RESULT), &result) {
            let publish = PriorBackupRetirementDiagnostic::new(Phase::PublishRetirementResult, &error, None);
            let mut stderr = std::io::stderr().lock();
            if let Some(detail) = result.diagnostic {
                detail.write_to(&mut stderr);
            }
            publish.write_to(stderr);
        }
    }

    pub(in crate::transaction) fn require_primary(path: &Path, journal: &MaintenanceJournal) -> MaintenanceResult<()> {
        let bytes = read(path, 2 * 1024 * 1024)?;
        let primary = validate_journal_location(serde_json::from_slice(&bytes).map_err(|_| RECONCILE)?, path.parent().ok_or(RECONCILE)?)?;
        if primary.request != journal.request || primary.phase != journal.phase || primary.schema_version != journal.schema_version
            || primary.updated_at_ms != journal.updated_at_ms || primary.inventory_sha256 != journal.inventory_sha256
            || primary.recovery_point != journal.recovery_point { return Err(RECONCILE.into()); }
        Ok(())
    }

    pub(crate) fn verify_flat_rollback_origin(journal: &MaintenanceJournal, completed: &MaintenanceJournal)
        -> MaintenanceResult<PortableRelease> {
        let request = &completed.request;
        let installation = request.installation_root();
        let path = request.journal_path();
        let session = path.parent().ok_or(UNPROVED)?;
        let point = completed.recovery_point.as_ref().ok_or(UNPROVED)?;
        let receipt = completed.activation.as_ref().ok_or(UNPROVED)?;
        if completed.phase != MaintenancePhase::RolledBack || completed.schema_version != SHORT_JOURNAL
            || completed.root_handoff.is_some() || completed.p17_bootstrap.is_some()
            || request.program_root != installation || request.data_root != installation.join("data")
            || point.original_activation_json.is_some() || point.retirement_approval_sha256.is_some()
            || receipt.previous.active_build_id.is_some() || receipt.previous.previous_build_id.is_some()
            || receipt.previous.session_id != request.session_id
            || completed.inventory_sha256.as_deref().is_none_or(|sha| !lower_hex(sha, 64)) {
            return Err(UNPROVED.into());
        }

        // The same invocation must have written this exact terminal record.
        // A fallback or a different primary cannot prove that write.
        let primary = read(&path, 2 * 1024 * 1024)?;
        let expected = serde_json::to_vec_pretty(completed).map_err(|_| UNPROVED)?;
        if primary != expected || serde_json::to_vec_pretty(journal).map_err(|_| UNPROVED)? != expected {
            return Err(UNPROVED.into());
        }

        let release = read_previous(session, completed)?;
        require_original_selection(request, point)?;
        activation::reject_unowned_slots(installation)?;
        let pending = request.data_root.join(PENDING_FILE);
        directory(pending.parent().ok_or(UNPROVED)?)?;
        if present(&pending)? || present(&pending.with_extension("next.json"))? || present(&path.with_extension("next.json"))? {
            return Err(UNPROVED.into());
        }
        Ok(release)
    }

    fn intent(session: &Path, journal: &MaintenanceJournal) -> MaintenanceResult<Option<Intent>> {
        if !automatic_backup::is_root(journal.request.installation_root(), &journal.request.backup_root) { return Ok(None); }
        let path = session.join(INTENT);
        if !present(&path)? {
            if present(&path.with_extension("next.json"))? || journal.recovery_point.as_ref()
                .is_some_and(|point| point.retirement_approval_sha256.is_some()) { return Err(RECONCILE.into()); }
            return Ok(None);
        }
        automatic_backup::verify_retained_session(&journal.request)?;
        let intent: Intent = read_record(&path)?;
        let plan = &intent.plan;
        let old = &plan.prior_request;
        let receipt = journal.activation.as_ref().ok_or(UNPROVED)?;
        if intent.schema_version != 2 || intent.new_session_id != journal.request.session_id
            || intent.human_explicit_waiver != plan.offer.removes_p17_recovery
            || (plan.offer.preserves_local_023_to_024_recovery || plan.offer.preserves_unresolved_cleanup)
                != plan.protected_backup_session.is_some()
            || plan.protected_backup_session.is_some() && (plan.offer.removes_p17_recovery || plan.inactive.is_none())
            || journal.recovery_point.as_ref().and_then(|point| point.retirement_approval_sha256.as_ref()) != Some(&plan.offer.confirmation_sha256)
            || plan.offer.confirmation_sha256 != confirmation(plan)? || plan.candidate_build_id != journal.request.expected_build_id
            || old.installation_root() != journal.request.installation_root() || old.backup_root != journal.request.backup_root
            || old.data_root != journal.request.data_root || old.session_id != receipt.previous.session_id
            || receipt.previous.active_build_id.as_ref() != Some(&old.expected_build_id)
            || old.journal_path().parent() != Some(plan.offer.backup_session.as_path())
            || activation::decode_descriptor(plan.raw_active.as_bytes())? != receipt.previous
            || id(journal.request.installation_root())? != plan.installation || id(&journal.request.data_root)? != plan.data {
            return Err(UNPROVED.into());
        }
        if let Some(slot) = &plan.inactive {
            let build = receipt.previous.previous_build_id.as_deref().ok_or(UNPROVED)?;
            if activation::slot_path(journal.request.installation_root(), activation::SHORT_STARTUP_PROTOCOL, build)? != slot.path
                || slot.path != old.program_root || plan.offer.inactive_slot.as_ref() != Some(&slot.path)
                || slot.path == journal.request.program_root || !lower_hex(&slot.manifest_sha256, 64) {
                return Err(UNPROVED.into());
            }
        }
        Ok(Some(intent))
    }

    // Bind the earlier intent and any incomplete refinement as opaque evidence,
    // never as permission to finish that cleanup. A zero-byte tear is possible.
    fn warning_digest(session: &Path, result: &[u8]) -> MaintenanceResult<String> {
        if present(&session.join(INTENT).with_extension("next.json"))? { return Err(RECONCILE.into()); }
        let mut digest = Sha256::new();
        digest.update(b"yichen.backup-retention-warning-evidence.v1\0");
        digest.update(Sha256::digest(read(&session.join(INTENT), RECORD_LIMIT)?));
        digest.update(Sha256::digest(result));
        let next = session.join(RESULT).with_extension("next.json");
        if present(&next)? {
            let mut file = directory(session)?.open_file(next.file_name().ok_or(UNPROVED)?, false).map_err(|_| RECONCILE)?;
            let stamp = file.snapshot().map_err(|_| RECONCILE)?;
            let bytes = if stamp.length == 0 { Vec::new() } else { read_pinned(&mut file, RECORD_LIMIT)? };
            if file.snapshot().map_err(|_| RECONCILE)? != stamp { return Err(RECONCILE.into()); }
            digest.update(Sha256::digest(bytes));
        }
        Ok(format!("{:x}", digest.finalize()))
    }

    fn require_isolated_warning(plan: &Plan) -> MaintenanceResult<()> {
        // No recursive walk of historical journals. Rebind the *exact* controls
        // verified under the cold lease when the old slot was isolated.
        let session = &plan.offer.backup_session;
        let source = approved_source(plan)?;
        // The old slot is now archived. Validate the historical receipt without
        // normalizing its former live path or granting cleanup of its contents.
        let prior: MaintenanceJournal = serde_json::from_slice(&source.journal_bytes).map_err(|_| RECONCILE)?;
        validate_journal_binding(&prior, session)?;
        if prior.request != source.request || prior.phase != MaintenancePhase::ActivatedWithoutDataMigration
            || prior.recovery_point.as_ref().map(|point| &point.session) != plan.protected_backup_session.as_ref()
            || local_recovery(&prior, true)?.is_some() != plan.offer.preserves_local_023_to_024_recovery {
            return Err(RECONCILE.into());
        }
        let bytes = read(&session.join(RESULT), RECORD_LIMIT)?;
        let warning = RecordedRetirement::RetainedWarning { digest: warning_digest(session, &bytes)?, diagnostic: None };
        if warning.bind_prior_evidence(source.evidence_sha256) != plan.prior_evidence_sha256 {
            return Err(RECONCILE.into());
        }
        Ok(())
    }

    fn recorded_retirement(journal: &MaintenanceJournal) -> MaintenanceResult<RecordedRetirement> {
        let request = &journal.request;
        if !automatic_backup::is_root(request.installation_root(), &request.backup_root) {
            return Ok(RecordedRetirement::NotRequested);
        }
        let path = request.journal_path();
        let session = path.parent().ok_or(RECONCILE)?;
        let intent = intent(session, journal)?;
        if journal.phase != MaintenancePhase::ActivatedWithoutDataMigration { return Ok(RecordedRetirement::NotRequested); }
        let result_path = session.join(RESULT);
        if present(&session.join(INTENT).with_extension("next.json"))? {
            return Err(RECONCILE.into());
        }
        let next = result_path.with_extension("next.json");
        let Some(intent) = intent else {
            if present(&result_path)? || present(&next)? || present(&session.join(PARKED))? { return Err(RECONCILE.into()); }
            return Ok(RecordedRetirement::NotRequested);
        };
        let bytes = read(&result_path, RECORD_LIMIT)?;
        // A crash while refining the committed checkpoint can leave a torn
        // sibling. It is never promoted, replayed, deleted, or treated as proof
        // of cleanup. Only the exact non-destructive checkpoint may survive it.
        if present(&next)? {
            if intent.plan.protected_backup_session.is_some() || bytes != checkpoint_bytes(journal, &intent.plan)? {
                return Err(RECONCILE.into());
            }
            tree::safe_file(&next)?;
            if fs::metadata(&next).map_err(|_| RECONCILE)?.len() > RECORD_LIMIT { return Err(RECONCILE.into()); }
        }
        let result: RetirementResult = serde_json::from_slice(&bytes).map_err(|_| RECONCILE)?;
        if result.schema_version != 1 || result.new_session_id != request.session_id
            || result.confirmation_sha256 != intent.plan.offer.confirmation_sha256 || intent.plan.inactive.is_none() {
            return Err(RECONCILE.into());
        }
        match (result.outcome, result.error_code.as_deref()) {
            (PriorBackupRetirement::Retired, None) if intent.plan.protected_backup_session.is_none() =>
                Ok(RecordedRetirement::Retired),
            (PriorBackupRetirement::RetainedProtected, None) if intent.plan.protected_backup_session.is_some() && result.diagnostic.is_none() => {
                require_parked_slot(session, &intent.plan)?;
                if intent.plan.offer.preserves_unresolved_cleanup { require_isolated_warning(&intent.plan)?; }
                Ok(RecordedRetirement::RetainedProtected { digest: format!("{:x}", Sha256::digest(bytes)) })
            }
            (PriorBackupRetirement::RetainedWarning, Some(CLEANUP_INCOMPLETE)) if intent.plan.protected_backup_session.is_none() =>
                Ok(RecordedRetirement::RetainedWarning {
                    digest: warning_digest(session, &bytes)?,
                    diagnostic: result.diagnostic.filter(|detail| PriorBackupRetirementDiagnostic::safe_code(&detail.error_code)),
                }),
            _ => Err(RECONCILE.into()),
        }
    }

    pub(in crate::transaction) fn status(journal: &MaintenanceJournal)
        -> (PriorBackupRetirement, Option<String>, Option<PriorBackupRetirementDiagnostic>) {
        match recorded_retirement(journal) {
            Ok(RecordedRetirement::NotRequested) => (PriorBackupRetirement::NotRequested, None, None),
            Ok(RecordedRetirement::Retired) => (PriorBackupRetirement::Retired, None, None),
            Ok(RecordedRetirement::RetainedProtected { .. }) => (PriorBackupRetirement::RetainedProtected, None, None),
            Ok(RecordedRetirement::RetainedWarning { diagnostic, .. }) =>
                (PriorBackupRetirement::RetainedWarning, Some(CLEANUP_INCOMPLETE.into()), diagnostic),
            Err(error) => (PriorBackupRetirement::RetainedWarning, Some(RECONCILE.into()),
                Some(PriorBackupRetirementDiagnostic::new(Phase::VerifyRetirementResult, &error, None))),
        }
    }

    #[derive(Clone, Copy)]
    pub(in crate::transaction) enum RollbackSelectorStage<'a> {
        ExistingContract,
        Reviewed(Option<(ObjectSnapshot, &'a str)>),
    }

    fn retain_interrupted_selection(session: &Path, journal: &MaintenanceJournal,
        active: Option<&[u8]>, previous: &[u8], candidate: &[u8], expected: RollbackSelectorStage<'_>) -> MaintenanceResult<()> {
        const RETAINED: &str = "failed-next-activation.json";
        let installation = journal.request.installation_root();
        let next = installation.join(activation::ACTIVE_RELEASE_FILE).with_extension("next.json");
        let exists = present(&next)?;
        if matches!(expected, RollbackSelectorStage::Reviewed(record) if record.is_some() != exists) {
            return Err(RECONCILE.into());
        }
        if !exists { return Ok(()); }
        let point = journal.recovery_point.as_ref().ok_or(RECONCILE)?;
        let source = directory(installation)?;
        let owner = directory(session)?;
        if directory_identity(&source)? != point.installation || directory_identity(&owner)? != point.session {
            return Err(RECONCILE.into());
        }
        let name = next.file_name().ok_or(RECONCILE)?;
        let mut stage = source.open_file(name, false).map_err(|_| RECONCILE)?;
        let bytes = read_pinned(&mut stage, activation::DESCRIPTOR_LIMIT)?;
        if bytes != candidate && bytes != previous { return Err(RECONCILE.into()); }
        let snapshot = stage.snapshot().map_err(|_| RECONCILE)?;
        if let RollbackSelectorStage::Reviewed(Some((expected_snapshot, expected_sha))) = expected {
            if snapshot != expected_snapshot || format!("{:x}", Sha256::digest(&bytes)) != expected_sha {
                return Err(RECONCILE.into());
            }
        }
        if !present(&session.join(RETAINED))? {
            drop(stage);
            source.move_child_write_through(name, snapshot, &owner, RETAINED).map_err(|_| RECONCILE)?;
            return Ok(());
        }

        // A second interruption can leave the exact same restore pending.
        // Pin the first evidence; only retire a proved duplicate, never adopt
        // it as the active selector or overwrite the original evidence.
        if journal.phase != MaintenancePhase::Restoring || active != Some(candidate) || bytes != previous
            || !source.matches_new_file_security(&stage).map_err(|_| RECONCILE)? {
            return Err(RECONCILE.into());
        }
        let mut evidence = owner.open_file(OsStr::new(RETAINED), false).map_err(|_| RECONCILE)?;
        if read_pinned(&mut evidence, activation::DESCRIPTOR_LIMIT)? != previous { return Err(RECONCILE.into()); }
        drop(stage);
        let metadata = source.open_move_file_source(name, snapshot, snapshot.length)
            .and_then(|file| file.metadata()).map_err(|_| RECONCILE)?;
        if metadata.streams.len() != 1 || !metadata.streams[0].name_utf16.is_empty() || !metadata.extended_attributes.is_empty() {
            return Err(RECONCILE.into());
        }
        source.remove_owned_child(name, snapshot).map_err(|_| RECONCILE.into())
    }

    pub(in crate::transaction) fn review_rollback_inactive(session: &Path, journal: &MaintenanceJournal)
        -> MaintenanceResult<Option<(DirectoryIdentity, bool)>> {
        inactive_before_rollback(session, intent(session, journal)?.as_ref())
    }

    fn inactive_before_rollback(session: &Path, intent: Option<&Intent>) -> MaintenanceResult<Option<(DirectoryIdentity, bool)>> {
        let parked = intent.map_or_else(|| session.join(PARKED), |entry| entry.plan.parked_path(session));
        let Some(inactive) = intent.and_then(|value| value.plan.inactive.as_ref()) else {
            return if present(&parked)? { Err(RECONCILE.into()) } else { Ok(None) };
        };
        let parked_now = present(&parked)?;
        if parked_now == present(&inactive.path)? { return Err(RECONCILE.into()); }
        if parked_now {
            require_parked_slot(session, &intent.ok_or(RECONCILE)?.plan).map_err(|_| RECONCILE)?;
        } else if id(&inactive.path)? != inactive.identity || PortableRelease::read(&inactive.path)?.manifest_sha256() != Some(&inactive.manifest_sha256) {
            return Err(RECONCILE.into());
        }
        Ok(Some((inactive.identity.clone(), parked_now)))
    }

    pub(in crate::transaction) fn rollback(path: &Path, journal: &mut MaintenanceJournal, scope: BackupDataScope,
        selector_stage: RollbackSelectorStage<'_>,
        cleanup_pending: impl FnOnce(&MaintenanceRequest) -> MaintenanceResult<()>) -> MaintenanceResult<Option<MaintenanceJournal>> {
        let Some(point) = journal.recovery_point.as_ref() else { return Ok(None); };
        let session = path.parent().ok_or(UNPROVED)?;
        let intent = intent(session, journal)?;
        let request = journal.request.clone();
        let installation = request.installation_root();
        let receipt = journal.activation.clone().ok_or(UNPROVED)?;
        let old_program = read_reference(session, journal, point)?;
        let staged = PortableRelease::decode_manifest(&read(&session.join(CANDIDATE_MANIFEST), MAX_MANIFEST_BYTES)?)?;
        activation::verify_selected_release(&receipt.candidate, &staged)?;
        if staged.manifest_sha256() != Some(&point.candidate_manifest_sha256) { return Err(UNPROVED.into()); }
        require_browser_backup_scope(scope, crate::manifest::classify_verified_setup_transition(&staged, &old_program)?)?;
        let verify_old_program = || old_program.verify_installed_program_for_update(&request.program_root, installation,
            staged.has_detached_builtin_models());
        // The flat predecessor shares the selector's parent. Only a stage
        // already pinned by this manual review can be preserved before the
        // exact tree check; never exclude that name from the program inventory.
        let preserve_stage_first = request.program_root == installation
            && matches!(selector_stage, RollbackSelectorStage::Reviewed(Some(_)));
        if !preserve_stage_first { verify_old_program()?; }
        if let Some(movement) = &point.builtin_model_move { movement.validate_pair(&old_program, &staged)?; }
        let slot = activation::resource_path(installation, Some(&receipt.candidate))?;
        let failed = session.join(FAILED);
        let candidate_record = session.join(CANDIDATE_STAMP);
        if present(&candidate_record.with_extension("next.json"))? { return Err(RECONCILE.into()); }
        let candidate: Option<CandidateStamp> = if present(&candidate_record)? { Some(read_record(&candidate_record)?) } else { None };
        let actual = present(&slot)?;
        let already_preserved = present(&failed)?;
        if actual && already_preserved || candidate.as_ref().is_some_and(|record|
            record.schema_version != 2 || record.session_id != request.session_id || record.manifest_sha256 != point.candidate_manifest_sha256)
            || (actual || already_preserved) != candidate.is_some() { return Err(RECONCILE.into()); }
        let observed_candidate = candidate.as_ref().map(|record| -> MaintenanceResult<DirectoryIdentity> {
            let current = id(if actual { &slot } else { &failed })?;
            if !record.matches(&current) { return Err(RECONCILE.into()); }
            Ok(current)
        }).transpose()?;
        let restore_inactive = inactive_before_rollback(session, intent.as_ref())?.is_some_and(|(_, parked)| parked);
        let active = activation::read_active_record_for_data(installation, &request.data_root)?.map(|(_, raw)| raw);
        let candidate_bytes = serde_json::to_vec_pretty(&receipt.candidate).map_err(|_| UNPROVED)?;
        let previous_bytes = match &point.original_activation_json {
            Some(raw) => raw.as_bytes().to_vec(),
            None => serde_json::to_vec_pretty(&receipt.previous).map_err(|_| UNPROVED)?,
        };
        let expected = if active.is_none() {
            if point.original_activation_json.is_some() || actual
                || already_preserved && fs::read_dir(&failed).map_err(|_| RECONCILE)?.next().is_some()
                || present(slot.parent().ok_or(RECONCILE)?)? { return Err(RECONCILE.into()); }
            None
        } else {
            if active.as_ref().is_none_or(|raw| raw != &previous_bytes && raw != &candidate_bytes) { return Err(RECONCILE.into()); }
            Some(previous_bytes.as_slice())
        };
        if journal.phase == MaintenancePhase::RolledBack {
            // A terminal rollback can only clear its still-owned fence. Never
            // replay a program move on a scene that disagrees with that receipt.
            if actual || restore_inactive || active.as_deref() != expected
                || present(&installation.join(activation::ACTIVE_RELEASE_FILE).with_extension("next.json"))? {
                return Err(RECONCILE.into());
            }
            require_owned_pending(journal)?;
            cleanup_pending(&request)?;
            return Ok(Some(journal.clone()));
        }
        retain_interrupted_selection(session, journal, active.as_deref(), &previous_bytes, &candidate_bytes, selector_stage)?;
        if preserve_stage_first { verify_old_program()?; }
        save_journal(path, journal, MaintenancePhase::Restoring)?;
        // Finish restoring the moved objects before the old release can start.
        if let Some(movement) = journal.recovery_point.as_ref().and_then(|point| point.builtin_model_move.as_ref()) {
            movement.restore_legacy(installation, &request.program_root)?;
        }
        if active.as_deref() != expected { publish_selection(session, journal, expected.ok_or(RECONCILE)?)?; }
        if actual {
            move_known(&slot, observed_candidate.as_ref().ok_or(RECONCILE)?, &failed)?;
        }
        if restore_inactive {
            move_inactive(session, &intent.as_ref().ok_or(RECONCILE)?.plan, true)?;
        }
        if activation::read_active_record_for_data(installation, &request.data_root)?
            .as_ref().map(|(_, bytes)| bytes.as_slice()) != expected {
            return Err(RECONCILE.into());
        }
        #[cfg(test)]
        crate::transaction::setup_recovery::fixture_stop_before_rollback_receipt();
        save_journal(path, journal, MaintenancePhase::RolledBack)?;
        require_owned_pending(journal)?;
        cleanup_pending(&request)?;
        Ok(Some(journal.clone()))
    }
}
