use super::*;
use std::{ffi::OsString, sync::Mutex, time::{Duration, Instant}};

use crate::{
    DataWriterLease, MaintenanceJournal, MaintenancePhase, PriorBackupRetirement,
    activation::{self, ActiveRelease},
    installer_upgrade::{InstallerUpgradeOutcome, InstallerUpgradeResult},
    managed::ManagedContext,
    manifest::{PortableRelease, RELEASE_MANIFEST, lower_hex},
    transaction::{self, INVENTORY_FILE, JOURNAL_FILE, SHORT_JOURNAL},
    upgrade_backups::{BackupCatalog, BackupDeletePermit, BackupDeletePreview, BackupDeleteReceipt, BackupProtection, BackupRow},
};

const OLD_DATA: &str = "old-data";
const REMOVAL: &str = "manual-backup-removal";
const INTENT: &str = "intent.json";
const COMPLETED: &str = "completed.json";
const CATALOG_ROW_LIMIT: usize = 512;
const CATALOG_INVENTORY_BUDGET: u64 = 8 * 1024 * 1024;
const CATALOG_CONTROL_BUDGET: u64 = 16 * 1024 * 1024;
const MAX_CHAIN: usize = 32;
const JOURNAL_LIMIT: u64 = 2 * 1024 * 1024;
const MANUAL_RECORD_LIMIT: u64 = 4 * 1024;
// A sealed Windows program alone has over 30,000 members. Bound the combined
// survivor while leaving room for tens of thousands of ordinary Data files.
const SURVIVOR_HANDLE_LIMIT: usize = 98_304;
const CHOICE_TTL: Duration = Duration::from_secs(10 * 60);
const PERMIT_TTL: Duration = Duration::from_secs(2 * 60);
const CHOICE_LIMIT: usize = 64;
const CHANGED: &str = "maintenance.backup_delete_evidence_changed";
const PROTECTED: &str = "maintenance.backup_delete_protected";
const STALE: &str = "maintenance.backup_delete_confirmation_expired";
const INCOMPLETE: &str = "maintenance.backup_delete_incomplete";
const BUSY: &str = "maintenance.backup_delete_busy";
const SURVIVOR_LIMIT: &str = "maintenance.backup_survivor_pin_limit";

static CHOICES: Mutex<Vec<Choice>> = Mutex::new(Vec::new());
static DELETING: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

type Entity = (yichen_file_native::ObjectIdentity, i64);

fn entity(directory: &NativeDirectory) -> MaintenanceResult<Entity> {
    let object = directory.snapshot().map_err(failure)?;
    Ok((object.identity, object.creation_time))
}

struct DeleteGuard(String);

impl DeleteGuard {
    fn acquire(context: &ManagedContext) -> MaintenanceResult<Self> {
        let id = crate::installation_digest(&context.installation_root);
        if !DELETING.lock().map_err(|_| BUSY)?.insert(id.clone()) { return Err(BUSY.into()); }
        Ok(Self(id))
    }
}

impl Drop for DeleteGuard {
    fn drop(&mut self) {
        if let Ok(mut active) = DELETING.lock() { active.remove(&self.0); }
    }
}

struct Scope<'a> {
    context: &'a ManagedContext,
    installation: NativeDirectory,
    data: NativeDirectory,
    namespace: Lease,
    selection: Option<(ActiveRelease, NativeFile)>,
}

impl<'a> Scope<'a> {
    fn open(context: &'a ManagedContext) -> MaintenanceResult<Option<Self>> {
        if tree::canonical_root(&context.installation_root)? != context.installation_root {
            return Err(CHANGED.into());
        }
        if !entry_exists(&context.installation_root.join(DIRECTORY))? { return Ok(None); }
        let installation = NativeDirectory::open_trusted(&context.installation_root).map_err(failure)?;
        let data = NativeDirectory::open_trusted(&context.data_root).map_err(failure)?;
        let namespace = namespace(&context.installation_root, false)?;
        let active_path = context.installation_root.join(activation::ACTIVE_RELEASE_FILE);
        let selection = if entry_exists(&active_path)? {
            let mut file = installation.open_file(OsStr::new(activation::ACTIVE_RELEASE_FILE), false).map_err(failure)?;
            let bytes = read_open_bytes(&mut file, activation::DESCRIPTOR_LIMIT)?.0;
            let active = activation::decode_descriptor(&bytes)?;
            if active.data_root != context.data_root { return Err(CHANGED.into()); }
            activation::validate_descriptor(&context.installation_root, &active)?;
            if activation::resource_for(&context.installation_root, Some(&active))? != context.resource_root
                || active.active_build_id.as_ref().unwrap_or(&active.base_build_id) != &context.build_id {
                return Err(CHANGED.into());
            }
            Some((active, file))
        } else {
            if context.resource_root != context.installation_root || context.data_root != context.installation_root.join("data") {
                return Err(CHANGED.into());
            }
            None
        };
        Ok(Some(Self { context, installation, data, namespace, selection }))
    }

    fn unblocked(&self) -> MaintenanceResult<()> {
        activation::require_no_pending(&self.context.data_root).map_err(|_| PROTECTED)?;
        crate::repair::require_resolved(&self.context.installation_root).map_err(|_| PROTECTED)?;
        if entry_exists(&self.context.installation_root.join(activation::ACTIVE_RELEASE_FILE).with_extension("next.json"))?
            || entry_exists(&self.context.data_root.join(crate::PENDING_FILE).with_extension("next.json"))? {
            return Err(PROTECTED.into());
        }
        Ok(())
    }
}

struct Observation {
    dir: NativeDirectory,
    _owner: NativeFile,
    primary: NativeFile,
    path: PathBuf,
    journal: MaintenanceJournal,
    members: BTreeSet<OsString>,
}

fn charged_read(file: &mut NativeFile, budget: &mut u64, limit: u64) -> MaintenanceResult<Vec<u8>> {
    let size = file.snapshot().map_err(failure)?.length;
    if size > limit { return Err(PROTECTED.into()); }
    *budget = budget.checked_sub(size).ok_or(PROTECTED)?;
    Ok(read_open_bytes(file, size)?.0)
}

impl Observation {
    fn open(scope: &Scope<'_>, id: &str, budget: &mut u64) -> MaintenanceResult<Self> {
        if !lower_hex(id, 64) { return Err(PROTECTED.into()); }
        let name = format!("u-{id}");
        let area = scope.context.installation_root.join(DIRECTORY);
        let path = area.join(&name);
        let dir = scope.namespace.directory.open_directory(OsStr::new(&name)).map_err(failure)?;
        let mut owner = dir.open_file(OsStr::new(MARKER), false).map_err(failure)?;
        let record: Session = serde_json::from_slice(&charged_read(&mut owner, budget, 64 * 1024)?).map_err(failure)?;
        if record.schema_version != 1 || record.request.installation_root() != scope.context.installation_root
            || record.request.backup_root != area || record.request.data_root != scope.context.data_root
            || record.request.session_id != id || !lower_hex(&record.request.expected_build_id, 64)
            || !record.directory.same_entity(&Stamp::of(dir.snapshot().map_err(failure)?)?) {
            return Err(PROTECTED.into());
        }
        let mut primary = dir.open_file(OsStr::new(JOURNAL_FILE), false).map_err(failure)?;
        let bytes = charged_read(&mut primary, budget, JOURNAL_LIMIT)?;
        let journal: MaintenanceJournal = serde_json::from_slice(&bytes).map_err(failure)?;
        // The general journal reader may fall back to an older copy. A
        // destructive management action requires a known primary record.
        let raw: serde_json::Value = serde_json::from_slice(&bytes).map_err(failure)?;
        let known = serde_json::to_value(&journal).map_err(failure)?;
        if journal.request != record.request || raw.as_object().is_none_or(|fields|
            fields.keys().any(|field| known.get(field).is_none())) {
            return Err(PROTECTED.into());
        }
        let (members, more) = dir.list_page(0, 64).map_err(failure)?;
        if more { return Err(PROTECTED.into()); }
        Ok(Self { dir, _owner: owner, primary, path, journal, members: members.into_iter().collect() })
    }

    fn has(&self, name: &str) -> bool { self.members.contains(OsStr::new(name)) }

    fn committed(&self) -> bool {
        self.journal.schema_version == SHORT_JOURNAL && self.journal.phase == MaintenancePhase::ActivatedWithoutDataMigration
            && self.journal.error_code.is_none() && self.journal.inventory_sha256.as_deref().is_some_and(|sha| lower_hex(sha, 64))
            && self.journal.activation.is_some() && self.journal.program_only_validation.as_ref().is_some_and(|v| v.data_snapshot_unchanged)
    }

    fn clean_setup_result(&self, retirement: PriorBackupRetirement) -> MaintenanceResult<bool> {
        // Signed desktop upgrades only write a journal; an archive-bound
        // Setup awaiting its persisted final receipt is not a clean outcome.
        if !self.has("installer-result.json") { return Ok(self.journal.setup_archive_descriptor_sha256.is_none()); }
        let result: InstallerUpgradeResult = serde_json::from_slice(&read_bytes_bounded(&self.dir, "installer-result.json", 64 * 1024)?.0)
            .map_err(failure)?;
        let receipt = self.journal.activation.as_ref().ok_or(PROTECTED)?;
        Ok(result.schema_version == 1 && result.outcome == InstallerUpgradeOutcome::Committed
            && result.phase == Some(MaintenancePhase::ActivatedWithoutDataMigration)
            && result.session_id.as_ref() == Some(&self.journal.request.session_id)
            && result.journal_path.as_ref() == Some(&self.path.join(JOURNAL_FILE))
            && result.retained_result_path.as_ref() == Some(&self.path.join("installer-result.json"))
            && result.current_build_id.as_ref() == Some(receipt.previous.active_build_id.as_ref().unwrap_or(&receipt.previous.base_build_id))
            && result.candidate_build_id.as_ref() == Some(&self.journal.request.expected_build_id)
            && result.active_build_id == receipt.candidate.active_build_id
            && result.error_code.is_none() && result.error.is_none() && result.backup_cleanup_error.is_none()
            && result.result_preservation_error.is_none() && result.result_output_error.is_none()
            && result.prior_backup_retirement_error_code.is_none() && result.prior_backup_retirement_diagnostic.is_none()
            && result.prior_backup_retirement == retirement
            && result.backup_cleanup == "retained" && result.recovery_status == "committed")
    }

    fn clean_retirement(&self) -> Option<PriorBackupRetirement> {
        if !self.committed() { return None; }
        let (retirement, error) = transaction::prior_backup_retirement(&self.journal);
        (error.is_none() && retirement != PriorBackupRetirement::RetainedWarning && self.clean_setup_result(retirement).ok() == Some(true))
            .then_some(retirement)
    }

    fn clean_data_point(&self) -> bool {
        // Only understood payload and control names can participate. The caller
        // must separately prove the recorded retirement outcome is settled.
        self.journal.recovery_point.is_some() && !self.journal.retains_deferred_owner_backup()
            && [OLD_DATA, INVENTORY_FILE, "owned-old-data.json", transaction::retention::CANDIDATE_MANIFEST]
                .into_iter().all(|name| self.has(name))
            && self.members.iter().all(|name| name.to_str().is_some_and(|name| {
                matches!(name, OLD_DATA | INVENTORY_FILE | "owned-old-data.json" | REFERENCE_CERTIFICATE
                    | transaction::retention::CANDIDATE_MANIFEST)
                    || COMPACT_RECORDS.contains(&name)
            }))
    }

    fn compact_only(&self) -> bool {
        self.members.iter().all(|name| name.to_str().is_some_and(|name| COMPACT_RECORDS.contains(&name)))
    }

    fn row(&self, budget: &mut u64, protection: BackupProtection) -> BackupRow {
        let created_at_ms = self.dir.snapshot().ok().and_then(|stamp| {
            const FILETIME_UNIX_EPOCH: i64 = 116_444_736_000_000_000;
            u64::try_from(stamp.creation_time.checked_sub(FILETIME_UNIX_EPOCH)?).ok().map(|ticks| ticks / 10_000)
        });
        let size_bytes = if protection == BackupProtection::AlreadyRemoved { Some(0) } else {
            self.dir.metadata(OsStr::new(INVENTORY_FILE)).ok().filter(|stamp| !stamp.directory && stamp.length <= *budget)
                .and_then(|stamp| {
                    *budget -= stamp.length;
                    let bytes = read_bytes_bounded(&self.dir, INVENTORY_FILE, stamp.length).ok()?.0;
                    transaction::inspect_catalog_inventory(&bytes, &self.journal).ok()
                })
        };
        let version = &self.journal.previous_version;
        let version = (version.len() <= 80 && semver::Version::parse(version).is_ok()).then(|| version.clone());
        BackupRow { backup_id: None, version, created_at_ms, size_bytes, protection }
    }
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct RemovalRecord { schema_version: u32, session_id: String, inventory_sha256: String, logical_bytes: u64 }

fn removal_state(source: &Observation) -> MaintenanceResult<BackupProtection> {
    let stored = source.dir.open_private_copy_directory(OsStr::new(REMOVAL)).map_err(failure)?;
    let (names, more) = stored.directory().list_page(0, 2).map_err(failure)?;
    if more || names.len() != 2 { return Err(INCOMPLETE.into()); }
    let read_record = |name| -> MaintenanceResult<RemovalRecord> {
        let path = OsStr::new(name);
        let (bytes, stamp) = read_bytes_bounded(stored.directory(), name, MANUAL_RECORD_LIMIT)?;
        if stored.directory().verify_private_copy_child(path, false).map_err(failure)? != stamp { return Err(INCOMPLETE.into()); }
        serde_json::from_slice(&bytes).map_err(failure)
    };
    let intent = read_record(INTENT)?;
    let completed = read_record(COMPLETED)?;
    if intent != completed || completed.schema_version != 1 || completed.session_id != source.journal.request.session_id
        || source.journal.inventory_sha256.as_ref() != Some(&completed.inventory_sha256) || source.has(OLD_DATA) {
        return Err(INCOMPLETE.into());
    }
    Ok(BackupProtection::AlreadyRemoved)
}

fn expects_predecessor(view: &Observation, retirement: PriorBackupRetirement) -> Option<&ActiveRelease> {
    let previous = &view.journal.activation.as_ref()?.previous;
    if retirement == PriorBackupRetirement::RetainedProtected || view.journal.retains_deferred_owner_backup()
        || !view.clean_data_point() && !view.compact_only() { return None; }
    previous.active_build_id.as_ref()?;
    Some(previous)
}

fn extends(view: &Observation, expected: &ActiveRelease, newer: Option<&Observation>) -> bool {
    view.journal.recovery_point.is_some() && view.journal.activation.as_ref().is_some_and(|receipt| &receipt.candidate == expected)
        && newer.is_none_or(|next| next.journal.previous_version == view.journal.candidate_version)
}

#[derive(Clone, PartialEq, Eq)]
struct ChoiceBinding {
    source_id: String,
    installation: Entity,
    data: Entity,
    namespace: Entity,
    source: Entity,
    source_journal: ObjectSnapshot,
    selection: ObjectSnapshot,
    ancestry: Vec<(Entity, ObjectSnapshot, PriorBackupRetirement)>,
}

fn bind<'a>(scope: &Scope<'_>, source: &Observation, ancestry: impl IntoIterator<Item = (&'a Observation, PriorBackupRetirement)>)
    -> MaintenanceResult<ChoiceBinding> {
    let (_, selector) = scope.selection.as_ref().ok_or(PROTECTED)?;
    let ancestry = ancestry.into_iter().map(|(view, retirement)| -> MaintenanceResult<_> {
        Ok((entity(&view.dir)?, view.primary.snapshot().map_err(failure)?, retirement))
    }).collect::<MaintenanceResult<_>>()?;
    Ok(ChoiceBinding {
        source_id: source.journal.request.session_id.clone(), installation: entity(&scope.installation)?, data: entity(&scope.data)?,
        namespace: entity(&scope.namespace.directory)?, source: entity(&source.dir)?, source_journal: source.primary.snapshot().map_err(failure)?,
        selection: selector.snapshot().map_err(failure)?, ancestry,
    })
}

struct Choice { id: String, binding: ChoiceBinding, listed_at: Instant }

fn choice_for(binding: ChoiceBinding) -> MaintenanceResult<String> {
    let mut choices = CHOICES.lock().map_err(|_| BUSY)?;
    choices.retain(|choice| choice.listed_at.elapsed() < CHOICE_TTL);
    if let Some(choice) = choices.iter().find(|choice| choice.binding == binding) { return Ok(choice.id.clone()); }
    let bytes = yichen_identity::IdentityCrypto::new().random_identifier::<16>().map_err(failure)?;
    let id: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    if choices.iter().any(|choice| choice.id == id) { return Err(CHANGED.into()); }
    if choices.len() == CHOICE_LIMIT { choices.remove(0); }
    choices.push(Choice { id: id.clone(), binding, listed_at: Instant::now() });
    Ok(id)
}

fn selected(id: &str) -> MaintenanceResult<ChoiceBinding> {
    if !lower_hex(id, 32) { return Err(STALE.into()); }
    CHOICES.lock().map_err(|_| BUSY)?.iter().find(|choice| choice.id == id && choice.listed_at.elapsed() < CHOICE_TTL)
        .map(|choice| choice.binding.clone()).ok_or_else(|| STALE.into())
}

pub(crate) fn list(context: &ManagedContext) -> MaintenanceResult<BackupCatalog> {
    let Some(scope) = Scope::open(context).map_err(|_| "maintenance.backup_catalog_unavailable")?
        else { return Ok(BackupCatalog { rows: Vec::new() }); };
    let (names, more) = scope.namespace.directory.list_page(0, CATALOG_ROW_LIMIT).map_err(failure)?;
    if more { return Err("maintenance.backup_catalog_too_large".into()); }
    let unblocked = scope.unblocked().is_ok();
    let mut control_budget = CATALOG_CONTROL_BUDGET;
    let mut rows = Vec::new();
    let mut observed = BTreeMap::new();
    for name in names.into_iter().filter(|name| name != MARKER) {
        let id = name.to_str().and_then(|value| value.strip_prefix("u-"));
        let Some(source) = id.and_then(|id| Observation::open(&scope, id, &mut control_budget).ok()) else {
            rows.push(BackupRow { backup_id: None, version: None, created_at_ms: None, size_bytes: None, protection: BackupProtection::Unrecognized });
            continue;
        };
        let status = source.clean_retirement();
        observed.insert(source.journal.request.session_id.clone(), (source, status));
    }

    let mut ancestry: Vec<(&Observation, PriorBackupRetirement)> = Vec::new();
    let mut expected = scope.selection.as_ref().map(|(active, _)| active);
    for _ in 0..MAX_CHAIN {
        let Some(selected) = expected else { break; };
        let Some((view, Some(retirement))) = observed.get(&selected.session_id) else { break; };
        if !extends(view, selected, ancestry.last().map(|(ancestor, _)| *ancestor))
            || ancestry.iter().any(|(ancestor, _)| ancestor.journal.request.session_id == selected.session_id) {
            break;
        }
        if ancestry.is_empty() && !view.clean_data_point() { break; }
        ancestry.push((view, *retirement));
        expected = expects_predecessor(view, *retirement);
    }

    let current = scope.selection.as_ref().map(|(active, _)| active.session_id.as_str());
    let mut budget = CATALOG_INVENTORY_BUDGET;
    for (id, (source, status)) in &observed {
        let depth = ancestry.iter().position(|(view, _)| view.journal.request.session_id == *id);
        let retired = depth.is_some_and(|index| index > 0 && ancestry[index - 1].1 == PriorBackupRetirement::Retired)
            && source.compact_only();
        let protection = if !source.committed() { BackupProtection::Incomplete }
            else if source.has(REMOVAL) { removal_state(source).unwrap_or(BackupProtection::RetainedWarning) }
            else if status.is_none() { BackupProtection::RetainedWarning }
            else if Some(id.as_str()) == current { BackupProtection::LatestRecoveryPoint }
            else if retired { BackupProtection::AlreadyRemoved }
            else if !source.journal.ordinary_data_backup() { BackupProtection::SpecialRecoveryPoint }
            else if !source.has(OLD_DATA) { BackupProtection::Unrecognized }
            else if !unblocked { BackupProtection::Incomplete }
            else if !source.clean_data_point() { BackupProtection::Unrecognized }
            else if !depth.is_some_and(|index| index > 0) { BackupProtection::NewerRecoveryUnproved }
            else { BackupProtection::Deletable };
        let mut row = source.row(&mut budget, protection);
        if protection == BackupProtection::Deletable {
            row.backup_id = Some(choice_for(bind(&scope, source, ancestry[..depth.ok_or(PROTECTED)?].iter().copied())?)?);
        }
        rows.push(row);
    }
    rows.sort_by_key(|row| std::cmp::Reverse(row.created_at_ms));
    Ok(BackupCatalog { rows })
}

pub(crate) struct DeletePermit {
    id: String,
    choice: ChoiceBinding,
    evidence: Vec<ObjectSnapshot>,
    bytes: u64,
    previewed_at: Instant,
}

#[derive(Default)]
struct SurvivorFence {
    files: Vec<NativeFile>,
    directories: Vec<(NativeDirectory, ObjectSnapshot)>,
}

impl SurvivorFence {
    fn pin(&mut self, root: NativeDirectory, nodes: &BTreeMap<String, Stamp>) -> MaintenanceResult<()> {
        let top = root.snapshot().map_err(failure)?;
        if !nodes.get("").is_some_and(|stamp| Stamp::of(top).is_ok_and(|actual| stamp.same_entity(&actual))) {
            return Err(CHANGED.into());
        }
        let mut pinned = BTreeMap::from([("", (root, top))]);
        for (path, stamp) in nodes.iter().filter(|(path, _)| !path.is_empty()) {
            let (parent_name, name) = path.rsplit_once('/').unwrap_or(("", path));
            let (parent, _) = pinned.get(parent_name).ok_or(CHANGED)?;
            if stamp.directory {
                let child = parent.open_directory(OsStr::new(name)).map_err(failure)?;
                let observed = child.snapshot().map_err(failure)?;
                if !stamp.same_entity(&Stamp::of(observed)?) { return Err(CHANGED.into()); }
                pinned.insert(path.as_str(), (child, observed));
            } else {
                // `open_file(false)` allows other readers, but denies write
                // and DELETE sharing for the exact, already-certified file.
                let child = parent.open_file(OsStr::new(name), false).map_err(failure)?;
                if !stamp.matches(&Stamp::of(child.snapshot().map_err(failure)?)?) { return Err(CHANGED.into()); }
                self.files.push(child);
            }
        }
        self.directories.extend(pinned.into_values());
        Ok(())
    }

    fn recheck_directories(&self) -> MaintenanceResult<()> {
        for (directory, expected) in &self.directories {
            if directory.snapshot().map_err(failure)? != *expected { return Err(CHANGED.into()); }
        }
        Ok(())
    }
}

struct Reviewed {
    source: Observation,
    _ancestry: Vec<Observation>,
    payload: ApprovedCleanup,
    evidence: Vec<ObjectSnapshot>,
    _pinned: Vec<NativeFile>,
    survivor_fence: SurvivorFence,
    bytes: u64,
}

impl Reviewed {
    fn open(scope: &Scope<'_>, choice: &ChoiceBinding, hash_latest: bool) -> MaintenanceResult<Self> {
        scope.unblocked()?;
        let (active, _) = scope.selection.as_ref().ok_or(PROTECTED)?;
        let mut budget = CATALOG_CONTROL_BUDGET;
        let mut ancestry: Vec<Observation> = Vec::new();
        let mut outcomes = Vec::new();
        let mut expected = active.clone();
        for _ in 0..choice.ancestry.len() {
            let view = Observation::open(scope, &expected.session_id, &mut budget)?;
            let status = view.clean_retirement().ok_or(PROTECTED)?;
            if !extends(&view, &expected, ancestry.last()) { return Err(CHANGED.into()); }
            transaction::validate_journal_binding(&view.journal, &view.path)?;
            expected = expects_predecessor(&view, status).ok_or(PROTECTED)?.clone();
            ancestry.push(view);
            outcomes.push(status);
        }
        let successor = ancestry.first().ok_or(PROTECTED)?;
        let source = Observation::open(scope, &choice.source_id, &mut budget)?;
        if !extends(&source, &expected, ancestry.last()) || source.clean_retirement().is_none()
            || !source.clean_data_point() || !source.journal.ordinary_data_backup() || !successor.clean_data_point()
            || bind(scope, &source, ancestry.iter().zip(outcomes.iter().copied()))? != *choice { return Err(CHANGED.into()); }
        transaction::validate_journal_location(source.journal.clone(), &source.path)?;
        transaction::validate_journal_location(successor.journal.clone(), &successor.path)?;
        let payload = qualify_cleanup(&source.journal.request, &source.journal, None)?;
        let bytes = payload.certificates.iter().flat_map(|certificate| certificate.nodes.values())
            .filter(|stamp| !stamp.directory).try_fold(0u64, |total, stamp| total.checked_add(stamp.length)).ok_or(PROTECTED)?;
        let inventory = read_bytes(&payload.lease.directory, INVENTORY_FILE)?.0;
        if payload.certificates.len() != 1 || payload.certificates[0].label != OLD_DATA
            || transaction::inspect_catalog_inventory(&inventory, &source.journal)? != bytes { return Err(CHANGED.into()); }

        let selected = NativeDirectory::open_trusted(&scope.context.resource_root).map_err(failure)?;
        let manifest = selected.open_file(OsStr::new(RELEASE_MANIFEST), false).map_err(failure)?;
        let release = PortableRelease::read(&scope.context.resource_root)?;
        activation::verify_selected_release(active, &release)?;
        let point = successor.journal.recovery_point.as_ref().ok_or(PROTECTED)?;
        if release.manifest_sha256() != Some(point.candidate_manifest_sha256.as_str()) { return Err(CHANGED.into()); }
        let previous = point.previous_program_certificate_sha256.as_deref().ok_or(PROTECTED)?;
        let survivor_program = NativeDirectory::open_trusted(&successor.journal.request.program_root).map_err(failure)?;
        let program = qualify_program_reference(&successor.journal.request, previous, &successor.journal.request.program_root)?;
        transaction::verify_catalog_recovery(&source.path, &source.journal, None)?;
        transaction::verify_catalog_recovery(&successor.path, &successor.journal, hash_latest.then_some(&release))?;
        let survivor_dir = successor.dir.open_directory(OsStr::new(OLD_DATA)).map_err(failure)?;
        let survivor_stamp = survivor_dir.snapshot().map_err(failure)?;
        let survivor = qualify_cleanup(&successor.journal.request, &successor.journal, None)?;
        let data = survivor.certificates.first().filter(|certificate| survivor.certificates.len() == 1 && certificate.label == OLD_DATA)
            .ok_or(PROTECTED)?;
        if data.nodes.len().checked_add(program.0.len()).is_none_or(|count| count > SURVIVOR_HANDLE_LIMIT) {
            return Err(SURVIVOR_LIMIT.into());
        }

        let mut evidence = vec![manifest.snapshot().map_err(failure)?, survivor_stamp];
        let mut pinned = vec![manifest];
        for (view, proved) in [(&source, &payload), (successor, &survivor)] {
            for (name, expected) in &proved.records {
                let file = view.dir.open_file(OsStr::new(name), false).map_err(failure)?;
                let stamp = file.snapshot().map_err(failure)?;
                if stamp != *expected { return Err(CHANGED.into()); }
                evidence.push(stamp);
                pinned.push(file);
            }
        }
        for view in std::iter::once(&source).chain(&ancestry) {
            for name in COMPACT_RECORDS.into_iter().skip(2).filter(|name| view.has(name)) {
                let file = view.dir.open_file(OsStr::new(name), false).map_err(failure)?;
                evidence.push(file.snapshot().map_err(failure)?);
                pinned.push(file);
            }
            if view.clean_retirement().is_none() { return Err(PROTECTED.into()); }
        }
        // The preview hashes the survivor on disk. At confirmation, reprove
        // its native stamps and keep these members pinned through the effect.
        let mut survivor_fence = SurvivorFence::default();
        if !hash_latest {
            survivor_fence.pin(survivor_dir, &data.nodes)?;
            survivor_fence.pin(survivor_program, &program.0)?;
        }
        Ok(Self { source, _ancestry: ancestry, payload, evidence, _pinned: pinned, bytes, survivor_fence })
    }
}

pub(crate) fn preview(context: &ManagedContext, backup_id: &str) -> MaintenanceResult<BackupDeletePreview> {
    let choice = selected(backup_id)?;
    let scope = Scope::open(context).map_err(|_| CHANGED)?.ok_or(CHANGED)?;
    let reviewed = Reviewed::open(&scope, &choice, true).map_err(review_error)?;
    let mut no_catalog_reads = 0;
    let mut row = reviewed.source.row(&mut no_catalog_reads, BackupProtection::Deletable);
    row.backup_id = Some(backup_id.to_owned());
    row.size_bytes = Some(reviewed.bytes);
    let permit = BackupDeletePermit { proof: DeletePermit {
        id: backup_id.to_owned(), choice, evidence: reviewed.evidence, bytes: reviewed.bytes, previewed_at: Instant::now(),
    } };
    Ok(BackupDeletePreview { row, permit })
}

pub(crate) fn delete<G>(context: &ManagedContext, writer: &DataWriterLease, permit: DeletePermit,
    authorize: impl FnOnce() -> MaintenanceResult<G>) -> MaintenanceResult<BackupDeleteReceipt> {
    if !writer.owns_root(&context.data_root) { return Err(PROTECTED.into()); }
    if permit.previewed_at.elapsed() >= PERMIT_TTL { return Err(STALE.into()); }
    let _operation = DeleteGuard::acquire(context)?;
    let scope = Scope::open(context).map_err(|_| CHANGED)?.ok_or(CHANGED)?;
    let reviewed = Reviewed::open(&scope, &permit.choice, false).map_err(review_error)?;
    if permit.evidence != reviewed.evidence || permit.bytes != reviewed.bytes { return Err(CHANGED.into()); }
    scope.unblocked()?;
    reviewed.survivor_fence.recheck_directories().map_err(|_| CHANGED)?;
    if permit.previewed_at.elapsed() >= PERMIT_TTL { return Err(STALE.into()); }
    // A partial deletion has no replay path. The authenticated attempt is
    // written and synced first, under a new restricted DACL in this old session.
    // Do not delete the session, backup indexes, journals, or any program.
    let record = RemovalRecord { schema_version: 1, session_id: permit.choice.source_id,
        inventory_sha256: reviewed.source.journal.inventory_sha256.clone().ok_or(CHANGED)?, logical_bytes: reviewed.bytes };
    let session = &reviewed.payload.lease.directory;
    let admission = authorize()?;
    scope.unblocked()?;
    if permit.previewed_at.elapsed() >= PERMIT_TTL { return Err(STALE.into()); }
    let control = session.create_private_copy_directory(REMOVAL).map_err(|_| INCOMPLETE)?;
    control.verify_for_inheritance().map_err(|_| INCOMPLETE)?;
    write_new(control.directory(), INTENT, &record).map_err(|_| INCOMPLETE)?;
    control.directory().verify_private_copy_child(OsStr::new(INTENT), false).map_err(|_| INCOMPLETE)?;
    drop(admission);
    remove_tree(session, OsStr::new(OLD_DATA), &reviewed.payload.certificates[0].nodes).map_err(|_| INCOMPLETE)?;
    if entry_exists(&reviewed.source.path.join(OLD_DATA)).map_err(|_| INCOMPLETE)? { return Err(INCOMPLETE.into()); }
    write_new(control.directory(), COMPLETED, &record).map_err(|_| INCOMPLETE)?;
    control.directory().verify_private_copy_child(OsStr::new(COMPLETED), false).map_err(|_| INCOMPLETE)?;
    Ok(BackupDeleteReceipt { backup_id: permit.id, removed_size_bytes: permit.bytes })
}

fn review_error(error: String) -> &'static str {
    if error == SURVIVOR_LIMIT { SURVIVOR_LIMIT } else { CHANGED }
}
