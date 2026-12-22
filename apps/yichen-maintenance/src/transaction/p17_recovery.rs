use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;

use yichen_file_native::{NativeDirectory, NativeFile, NativePrivateDirectory, ObjectIdentity, ObjectSnapshot,
    WindowsApiEvidence, WindowsCapacityNamespace, WindowsSourceProvider};

use super::*;
use crate::data_scope::{BackupDataScope, RetainedWebviewMembers};

const RECOVERY_DIR: &str = "p17-recovery";
const LOCAL_024_RECOVERY_DIR: &str = "local-023-to-024-recovery";
const LOCAL_024_HELPER: &str = "yichen-updater.exe";
const PREPARED: &str = "preserved.json";
const STAGED: &str = "restore-stage.json";
const RESTORING: &str = "restoring-data.json";
const RESTORED: &str = "restored.json";
const FAILED_DATA: &str = "failed-data";
const FAILED_INVENTORY: &str = "failed-data-inventory.json";
const FAILED_ACTIVATION: &str = "failed-active-release.json";
const RECOVERY_OPERATION: &str = "restore_p17_pre_bootstrap_snapshot";
const LOCAL_024_OPERATION: &str = "restore_local_023_to_024_pre_upgrade_snapshot";
const INVENTORY_LIMIT: u64 = 128 * 1024 * 1024;
const READ_ONLY_ATTRIBUTE: u32 = 1;

#[derive(Clone, Copy, PartialEq, Eq)]
enum RecoveryKind { P17, Local023To024 }

impl RecoveryKind {
    fn directory(self) -> &'static str {
        match self { Self::P17 => RECOVERY_DIR, Self::Local023To024 => LOCAL_024_RECOVERY_DIR }
    }
    fn operation(self) -> &'static str {
        match self { Self::P17 => RECOVERY_OPERATION, Self::Local023To024 => LOCAL_024_OPERATION }
    }
    fn stage_prefix(self) -> &'static str {
        match self { Self::P17 => "p17-recovery-stage-", Self::Local023To024 => "local-023-to-024-stage-" }
    }
    fn transition(self) -> ProgramOnlyTransition {
        match self {
            Self::P17 => ProgramOnlyTransition::ReviewedP17DeferredServerMigration,
            Self::Local023To024 => ProgramOnlyTransition::ReviewedLocal023To024,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DataInventory {
    files: Vec<ReleaseFile>,
    directories: Vec<String>,
    live_members: BTreeMap<String, LiveMember>,
    #[serde(default, skip_serializing_if = "RetainedWebviewMembers::is_empty")]
    retained_webview: RetainedWebviewMembers,
}

#[derive(PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LiveMember {
    object: DirectoryIdentity,
    length: u64,
    written: i64,
    changed: i64,
    attributes: u32,
    directory_dacl: Option<[u8; 32]>,
}

struct RetainedAnchor { directory: NativeDirectory, live_member: LiveMember }
type RetainedAnchors = BTreeMap<String, RetainedAnchor>;

#[derive(Default)]
struct RecoveryAnchors { directories: RetainedAnchors, registrations: BTreeSet<String> }

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RecoveryGuard { schema_version: u32, operation: String, journal_sha256: String, preserved_sha256: String }

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RestoreStage { guard: RecoveryGuard, directory: DirectoryIdentity, system: DirectoryIdentity }

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PreservedState {
    schema_version: u32,
    source_session_id: String,
    source_journal_sha256: String,
    failed_activation_sha256: String,
    failed_inventory_sha256: String,
    failed_dacl_sha256: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum RecoveryCheckpoint {
    FailedScenePreserved,
    GuardPublished,
    DataCleared,
    DataRestoreStarted,
    DataRestored,
    ActivationPublished,
    ReceiptPublished,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ColdRestoreReceipt {
    schema_version: u32,
    operation: String,
    source_journal: PathBuf,
    source_journal_sha256: String,
    source_session_id: String,
    preserved_state_sha256: String,
    failed_resource_root: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    failed_data_root: Option<PathBuf>,
    restored_resource_root: PathBuf,
    restored_build_id: String,
    restored_inventory_sha256: String,
    #[serde(default, skip_serializing_if = "BackupDataScope::is_full")]
    data_scope: BackupDataScope,
    original_activation_was_present: bool,
    application_started: bool,
    authenticated_owner_readback_performed: bool,
}

pub type P17RecoveryReceipt = ColdRestoreReceipt;
pub type Local023To024RecoveryReceipt = ColdRestoreReceipt;

fn sha256(bytes: &[u8]) -> String { format!("{:x}", Sha256::digest(bytes)) }

fn present(path: &Path) -> MaintenanceResult<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err("maintenance.p17_recovery_path_unavailable".into()),
    }
}

pub(super) fn read(path: &Path, limit: u64) -> MaintenanceResult<Vec<u8>> {
    let directory = open_directory(path.parent().ok_or("maintenance.p17_recovery_record_invalid")?)?;
    let mut file = directory.open_file(path.file_name().ok_or("maintenance.p17_recovery_record_invalid")?, false)
        .map_err(|_| "maintenance.p17_recovery_record_unreadable")?;
    read_pinned(&mut file, limit)
}

pub(super) fn read_pinned(file: &mut NativeFile, limit: u64) -> MaintenanceResult<Vec<u8>> {
    let snapshot = file.snapshot().map_err(|_| "maintenance.p17_recovery_record_unreadable")?;
    if snapshot.length == 0 || snapshot.length > limit { return Err("maintenance.p17_recovery_record_invalid".into()); }
    let mut bytes = Vec::new();
    while (bytes.len() as u64) < snapshot.length {
        let offset = bytes.len() as u64;
        bytes.extend(file.read_range(snapshot, offset, (snapshot.length - offset).min(1024 * 1024) as u32)
            .map_err(|_| "maintenance.p17_recovery_record_unreadable")?);
    }
    Ok(bytes)
}

fn parse<T: for<'de> Deserialize<'de>>(bytes: &[u8]) -> MaintenanceResult<T> {
    serde_json::from_slice(bytes).map_err(|_| "maintenance.p17_recovery_record_invalid".into())
}

fn open_directory(path: &Path) -> MaintenanceResult<NativeDirectory> {
    if tree::canonical_root(path)? != path { return Err("maintenance.p17_recovery_directory_alias".into()); }
    NativeDirectory::open_trusted(path).map_err(|_| "maintenance.p17_recovery_directory_unproved".into())
}

pub(super) fn directory_identity(directory: &NativeDirectory) -> MaintenanceResult<DirectoryIdentity> {
    let snapshot = directory.snapshot().map_err(|_| "maintenance.p17_recovery_directory_unproved")?;
    if !snapshot.directory { return Err("maintenance.p17_recovery_directory_unproved".into()); }
    object_identity(snapshot)
}

fn object_identity(snapshot: ObjectSnapshot) -> MaintenanceResult<DirectoryIdentity> {
    let (volume, file_id) = snapshot.identity.id128_parts().ok_or("maintenance.p17_recovery_member_unproved")?;
    if snapshot.creation_time <= 0 { return Err("maintenance.p17_recovery_member_unproved".into()); }
    Ok(DirectoryIdentity { volume, file_id, created: snapshot.creation_time })
}

fn root_dacl(root: &Path) -> MaintenanceResult<String> {
    let (Some(parent), Some(name)) = (root.parent(), root.file_name()) else { return Err("maintenance.p17_recovery_directory_unproved".into()); };
    let parent = NativeDirectory::open_trusted(parent).map_err(|_| "maintenance.p17_recovery_directory_unproved")?;
    let security = parent.capture_child_copy_security(name, true).map_err(|_| "maintenance.p17_recovery_dacl_unproved")?;
    Ok(sha256(&security.dacl_fingerprint()))
}

fn identity_selection(root: &Path, logical_data: &Path) -> MaintenanceResult<String> {
    #[derive(Deserialize)]
    struct Selection { registry_version: u16, default_person_id: String, identities: Vec<Identity> }
    #[derive(Deserialize)]
    struct Identity { person_id: String, package_path: PathBuf }
    let identities = root.join("identities");
    tree::safe_directory(&identities)?;
    let selection: Selection = parse(&read(&identities.join("catalog.json"), 1024 * 1024)?)?;
    if selection.registry_version != 1 || selection.identities.len() > 64 {
        return Err("maintenance.p17_recovery_identity_unproved".into());
    }
    let mut people = BTreeMap::new();
    for identity in &selection.identities {
        if !lower_hex(&identity.person_id, 64) || people.contains_key(identity.person_id.as_str()) {
            return Err("maintenance.p17_recovery_identity_unproved".into());
        }
        let relative = Path::new("identities").join(&identity.person_id);
        if identity.package_path != logical_data.join(&relative).join("formal.yid") {
            return Err("maintenance.p17_recovery_identity_unproved".into());
        }
        let directory = root.join(relative);
        // Bind the src05 owner, local workspace and device to the same data
        // authority without loading any OS secret or decrypting the package.
        let evidence = [sha256(&read(&directory.join("formal.yid"), 1024 * 1024)?),
            sha256(&read(&directory.join("profile.json"), 65_536)?),
            sha256(&read(&directory.join("current.ydevice"), 65_536)?)];
        people.insert(identity.person_id.as_str(), evidence);
    }
    if !people.contains_key(selection.default_person_id.as_str()) {
        return Err("maintenance.p17_recovery_identity_unproved".into());
    }
    Ok(sha256(&serde_json::to_vec(&(selection.default_person_id, people)).map_err(|_| "maintenance.p17_recovery_identity_unproved")?))
}

fn private_owner(parent: &NativeDirectory, name: &str, expected: &DirectoryIdentity) -> MaintenanceResult<NativePrivateDirectory> {
    let identity = ObjectIdentity::WindowsFileId128 { volume: expected.volume, file_id: expected.file_id };
    let private = parent.open_private_directory(OsStr::new(name), identity)
        .map_err(|_| "maintenance.p17_recovery_owner_unproved")?;
    let snapshot = private.snapshot().map_err(|_| "maintenance.p17_recovery_owner_unproved")?;
    if object_identity(snapshot)? != *expected { return Err("maintenance.p17_recovery_owner_unproved".into()); }
    Ok(private)
}

pub(super) fn unused_recovery_owner(session: &Path, binding: &P17BootstrapBinding) -> MaintenanceResult<ObjectSnapshot> {
    let parent = open_directory(session)?;
    let owner = private_owner(&parent, RECOVERY_DIR, &binding.recovery_owner)?;
    if fs::read_dir(session.join(RECOVERY_DIR)).map_err(|_| "maintenance.p17_recovery_owner_unproved")?.next().is_some() {
        return Err("maintenance.retention_prior_recovery_material_requires_preservation".into());
    }
    owner.snapshot().map_err(|_| "maintenance.p17_recovery_owner_unproved".into())
}

pub(super) fn create_binding(request: &MaintenanceRequest, session: &Path, program_evidence: &Path, candidate: &PortableRelease,
    old_data_members_dacl_sha256: String, original_activation: Option<&[u8]>) -> MaintenanceResult<P17BootstrapBinding> {
    let backup = open_directory(session)?;
    let private = backup.create_private_directory(RECOVERY_DIR).map_err(|_| "maintenance.p17_recovery_owner_unproved")?;
    let snapshot = private.snapshot().map_err(|_| "maintenance.p17_recovery_owner_unproved")?;
    capture_binding(request, session, program_evidence, candidate, old_data_members_dacl_sha256, original_activation, object_identity(snapshot)?)
}

fn capture_binding(request: &MaintenanceRequest, session: &Path, program_evidence: &Path, candidate: &PortableRelease,
    old_data_members_dacl_sha256: String, original_activation: Option<&[u8]>, recovery_owner: DirectoryIdentity) -> MaintenanceResult<P17BootstrapBinding> {
    let backup_data = session.join("old-data");
    let data = &request.data_root;
    let live_data = open_directory(data)?;
    let backup = open_directory(session)?;
    let _private = private_owner(&backup, RECOVERY_DIR, &recovery_owner)?;
    require_ntfs_data(&live_data)?;
    local_space(&live_data)?;
    local_space(&backup)?;
    let identity_selection_sha256 = identity_selection(data, data)?;
    if postgres_major(data)? != Some(17) || identity_selection(&backup_data, data)? != identity_selection_sha256 {
        return Err("maintenance.p17_recovery_identity_unproved".into());
    }
    Ok(P17BootstrapBinding {
        installation: directory_identity(&open_directory(request.installation_root())?)?,
        data_root: directory_identity(&live_data)?,
        backup_session: directory_identity(&backup)?,
        old_data: directory_identity(&open_directory(&backup_data)?)?,
        old_program: directory_identity(&open_directory(program_evidence)?)?,
        recovery_owner,
        old_data_members_dacl_sha256,
        live_data_root_dacl_sha256: root_dacl(data)?,
        identity_selection_sha256,
        candidate_manifest_sha256: candidate.manifest_sha256().ok_or("maintenance.p17_recovery_manifest_unproved")?.into(),
        original_activation_json: original_activation.map(|bytes| std::str::from_utf8(bytes).map(str::to_owned)).transpose()
            .map_err(|_| "maintenance.activation_invalid")?,
    })
}

fn require_ntfs_data(directory: &NativeDirectory) -> MaintenanceResult<()> {
    let data_volume = directory.continuity_evidence().map_err(|_| "maintenance.p17_recovery_requires_local_ntfs_data")?;
    if !matches!(data_volume.profile.provider, WindowsSourceProvider::LocalKernelVolume)
        || !matches!(data_volume.profile.volume, WindowsApiEvidence::Available(volume)
            if volume.filesystem_name.to_string_lossy().eq_ignore_ascii_case("NTFS")) {
        return Err("maintenance.p17_recovery_requires_local_ntfs_data".into());
    }
    Ok(())
}

pub(super) fn validate_restore_names(inventory: &BackupInventory) -> MaintenanceResult<()> {
    validate_restore_names_for(RecoveryKind::P17, inventory)
}

fn validate_restore_names_for(kind: RecoveryKind, inventory: &BackupInventory) -> MaintenanceResult<()> {
    let stage = format!("system/{}", kind.stage_prefix());
    for relative in inventory.data.iter().map(|file| file.path.as_str()).chain(inventory.data_directories.iter().map(String::as_str)) {
        let name = relative.strip_prefix("system/").unwrap_or(relative);
        if !name.contains('/') {
            yichen_file_native::validate_new_name(name).map_err(|_| "maintenance.p17_recovery_name_unproved")?;
        }
        if relative.starts_with(&stage) { return Err("maintenance.p17_recovery_stage_changed".into()); }
    }
    Ok(())
}

fn local_024_binding(journal: &MaintenanceJournal) -> MaintenanceResult<(&retention::RecoveryPointV2, &Local023To024Binding)> {
    let point = journal.recovery_point.as_ref().ok_or("maintenance.local_023_to_024_recovery_evidence_missing")?;
    let binding = point.local_023_to_024.as_ref().ok_or("maintenance.local_023_to_024_recovery_evidence_missing")?;
    Ok((point, binding))
}

fn local_024_scope(inventory: &BackupInventory) -> MaintenanceResult<()> {
    if inventory.data_scope != BackupDataScope::IdentityBrowserModuleV2AndComponentWebviewRetainedV1
        || !inventory.program.is_empty() || !inventory.program_directories.is_empty() {
        return Err("maintenance.local_023_to_024_native_cold_backup_required".into());
    }
    Ok(())
}

pub(super) fn local_024_error(error: String) -> String {
    error.replace("maintenance.p17_recovery_", "maintenance.local_023_to_024_recovery_")
}

pub(super) fn require_unused_local_024_recovery(session: &Path, binding: &Local023To024Binding) -> MaintenanceResult<()> {
    let parent = open_directory(session)?;
    let _owner = private_owner(&parent, LOCAL_024_RECOVERY_DIR, &binding.recovery_owner).map_err(local_024_error)?;
    let invalid = "maintenance.retention_prior_recovery_material_requires_preservation";
    let mut entries = fs::read_dir(session.join(LOCAL_024_RECOVERY_DIR)).map_err(|_| invalid)?;
    if !matches!(entries.next(), Some(Ok(entry)) if entry.file_name() == LOCAL_024_HELPER) || entries.next().is_some() {
        return Err(invalid.into());
    }
    Ok(())
}

pub(super) fn create_local_024_binding(request: &MaintenanceRequest, session: &Path, candidate: &PortableRelease,
    inventory: &BackupInventory, old_data_members_dacl_sha256: String) -> MaintenanceResult<Local023To024Binding> {
    const ERROR: &str = "maintenance.local_023_to_024_recovery_helper_unproved";
    local_024_scope(inventory)?;
    validate_restore_names_for(RecoveryKind::Local023To024, inventory)?;
    let data = &request.data_root;
    let live = open_directory(data)?;
    let backup = open_directory(session)?;
    require_ntfs_data(&live)?;
    local_space(&live)?;
    local_space(&backup)?;
    if root_dacl(&data.join("system"))? != root_dacl(&session.join("old-data/system"))? {
        return Err("maintenance.local_023_to_024_recovery_snapshot_binding_changed".into());
    }
    let entry = candidate.program_files.iter().find(|entry| entry.path == crate::manifest::HELPER_PATH).ok_or(ERROR)?;
    let (source, name) = data_parent(&open_directory(&request.candidate_root)?, &entry.path)?;
    let (mut helper, stamp) = observe_live_file(&source, name)?;
    if stamp.length != entry.size_bytes || stamp.length == 0 { return Err(ERROR.into()); }
    let private = backup.create_private_directory(LOCAL_024_RECOVERY_DIR).map_err(|_| ERROR)?;
    let recovery = open_directory(&session.join(LOCAL_024_RECOVERY_DIR))?;
    let mut copy = recovery.create_file(LOCAL_024_HELPER).map_err(|_| ERROR)?;
    let mut digest = Sha256::new();
    let mut offset = 0;
    while offset < stamp.length {
        let count = (stamp.length - offset).min(1024 * 1024) as u32;
        let bytes = helper.read_range(stamp, offset, count).map_err(|_| ERROR)?;
        digest.update(&bytes);
        copy.write_range(offset, &bytes).map_err(|_| ERROR)?;
        offset += u64::from(count);
    }
    copy.sync().map_err(|_| ERROR)?;
    drop(copy);
    if format!("{:x}", digest.finalize()) != entry.sha256
        || sha256_file(&session.join(LOCAL_024_RECOVERY_DIR).join(LOCAL_024_HELPER))? != entry.sha256 {
        return Err(ERROR.into());
    }
    Ok(Local023To024Binding { schema_version: 1,
        recovery_owner: object_identity(private.snapshot().map_err(|_| ERROR)?)?, old_data_members_dacl_sha256,
        live_data_root_dacl_sha256: root_dacl(data)?, helper_sha256: entry.sha256.clone() })
}

pub(super) fn verify_local_024_binding(journal: &MaintenanceJournal, session: &Path, candidate: &PortableRelease,
    inventory: &BackupInventory) -> MaintenanceResult<()> {
    let (point, binding) = local_024_binding(journal)?;
    local_024_scope(inventory)?;
    let backup = open_directory(session)?;
    let _owner = private_owner(&backup, LOCAL_024_RECOVERY_DIR, &binding.recovery_owner)?;
    let data = &journal.request.data_root;
    require_ntfs_data(&open_directory(data)?)?;
    let previous_data = session.join("old-data");
    let scope = inventory.data_scope;
    if point.builtin_model_move.is_some() || root_dacl(data)? != binding.live_data_root_dacl_sha256
        || root_dacl(&data.join("system"))? != root_dacl(&previous_data.join("system"))?
        || tree::p17_data_dacl_sha256(&previous_data, &tree::snapshot_data_inventory(&previous_data, scope)?)?
            != binding.old_data_members_dacl_sha256
    {
        return Err("maintenance.local_023_to_024_recovery_snapshot_binding_changed".into());
    }
    let helper = candidate.program_files.iter().find(|entry| entry.path == crate::manifest::HELPER_PATH)
        .ok_or("maintenance.local_023_to_024_recovery_helper_unproved")?;
    let (mut copy, stamp) = observe_live_file(&open_directory(&session.join(LOCAL_024_RECOVERY_DIR))?, OsStr::new(LOCAL_024_HELPER))?;
    if helper.sha256 != binding.helper_sha256 || stamp.length != helper.size_bytes || hash_member(&mut copy, stamp)? != helper.sha256 {
        return Err("maintenance.local_023_to_024_recovery_helper_unproved".into());
    }
    Ok(())
}

pub(super) fn verify_cold_binding(request: &MaintenanceRequest, session: &Path, program_evidence: &Path, candidate: &PortableRelease,
    receipt: &ActivationReceipt, scope: BackupDataScope, expected: &P17BootstrapBinding) -> MaintenanceResult<()> {
    original_activation(expected, &receipt.previous)?;
    let installation = request.installation_root();
    let candidate_bytes = serde_json::to_vec_pretty(&receipt.candidate).map_err(|_| "maintenance.activation_invalid")?;
    if activation::read_active_record_for_data(installation, &request.data_root)? != Some((receipt.candidate.clone(), candidate_bytes))
        || present(&installation.join(activation::ACTIVE_RELEASE_FILE).with_extension("next.json"))? {
        return Err("maintenance.p17_recovery_active_release_changed".into());
    }
    let backup = session.join("old-data");
    let dacl = tree::p17_data_dacl_sha256(&backup, &tree::snapshot_data_inventory(&backup, scope)?)?;
    let actual = capture_binding(request, session, program_evidence, candidate, dacl, expected.original_activation_json.as_deref().map(str::as_bytes),
        expected.recovery_owner.clone())?;
    crate::automatic_backup::verify_retained_session(request)?;
    if actual != *expected { return Err("maintenance.p17_recovery_snapshot_binding_changed".into()); }
    Ok(())
}

fn local_space(directory: &NativeDirectory) -> MaintenanceResult<(WindowsCapacityNamespace, u64)> {
    let space = directory.available_to_caller_space().map_err(|_| "maintenance.p17_recovery_space_unproved")?;
    if !matches!(space.namespace, WindowsCapacityNamespace::LocalVolume { .. }) {
        return Err("maintenance.p17_recovery_requires_local_volume".into());
    }
    Ok((space.namespace, space.available_to_caller))
}

fn prove_space(data: &NativeDirectory, backup: &NativeDirectory, old: &[ReleaseFile], failed: &tree::TreeInventory) -> MaintenanceResult<()> {
    let overflow = "maintenance.space_budget_overflow";
    let old_bytes = old.iter().try_fold(0u64, |n, f| n.checked_add(f.size_bytes)).ok_or(overflow)?;
    let failed_bytes = failed.files.iter().try_fold(64 * 1024 * 1024u64, |n, f| n.checked_add(f.size_bytes)).ok_or(overflow)?;
    let (data_volume, data_available) = local_space(data)?;
    let (backup_volume, backup_available) = local_space(backup)?;
    let sufficient = if data_volume == backup_volume {
        data_available.min(backup_available) >= old_bytes.checked_add(failed_bytes).ok_or(overflow)?
    } else { data_available >= old_bytes && backup_available >= failed_bytes };
    if !sufficient { return Err("maintenance.insufficient_space_for_p17_recovery".into()); }
    Ok(())
}

fn recovery_inventory(root: &Path, stage: Option<&str>, scope: BackupDataScope)
    -> MaintenanceResult<(tree::TreeInventory, RetainedWebviewMembers)> {
    let (mut actual, retained) = tree::live_data_inventory(root, scope)?;
    if let Some(stage) = stage {
        let prefix = format!("{stage}/");
        actual.files.retain(|file| !file.path.starts_with(&prefix));
        actual.directories.retain(|dir| dir != stage && !dir.starts_with(&prefix));
    }
    Ok((actual, retained))
}

fn verify_data(root: &Path, files: &[ReleaseFile], directories: &[String], with_pending: bool,
    stage: Option<&str>, scope: BackupDataScope, expected_retained: &RetainedWebviewMembers) -> MaintenanceResult<tree::TreeInventory> {
    let (mut actual, retained) = recovery_inventory(root, stage, scope)?;
    if retained != *expected_retained { return Err("maintenance.p17_recovery_retained_webview_changed".into()); }
    if with_pending { actual.files.retain(|file| file.path != PENDING_FILE); }
    if actual.directories != directories || actual.files.len() != files.len() { return Err("maintenance.p17_recovery_data_tree_changed".into()); }
    for (expected, actual) in files.iter().zip(&actual.files) {
        if actual.path != expected.path || actual.size_bytes != expected.size_bytes || sha256_file(&root.join(&actual.path))? != expected.sha256 {
            return Err("maintenance.p17_recovery_data_file_changed".into());
        }
    }
    Ok(actual)
}

fn data_parent<'a>(root: &NativeDirectory, relative: &'a str) -> MaintenanceResult<(NativeDirectory, &'a OsStr)> {
    let mut parent = root.clone();
    let (directories, name) = relative.rsplit_once('/').unwrap_or(("", relative));
    for part in directories.split('/').filter(|part| !part.is_empty()) {
        parent = parent.open_directory(OsStr::new(part)).map_err(|_| "maintenance.p17_recovery_member_unproved")?;
    }
    Ok((parent, OsStr::new(name)))
}

fn live_stamp(snapshot: ObjectSnapshot, directory_dacl: Option<[u8; 32]>) -> MaintenanceResult<LiveMember> {
    Ok(LiveMember { object: object_identity(snapshot)?, length: snapshot.length, written: snapshot.last_write_time,
        changed: snapshot.change_time, attributes: snapshot.attributes, directory_dacl })
}

fn observe_live_directory(parent: &NativeDirectory, name: &OsStr) -> MaintenanceResult<(ObjectSnapshot, LiveMember)> {
    let directory = parent.open_directory(name).map_err(|_| "maintenance.p17_recovery_member_unproved")?;
    observe_open_live_directory(parent, name, &directory)
}

fn observe_open_live_directory(parent: &NativeDirectory, name: &OsStr, directory: &NativeDirectory)
    -> MaintenanceResult<(ObjectSnapshot, LiveMember)> {
    let snapshot = directory.snapshot().map_err(|_| "maintenance.p17_recovery_member_unproved")?;
    let security = parent.capture_child_copy_security(name, true).map_err(|_| "maintenance.p17_recovery_member_unproved")?;
    if directory.snapshot().map_err(|_| "maintenance.p17_recovery_member_unproved")? != snapshot {
        return Err("maintenance.p17_recovery_live_member_changed".into());
    }
    let mut member = live_stamp(snapshot, Some(security.dacl_fingerprint()))?;
    // The guard and removal of owned children change directory times.
    member.length = 0;
    member.written = 0;
    member.changed = 0;
    Ok((snapshot, member))
}

fn retained_ancestors(kind: RecoveryKind, scope: BackupDataScope, retained: &RetainedWebviewMembers)
    -> MaintenanceResult<(BTreeSet<String>, BTreeSet<String>)> {
    if kind == RecoveryKind::P17 { return Ok((scope.retained_ancestors(retained)?, BTreeSet::new())); }
    let error = "maintenance.p17_recovery_retained_webview_anchor_unproved";
    if retained.directories.windows(2).any(|pair| pair[0] >= pair[1]) { return Err(error.into()); }
    let mut browser = RetainedWebviewMembers { directories: Vec::new(), files: retained.files.clone() };
    let mut names = BTreeSet::new();
    let mut registrations = BTreeSet::new();
    for relative in &retained.directories {
        if let Some(leaf) = scope.component_webview_leaf(Path::new(relative)) {
            let profile_root = format!("module-staging/component-realms/managed-v1/{leaf}");
            if *relative != format!("{profile_root}/EBWebView") { return Err(error.into()); }
            names.extend(relative.match_indices('/').map(|(end, _)| relative[..end].to_owned()));
            registrations.insert(format!("module-staging/component-realms/managed-v1/{leaf}.registration-v1.json"));
        } else {
            browser.directories.push(relative.clone());
        }
    }
    names.extend(scope.retained_ancestors(&browser)?);
    Ok((names, registrations))
}

fn qualify_retained_anchors(kind: RecoveryKind, live: &NativeDirectory, backup: &NativeDirectory, inventory: &BackupInventory,
    retained: &RetainedWebviewMembers) -> MaintenanceResult<RecoveryAnchors> {
    let (names, registrations) = retained_ancestors(kind, inventory.data_scope, retained)?;
    if names.is_empty() { return Ok(RecoveryAnchors::default()); }
    let leaf_names: BTreeSet<_> = retained.files.iter().chain(&retained.directories)
        .map(|name| name.to_ascii_lowercase()).collect();
    let error = "maintenance.p17_recovery_retained_webview_anchor_unproved";
    for relative in inventory.data.iter().map(|file| file.path.as_str()).chain(inventory.data_directories.iter().map(String::as_str)) {
        if leaf_names.contains(&relative.to_ascii_lowercase()) { return Err(error.into()); }
        if let Some((parent, name)) = relative.rsplit_once('/') {
            if names.contains(parent) { yichen_file_native::validate_new_name(name).map_err(|_| error)?; }
        }
    }
    let mut anchors = BTreeMap::new();
    for relative in names {
        // An ancestor must already belong to the snapshot and keep its live ACL.
        if inventory.data_directories.binary_search(&relative).is_err() { return Err(error.into()); }
        let (parent, name) = data_parent(live, &relative)?;
        let directory = parent.open_directory(name).map_err(|_| error)?;
        let (_, live_member) = observe_open_live_directory(&parent, name, &directory)?;
        let (old_parent, old_name) = data_parent(backup, &relative)?;
        let old_security = old_parent.capture_child_copy_security(old_name, true).map_err(|_| error)?;
        if live_member.directory_dacl != Some(old_security.dacl_fingerprint()) { return Err(error.into()); }
        anchors.insert(relative, RetainedAnchor { directory, live_member });
    }
    for relative in &registrations {
        // Copying this registration over itself would leave an interruption
        // window in which the retained WebView tree loses its live identity.
        let index = inventory.data.binary_search_by(|file| file.path.cmp(relative)).map_err(|_| error)?;
        let expected = &inventory.data[index];
        let (parent, name) = data_parent(live, relative)?;
        let (mut live_file, stamp) = observe_live_file(&parent, name)?;
        let (old_parent, old_name) = data_parent(backup, relative)?;
        let live_acl = parent.capture_child_copy_security(name, false).map_err(|_| error)?;
        let old_acl = old_parent.capture_child_copy_security(old_name, false).map_err(|_| error)?;
        if stamp.length != expected.size_bytes || hash_member(&mut live_file, stamp)? != expected.sha256
            || live_acl.dacl_fingerprint() != old_acl.dacl_fingerprint() {
            return Err(error.into());
        }
    }
    Ok(RecoveryAnchors { directories: anchors, registrations })
}

fn observe_live_file(parent: &NativeDirectory, name: &OsStr) -> MaintenanceResult<(NativeFile, ObjectSnapshot)> {
    let file = parent.open_file(name, false).map_err(|_| "maintenance.p17_recovery_member_unproved")?;
    let snapshot = file.snapshot().map_err(|_| "maintenance.p17_recovery_member_unproved")?;
    Ok((file, snapshot))
}

fn hash_member(file: &mut NativeFile, snapshot: ObjectSnapshot) -> MaintenanceResult<String> {
    let mut digest = Sha256::new();
    let mut offset = 0u64;
    while offset < snapshot.length {
        let count = (snapshot.length - offset).min(1024 * 1024) as u32;
        digest.update(file.read_range(snapshot, offset, count).map_err(|_| "maintenance.p17_recovery_live_member_changed")?);
        offset += u64::from(count);
    }
    Ok(format!("{:x}", digest.finalize()))
}

fn capture_live_members(data: &Path, root: &NativeDirectory, files: &[ReleaseFile], directories: &[String],
    scope: BackupDataScope, expected_retained: &RetainedWebviewMembers) -> MaintenanceResult<BTreeMap<String, LiveMember>> {
    let (actual, retained) = tree::live_data_inventory(data, scope)?;
    if retained != *expected_retained { return Err("maintenance.p17_recovery_retained_webview_changed".into()); }
    if actual.directories != directories || actual.files.len() != files.len() {
        return Err("maintenance.p17_recovery_data_tree_changed".into());
    }
    let mut members = BTreeMap::new();
    for relative in directories {
        let (parent, name) = data_parent(root, relative)?;
        members.insert(relative.clone(), observe_live_directory(&parent, name)?.1);
    }
    for (expected, actual) in files.iter().zip(actual.files) {
        let (parent, name) = data_parent(root, &actual.path)?;
        let (mut file, snapshot) = observe_live_file(&parent, name)?;
        if actual.path != expected.path || snapshot.length != expected.size_bytes {
            return Err("maintenance.p17_recovery_data_file_changed".into());
        }
        if hash_member(&mut file, snapshot)? != expected.sha256 {
            return Err("maintenance.p17_recovery_data_file_changed".into());
        }
        members.insert(actual.path, live_stamp(snapshot, None)?);
    }
    Ok(members)
}

fn clear_failed_members(data: &Path, root: &NativeDirectory, known: &DataInventory, stage: &str,
    failed_root: &NativeDirectory, failed_proof: &BTreeMap<String, ObjectSnapshot>, scope: BackupDataScope,
    anchors: &RecoveryAnchors) -> MaintenanceResult<()> {
    let (actual, retained) = recovery_inventory(data, Some(stage), scope)?;
    if retained != known.retained_webview { return Err("maintenance.p17_recovery_retained_webview_changed".into()); }
    let mut files = Vec::new();
    let mut directories = Vec::new();
    // Check the complete surviving tree before the first removal. A matching
    // name, size, or even identical bytes do not prove ownership of a replacement.
    for relative in &actual.directories {
        let expected = known.live_members.get(relative).ok_or("maintenance.p17_recovery_unowned_data_entry")?;
        let (parent, name) = data_parent(root, relative)?;
        if observe_live_directory(&parent, name)?.1 != *expected {
            return Err("maintenance.p17_recovery_live_member_changed".into());
        }
        if relative != "system" && !anchors.directories.contains_key(relative) { directories.push((relative, expected)); }
    }
    for entry in &actual.files {
        if entry.path == PENDING_FILE { continue; }
        let expected = known.live_members.get(&entry.path).ok_or("maintenance.p17_recovery_unowned_data_entry")?;
        let (parent, name) = data_parent(root, &entry.path)?;
        let (_, snapshot) = observe_live_file(&parent, name)?;
        if live_stamp(snapshot, None)? != *expected { return Err("maintenance.p17_recovery_live_member_changed".into()); }
        if !anchors.registrations.contains(&entry.path) { files.push((&entry.path, snapshot)); }
    }
    for (relative, before) in files {
        let (backup, backup_name) = data_parent(failed_root, relative)?;
        let (_copy, copy_snapshot) = observe_live_file(&backup, backup_name)?;
        if failed_proof.get(relative.as_str()) != Some(&copy_snapshot) {
            return Err("maintenance.p17_recovery_preservation_changed".into());
        }
        let (parent, name) = data_parent(root, relative)?;
        let expected = if before.attributes & READ_ONLY_ATTRIBUTE != 0 {
            // Pin this exact file and its ancestors during the attribute-only change.
            let (file, snapshot) = observe_live_file(&parent, name)?;
            if snapshot != before { return Err("maintenance.p17_recovery_live_member_changed".into()); }
            let path = data.join(relative);
            let mut permissions = fs::metadata(&path).map_err(|_| "maintenance.p17_recovery_remove_failed")?.permissions();
            permissions.set_readonly(false);
            fs::set_permissions(&path, permissions).map_err(|_| "maintenance.p17_recovery_remove_failed")?;
            let after = file.snapshot().map_err(|_| "maintenance.p17_recovery_remove_failed")?;
            let attributes = before.attributes & !READ_ONLY_ATTRIBUTE;
            let attributes = if attributes == 0 { 0x80 } else { attributes }; // FILE_ATTRIBUTE_NORMAL
            if after != (ObjectSnapshot { attributes, change_time: after.change_time, ..before }) {
                return Err("maintenance.p17_recovery_live_member_changed".into());
            }
            after
        } else { before };
        parent.remove_owned_child(name, expected).map_err(|_| "maintenance.p17_recovery_remove_failed")?;
    }
    directories.sort_by_key(|(path, _)| std::cmp::Reverse(path.matches('/').count()));
    for (relative, expected) in directories {
        let (backup, backup_name) = data_parent(failed_root, relative)?;
        let copy = backup.open_directory(backup_name).map_err(|_| "maintenance.p17_recovery_preservation_changed")?;
        if failed_proof.get(relative.as_str()) != Some(&copy.snapshot().map_err(|_| "maintenance.p17_recovery_preservation_changed")?) {
            return Err("maintenance.p17_recovery_preservation_changed".into());
        }
        let (parent, name) = data_parent(root, relative)?;
        let (actual, member) = observe_live_directory(&parent, name)?;
        if member != *expected { return Err("maintenance.p17_recovery_live_member_changed".into()); }
        parent.remove_owned_recovery_directory(name, actual).map_err(|_| "maintenance.p17_recovery_remove_failed")?;
    }
    Ok(())
}

pub(super) fn create_control(path: &Path, bytes: &[u8]) -> MaintenanceResult<()> {
    use std::io::Write;
    let _parent = open_directory(path.parent().ok_or("maintenance.p17_recovery_record_invalid")?)?;
    let next = path.with_extension("next.json");
    let mut file = fs::OpenOptions::new().write(true).create_new(true).open(&next)
        .map_err(|_| "maintenance.p17_recovery_record_create_failed")?;
    file.write_all(bytes).and_then(|_| file.sync_all()).map_err(|_| "maintenance.p17_recovery_record_write_failed")?;
    drop(file);
    yichen_webview_native::durable_move(&next, path, false).map_err(|_| "maintenance.p17_recovery_record_publish_failed".into())
}

pub(super) fn create_control_json(path: &Path, value: &impl Serialize) -> MaintenanceResult<()> {
    create_control(path, &serde_json::to_vec_pretty(value).map_err(|_| "maintenance.p17_recovery_record_invalid")?)
}

fn preserve_failed(kind: RecoveryKind, data: &Path, root: &NativeDirectory, recovery_root: &NativeDirectory, recovery: &Path,
    journal: &MaintenanceJournal, digest: &str, active: &[u8], scope: BackupDataScope,
    retained_webview: RetainedWebviewMembers) -> MaintenanceResult<()> {
    let error = "maintenance.p17_recovery_exists_inspect_preserved_state";
    for entry in fs::read_dir(recovery).map_err(|_| "maintenance.p17_recovery_preservation_failed")? {
        let name = entry.map_err(|_| error)?.file_name();
        if kind != RecoveryKind::Local023To024 || name != LOCAL_024_HELPER { return Err(error.into()); }
    }
    let private = recovery_root.create_private_copy_directory(FAILED_DATA).map_err(|_| "maintenance.p17_recovery_preservation_failed")?;
    let failed = recovery.join(FAILED_DATA);
    let failed_dacl_sha256 = tree::copy_scoped_cold_data(data, &failed, &private, scope)?;
    let tree::TreeInventory { files, directories } = tree::snapshot_data_inventory(&failed, scope)?;
    let files = hash_inventory_files(&failed, files)?;
    let live_members = capture_live_members(data, root, &files, &directories, scope, &retained_webview)?;
    let inventory = DataInventory { files, directories, live_members, retained_webview };
    create_control_json(&recovery.join(FAILED_INVENTORY), &inventory)?;
    if fs::metadata(recovery.join(FAILED_INVENTORY)).map_err(|_| "maintenance.p17_recovery_preservation_failed")?.len() > INVENTORY_LIMIT {
        return Err("maintenance.p17_recovery_record_invalid".into());
    }
    create_control(&recovery.join(FAILED_ACTIVATION), active)?;
    let preserved = PreservedState { schema_version: 1, source_session_id: journal.request.session_id.clone(), source_journal_sha256: digest.into(),
        failed_activation_sha256: sha256(active), failed_inventory_sha256: sha256_file(&recovery.join(FAILED_INVENTORY))?, failed_dacl_sha256 };
    create_control_json(&recovery.join(PREPARED), &preserved)?;
    Ok(())
}

fn read_preserved(kind: RecoveryKind, recovery: &Path, guard: &RecoveryGuard, journal: &MaintenanceJournal,
    candidate_descriptor: &[u8], scope: BackupDataScope) -> MaintenanceResult<(DataInventory, String)> {
    let bytes = read(&recovery.join(PREPARED), 16 * 1024)?;
    if sha256(&bytes) != guard.preserved_sha256 { return Err("maintenance.p17_recovery_preservation_changed".into()); }
    let state: PreservedState = parse(&bytes)?;
    if state.schema_version != 1 || state.source_session_id != journal.request.session_id || state.source_journal_sha256 != guard.journal_sha256
        || sha256(candidate_descriptor) != state.failed_activation_sha256
        || read(&recovery.join(FAILED_ACTIVATION), activation::DESCRIPTOR_LIMIT)? != candidate_descriptor {
        return Err("maintenance.p17_recovery_preservation_changed".into());
    }
    let bytes = read(&recovery.join(FAILED_INVENTORY), INVENTORY_LIMIT)?;
    if sha256(&bytes) != state.failed_inventory_sha256 { return Err("maintenance.p17_recovery_preservation_changed".into()); }
    let inventory: DataInventory = parse(&bytes)?;
    retained_ancestors(kind, scope, &inventory.retained_webview)?;
    if inventory.live_members.len() != inventory.files.len() + inventory.directories.len()
        || inventory.files.iter().any(|file| !inventory.live_members.contains_key(&file.path))
        || inventory.directories.iter().any(|directory| !inventory.live_members.contains_key(directory)) {
        return Err("maintenance.p17_recovery_preservation_changed".into());
    }
    Ok((inventory, state.failed_dacl_sha256))
}

fn prove_preserved_data(failed: &Path, root: &NativeDirectory, inventory: &DataInventory, expected_dacl: &str,
    logical_data: &Path, identity_digest: Option<&str>, scope: BackupDataScope) -> MaintenanceResult<BTreeMap<String, ObjectSnapshot>> {
    let actual = tree::snapshot_data_inventory(failed, scope)?;
    if actual.directories != inventory.directories || actual.files.len() != inventory.files.len()
        || tree::p17_data_dacl_sha256(failed, &actual)? != expected_dacl
        || identity_digest.map(|expected| identity_selection(failed, logical_data).map(|observed| observed != expected))
            .transpose()?.unwrap_or(false) {
        return Err("maintenance.p17_recovery_preservation_changed".into());
    }
    let mut proved = BTreeMap::new();
    for relative in actual.directories {
        let (parent, name) = data_parent(root, &relative)?;
        let (snapshot, _) = observe_live_directory(&parent, name)?;
        proved.insert(relative, snapshot);
    }
    for (expected, actual) in inventory.files.iter().zip(actual.files) {
        let (parent, name) = data_parent(root, &actual.path)?;
        let (mut file, snapshot) = observe_live_file(&parent, name)?;
        if expected.path != actual.path || expected.size_bytes != snapshot.length || hash_member(&mut file, snapshot)? != expected.sha256 {
            return Err("maintenance.p17_recovery_preservation_changed".into());
        }
        proved.insert(actual.path, snapshot);
    }
    Ok(proved)
}

fn verify_stage(path: &Path, inventory: &BackupInventory, expected_dacl: &str) -> MaintenanceResult<tree::TreeInventory> {
    let scope = if inventory.data_scope.has_opaque_browser_roots() { inventory.data_scope } else { BackupDataScope::Full };
    let actual = verify_data(path, &inventory.data, &inventory.data_directories, false, None,
        scope, &RetainedWebviewMembers::default())?;
    if tree::p17_data_dacl_sha256(path, &actual)? != expected_dacl { return Err("maintenance.p17_recovery_stage_changed".into()); }
    Ok(actual)
}

fn read_stage_owner(system: &NativeDirectory, name: &str, stage_record: &Path, guard: &RecoveryGuard)
    -> MaintenanceResult<(NativeDirectory, RestoreStage)> {
    let proof: RestoreStage = parse(&read(stage_record, 16 * 1024)?)?;
    if proof.guard != *guard { return Err("maintenance.p17_recovery_stage_changed".into()); }
    let stage = system.open_directory(OsStr::new(name)).map_err(|_| "maintenance.p17_recovery_stage_changed")?;
    if directory_identity(&stage)? != proof.directory { return Err("maintenance.p17_recovery_stage_changed".into()); }
    // A receipted legacy stage is only reopened for verification and move;
    // never use it as a DAT destination or retrofit its DACL.
    if stage.verify_private_copy_root().is_err() { private_owner(system, name, &proof.directory)?; }
    Ok((stage, proof))
}

fn move_restored_members(source: &NativeDirectory, target: &NativeDirectory, prefix: &str,
    inventory: &tree::TreeInventory, anchors: &RecoveryAnchors) -> MaintenanceResult<()> {
    fn child<'a>(path: &'a str, prefix: &str) -> Option<&'a str> {
        path.strip_prefix(prefix).filter(|name| !name.is_empty() && !name.contains('/'))
    }
    let failure = |_| "maintenance.p17_recovery_no_replace_publish_failed";
    for name in inventory.directories.iter().filter_map(|dir| child(dir, prefix)).filter(|name| !(prefix.is_empty() && *name == "system")) {
        let child = source.open_directory(OsStr::new(name)).map_err(failure)?;
        let expected = child.snapshot().map_err(failure)?;
        let relative = format!("{prefix}{name}");
        if let Some(anchor) = anchors.directories.get(&relative) {
            move_restored_members(&child, &anchor.directory, &format!("{relative}/"), inventory, anchors)?;
            let empty = child.snapshot().map_err(failure)?;
            if object_identity(empty)? != object_identity(expected)? {
                return Err("maintenance.p17_recovery_stage_changed".into());
            }
            drop(child);
            source.remove_owned_recovery_directory(OsStr::new(name), empty).map_err(failure)?;
        } else {
            drop(child);
            source.move_child_write_through(OsStr::new(name), expected, target, name).map_err(failure)?;
        }
    }
    for name in inventory.files.iter().filter_map(|file| child(&file.path, prefix)) {
        let (child, expected) = observe_live_file(source, OsStr::new(name))?;
        drop(child);
        if anchors.registrations.contains(&format!("{prefix}{name}")) {
            source.remove_owned_child(OsStr::new(name), expected).map_err(failure)?;
        } else {
            source.move_child_write_through(OsStr::new(name), expected, target, name).map_err(failure)?;
        }
    }
    Ok(())
}

fn retire_stage(system: &NativeDirectory, name: &str, stage: &Path, private: NativeDirectory,
    proof: &RestoreStage, scope: BackupDataScope) -> MaintenanceResult<()> {
    let expected = private.snapshot().map_err(|_| "maintenance.p17_recovery_stage_changed")?;
    let root = open_directory(stage)?;
    let contents = tree::snapshot_data_inventory(stage, scope)?;
    if !contents.files.is_empty() || !matches!(contents.directories.as_slice(), [] | [_])
        || contents.directories.first().is_some_and(|name| name != "system") {
        return Err("maintenance.p17_recovery_stage_changed".into());
    }
    if contents.directories.len() == 1 {
        let empty_system = root.open_directory(OsStr::new("system")).map_err(|_| "maintenance.p17_recovery_stage_changed")?;
        let snapshot = empty_system.snapshot().map_err(|_| "maintenance.p17_recovery_stage_changed")?;
        if object_identity(snapshot)? != proof.system { return Err("maintenance.p17_recovery_stage_changed".into()); }
        drop(empty_system);
        root.remove_owned_recovery_directory(OsStr::new("system"), snapshot).map_err(|_| "maintenance.p17_recovery_stage_cleanup_failed")?;
    }
    let current = root.snapshot().map_err(|_| "maintenance.p17_recovery_stage_changed")?;
    if object_identity(current)? != object_identity(expected)? { return Err("maintenance.p17_recovery_stage_changed".into()); }
    drop(root);
    drop(private);
    system.remove_owned_recovery_directory(OsStr::new(name), current).map_err(|_| "maintenance.p17_recovery_stage_cleanup_failed".into())
}

fn matches_guard(path: &Path, guard: &RecoveryGuard) -> MaintenanceResult<()> {
    if parse::<RecoveryGuard>(&read(path, 16 * 1024)?)? != *guard {
        return Err("maintenance.p17_recovery_interlock_changed".into());
    }
    Ok(())
}

fn clear_guard(data: &NativeDirectory, pending: &Path, guard: &RecoveryGuard) -> MaintenanceResult<()> {
    let system = data.open_directory(OsStr::new("system")).map_err(|_| "maintenance.p17_recovery_interlock_changed")?;
    let name = pending.file_name().ok_or("maintenance.p17_recovery_interlock_changed")?;
    let file = system.open_file(name, false).map_err(|_| "maintenance.p17_recovery_interlock_changed")?;
    let expected = file.snapshot().map_err(|_| "maintenance.p17_recovery_interlock_changed")?;
    matches_guard(pending, guard)?;
    drop(file);
    system.remove_owned_child(name, expected).map_err(|_| "maintenance.p17_recovery_interlock_cleanup_failed".into())
}

fn original_activation(binding: &P17BootstrapBinding, previous: &ActiveRelease) -> MaintenanceResult<Vec<u8>> {
    original_activation_bytes(binding.original_activation_json.as_deref(), previous)
}

fn original_activation_bytes(raw: Option<&str>, previous: &ActiveRelease) -> MaintenanceResult<Vec<u8>> {
    if let Some(raw) = raw {
        if activation::decode_descriptor(raw.as_bytes())? != *previous { return Err("maintenance.p17_recovery_original_activation_changed".into()); }
        return Ok(raw.as_bytes().to_vec());
    }
    if previous.active_build_id.is_some() || previous.previous_build_id.is_some() {
        return Err("maintenance.p17_recovery_original_activation_changed".into());
    }
    // A fresh flat base did not have a selector. Keep the failed slot inactive
    // by using the transaction's equivalent, explicitly selected base record.
    serde_json::to_vec_pretty(previous).map_err(|_| "maintenance.activation_invalid".into())
}

pub fn recover_p17_bootstrap(journal_path: &Path, expected_journal_sha256: &str, timeout: Duration) -> MaintenanceResult<P17RecoveryReceipt> {
    recover_with(journal_path, expected_journal_sha256, timeout, PortableRelease::classify_program_only_transition, |_| Ok(()))
}

pub fn recover_local_023_to_024(journal_path: &Path, expected_journal_sha256: &str, timeout: Duration)
    -> MaintenanceResult<Local023To024RecoveryReceipt> {
    recover_local_024_with(journal_path, expected_journal_sha256, timeout,
        crate::manifest::classify_verified_setup_transition, |_| Ok(()))
}

pub(super) fn recover_local_024_with(journal_path: &Path, digest: &str, timeout: Duration,
    classify: impl FnOnce(&PortableRelease, &PortableRelease) -> MaintenanceResult<ProgramOnlyTransition>,
    checkpoint: impl FnMut(RecoveryCheckpoint) -> MaintenanceResult<()>) -> MaintenanceResult<Local023To024RecoveryReceipt> {
    recover_cold(RecoveryKind::Local023To024, journal_path, digest, timeout, classify, checkpoint)
        .map_err(local_024_error)
}

pub(super) fn recover_with(journal_path: &Path, digest: &str, timeout: Duration,
    classify: impl FnOnce(&PortableRelease, &PortableRelease) -> MaintenanceResult<ProgramOnlyTransition>,
    checkpoint: impl FnMut(RecoveryCheckpoint) -> MaintenanceResult<()>) -> MaintenanceResult<P17RecoveryReceipt> {
    recover_cold(RecoveryKind::P17, journal_path, digest, timeout, classify, checkpoint)
}

fn recover_cold(kind: RecoveryKind, journal_path: &Path, digest: &str, timeout: Duration,
    classify: impl FnOnce(&PortableRelease, &PortableRelease) -> MaintenanceResult<ProgramOnlyTransition>,
    mut checkpoint: impl FnMut(RecoveryCheckpoint) -> MaintenanceResult<()>) -> MaintenanceResult<ColdRestoreReceipt> {
    let recovery_error = "maintenance.p17_recovery_not_available";
    if !lower_hex(digest, 64) || journal_path.file_name() != Some(OsStr::new(JOURNAL_FILE)) {
        return Err(recovery_error.into());
    }
    let session = tree::canonical_root(journal_path.parent().ok_or(recovery_error)?)?;
    let path = session.join(JOURNAL_FILE);
    let backup_handle = open_directory(&session)?;
    let mut approved_journal = backup_handle.open_file(OsStr::new(JOURNAL_FILE), false)
        .map_err(|_| "maintenance.p17_recovery_record_unreadable")?;
    let bytes = read_pinned(&mut approved_journal, 2 * 1024 * 1024)?;
    if sha256(&bytes) != digest { return Err("maintenance.p17_recovery_journal_changed".into()); }
    // Do not fall back to a previous journal copy or reinterpret precommit rollback.
    let journal = validate_journal_location(parse(&bytes)?, &session)?;
    if journal.phase != MaintenancePhase::ActivatedWithoutDataMigration { return Err(recovery_error.into()); }
    let transition = kind.transition();
    validate_program_only_receipt(&journal, transition)?;
    let p17 = if kind == RecoveryKind::P17 { Some(journal.p17_bootstrap.as_ref().ok_or(recovery_error)?) } else { None };
    let local_024 = if kind == RecoveryKind::Local023To024 { Some(local_024_binding(&journal)?) } else { None };
    let (recovery_owner, old_dacl, live_dacl, identity_digest, original, candidate_manifest_digest) = match (p17, local_024) {
        (Some(binding), None) => (&binding.recovery_owner, binding.old_data_members_dacl_sha256.as_str(),
            binding.live_data_root_dacl_sha256.as_str(), Some(binding.identity_selection_sha256.as_str()),
            binding.original_activation_json.as_deref(), binding.candidate_manifest_sha256.as_str()),
        (None, Some((point, binding))) => (&binding.recovery_owner, binding.old_data_members_dacl_sha256.as_str(),
            binding.live_data_root_dacl_sha256.as_str(), None, point.original_activation_json(), point.candidate_manifest_sha256.as_str()),
        _ => return Err(recovery_error.into()),
    };
    let activation = journal.activation.as_ref().ok_or(recovery_error)?;
    let request = &journal.request;
    let installation = request.installation_root();
    let data = &request.data_root;
    let backup_data = session.join("old-data");
    let backup_program = retention::program_path(&session, &journal);
    let installation_handle = open_directory(installation)?;
    let data_handle = open_directory(data)?;
    let system = data_handle.open_directory(OsStr::new("system")).map_err(|_| "maintenance.p17_recovery_interlock_changed")?;
    let backup_data_handle = open_directory(&backup_data)?;
    let backup_program_handle = open_directory(&backup_program)?;
    if let Some(binding) = p17 {
        for (actual, expected) in [(&installation_handle, &binding.installation), (&data_handle, &binding.data_root),
            (&backup_handle, &binding.backup_session), (&backup_data_handle, &binding.old_data), (&backup_program_handle, &binding.old_program)] {
            if directory_identity(actual)? != *expected { return Err("maintenance.p17_recovery_directory_changed".into()); }
        }
    }
    let referenced_base = journal.recovery_point.is_some() && backup_program == installation;
    if tree::overlaps(data, &session)? || !referenced_base && tree::overlaps(&backup_data, &backup_program)? {
        return Err("maintenance.p17_recovery_directory_alias".into());
    }
    crate::repair::require_resolved(installation)?;
    let inventory = read_verified_inventory(&session, &journal)?;
    let scope = inventory.data_scope;
    require_browser_backup_scope(scope, transition)?;
    if local_024.is_some() { local_024_scope(&inventory)?; }
    let _cold = ColdLease::wait_scoped_recovery(installation, data, timeout, scope)?;
    crate::repair::require_resolved(installation)?;
    require_ntfs_data(&data_handle)?;
    crate::automatic_backup::verify_retained_session(request)?;
    let previous_bytes = original_activation_bytes(original, &activation.previous)?;
    let candidate_bytes = serde_json::to_vec_pretty(&activation.candidate).map_err(|_| "maintenance.activation_invalid")?;
    let pointer = installation.join(activation::ACTIVE_RELEASE_FILE);
    let pointer_next = pointer.with_extension("next.json");
    let (_, current_bytes) = activation::read_active_record_for_data(installation, data)?.ok_or("maintenance.p17_recovery_active_release_changed")?;
    let pending = data.join(PENDING_FILE);
    if present(&pending.with_extension("next.json"))? { return Err("maintenance.previous_update_unresolved".into()); }
    let recovery = session.join(kind.directory());
    let _recovery_owner = private_owner(&backup_handle, kind.directory(), recovery_owner)?;
    let recovery_root = open_directory(&recovery)?;
    let stage_name = format!("{}{}", kind.stage_prefix(), request.session_id);
    let stage_relative = format!("system/{stage_name}");
    let stage = data.join(&stage_relative);
    let stage_record = recovery.join(STAGED);
    let existing_guard: Option<RecoveryGuard> = if present(&pending)? {
        let guard: RecoveryGuard = parse(&read(&pending, 16 * 1024)?).map_err(|_| "maintenance.previous_update_unresolved")?;
        if guard.schema_version != 1 || guard.operation != kind.operation() || guard.journal_sha256 != digest
            || !lower_hex(&guard.preserved_sha256, 64) { return Err("maintenance.previous_update_unresolved".into()); }
        Some(guard)
    } else { None };
    let restoring = recovery.join(RESTORING);
    let restore_started = present(&restoring)?;
    if present(&restoring.with_extension("next.json"))? {
        return Err("maintenance.p17_recovery_copy_outcome_unproved".into());
    }
    if current_bytes != candidate_bytes && (existing_guard.is_none() || !restore_started || current_bytes != previous_bytes) {
        return Err("maintenance.p17_recovery_active_release_changed".into());
    }
    if present(&pointer_next)? && (existing_guard.is_none() || !restore_started || read(&pointer_next, activation::DESCRIPTOR_LIMIT)? != previous_bytes) {
        return Err("maintenance.unowned_activation_material_requires_preservation".into());
    }
    let failed_root = activation::resource_for(installation, Some(&activation.candidate))?;
    let restored_root = activation::resource_for(installation, Some(&activation.previous))?;
    let failed_slot_handle = open_directory(&failed_root)?;
    let restored_slot_handle = open_directory(&restored_root)?;
    let candidate = PortableRelease::read(&failed_root)?;
    let previous = retention::read_previous(&session, &journal)?;
    let old_slot = PortableRelease::read(&restored_root)?;
    activation::verify_selected_release(&activation.candidate, &candidate)?;
    activation::verify_selected_release(&activation.previous, &previous)?;
    if candidate.manifest_sha256() != Some(candidate_manifest_digest) || !previous.same_manifest(&old_slot)
        || classify(&candidate, &previous)? != transition {
        return Err("maintenance.p17_recovery_manifest_unproved".into());
    }
    verify_snapshot_inventory(&session, &journal, &inventory)?;
    validate_restore_names_for(kind, &inventory)?;
    if let Some((point, _)) = local_024 {
        require_local_024_backup_plan(transition, BackupFormat::DataOnlyV2, &old_slot, &candidate)?;
        retention::verify_candidate(&session, &journal, &failed_root, &candidate)?;
        let bound_manifest = read(&session.join(retention::CANDIDATE_MANIFEST), crate::manifest::MAX_MANIFEST_BYTES)?;
        if sha256(&bound_manifest) != candidate_manifest_digest { return Err("maintenance.p17_recovery_manifest_unproved".into()); }
        old_slot.verify_installed_program_for_update(&restored_root, installation, candidate.has_detached_builtin_models())?;
        if let Some(reference) = point.previous_program_certificate_sha256.as_deref() {
            crate::automatic_backup::qualify_program_reference(request, reference, &restored_root)?;
        }
        crate::automatic_backup::verify_data_snapshot_identity(request)?;
        verify_local_024_binding(&journal, &session, &candidate, &inventory)?;
    } else {
        old_slot.verify_installed_program(&restored_root)?;
    }
    if let Some(expected) = identity_digest {
        if root_dacl(data)? != live_dacl || identity_selection(&backup_data, data)? != expected
        || root_dacl(&data.join("system"))? != root_dacl(&backup_data.join("system"))?
        || tree::p17_data_dacl_sha256(&backup_data, &tree::snapshot_data_inventory(&backup_data, scope)?)? != old_dacl {
            return Err("maintenance.p17_recovery_snapshot_binding_changed".into());
        }
    }

    let (guard, initial_anchors) = if let Some(guard) = existing_guard {
        (guard, None)
    } else {
        if present(&stage)? || present(&stage_record)? || restore_started {
            return Err("maintenance.p17_recovery_stage_changed".into());
        }
        if let Some(expected) = identity_digest {
            if identity_selection(data, data)? != expected { return Err("maintenance.p17_recovery_identity_changed".into()); }
        }
        let (live, retained) = tree::live_data_inventory(data, scope)?;
        let anchors = qualify_retained_anchors(kind, &data_handle, &backup_data_handle, &inventory, &retained)?;
        let prepared = kind == RecoveryKind::Local023To024 && present(&recovery.join(PREPARED))?;
        if !prepared {
            prove_space(&data_handle, &backup_handle, &inventory.data, &live)?;
            preserve_failed(kind, data, &data_handle, &recovery_root, &recovery, &journal, digest, &current_bytes, scope, retained.clone())?;
            checkpoint(RecoveryCheckpoint::FailedScenePreserved)?;
        }
        let guard = RecoveryGuard { schema_version: 1, operation: kind.operation().into(), journal_sha256: digest.into(),
            preserved_sha256: sha256(&read(&recovery.join(PREPARED), 16 * 1024)?) };
        if prepared {
            // The copy is reusable only if all live objects still match the
            // authenticated scene, before introducing a startup interlock.
            let (known, _) = read_preserved(kind, &recovery, &guard, &journal, &candidate_bytes, scope)?;
            if known.retained_webview != retained || capture_live_members(data, &data_handle, &known.files, &known.directories,
                scope, &retained)? != known.live_members {
                return Err("maintenance.p17_recovery_live_member_changed".into());
            }
        }
        activation::require_no_pending(data)?;
        create_control_json(&pending, &guard)?;
        checkpoint(RecoveryCheckpoint::GuardPublished)?;
        (guard, Some(anchors))
    };
    let (known_failed, failed_dacl) = read_preserved(kind, &recovery, &guard, &journal, &candidate_bytes, scope)?;
    let anchors = match initial_anchors {
        Some(anchors) => anchors,
        None => qualify_retained_anchors(kind, &data_handle, &backup_data_handle, &inventory, &known_failed.retained_webview)?,
    };
    if anchors.directories.iter().any(|(path, anchor)| known_failed.live_members.get(path) != Some(&anchor.live_member)) {
        return Err("maintenance.p17_recovery_retained_webview_anchor_unproved".into());
    }
    let failed_path = recovery.join(FAILED_DATA);
    let failed_data = open_directory(&failed_path)?;
    let prove_failed = || prove_preserved_data(&failed_path, &failed_data, &known_failed, &failed_dacl, data, identity_digest, scope);
    if restore_started { matches_guard(&restoring, &guard)?; }
    let verify_restored = |excluded_stage| -> MaintenanceResult<()> {
        let restored = verify_data(data, &inventory.data, &inventory.data_directories, true, excluded_stage, scope,
            &known_failed.retained_webview)?;
        if tree::p17_data_dacl_sha256(data, &restored)? != old_dacl
            || identity_digest.map(|expected| identity_selection(data, data).map(|observed| observed != expected)).transpose()?.unwrap_or(false)
            || root_dacl(data)? != live_dacl {
            return Err("maintenance.p17_recovery_snapshot_binding_changed".into());
        }
        Ok(())
    };
    let receipt = ColdRestoreReceipt { schema_version: 1, operation: kind.operation().into(), source_journal: path,
        source_journal_sha256: digest.into(), source_session_id: request.session_id.clone(), preserved_state_sha256: guard.preserved_sha256.clone(),
        failed_resource_root: failed_root, failed_data_root: local_024.map(|_| failed_path.clone()),
        restored_resource_root: restored_root, restored_build_id: previous.build_id.ok_or(recovery_error)?,
        restored_inventory_sha256: journal.inventory_sha256.clone().ok_or(recovery_error)?, data_scope: scope,
        original_activation_was_present: original.is_some(),
        application_started: false, authenticated_owner_readback_performed: false };
    let result = recovery.join(RESTORED);
    let result_next = result.with_extension("next.json");
    let result_exists = present(&result)?;
    let next_exists = present(&result_next)?;
    if result_exists || next_exists {
        let record = if result_exists { &result } else { &result_next };
        if !restore_started || result_exists && next_exists || current_bytes != previous_bytes || present(&pointer_next)?
            || parse::<P17RecoveryReceipt>(&read(record, 32 * 1024)?)? != receipt {
            return Err("maintenance.p17_recovery_result_changed".into());
        }
        prove_failed()?;
        verify_restored(None)?;
        if next_exists {
            yichen_webview_native::durable_move(&result_next, &result, false)
                .map_err(|_| "maintenance.p17_recovery_result_publish_failed")?;
        }
    } else {
        matches_guard(&pending, &guard)?;
        if restore_started {
            // Once a restore may have written Data, never replay its copy or
            // clear the resulting scene. Only an exact completed copy can proceed.
            prove_failed()?;
            let existing_stage = if present(&stage)? { Some(read_stage_owner(&system, &stage_name, &stage_record, &guard)?) }
                else { None };
            verify_restored(existing_stage.as_ref().map(|_| stage_relative.as_str()))
                .map_err(|error| format!("maintenance.p17_recovery_copy_outcome_unproved:{error}"))?;
            if let Some((private, proof)) = existing_stage { retire_stage(&system, &stage_name, &stage, private, &proof, scope)?; }
        } else {
            let (private, proof) = if present(&stage_record)? {
                read_stage_owner(&system, &stage_name, &stage_record, &guard)?
            } else {
                if present(&stage)? || present(&stage_record.with_extension("next.json"))? {
                    return Err("maintenance.p17_recovery_stage_changed".into());
                }
                let private = system.create_private_copy_directory(&stage_name).map_err(|_| "maintenance.p17_recovery_stage_changed")?;
                let dacl = if scope.has_opaque_browser_roots() { tree::copy_scoped_cold_data(&backup_data, &stage, &private, scope)? }
                    else { tree::copy_cold_data_for_p17(&backup_data, &stage, &private)? };
                if dacl != old_dacl { return Err("maintenance.p17_recovery_stage_changed".into()); }
                let proof = RestoreStage { guard: guard.clone(),
                    directory: directory_identity(private.directory())?,
                    system: directory_identity(&open_directory(&stage.join("system"))?)? };
                create_control_json(&stage_record, &proof)?;
                (private.directory().clone(), proof)
            };
            let staged = verify_stage(&stage, &inventory, old_dacl)?;
            let stage_root = open_directory(&stage)?;
            let stage_system = stage_root.open_directory(OsStr::new("system")).map_err(|_| "maintenance.p17_recovery_stage_changed")?;
            if directory_identity(&stage_system)? != proof.system { return Err("maintenance.p17_recovery_stage_changed".into()); }
            let failed_proof = prove_failed()?;
            matches_guard(&pending, &guard)?;
            clear_failed_members(data, &data_handle, &known_failed, &stage_relative, &failed_data, &failed_proof, scope, &anchors)?;
            checkpoint(RecoveryCheckpoint::DataCleared)?;
            create_control_json(&restoring, &guard)?;
            checkpoint(RecoveryCheckpoint::DataRestoreStarted)?;
            move_restored_members(&stage_root, &data_handle, "", &staged, &anchors)?;
            move_restored_members(&stage_system, &system, "system/", &staged, &anchors)?;
            drop(stage_system);
            drop(stage_root);
            retire_stage(&system, &stage_name, &stage, private, &proof, scope)?;
            verify_restored(None)?;
            checkpoint(RecoveryCheckpoint::DataRestored)?;
        }
        matches_guard(&pending, &guard)?;
        if activation::read_active_record_for_data(installation, data)?.as_ref().map(|(_, bytes)| bytes) != Some(&current_bytes) {
            return Err("maintenance.p17_recovery_active_release_changed".into());
        }
        if present(&pointer_next)? {
            if read(&pointer_next, activation::DESCRIPTOR_LIMIT)? != previous_bytes {
                return Err("maintenance.unowned_activation_material_requires_preservation".into());
            }
            yichen_webview_native::durable_move(&pointer_next, &pointer, true)
                .map_err(|_| "maintenance.p17_recovery_activation_publish_failed")?;
        } else if current_bytes != previous_bytes {
            tree::durable_write_bytes(&pointer, &previous_bytes)?;
        }
        if activation::read_active_record_for_data(installation, data)? != Some((activation.previous.clone(), previous_bytes)) {
            return Err("maintenance.p17_recovery_activation_publish_failed".into());
        }
        checkpoint(RecoveryCheckpoint::ActivationPublished)?;
        create_control_json(&result, &receipt)?;
    }
    failed_slot_handle.snapshot().map_err(|_| "maintenance.p17_recovery_active_release_changed")?;
    restored_slot_handle.snapshot().map_err(|_| "maintenance.p17_recovery_active_release_changed")?;
    if parse::<P17RecoveryReceipt>(&read(&result, 32 * 1024)?)? != receipt {
        return Err("maintenance.p17_recovery_result_changed".into());
    }
    checkpoint(RecoveryCheckpoint::ReceiptPublished)?;
    clear_guard(&data_handle, &pending, &guard)?;
    Ok(receipt)
}
