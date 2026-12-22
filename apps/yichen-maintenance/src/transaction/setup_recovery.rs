//! Recover one known short-protocol Setup transaction, never start a new one.
use std::ffi::OsStr;

use yichen_file_native::{NativeDirectory, ObjectSnapshot};

use super::*;
use crate::automatic_backup;
use crate::manifest::MAX_MANIFEST_BYTES;

const UNPROVED: &str = "installer.recovery_transaction_unproved";
const CHANGED: &str = "installer.recovery_review_changed";
const CONTROL_LIMIT: u64 = 64 * 1024;
const JOURNAL_LIMIT: u64 = 2 * 1024 * 1024;
const PENDING_LIMIT: u64 = 16 * 1024;

#[cfg(test)]
pub(in crate::transaction) mod tests;

#[cfg(test)]
thread_local! {
    static STOP_AFTER_PENDING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static STOP_BEFORE_SELECTION: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static STOP_BEFORE_ROLLBACK_RECEIPT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub(super) fn fixture_stop_after_pending() {
    assert!(!STOP_AFTER_PENDING.replace(false), "fixture: interrupted at durable pending publication");
}

#[cfg(test)]
pub(super) fn fixture_stop_before_selection() {
    assert!(!STOP_BEFORE_SELECTION.replace(false), "fixture: interrupted before selecting the verified candidate");
}

#[cfg(test)]
pub(super) fn fixture_stop_before_rollback_receipt() {
    assert!(!STOP_BEFORE_ROLLBACK_RECEIPT.replace(false), "fixture: interrupted before terminal rollback receipt");
}

pub(crate) struct Scope {
    pub(crate) installation: PathBuf,
    pub(crate) data: PathBuf,
    installation_dir: NativeDirectory,
    data_dir: NativeDirectory,
}

impl Scope {
    pub(crate) fn open(installation: &Path) -> MaintenanceResult<Self> {
        crate::install::local_windows_absolute_path(installation)?;
        let installation = tree::canonical_root(installation)?;
        let installation_dir = directory(&installation)?;
        let data = match activation::read_active_record(&installation, None)? {
            Some((selected, _)) => selected.data_root,
            None if std::env::var_os("YICHEN_DATA_ROOT").is_none() => installation.join("data"),
            None => return Err("installer.external_data_locator_required".into()),
        };
        crate::install::local_windows_absolute_path(&data)?;
        let data_dir = directory(&data)?;
        Ok(Self { installation, data, installation_dir, data_dir })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Action { RestorePrevious, FinishRollback, FinishCommit }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CandidateState { NotInstalled, InactiveSlot, SelectedSlot, Preserved }

#[derive(Clone, Debug, PartialEq, Eq)]
struct Record {
    snapshot: ObjectSnapshot,
    sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Review {
    pub(crate) action: Action,
    pub(crate) candidate_state: CandidateState,
    pub(crate) phase: MaintenancePhase,
    pub(crate) session_id: String,
    pub(crate) journal_path: PathBuf,
    pub(crate) previous_version: String,
    pub(crate) previous_build_id: String,
    pub(crate) candidate_version: String,
    pub(crate) candidate_build_id: String,
    pub(crate) descriptor_sha256: String,
    pending: Record,
    system: DirectoryIdentity,
    selector: Option<Record>,
    selector_stage: Option<Record>,
    expected_selector_sha256: Option<String>,
    rollback_inactive: Option<(DirectoryIdentity, bool)>,
    records: Vec<Option<Record>>,
    directories: Vec<DirectoryIdentity>,
}

fn directory(path: &Path) -> MaintenanceResult<NativeDirectory> {
    if tree::canonical_root(path)? != path { return Err(UNPROVED.into()); }
    NativeDirectory::open_trusted(path).map_err(|_| UNPROVED.into())
}

fn exists(path: &Path) -> MaintenanceResult<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(UNPROVED.into()),
    }
}

fn read(owner: &NativeDirectory, name: &str, maximum: u64) -> MaintenanceResult<(Record, Vec<u8>)> {
    let mut file = owner.open_file(OsStr::new(name), false).map_err(|_| UNPROVED)?;
    let snapshot = file.snapshot().map_err(|_| UNPROVED)?;
    let bytes = p17_recovery::read_pinned(&mut file, maximum)?;
    if file.snapshot().ok() != Some(snapshot) { return Err(CHANGED.into()); }
    Ok((Record { snapshot, sha256: digest(&bytes) }, bytes))
}

fn digest(bytes: &[u8]) -> String { format!("{:x}", Sha256::digest(bytes)) }

fn read_optional(owner: &NativeDirectory, parent: &Path, name: &str, maximum: u64)
    -> MaintenanceResult<Option<(Record, Vec<u8>)>> {
    exists(&parent.join(name))?.then(|| read(owner, name, maximum)).transpose()
}

fn parse_pending(bytes: &[u8]) -> MaintenanceResult<PendingUpdate> {
    let object: serde_json::Value = serde_json::from_slice(bytes).map_err(|_| UNPROVED)?;
    if object.as_object().is_none_or(|fields| fields.len() != 4) { return Err(UNPROVED.into()); }
    serde_json::from_slice(bytes).map_err(|_| UNPROVED.into())
}

fn require_plain_control(owner: &NativeDirectory, name: &str, proof: &Record, limit: u64) -> MaintenanceResult<()> {
    let source = owner.open_move_file_source(OsStr::new(name), proof.snapshot, limit)
        .map_err(|_| "installer.recovery_control_identity_unproved")?;
    let metadata = source.metadata().map_err(|_| "installer.recovery_control_identity_unproved")?;
    if metadata.streams.len() != 1 || !metadata.streams[0].name_utf16.is_empty() || !metadata.extended_attributes.is_empty() {
        return Err("installer.recovery_control_identity_unproved".into());
    }
    Ok(())
}

fn require_same_journal(previous: &MaintenanceJournal, current: &MaintenanceJournal) -> MaintenanceResult<()> {
    use MaintenancePhase::*;
    if previous.schema_version != SHORT_JOURNAL || previous.request != current.request
        || previous.setup_archive_descriptor_sha256 != current.setup_archive_descriptor_sha256
        || previous.previous_version != current.previous_version || previous.candidate_version != current.candidate_version
        || previous.inventory_sha256 != current.inventory_sha256 || previous.recovery_point != current.recovery_point
        || serde_json::to_value(&previous.activation).ok() != serde_json::to_value(&current.activation).ok()
        || previous.updated_at_ms >= current.updated_at_ms
        || !matches!((&previous.phase, &current.phase),
            (BackupComplete | ReplacingProgram, ReplacingProgram)
            | (ReplacingProgram | Restoring, Restoring)
            | (Restoring, RolledBack)
            | (ReplacingProgram | ActivatedWithoutDataMigration, ActivatedWithoutDataMigration)) {
        return Err(UNPROVED.into());
    }
    Ok(())
}

pub(crate) fn review(scope: &Scope, candidate: &PortableRelease, descriptor_sha256: &str) -> MaintenanceResult<Review> {
    inspect(scope, candidate, descriptor_sha256).map(|(review, _)| review)
}

fn inspect(scope: &Scope, candidate: &PortableRelease, descriptor_sha256: &str)
    -> MaintenanceResult<(Review, MaintenanceJournal)> {
    let installation = &scope.installation;
    let data = &scope.data;
    crate::repair::require_resolved(installation)?;
    crate::repair::require_models_resolved(installation)?;
    let pending_path = data.join(PENDING_FILE);
    let pending_name = pending_path.file_name().and_then(OsStr::to_str).ok_or(UNPROVED)?;
    if exists(&pending_path.with_extension("next.json"))? {
        return Err("installer.recovery_pending_staging_unresolved".into());
    }
    if !exists(&pending_path)? { return Err("installer.recovery_no_pending".into()); }
    let system = scope.data_dir.open_directory(OsStr::new("system")).map_err(|_| UNPROVED)?;
    let (pending, pending_bytes) = read(&system, pending_name, PENDING_LIMIT)?;
    let locator = parse_pending(&pending_bytes)?;
    let backup_root = installation.join(automatic_backup::DIRECTORY);
    if locator.schema_version != 1 || !lower_hex(&locator.session_id, 64)
        || candidate.build_id.as_ref() != Some(&locator.build_id) || !lower_hex(descriptor_sha256, 64) {
        return Err("installer.recovery_same_media_required".into());
    }
    let session_path = backup_root.join(format!("u-{}", locator.session_id));
    let journal_path = session_path.join(JOURNAL_FILE);
    if locator.journal != journal_path || exists(&journal_path.with_extension("next.json"))? {
        return Err(UNPROVED.into());
    }
    let namespace = directory(&backup_root)?;
    let session = directory(&session_path)?;
    // Never infer the terminal state from the fallback journal.
    let (primary, bytes) = read(&session, JOURNAL_FILE, JOURNAL_LIMIT)?;
    let journal: MaintenanceJournal = serde_json::from_slice(&bytes).map_err(|_| UNPROVED)?;
    let request = &journal.request;
    if journal.schema_version != SHORT_JOURNAL || request.installation_root.as_ref() != Some(installation)
        || &request.data_root != data || request.backup_root != backup_root || request.journal_path() != journal_path
        || request.session_id != locator.session_id || request.expected_build_id != locator.build_id
        || journal.owner_validation.is_some() || journal.p17_bootstrap.is_some() || journal.root_handoff.is_some()
        || journal.inventory_sha256.as_deref().is_none_or(|digest| !lower_hex(digest, 64)) {
        return Err(UNPROVED.into());
    }
    let point = journal.recovery_point.as_ref().ok_or(UNPROVED)?;
    if point.local_023_to_024.is_some() { return Err(UNPROVED.into()); }
    if journal.setup_archive_descriptor_sha256.as_deref() != Some(descriptor_sha256)
        || candidate.manifest_sha256() != Some(point.candidate_manifest_sha256.as_str())
        || candidate.version != journal.candidate_version {
        return Err("installer.recovery_same_media_required".into());
    }
    let journal = validate_journal_location(journal, &session_path)?;
    let request = &journal.request;
    let point = journal.recovery_point.as_ref().ok_or(UNPROVED)?;
    let receipt = journal.activation.as_ref().ok_or(UNPROVED)?;
    let previous = retention::read_previous(&session_path, &journal)?;
    if previous.version != journal.previous_version
        || semver::Version::parse(&candidate.version).map_err(|_| UNPROVED)?
            <= semver::Version::parse(&previous.version).map_err(|_| UNPROVED)? {
        return Err(UNPROVED.into());
    }
    crate::manifest::classify_verified_setup_transition(candidate, &previous)?;
    activation::verify_selected_release(&receipt.candidate, candidate)?;
    let (candidate_manifest, _) = read(&session, retention::CANDIDATE_MANIFEST, MAX_MANIFEST_BYTES)?;
    if candidate_manifest.sha256 != point.candidate_manifest_sha256 { return Err(UNPROVED.into()); }
    let (predecessor_journal, bytes) = read(&session, "maintenance-journal.previous.json", JOURNAL_LIMIT)?;
    let predecessor: MaintenanceJournal = serde_json::from_slice(&bytes).map_err(|_| UNPROVED)?;
    require_same_journal(&predecessor, &journal)?;
    let active_bytes = read_optional(&scope.installation_dir, installation, activation::ACTIVE_RELEASE_FILE,
        activation::DESCRIPTOR_LIMIT)?;
    let active = activation::read_active_record_for_data(installation, data)?;
    if active_bytes.as_ref().map(|(_, bytes)| bytes) != active.as_ref().map(|(_, bytes)| bytes)
        || (active.is_none() && data != &installation.join("data")) {
        return Err(CHANGED.into());
    }
    let original = point.original_activation_json().map(str::as_bytes);
    let previous_bytes = serde_json::to_vec_pretty(&receipt.previous).map_err(|_| UNPROVED)?;
    let candidate_bytes = serde_json::to_vec_pretty(&receipt.candidate).map_err(|_| UNPROVED)?;
    let selected_candidate = active.as_ref().is_some_and(|(value, bytes)| value == &receipt.candidate && bytes == &candidate_bytes);
    if !selected_candidate && match active.as_ref() {
        Some((value, bytes)) => value != &receipt.previous || bytes != original.unwrap_or(&previous_bytes),
        None => original.is_some() || receipt.previous.active_build_id.is_some(),
    } { return Err(UNPROVED.into()); }
    let next = installation.join(activation::ACTIVE_RELEASE_FILE).with_extension("next.json");
    let next_name = next.file_name().and_then(OsStr::to_str).ok_or(UNPROVED)?;
    let staged_selector = read_optional(&scope.installation_dir, installation, next_name, activation::DESCRIPTOR_LIMIT)?;
    let slot = activation::resource_path(installation, Some(&receipt.candidate))?;
    let failed = session_path.join("retention-failed-candidate");
    let (slot_exists, failed_exists) = (exists(&slot)?, exists(&failed)?);
    if slot_exists == failed_exists || selected_candidate && !slot_exists
        || exists(&session_path.join("retention-candidate.next.json"))? {
        return Err(UNPROVED.into());
    }
    if let Some((record, bytes)) = staged_selector.as_ref() {
        let same_staged_selection = match journal.phase {
            MaintenancePhase::ReplacingProgram if active.is_none() && !slot_exists => bytes == &previous_bytes,
            MaintenancePhase::ReplacingProgram if !selected_candidate && slot_exists => bytes == &candidate_bytes,
            MaintenancePhase::Restoring if selected_candidate => bytes == original.unwrap_or(&previous_bytes),
            _ => false,
        };
        if !same_staged_selection { return Err("installer.recovery_selector_staging_unresolved".into()); }
        require_plain_control(&scope.installation_dir, next_name, record, activation::DESCRIPTOR_LIMIT)?;
    }
    let candidate_dir = if slot_exists { &slot } else { &failed };
    retention::verify_candidate(&session_path, &journal, candidate_dir, candidate)?;
    if selected_candidate && !PortableRelease::read(&slot)?.same_manifest(candidate) { return Err(UNPROVED.into()); }
    let candidate_state = match (slot_exists, selected_candidate, &journal.phase) {
        (true, true, _) => CandidateState::SelectedSlot,
        (true, false, _) => CandidateState::InactiveSlot,
        (false, _, MaintenancePhase::ReplacingProgram) => CandidateState::NotInstalled,
        _ => CandidateState::Preserved,
    };
    let action = match journal.phase {
        MaintenancePhase::ActivatedWithoutDataMigration if selected_candidate => {
            require_program_only_commit_available(&journal)?;
            if retention::status(&journal).1.as_deref() == Some("maintenance.retention_reconciliation_required") {
                return Err(UNPROVED.into());
            }
            Action::FinishCommit
        }
        MaintenancePhase::ReplacingProgram | MaintenancePhase::Restoring => Action::RestorePrevious,
        MaintenancePhase::RolledBack if !selected_candidate && !slot_exists => Action::FinishRollback,
        _ => return Err(UNPROVED.into()),
    };
    require_plain_control(&system, pending_name, &pending, PENDING_LIMIT)?;
    let mut records = vec![Some(primary), Some(predecessor_journal), Some(candidate_manifest),
        Some(read(&namespace, "owner.json", CONTROL_LIMIT)?.0)];
    for name in ["owner.json", "retention-candidate.json", "retention-intent.json", "retention-result.json",
        "retention-result.next.json", "failed-next-activation.json", "installer-result.json"] {
        // An unexpected or torn result sibling is held, not promoted to proof.
        records.push(read_optional(&session, &session_path, name, CONTROL_LIMIT)?.map(|(record, _)| record));
    }
    let expected_selector_sha256 = match action {
        Action::FinishCommit => Some(digest(&candidate_bytes)),
        _ => active.as_ref().map(|_| digest(original.unwrap_or(&previous_bytes))),
    };
    let rollback_inactive = match action {
        Action::FinishCommit => None,
        _ => retention::review_rollback_inactive(&session_path, &journal)?,
    };
    let directories = [&scope.installation_dir, &scope.data_dir, &namespace, &session, &directory(candidate_dir)?]
        .into_iter().map(p17_recovery::directory_identity).collect::<MaintenanceResult<Vec<_>>>()?;
    Ok((Review { action, candidate_state, phase: journal.phase.clone(), session_id: request.session_id.clone(), journal_path,
        previous_version: previous.version, previous_build_id: previous.build_id.ok_or(UNPROVED)?, candidate_version: candidate.version.clone(),
        candidate_build_id: request.expected_build_id.clone(), descriptor_sha256: descriptor_sha256.to_owned(), pending,
        system: p17_recovery::directory_identity(&system)?, selector: active_bytes.map(|(record, _)| record),
        selector_stage: staged_selector.map(|(record, _)| record),
        expected_selector_sha256, rollback_inactive, records, directories }, journal))
}

fn require_final_selection(scope: &Scope, approved: &Review) -> MaintenanceResult<()> {
    let expected = approved.expected_selector_sha256.as_deref();
    let observed = read_optional(&scope.installation_dir, &scope.installation, activation::ACTIVE_RELEASE_FILE,
        activation::DESCRIPTOR_LIMIT)?.map(|(record, _)| record.sha256);
    if observed.as_deref() != expected
        || exists(&scope.installation.join(activation::ACTIVE_RELEASE_FILE).with_extension("next.json"))? {
        return Err(CHANGED.into());
    }
    Ok(())
}

fn cleanup(scope: &Scope, approved: &Review, request: &MaintenanceRequest) -> MaintenanceResult<()> {
    if request.journal_path() != approved.journal_path || request.installation_root() != scope.installation
        || request.data_root != scope.data || request.session_id != approved.session_id
        || request.expected_build_id != approved.candidate_build_id {
        return Err(CHANGED.into());
    }
    require_final_selection(scope, approved)?;
    let pending_path = scope.data.join(PENDING_FILE);
    let name = pending_path.file_name().and_then(OsStr::to_str).ok_or(CHANGED)?;
    let system = scope.data_dir.open_directory(OsStr::new("system")).map_err(|_| CHANGED)?;
    if exists(&pending_path.with_extension("next.json"))? || p17_recovery::directory_identity(&system)? != approved.system
        || read(&system, name, PENDING_LIMIT)?.0 != approved.pending {
        return Err(CHANGED.into());
    }
    require_plain_control(&system, name, &approved.pending, PENDING_LIMIT)?;
    system.remove_owned_child(OsStr::new(name), approved.pending.snapshot)
        .map_err(|_| "installer.recovery_pending_cleanup_failed".into())
}

pub(crate) fn execute(scope: &Scope, candidate: &PortableRelease, descriptor_sha256: &str,
    approved: &Review, timeout: Duration) -> MaintenanceResult<MaintenanceJournal> {
    let _cold = ColdLease::wait_for_selected_program(&scope.installation, &scope.data, timeout)?;
    let (current, mut journal) = inspect(scope, candidate, descriptor_sha256)?;
    if &current != approved { return Err(CHANGED.into()); }
    let cleanup = |request: &MaintenanceRequest| cleanup(scope, approved, request);
    let done = match approved.action {
        Action::FinishCommit => complete_program_only_update_cold(journal, None, cleanup)?,
        Action::RestorePrevious | Action::FinishRollback => {
            let path = &approved.journal_path;
            let inventory = verify_snapshot(path.parent().ok_or(UNPROVED)?, &journal)?;
            verify_unchanged_data_against(&scope.data, &inventory, true)?;
            let stage = approved.selector_stage.as_ref().map(|record| (record.snapshot, record.sha256.as_str()));
            retention::rollback(path, &mut journal, inventory.data_scope, retention::RollbackSelectorStage::Reviewed(stage), cleanup)?.ok_or(UNPROVED)?
        }
    };
    let expected_phase = if approved.action == Action::FinishCommit { MaintenancePhase::ActivatedWithoutDataMigration }
        else { MaintenancePhase::RolledBack };
    if done.phase != expected_phase || done.request.journal_path() != approved.journal_path
        || exists(&scope.data.join(PENDING_FILE))? {
        return Err("installer.recovery_outcome_uncertain".into());
    }
    require_final_selection(scope, approved)?;
    let session = directory(approved.journal_path.parent().ok_or(UNPROVED)?)?;
    let (_, primary) = read(&session, JOURNAL_FILE, JOURNAL_LIMIT)?;
    if primary != serde_json::to_vec_pretty(&done).map_err(|_| UNPROVED)? {
        return Err("installer.recovery_outcome_uncertain".into());
    }
    Ok(done)
}
