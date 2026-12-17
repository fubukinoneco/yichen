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
    pub confirmation_sha256: String,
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PriorBackupRetirement {
    #[default]
    NotRequested,
    Retired,
    RetainedWarning,
}

impl PriorBackupRetirement {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::NotRequested => "not_requested",
            Self::Retired => "retired",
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
pub(super) use windows::{Plan, begin, capture_point, finish, observe, park_inactive, prepare_candidate, qualify_inactive,
    require_original_selection, require_precommit_selection, require_primary, rollback, status, verify_candidate};

#[cfg(windows)]
mod windows {
    use std::ffi::OsStr;

    use yichen_file_native::{NativeDirectory, WindowsApiEvidence, WindowsSourceProvider};

    use super::*;
    use crate::automatic_backup::{self, CleanupFailure, OwnedTree};
    use super::PriorBackupRetirementPhase as Phase;
    use crate::manifest::{MAX_MANIFEST_BYTES, RELEASE_MANIFEST};
    use crate::transaction::p17_recovery::{create_control, create_control_json, directory_identity, read, read_pinned, unused_recovery_owner};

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
    }

    #[derive(Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Intent { schema_version: u32, new_session_id: String, human_explicit_waiver: bool, plan: Plan }

    #[derive(Serialize, Deserialize)]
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
        RetainedWarning { digest: String, diagnostic: Option<PriorBackupRetirementDiagnostic> },
    }

    impl RecordedRetirement {
        fn bind_prior_evidence(&self, source: String) -> String {
            let Self::RetainedWarning { digest: warning, .. } = self else { return source; };
            let mut digest = Sha256::new();
            digest.update(b"yichen.backup-retention-prior-warning.v1\0");
            digest.update(source.as_bytes());
            digest.update(warning.as_bytes());
            format!("{:x}", digest.finalize())
        }
    }

    pub(in crate::transaction) struct Qualified { prior: MaintenanceJournal, inactive: OwnedTree, preserve_prior: bool }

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
        let actual = activation::read_active_record(request.installation_root())?;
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
        if activation::read_active_record(journal.request.installation_root())? != Some((previous.clone(), raw)) {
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
        if &receipt.candidate != active || &prior.request.expected_build_id != active_build
            || prior.request.data_root != request.data_root || inactive != prior.request.program_root
            || inactive == request.program_root || prior.retains_deferred_owner_backup() && prior.p17_bootstrap.is_none() {
            return Ok(None);
        }
        let (_, raw_active) = activation::read_active_record(installation)?.filter(|(actual, _)| actual == active).ok_or(UNPROVED)?;
        let prior_path = prior.request.journal_path();
        let prior_session = prior_path.parent().ok_or(UNPROVED)?;
        if let Some(binding) = &prior.p17_bootstrap { unused_recovery_owner(prior_session, binding)?; }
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
        let mut plan = Plan {
            offer: BackupRetentionOffer { backup_session: prior_session.to_path_buf(), backup_version: slot.version,
                backup_build_id: previous_build.clone(), inactive_slot: Some(inactive.path.clone()), removes_p17_recovery: prior.p17_bootstrap.is_some(),
                confirmation_sha256: String::new() },
            prior_request: source.request, prior_evidence_sha256: retirement.bind_prior_evidence(source.evidence_sha256),
            raw_active: String::from_utf8(raw_active).map_err(|_| UNPROVED)?,
            installation, data, current_manifest_sha256: manifest_digest(current)?,
            candidate_build_id: request.expected_build_id.clone(), candidate_manifest_sha256: manifest_digest(candidate)?, inactive: Some(inactive),
        };
        plan.offer.confirmation_sha256 = confirmation(&plan)?;
        Ok(Some(plan))
    }

    fn approved_source(plan: &Plan) -> MaintenanceResult<automatic_backup::RetainedSource> {
        let source = automatic_backup::retained_source(plan.prior_request.installation_root(), &plan.prior_request.session_id)?
            .ok_or("maintenance.retention_approval_changed")?;
        if source.request != plan.prior_request { return Err("maintenance.retention_approval_changed".into()); }
        Ok(source)
    }

    fn require_source_evidence(plan: &Plan, prior: &MaintenanceJournal, evidence: String) -> MaintenanceResult<RecordedRetirement> {
        let retirement = recorded_retirement(prior).map_err(|_| RECONCILE)?;
        if prior.request != plan.prior_request || retirement.bind_prior_evidence(evidence) != plan.prior_evidence_sha256 {
            return Err("maintenance.retention_approval_changed".into());
        }
        Ok(retirement)
    }

    fn require_approved_source(plan: &Plan) -> MaintenanceResult<(MaintenanceJournal, RecordedRetirement)> {
        let source = approved_source(plan)?;
        let prior = exact_prior(&source)?;
        let retirement = require_source_evidence(plan, &prior, source.evidence_sha256)?;
        Ok((prior, retirement))
    }

    pub(in crate::transaction) fn qualify_inactive(plan: &Plan) -> MaintenanceResult<Qualified> {
        let (prior, retirement) = require_approved_source(plan)?;
        let session = &plan.offer.backup_session;
        if prior.p17_bootstrap.is_some() != plan.offer.removes_p17_recovery { return Err(UNPROVED.into()); }
        if let Some(binding) = &prior.p17_bootstrap { unused_recovery_owner(session, binding)?; }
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
        Ok(Qualified { prior, inactive, preserve_prior: matches!(retirement, RecordedRetirement::RetainedWarning { .. }) })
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
        let child = source_parent.open_directory(name).map_err(|_| UNPROVED)?;
        if directory_identity(&child)? != *expected { return Err(UNPROVED.into()); }
        let snapshot = child.snapshot().map_err(|_| UNPROVED)?;
        drop(child);
        source_parent.move_child_write_through(name, snapshot, &target_parent, target)
            .map_err(|_| "maintenance.retention_slot_publication_unproved")?;
        if id(destination)? != *expected { return Err(UNPROVED.into()); }
        Ok(())
    }

    pub(in crate::transaction) fn park_inactive(session: &Path, plan: &Plan) -> MaintenanceResult<()> {
        if let Some(inactive) = &plan.inactive { move_known(&inactive.path, &inactive.identity, &session.join(PARKED))?; }
        Ok(())
    }

    pub(in crate::transaction) fn prepare_candidate(session: &Path, journal: &MaintenanceJournal,
        copy_from_directory: bool) -> MaintenanceResult<(PathBuf, NativeDirectory)> {
        let request = &journal.request;
        let installation = request.installation_root();
        let point = journal.recovery_point.as_ref().ok_or(UNPROVED)?;
        let previous = activation::read_active_release(installation)?;
        activation::inspect_short_slot(installation, &request.expected_build_id, previous.as_ref())?;
        let slot = activation::slot_path(installation, activation::SHORT_STARTUP_PROTOCOL, &request.expected_build_id)?;
        let root = slot.parent().ok_or(UNPROVED)?;
        // The explicitly deep directory path uses Robocopy's /DCOPY:DAT,
        // which can apply the source's creation time to the same target ID.
        let copied_creation_time = if copy_from_directory { Some(id(&request.candidate_root)?.created) } else { None };
        let parent = if present(root)? { directory(root)? } else {
            directory(installation)?.create_directory(activation::SHORT_RELEASES_DIRECTORY).map_err(|_| UNPROVED)?
        };
        let name = slot.file_name().and_then(OsStr::to_str).ok_or(UNPROVED)?;
        let created = parent.create_directory(name).map_err(|_| "maintenance.release_slot_unavailable")?;
        create_control_json(&session.join(CANDIDATE_STAMP), &CandidateStamp { schema_version: 2, session_id: request.session_id.clone(),
            manifest_sha256: point.candidate_manifest_sha256.clone(), directory: directory_identity(&created)?, copied_creation_time })?;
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

    fn recheck_parked_approval(session: &Path, journal: &MaintenanceJournal, plan: &Plan, proof: &Qualified)
        -> Result<(NativeDirectory, NativeDirectory), CleanupFailure> {
        let approved = intent(session, journal)?.ok_or(RECONCILE)?;
        if approved.plan != *plan || journal.request.journal_path().parent() != Some(session) {
            return Err("maintenance.retention_approval_changed".into());
        }
        let point = journal.recovery_point.as_ref().ok_or(UNPROVED)?;
        let inactive = plan.inactive.as_ref().ok_or(UNPROVED)?;
        let parent = directory(session)?;
        if directory_identity(&parent)? != point.session || present(&inactive.path)? {
            return Err(PARKED_CHANGED.into());
        }
        let parked = parent.open_directory(OsStr::new(PARKED)).map_err(|_| PARKED_CHANGED)?;
        let parked_path = session.join(PARKED);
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
        activation::verify_selected_release(&proof.prior.activation.as_ref().ok_or(UNPROVED)?.previous, &release)?;
        proof.inactive.verify_at(&parked, &parked_path)?;

        // The original path was validated before our rename. Rebind the exact
        // raw prior controls (including the journal bytes), not a new path.
        let source = approved_source(plan)?;
        require_source_evidence(plan, &proof.prior, source.evidence_sha256)?;
        Ok((parent, parked))
    }

    pub(in crate::transaction) fn finish(session: &Path, journal: &MaintenanceJournal, plan: &Plan, proof: Qualified) {
        progress::stage("retiring_prior_backup");
        let mut phase = Phase::VerifyCommittedSelection;
        let retirement = (|| -> Result<PriorBackupRetirement, CleanupFailure> {
            let request = &journal.request;
            require_primary(&request.journal_path(), journal)?;
            if journal.phase != MaintenancePhase::ActivatedWithoutDataMigration { return Err(RECONCILE.into()); }
            activation::require_no_pending(&request.data_root)?;
            let candidate = &journal.activation.as_ref().ok_or(UNPROVED)?.candidate;
            if activation::read_active_release(request.installation_root())?.as_ref() != Some(candidate) { return Err(RECONCILE.into()); }
            phase = Phase::VerifyCandidate;
            let resource = activation::resource_for(request.installation_root(), Some(candidate))?;
            verify_candidate(session, journal, &resource, &PortableRelease::read(&resource)?)?;
            phase = Phase::VerifyNewRecoveryPoint;
            read_previous(session, journal)?;
            automatic_backup::verify_data_snapshot_identity(request)?;
            if proof.preserve_prior {
                // Do not retry uncertain cleanup. The retained predecessor
                // also needs its program reference, now parked in this session.
                return Ok(PriorBackupRetirement::RetainedWarning);
            }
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
        // Commit is already durable. A missing result is a warning/reconciliation
        // requirement, never authorization for a second deletion attempt.
        if let Err(error) = create_control_json(&session.join(RESULT), &result) {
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
        if present(&session.join(INTENT).with_extension("next.json"))? || present(&result_path.with_extension("next.json"))? {
            return Err(RECONCILE.into());
        }
        let Some(intent) = intent else {
            if present(&result_path)? || present(&session.join(PARKED))? { return Err(RECONCILE.into()); }
            return Ok(RecordedRetirement::NotRequested);
        };
        let bytes = read(&result_path, RECORD_LIMIT)?;
        let result: RetirementResult = serde_json::from_slice(&bytes).map_err(|_| RECONCILE)?;
        if result.schema_version != 1 || result.new_session_id != request.session_id
            || result.confirmation_sha256 != intent.plan.offer.confirmation_sha256 || intent.plan.inactive.is_none() {
            return Err(RECONCILE.into());
        }
        match (result.outcome, result.error_code.as_deref()) {
            (PriorBackupRetirement::Retired, None) => Ok(RecordedRetirement::Retired),
            (PriorBackupRetirement::RetainedWarning, Some(CLEANUP_INCOMPLETE)) =>
                Ok(RecordedRetirement::RetainedWarning {
                    digest: format!("{:x}", Sha256::digest(bytes)),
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
            Ok(RecordedRetirement::RetainedWarning { diagnostic, .. }) =>
                (PriorBackupRetirement::RetainedWarning, Some(CLEANUP_INCOMPLETE.into()), diagnostic),
            Err(error) => (PriorBackupRetirement::RetainedWarning, Some(RECONCILE.into()),
                Some(PriorBackupRetirementDiagnostic::new(Phase::VerifyRetirementResult, &error, None))),
        }
    }

    pub(in crate::transaction) fn rollback(path: &Path, journal: &mut MaintenanceJournal, scope: BackupDataScope) -> MaintenanceResult<Option<MaintenanceJournal>> {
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
        old_program.verify_installed_program_for_update(&request.program_root, installation, staged.has_detached_builtin_models())?;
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
        let parked = session.join(PARKED);
        let inactive = intent.as_ref().and_then(|value| value.plan.inactive.as_ref());
        let restore_inactive = if let Some(inactive) = inactive {
            let parked_now = present(&parked)?;
            if parked_now == present(&inactive.path)? { return Err(RECONCILE.into()); }
            let material = if parked_now { &parked } else { &inactive.path };
            if id(material)? != inactive.identity || PortableRelease::read(material)?.manifest_sha256() != Some(&inactive.manifest_sha256) {
                return Err(RECONCILE.into());
            }
            parked_now
        } else {
            if present(&parked)? { return Err(RECONCILE.into()); }
            false
        };
        let pointer = installation.join(activation::ACTIVE_RELEASE_FILE);
        let next = pointer.with_extension("next.json");
        let active = activation::read_active_record(installation)?.map(|(_, raw)| raw);
        let candidate_bytes = serde_json::to_vec_pretty(&receipt.candidate).map_err(|_| UNPROVED)?;
        let previous_bytes = match &point.original_activation_json {
            Some(raw) => raw.as_bytes().to_vec(),
            None => serde_json::to_vec_pretty(&receipt.previous).map_err(|_| UNPROVED)?,
        };
        let expected = if active.is_none() {
            if point.original_activation_json.is_some() || actual || already_preserved
                || present(slot.parent().ok_or(RECONCILE)?)? { return Err(RECONCILE.into()); }
            None
        } else {
            if active.as_ref().is_none_or(|raw| raw != &previous_bytes && raw != &candidate_bytes) { return Err(RECONCILE.into()); }
            Some(previous_bytes.as_slice())
        };
        if present(&next)? {
            let bytes = read(&next, activation::DESCRIPTOR_LIMIT)?;
            if bytes != candidate_bytes && bytes != previous_bytes { return Err(RECONCILE.into()); }
            yichen_webview_native::durable_move(&next, &session.join("failed-next-activation.json"), false).map_err(|_| RECONCILE)?;
        }
        save_journal(path, journal, MaintenancePhase::Restoring)?;
        // Finish restoring the moved objects before the old release can start.
        if let Some(movement) = journal.recovery_point.as_ref().and_then(|point| point.builtin_model_move.as_ref()) {
            movement.restore_legacy(installation, &request.program_root)?;
        }
        if active.as_deref() != expected { tree::durable_write_bytes(&pointer, expected.ok_or(RECONCILE)?)?; }
        if actual {
            move_known(&slot, observed_candidate.as_ref().ok_or(RECONCILE)?, &failed)?;
        }
        if restore_inactive {
            let inactive = inactive.ok_or(RECONCILE)?;
            move_known(&parked, &inactive.identity, &inactive.path)?;
        }
        if activation::read_active_record(installation)?.as_ref().map(|(_, bytes)| bytes.as_slice()) != expected {
            return Err(RECONCILE.into());
        }
        save_journal(path, journal, MaintenancePhase::RolledBack)?;
        require_owned_pending(journal)?;
        remove_pending_update(&request)?;
        Ok(Some(journal.clone()))
    }
}
