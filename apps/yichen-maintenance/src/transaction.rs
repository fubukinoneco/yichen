use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use crate::cold::ColdLease;
use crate::manifest::{PortableRelease, ProgramOnlyTransition, ReleaseFile, lower_hex, sha256_file};
use crate::{MaintenanceResult, PENDING_FILE, tree};
use crate::activation::{self, ActiveRelease};

const JOURNAL_FILE: &str = "maintenance-journal.json";
const INVENTORY_FILE: &str = "backup-inventory.json";
const PROGRAM_ONLY_SCOPE: &str = "whole_release_program_only_no_data_migration";
const DEFERRED_EMPTY_MEME_PROGRAM_SCOPE: &str = "whole_release_program_only_deferred_empty_meme_initialization";
const REVIEWED_A08_PROGRAM_SCOPE: &str = "whole_release_program_only_reviewed_a08_catalog_declaration";
const REVIEWED_MANAGED_PROGRAM_SCOPE: &str = "whole_release_program_only_reviewed_managed_state_declaration";
const REVIEWED_SHORT_PROGRAM_SCOPE: &str = "whole_release_program_only_reviewed_a09_short_slots";
const SHORT_JOURNAL: u32 = 3;

mod deferred_memes;
pub(crate) mod handoff;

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
}

#[derive(Clone, Debug, Serialize)]
pub struct MaintenancePreview {
    pub request: MaintenanceRequest, pub current_release: PortableRelease,
    pub candidate_release: PortableRelease, pub postgres_major_version: Option<u32>,
    pub pending: Option<MaintenanceJournal>,
}

#[derive(Serialize, Deserialize)]
struct BackupInventory {
    program: Vec<ReleaseFile>, data: Vec<ReleaseFile>,
    program_directories: Vec<String>, data_directories: Vec<String>,
}
#[derive(Serialize, Deserialize)]
struct PendingUpdate { schema_version: u32, journal: PathBuf, session_id: String, build_id: String }

pub fn new_session_id() -> String {
    format!("{:x}", Sha256::digest(format!("{}:{}", std::process::id(), now_ms()).as_bytes()))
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
    let request = request.normalize()?;
    tree::reject_resource_payload(&request.candidate_root)?;
    let active = activation::verify_resource_scope(request.installation_root(), &request.program_root, &request.data_root)?;
    let current_release = PortableRelease::read(&request.program_root)?;
    let candidate_release = PortableRelease::read(&request.candidate_root)?;
    candidate_release.validate_update_package()?;
    let transition = candidate_release.classify_program_only_transition(&current_release)?;
    if candidate_release.build_id.as_deref() != Some(&request.expected_build_id) {
        return Err("maintenance.selected_build_changed".into());
    }
    validate_activation_plan(&request, active.as_ref(), &current_release, &candidate_release, transition)?;
    let postgres_major_version = postgres_major(&request.data_root)?;
    if postgres_major_version.is_some_and(|major| candidate_release.maintenance.as_ref()
        .is_none_or(|support| support.postgres_major_version != major)) {
        return Err("maintenance.postgres_major_not_supported".into());
    }
    Ok(MaintenancePreview { pending: read_pending(&request.program_root, &request.data_root)?,
        request, current_release, candidate_release, postgres_major_version })
}

fn validate_activation_plan(request: &MaintenanceRequest, active: Option<&ActiveRelease>, current: &PortableRelease,
    candidate: &PortableRelease, transition: ProgramOnlyTransition) -> MaintenanceResult<Option<PortableRelease>> {
    if let Some(active) = active { activation::verify_selected_release(active, current)?; }
    if candidate.startup_protocol() == Some(activation::SHORT_STARTUP_PROTOCOL) {
        activation::inspect_short_slot(request.installation_root(), &request.expected_build_id, active)?;
        if transition == ProgramOnlyTransition::ReviewedA09ShortSlots {
            #[cfg(not(windows))]
            return Err("maintenance.legacy_root_handoff_platform_unsupported".into());
            #[cfg(windows)]
            {
                if active.is_none() && request.data_root != request.installation_root().join("data") {
                    return Err("installer.external_data_locator_required".into());
                }
                return handoff::admit_layout(request.installation_root(), active).map(Some);
            }
        }
    }
    Ok(None)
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
    if let Ok(serde_json::Value::String(stage)) = serde_json::to_value(&updated.phase) {
        crate::installer_upgrade::progress::stage(&stage);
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
    let mut journal = candidates.into_iter().max_by_key(|journal| journal.updated_at_ms)
        .ok_or("maintenance.journal_invalid")?;
    journal.request = journal.request.normalize_scopes(false)?;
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
    Ok(journal)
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

fn hash_snapshot(root: &Path, data: bool) -> MaintenanceResult<Vec<ReleaseFile>> {
    tree::inventory(root, data)?.files.into_iter().map(|entry| {
        Ok(ReleaseFile { sha256: sha256_file(&root.join(&entry.path))?, path: entry.path, size_bytes: entry.size_bytes })
    }).collect()
}

fn verify_snapshot(session: &Path, journal: &MaintenanceJournal) -> MaintenanceResult<()> {
    let path = session.join(INVENTORY_FILE); tree::safe_file(&path)?;
    if fs::metadata(&path).map_err(|_| "maintenance.backup_unreadable")?.len() > 128 * 1024 * 1024
        || journal.inventory_sha256.as_deref() != Some(sha256_file(&path)?.as_str()) {
        return Err("maintenance.backup_inventory_changed".into());
    }
    let inventory: BackupInventory = serde_json::from_slice(&fs::read(path)
        .map_err(|_| "maintenance.backup_unreadable")?).map_err(|_| "maintenance.backup_invalid")?;
    for (name, files, directories, data) in [("old-program", inventory.program, inventory.program_directories, false),
        ("old-data", inventory.data, inventory.data_directories, true)] {
        let root = session.join(name); let actual = tree::inventory(&root, data)?;
        if files.len() != actual.files.len() || directories != actual.directories {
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

pub fn apply_update(request: &MaintenanceRequest, timeout: Duration) -> MaintenanceResult<MaintenanceJournal> {
    apply_update_with(request, timeout, apply_cold)
}

fn apply_update_with(request: &MaintenanceRequest, timeout: Duration,
    apply: impl FnOnce(&Path, &mut MaintenanceJournal, Duration) -> MaintenanceResult<()>) -> MaintenanceResult<MaintenanceJournal> {
    let preview = inspect_request(request)?;
    if preview.pending.is_some() { return Err("maintenance.previous_update_unresolved".into()); }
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
        activation: None, program_only_validation: None, root_handoff: None };
    save_journal(&path, &mut journal, MaintenancePhase::WaitingForColdStop)?;
    if let Err(error) = apply(&path, &mut journal, timeout) {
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

fn apply_cold(path: &Path, journal: &mut MaintenanceJournal, timeout: Duration) -> MaintenanceResult<()> {
    apply_cold_with(path, journal, timeout, inspect_owner_data, inspect_core_dependencies,
        |request| launch_updated_application(request, false))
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
    expected_current_build: &str,
    timeout: Duration) -> MaintenanceResult<MaintenanceJournal> {
    apply_installer_update_with(request, expected, expected_current_build, timeout, inspect_owner_data, inspect_core_dependencies,
        |request| launch_updated_application(request, true))
}

pub(crate) fn apply_installer_update_with(request: &MaintenanceRequest, expected: Option<&ActiveRelease>,
    expected_current_build: &str,
    timeout: Duration,
    inspect: impl FnOnce(&Path, &Path, ProgramOnlyTransition) -> MaintenanceResult<serde_json::Value>,
    dependencies: impl FnOnce(&Path) -> MaintenanceResult<()>,
    launch: impl FnOnce(&MaintenanceRequest) -> MaintenanceResult<()>) -> MaintenanceResult<MaintenanceJournal> {
    apply_update_with(request, timeout, |path, journal, timeout| {
        apply_cold_with(path, journal, timeout, |staged, data, transition| {
            // This callback runs under the existing cold lease, before Data
            // inspection/backup and activation, not under desktop identity.
            if activation::read_active_release(request.installation_root())?.as_ref() != expected
                || PortableRelease::read(&request.program_root)?.build_id.as_deref()
                    != Some(expected_current_build) {
                return Err("installer.upgrade_plan_changed".into());
            }
            if expected.is_none()
                && (request.program_root != request.installation_root()
                    || crate::installer_upgrade::flat_default_data(request.installation_root())? != request.data_root) {
                return Err("installer.upgrade_plan_changed".into());
            }
            if read_pending(request.installation_root(), &request.data_root)?.is_some() {
                return Err("maintenance.previous_update_unresolved".into());
            }
            inspect(staged, data, transition)
        }, dependencies, launch)
    })
}

fn apply_cold_with(path: &Path, journal: &mut MaintenanceJournal, timeout: Duration,
    inspect: impl FnOnce(&Path, &Path, ProgramOnlyTransition) -> MaintenanceResult<serde_json::Value>,
    dependencies: impl FnOnce(&Path) -> MaintenanceResult<()>,
    launch: impl FnOnce(&MaintenanceRequest) -> MaintenanceResult<()>) -> MaintenanceResult<()> {
    apply_cold_with_finalization(path, journal, timeout, inspect, dependencies, remove_pending_update, launch)
}

fn remove_pending_update(request: &MaintenanceRequest) -> MaintenanceResult<()> {
    fs::remove_file(request.data_root.join(PENDING_FILE)).map_err(|_| "maintenance.pending_cleanup_failed".into())
}

fn apply_cold_with_finalization(path: &Path, journal: &mut MaintenanceJournal, timeout: Duration,
    inspect: impl FnOnce(&Path, &Path, ProgramOnlyTransition) -> MaintenanceResult<serde_json::Value>,
    dependencies: impl FnOnce(&Path) -> MaintenanceResult<()>,
    cleanup_pending: impl FnOnce(&MaintenanceRequest) -> MaintenanceResult<()>,
    launch: impl FnOnce(&MaintenanceRequest) -> MaintenanceResult<()>) -> MaintenanceResult<()> {
    apply_cold_with_precommit(path, journal, timeout, inspect, dependencies, |_| Ok(()), cleanup_pending, launch)
}

fn apply_cold_with_precommit(path: &Path, journal: &mut MaintenanceJournal, timeout: Duration,
    inspect: impl FnOnce(&Path, &Path, ProgramOnlyTransition) -> MaintenanceResult<serde_json::Value>,
    dependencies: impl FnOnce(&Path) -> MaintenanceResult<()>,
    before_commit: impl FnOnce(&MaintenanceRequest) -> MaintenanceResult<()>,
    cleanup_pending: impl FnOnce(&MaintenanceRequest) -> MaintenanceResult<()>,
    launch: impl FnOnce(&MaintenanceRequest) -> MaintenanceResult<()>) -> MaintenanceResult<()> {
    let request = journal.request.clone(); let session = path.parent().ok_or("maintenance.session_invalid")?;
    let cold = ColdLease::wait(request.installation_root(), &request.data_root, timeout)?;
    request.normalize()?;
    tree::reject_resource_payload(&request.candidate_root)?;
    save_journal(path, journal, MaintenancePhase::Staging)?;
    let installation = request.installation_root();
    let active = activation::verify_resource_scope(installation, &request.program_root, &request.data_root)?;
    activation::require_no_pending(&request.data_root)?;
    let current = PortableRelease::read(&request.program_root)?;
    current.verify_installed_program(&request.program_root)
        .map_err(|_| "maintenance.program_extensions_require_manual_preservation")?;
    let candidate_manifest = PortableRelease::read(&request.candidate_root)?;
    let transition = candidate_manifest.classify_program_only_transition(&current)?;
    let protocol = candidate_manifest.startup_protocol().ok_or("maintenance.activation_contract_missing")?;
    if (journal.schema_version == SHORT_JOURNAL) != (protocol == activation::SHORT_STARTUP_PROTOCOL) {
        return Err("maintenance.activation_receipt_scope_mismatch".into());
    }
    let old_base = validate_activation_plan(&request, active.as_ref(), &current, &candidate_manifest, transition)?;
    prove_space_budget(&request, old_base.as_ref(), &candidate_manifest)?;
    let staged = session.join("new-program"); fs::create_dir(&staged).map_err(|_| "maintenance.staging_unavailable")?;
    tree::copy_tree(&request.candidate_root, &staged, false)?;
    tree::reject_resource_payload(&request.candidate_root)?;
    let release = PortableRelease::read(&staged)?;
    if release.build_id.as_deref() != Some(&request.expected_build_id) { return Err("maintenance.selected_build_changed".into()); }
    release.verify_program(&staged)?;
    if release.classify_program_only_transition(&current)? != transition {
        return Err("maintenance.selected_build_changed".into());
    }
    dependencies(&staged)?;
    let inspection = inspect(&staged, &request.data_root, transition)?; let supported = inspection["supported"] == true;
    journal.read_only_inspection = Some(inspection); save_journal(path, journal, MaintenancePhase::DataInspected)?;
    if !supported { return Err("maintenance.custom_data_not_preserved".into()); }
    if reviewed_declaration(transition) {
        validate_reviewed_a08_inspection(journal.read_only_inspection.as_ref().ok_or("maintenance.data_inspection_invalid")?)?;
    }
    let meme_evidence = deferred_memes::inspect_evidence(journal.read_only_inspection.as_ref()
        .ok_or("maintenance.data_inspection_invalid")?, transition)?;
    save_journal(path, journal, MaintenancePhase::BackingUp)?;
    for (name, source, data) in [("old-program", &request.program_root, false), ("old-data", &request.data_root, true)] {
        let target = session.join(name); fs::create_dir(&target).map_err(|_| "maintenance.backup_directory_unavailable")?;
        if data { tree::copy_tree(source, &target, true)?; }
        else { tree::copy_payload_tree(source, &target)?; }
    }
    current.verify_previous_program(&session.join("old-program"))?;
    let inventory = BackupInventory { program: hash_snapshot(&session.join("old-program"), false)?,
        data: hash_snapshot(&session.join("old-data"), true)?,
        program_directories: tree::inventory(&session.join("old-program"), false)?.directories,
        data_directories: tree::inventory(&session.join("old-data"), true)?.directories };
    if let Some(evidence) = &meme_evidence {
        evidence.verify_backup(&session.join("old-data"), &inventory)?;
    }
    tree::write_json(&session.join(INVENTORY_FILE), &inventory)?;
    journal.inventory_sha256 = Some(sha256_file(&session.join(INVENTORY_FILE))?);
    let active_record = activation::read_active_record(installation)?;
    if active_record.as_ref().map(|(descriptor, _)| descriptor) != active.as_ref() {
        return Err("maintenance.activation_scope_mismatch".into());
    }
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
    save_journal(path, journal, MaintenancePhase::BackupComplete)?;
    if active.is_none() && old_base.is_none() {
        activation::write_active_release(installation, &journal.activation.as_ref().ok_or("maintenance.activation_receipt_missing")?.previous)?;
    }
    let slot = activation::prepare_release_slot(installation, protocol, &request.expected_build_id)?;
    tree::copy_tree(&staged, &slot, false)?;
    release.verify_program(&slot)?;
    #[cfg(windows)]
    crate::webview2_acl::prepare_managed_runtime(&slot, &release)?;
    #[cfg(windows)]
    if let Some(base) = &old_base {
        journal.root_handoff = Some(handoff::stage(installation, &slot, session, base, &release,
            active_record.as_ref().map(|(_, bytes)| bytes.as_slice()))?);
    }
    let pending_path = request.data_root.join(PENDING_FILE);
    let pending = PendingUpdate { schema_version: 1, journal: path.to_path_buf(),
        session_id: request.session_id.clone(), build_id: request.expected_build_id.clone() };
    if journal.schema_version == SHORT_JOURNAL {
        save_journal(path, journal, MaintenancePhase::ReplacingProgram)?;
        activation::require_no_pending(&request.data_root)?;
        tree::durable_write_json(&pending_path, &pending)?;
    } else {
        tree::atomic_write_json(&pending_path, &pending)?;
        save_journal(path, journal, MaintenancePhase::ReplacingProgram)?;
    }
    #[cfg(windows)]
    if let (Some(base), Some(proof)) = (&old_base, &journal.root_handoff) {
        if activation::read_active_record(installation)? != active_record {
            return Err("maintenance.activation_scope_mismatch".into());
        }
        handoff::publish(installation, &slot, base, &release, proof)?;
    }
    activation::write_active_release(installation, &journal.activation.as_ref().ok_or("maintenance.activation_receipt_missing")?.candidate)?;
    if journal.schema_version == SHORT_JOURNAL {
        let selected = journal.activation.as_ref().ok_or("maintenance.activation_receipt_missing")?;
        if activation::read_active_release(installation)?.as_ref() != Some(&selected.candidate)
            || activation::resource_for(installation, Some(&selected.candidate))? != slot
        {
            return Err("maintenance.activation_scope_mismatch".into());
        }
    }
    verify_unchanged_data(session, journal)?;
    journal.program_only_validation = Some(ProgramOnlyValidation {
        scope: match transition {
            ProgramOnlyTransition::SameContract => PROGRAM_ONLY_SCOPE,
            ProgramOnlyTransition::DeferredEmptyMemeInitialization => DEFERRED_EMPTY_MEME_PROGRAM_SCOPE,
            ProgramOnlyTransition::ReviewedA08CatalogDeclaration => REVIEWED_A08_PROGRAM_SCOPE,
            ProgramOnlyTransition::ReviewedManagedStateDeclaration => REVIEWED_MANAGED_PROGRAM_SCOPE,
            ProgramOnlyTransition::ReviewedA09ShortSlots => REVIEWED_SHORT_PROGRAM_SCOPE,
        }.into(), data_snapshot_unchanged: true,
        owner_contracts_unchanged: transition == ProgramOnlyTransition::SameContract,
        authenticated_owner_readback_performed: false,
    });
    before_commit(&request)?;
    save_journal(path, journal, MaintenancePhase::ActivatedWithoutDataMigration)?;
    cleanup_pending(&request).map_err(|error| format!("maintenance.committed_pending_cleanup_failed:{error}"))?;
    drop(cold);
    launch(&request).map_err(|error| format!("maintenance.committed_launch_failed:{error}"))
}

fn prove_space_budget(request: &MaintenanceRequest, old_base: Option<&PortableRelease>, next: &PortableRelease) -> MaintenanceResult<()> {
    let total = |inventory: tree::TreeInventory| inventory.files.into_iter()
        .try_fold(0u64, |sum, entry| sum.checked_add(entry.size_bytes).ok_or("maintenance.space_budget_overflow"));
    let candidate = total(tree::inventory(&request.candidate_root, false)?)?;
    let program = total(tree::payload_inventory(&request.program_root)?)?;
    let data = total(tree::inventory(&request.data_root, true)?)?;
    // Reserve candidate staging, both full snapshots, a retained failure scene and metadata headroom.
    let extra = |release: &PortableRelease| release.program_files.iter()
        .filter(|entry| entry.path == "yichen.exe" || activation::ROOT_SCRIPTS.contains(&entry.path.as_str()))
        .try_fold(0u64, |sum, entry| sum.checked_add(entry.size_bytes).ok_or("maintenance.space_budget_overflow"));
    let old_entrypoints = old_base.map(extra).transpose()?.unwrap_or(0);
    let new_entrypoints = if old_base.is_some() { extra(next)? } else { 0 };
    let backup = program.checked_add(data).and_then(|bytes| bytes.checked_mul(2))
        .and_then(|bytes| bytes.checked_add(old_entrypoints))
        .and_then(|bytes| bytes.checked_add(candidate)).and_then(|bytes| bytes.checked_add(64 * 1024 * 1024))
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

fn verify_unchanged_data(session: &Path, journal: &MaintenanceJournal) -> MaintenanceResult<()> {
    let inventory: BackupInventory = serde_json::from_slice(&fs::read(session.join(INVENTORY_FILE))
        .map_err(|_| "maintenance.backup_unreadable")?).map_err(|_| "maintenance.backup_invalid")?;
    let data = &journal.request.data_root;
    let actual = tree::inventory(data, true)?;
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
    Ok(())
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
    let mut journal = read_journal(path)?;
    if journal.inventory_sha256.is_none() || matches!(journal.phase, MaintenancePhase::Validated | MaintenancePhase::ActivatedWithoutDataMigration)
        || (journal.phase == MaintenancePhase::RolledBack && journal.schema_version == 1)
        || (journal.phase == MaintenancePhase::RolledBack
            && !journal.request.data_root.join(PENDING_FILE).exists()) {
        return Err("maintenance.rollback_not_available".into());
    }
    let request = journal.request.clone(); let path = request.journal_path();
    let session = path.parent().ok_or("maintenance.session_invalid")?;
    let _cold = ColdLease::wait(request.installation_root(), &request.data_root, timeout)?;
    request.normalize_scopes(false)?; verify_snapshot(session, &journal)?;
    if journal.schema_version == SHORT_JOURNAL {
        return rollback_short_update(&path, &mut journal);
    }
    if journal.schema_version == 2 {
        return rollback_program_only(&path, &mut journal);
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
        save_journal(&path, &mut journal, MaintenancePhase::PreservingFailedState)?;
        for (name, source, data) in [("failed-program", &request.program_root, false), ("failed-data", &request.data_root, true)] {
            let target = session.join(name);
            if target.exists() && !continuing_preservation {
                return Err("maintenance.failed_scene_already_exists_inspect_journal".into());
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
    let mut journal = read_journal(path)?;
    if !matches!(journal.schema_version, 2 | SHORT_JOURNAL) || journal.phase != MaintenancePhase::ActivatedWithoutDataMigration
        || journal.program_only_validation.as_ref().is_none_or(|validation|
            !validation.data_snapshot_unchanged || validation.authenticated_owner_readback_performed) {
        return Err("maintenance.program_only_commit_not_available".into());
    }
    let request = &journal.request;
    let _cold = ColdLease::wait(request.installation_root(), &request.data_root, timeout)?;
    require_owned_pending(&journal)?;
    let receipt = journal.activation.as_ref().ok_or("maintenance.activation_receipt_missing")?;
    if activation::read_active_release(request.installation_root())?.as_ref() != Some(&receipt.candidate) {
        return Err("maintenance.activation_scope_mismatch".into());
    }
    let resource = activation::resource_for(request.installation_root(), Some(&receipt.candidate))?;
    let candidate = PortableRelease::read(&resource)?;
    activation::verify_selected_release(&receipt.candidate, &candidate)?;
    candidate.verify_program(&resource)?;
    let journal_path = request.journal_path();
    let session = journal_path.parent().ok_or("maintenance.session_invalid")?;
    verify_snapshot(session, &journal)?; verify_unchanged_data(session, &journal)?;
    let previous = PortableRelease::read(&session.join("old-program"))?;
    let transition = candidate.classify_program_only_transition(&previous)?;
    validate_program_only_receipt(&journal, transition)?;
    if let Some(base) = handoff_base(&journal, transition)? {
        #[cfg(windows)]
        handoff::verify(request.installation_root(), &base, &candidate,
            journal.root_handoff.as_ref().ok_or("maintenance.activation_receipt_missing")?, true)?;
        #[cfg(not(windows))]
        let _ = base;
    }
    if transition == ProgramOnlyTransition::DeferredEmptyMemeInitialization {
        let inventory: BackupInventory = serde_json::from_slice(&fs::read(session.join(INVENTORY_FILE))
            .map_err(|_| "maintenance.backup_unreadable")?).map_err(|_| "maintenance.backup_invalid")?;
        let evidence = deferred_memes::inspect_evidence(journal.read_only_inspection.as_ref()
            .ok_or("maintenance.empty_meme_inspection_invalid")?, transition)?
            .ok_or("maintenance.empty_meme_inspection_invalid")?;
        evidence.verify_backup(&session.join("old-data"), &inventory)?;
    }
    // Terminal activation is never downgraded. Cleanup only reopens this same committed version.
    fs::remove_file(request.data_root.join(PENDING_FILE)).map_err(|_| "maintenance.pending_cleanup_failed")?;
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
        ProgramOnlyTransition::SameContract => (PROGRAM_ONLY_SCOPE, true),
        ProgramOnlyTransition::DeferredEmptyMemeInitialization => (DEFERRED_EMPTY_MEME_PROGRAM_SCOPE, false),
        ProgramOnlyTransition::ReviewedA08CatalogDeclaration => (REVIEWED_A08_PROGRAM_SCOPE, false),
        ProgramOnlyTransition::ReviewedManagedStateDeclaration => (REVIEWED_MANAGED_PROGRAM_SCOPE, false),
        ProgramOnlyTransition::ReviewedA09ShortSlots => (REVIEWED_SHORT_PROGRAM_SCOPE, false),
    };
    if receipt.scope != scope || receipt.owner_contracts_unchanged != unchanged || !receipt.data_snapshot_unchanged
        || receipt.authenticated_owner_readback_performed {
        return Err("maintenance.program_only_commit_not_available".into());
    }
    if transition == ProgramOnlyTransition::DeferredEmptyMemeInitialization {
        deferred_memes::inspect_evidence(journal.read_only_inspection.as_ref()
            .ok_or("maintenance.empty_meme_inspection_invalid")?, transition)?;
    }
    if reviewed_declaration(transition) {
        validate_reviewed_a08_inspection(journal.read_only_inspection.as_ref().ok_or("maintenance.data_inspection_invalid")?)?;
    }
    Ok(())
}

fn reviewed_declaration(transition: ProgramOnlyTransition) -> bool {
    matches!(transition, ProgramOnlyTransition::ReviewedA08CatalogDeclaration
        | ProgramOnlyTransition::ReviewedManagedStateDeclaration | ProgramOnlyTransition::ReviewedA09ShortSlots)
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

fn rollback_short_update(path: &Path, journal: &mut MaintenanceJournal) -> MaintenanceResult<MaintenanceJournal> {
    require_owned_pending(journal)?;
    let request = journal.request.clone();
    let installation = request.installation_root();
    let session = path.parent().ok_or("maintenance.session_invalid")?;
    let receipt = journal.activation.clone().ok_or("maintenance.activation_receipt_missing")?;
    verify_unchanged_data(session, journal)?;
    let previous = PortableRelease::read(&session.join("old-program"))?;
    let candidate = PortableRelease::read(&session.join("new-program"))?;
    let slot = activation::resource_for(installation, Some(&receipt.candidate))?;
    activation::verify_selected_release(&receipt.candidate, &candidate)?;
    activation::verify_selected_release(&receipt.candidate, &PortableRelease::read(&slot)?)?;
    let transition = candidate.classify_program_only_transition(&previous)?;
    let old_base = handoff_base(journal, transition)?;
    let root_handoff = journal.root_handoff.clone();
    let previous_bytes = match &root_handoff {
        Some(proof) => proof.original_descriptor(session, &receipt.previous)?,
        None => Some(serde_json::to_vec_pretty(&receipt.previous).map_err(|_| "maintenance.activation_invalid")?),
    };
    let active = activation::read_active_record(installation)?;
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
    let restored = activation::read_active_record(installation)?;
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

fn rollback_program_only(path: &Path, journal: &mut MaintenanceJournal) -> MaintenanceResult<MaintenanceJournal> {
    let request = journal.request.clone();
    let session = path.parent().ok_or("maintenance.session_invalid")?;
    let receipt = journal.activation.clone().ok_or("maintenance.activation_receipt_missing")?;
    // No owner is started while pending. Refuse data restoration rather than overwrite any unexpected write.
    verify_unchanged_data(session, journal)?;
    save_journal(path, journal, MaintenancePhase::PreservingFailedState)?;
    let failed = session.join("failed-activation.json");
    if !failed.exists() {
        let active = request.installation_root().join(activation::ACTIVE_RELEASE_FILE);
        if active.exists() {
            tree::safe_file(&active)?;
            fs::copy(&active, session.join("failed-active-release.json"))
                .map_err(|_| "maintenance.failed_activation_preservation_failed")?;
        }
        tree::write_json(&failed, &serde_json::json!({ "active_release": activation::read_active_release(request.installation_root()).ok(),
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
        let inventory = BackupInventory { program: hash_snapshot(&session.join("old-program"), false).expect("program backup"),
            data: hash_snapshot(&session.join("old-data"), true).expect("data backup"),
            program_directories: tree::inventory(&session.join("old-program"), false).expect("directories").directories,
            data_directories: tree::inventory(&session.join("old-data"), true).expect("directories").directories };
        tree::write_json(&session.join(INVENTORY_FILE), &inventory).expect("backup inventory");
        let mut journal = MaintenanceJournal { schema_version: 1, request: request.clone(), phase: MaintenancePhase::ReplacingProgram,
            updated_at_ms: 1, previous_version: "0.1.0".into(), candidate_version: "0.1.0".into(),
            inventory_sha256: Some(sha256_file(&session.join(INVENTORY_FILE)).expect("backup digest")),
            read_only_inspection: None, owner_validation: None, error_code: None, activation: None, program_only_validation: None,
            root_handoff: None };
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
        let inventory = BackupInventory { program: hash_snapshot(&session.join("old-program"), false).expect("program inventory"),
            data: hash_snapshot(&session.join("old-data"), true).expect("data inventory"),
            program_directories: tree::inventory(&session.join("old-program"), false).expect("directories").directories,
            data_directories: tree::inventory(&session.join("old-data"), true).expect("directories").directories };
        tree::write_json(&session.join(INVENTORY_FILE), &inventory).expect("backup descriptor");
        let mut journal = MaintenanceJournal { schema_version: 1, request: request.clone(), phase: MaintenancePhase::ReplacingProgram,
            updated_at_ms: 1, previous_version: "0.1.0".into(), candidate_version: "0.1.0".into(),
            inventory_sha256: Some(sha256_file(&session.join(INVENTORY_FILE)).expect("inventory digest")),
            read_only_inspection: None, owner_validation: None, error_code: None, activation: None, program_only_validation: None,
            root_handoff: None };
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
