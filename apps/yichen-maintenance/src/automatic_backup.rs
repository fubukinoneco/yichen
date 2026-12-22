use std::path::{Path, PathBuf};
use crate::{MaintenanceRequest, MaintenanceResult, tree};

pub(crate) const DIRECTORY: &str = ".yu";
pub(crate) fn is_root(installation: &Path, backup: &Path) -> bool { backup == installation.join(DIRECTORY) }
pub(crate) fn session_name(request: &MaintenanceRequest) -> String {
    if is_root(request.installation_root(), &request.backup_root) { format!("u-{}", request.session_id) }
    else { format!("yichen-upgrade-{}", request.session_id) }
}

pub(crate) fn prospective_root(installation: &Path) -> MaintenanceResult<PathBuf> {
    let root = installation.join(DIRECTORY);
    match std::fs::symlink_metadata(&root) {
        Ok(_) => { validate_namespace(installation)?; }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err("maintenance.automatic_backup_unavailable".into()),
    }
    Ok(root)
}

pub(crate) fn canonical_backup(installation: &Path, selected: &Path) -> MaintenanceResult<PathBuf> {
    if selected.file_name().is_some_and(|name| name == DIRECTORY)
        && selected.parent().map(tree::canonical_root).transpose()?.as_deref() == Some(installation) {
        prospective_root(installation)
    } else { tree::canonical_root(selected) }
}

#[cfg(windows)]
pub(crate) use windows::{create_session, validate_namespace, record_copy, persist_result, is_snapshot_target};
#[cfg(windows)]
pub(crate) use windows::manual;
#[cfg(all(test, windows))]
pub(crate) use windows::cleanup_payloads;
#[cfg(windows)]
pub(crate) use windows::verify_retained_session;
#[cfg(windows)]
pub(crate) use windows::{CleanupFailure, OwnedTree, RetainedSource, qualify_cleanup, qualify_program_tree,
    qualify_program_reference, record_program_reference, retained_source, retire_tree, settle_cleanup, verify_data_snapshot_identity};
#[cfg(not(windows))]
pub(crate) fn validate_namespace(_: &Path) -> MaintenanceResult<()> { Err("maintenance.automatic_backup_platform_unsupported".into()) }
#[cfg(not(windows))]
pub(crate) fn create_session(request: &MaintenanceRequest) -> MaintenanceResult<Option<()>> {
    if is_root(request.installation_root(), &request.backup_root) { validate_namespace(request.installation_root())?; } Ok(None)
}
#[cfg(not(windows))]
pub(crate) fn record_copy(_: &Path, _: &tree::TreeInventory) -> MaintenanceResult<()> { Ok(()) }
#[cfg(not(windows))]
pub(crate) fn is_snapshot_target(_: &Path, _: &Path) -> MaintenanceResult<bool> { Ok(false) }
#[cfg(not(windows))]
pub(crate) fn persist_result(_: &MaintenanceRequest, _: &mut crate::installer_upgrade::InstallerUpgradeResult) -> MaintenanceResult<()> {
    Err("maintenance.automatic_backup_platform_unsupported".into())
}

#[cfg(windows)]
mod windows {
    use super::*;
    use std::{collections::{BTreeMap, BTreeSet}, ffi::OsStr, fs};
    use serde::{Deserialize, Serialize};
    use sha2::{Digest, Sha256};
    use yichen_file_native::{NativeDirectory, NativeError, NativeFile, ObjectSnapshot};

    pub(crate) mod manual;

    const MARKER: &str = "owner.json";
    const LABELS: [&str; 3] = ["new-program", "old-program", "old-data"];
    const REFERENCE_CERTIFICATE: &str = "owned-previous-program.json";
    const COMPACT_RECORDS: [&str; 7] = [MARKER, "maintenance-journal.json", "maintenance-journal.previous.json",
        "installer-result.json", "retention-intent.json", "retention-candidate.json", "retention-result.json"];
    const FILE_ATTRIBUTE_ARCHIVE: u32 = 0x20;
    const UNPROVED: &str = "maintenance.automatic_backup_identity_unproved";
    const UNAVAILABLE: &str = "maintenance.automatic_backup_unavailable";
    fn failure(_: impl std::fmt::Display) -> String { UNPROVED.into() }

    // Keep detailed diagnostics separate from the error contract of callers
    // that are proving backup ownership rather than reporting cleanup.
    pub(crate) struct CleanupFailure {
        pub(crate) error_code: String,
        pub(crate) os_error: Option<i32>,
        public_code: Option<&'static str>,
    }
    impl CleanupFailure {
        fn native(error: NativeError) -> Self { Self::remove((error, None)) }
        fn remove((error, os_error): (NativeError, Option<i32>)) -> Self {
            Self { error_code: error.to_string(), os_error, public_code: Some(UNPROVED) }
        }
        fn io(error: std::io::Error) -> Self {
            Self { error_code: UNAVAILABLE.into(), os_error: error.raw_os_error(), public_code: None }
        }
    }
    impl From<String> for CleanupFailure {
        fn from(error_code: String) -> Self { Self { error_code, os_error: None, public_code: None } }
    }
    impl From<&str> for CleanupFailure {
        fn from(error_code: &str) -> Self { error_code.to_owned().into() }
    }
    impl From<CleanupFailure> for String {
        fn from(failure: CleanupFailure) -> Self { failure.public_code.map_or(failure.error_code, str::to_owned) }
    }
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Stamp { volume: u64, id: [u8; 16], created: i64, directory: bool, length: u64,
        written: i64, changed: i64, attributes: u32 }
    impl Stamp {
        fn of(snapshot: ObjectSnapshot) -> MaintenanceResult<Self> {
            let (volume, id) = snapshot.identity.id128_parts().ok_or("maintenance.automatic_backup_identity_unproved")?;
            Ok(Self { volume, id, created: snapshot.creation_time, directory: snapshot.directory, length: snapshot.length,
                written: snapshot.last_write_time, changed: snapshot.change_time, attributes: snapshot.attributes })
        }
        fn same_entity(&self, other: &Self) -> bool {
            // Archive is mutable backup bookkeeping, not a directory identity bit.
            let ignored = if self.directory && other.directory { FILE_ATTRIBUTE_ARCHIVE } else { 0 };
            self.volume == other.volume && self.id == other.id && self.created == other.created
                && self.directory == other.directory && ((self.attributes ^ other.attributes) & !ignored) == 0
        }
        fn matches(&self, other: &Self) -> bool { if self.directory { self.same_entity(other) } else { self == other } }
    }
    #[derive(Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Owner { schema_version: u32, kind: String, installation_root: PathBuf, installation: Stamp, directory: Stamp }
    #[derive(Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Session { schema_version: u32, request: MaintenanceRequest, directory: Stamp }
    #[derive(Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Certificate { schema_version: u32, session_id: String, label: String, nodes: BTreeMap<String, Stamp> }

    pub(crate) struct Lease { directory: NativeDirectory, _owner: NativeFile, _namespace: Option<Box<Lease>> }
    fn read_bytes(directory: &NativeDirectory, name: &str) -> Result<(Vec<u8>, ObjectSnapshot), CleanupFailure> {
        let maximum = if name == MARKER { 65_536 } else { 128 * 1024 * 1024 };
        read_bytes_bounded(directory, name, maximum)
    }
    fn read_bytes_bounded(directory: &NativeDirectory, name: &str, maximum: u64) -> Result<(Vec<u8>, ObjectSnapshot), CleanupFailure> {
        let mut file = directory.open_file(OsStr::new(name), false).map_err(CleanupFailure::native)?;
        read_open_bytes(&mut file, maximum)
    }
    fn read_open_bytes(file: &mut NativeFile, maximum: u64) -> Result<(Vec<u8>, ObjectSnapshot), CleanupFailure> {
        let snapshot = file.snapshot().map_err(CleanupFailure::native)?;
        if snapshot.length == 0 || snapshot.length > maximum { return Err("maintenance.automatic_backup_record_invalid".into()); }
        let mut bytes = Vec::new();
        while (bytes.len() as u64) < snapshot.length {
            bytes.extend(file.read_range(snapshot, bytes.len() as u64, (snapshot.length - bytes.len() as u64).min(1024 * 1024) as u32).map_err(CleanupFailure::native)?);
        }
        Ok((bytes, snapshot))
    }
    fn read<T: for<'de> Deserialize<'de>>(directory: &NativeDirectory, name: &str) -> Result<T, CleanupFailure> {
        serde_json::from_slice(&read_bytes(directory, name)?.0).map_err(|_| "maintenance.automatic_backup_record_invalid".into())
    }
    fn write_new(directory: &NativeDirectory, name: &str, value: &impl Serialize) -> MaintenanceResult<()> {
        let bytes = serde_json::to_vec_pretty(value).map_err(|_| "maintenance.automatic_backup_record_invalid")?;
        write_new_bytes(directory, name, &bytes)
    }
    fn write_new_bytes(directory: &NativeDirectory, name: &str, bytes: &[u8]) -> MaintenanceResult<()> {
        let mut file = directory.create_file(name).map_err(failure)?;
        for (index, part) in bytes.chunks(1024 * 1024).enumerate() {
            file.write_range((index * 1024 * 1024) as u64, part).map_err(failure)?;
        }
        file.sync().map_err(failure)
    }
    fn namespace(installation: &Path, create: bool) -> MaintenanceResult<Lease> {
        let parent = NativeDirectory::open_trusted(installation).map_err(failure)?;
        let root = installation.join(DIRECTORY);
        let created = match fs::symlink_metadata(&root) {
            Ok(_) => false,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound && create => true,
            _ => return Err("maintenance.automatic_backup_unavailable".into()),
        };
        let directory = if created { parent.create_directory(DIRECTORY) } else { parent.open_directory(OsStr::new(DIRECTORY)) }.map_err(failure)?;
        let installation_stamp = Stamp::of(parent.snapshot().map_err(failure)?)?;
        let directory_stamp = Stamp::of(directory.snapshot().map_err(failure)?)?;
        if created {
            write_new(&directory, MARKER, &Owner { schema_version: 1, kind: "installer_temporary_backups".into(),
                installation_root: installation.to_path_buf(), installation: installation_stamp.clone(), directory: directory_stamp.clone() })?;
        }
        let owner: Owner = read(&directory, MARKER)?;
        if owner.schema_version != 1 || owner.kind != "installer_temporary_backups" || owner.installation_root != installation
            || !owner.installation.same_entity(&installation_stamp) || !owner.directory.same_entity(&directory_stamp) {
            return Err("maintenance.automatic_backup_owner_mismatch".into());
        }
        let marker = directory.open_file(OsStr::new(MARKER), false).map_err(failure)?;
        Ok(Lease { directory, _owner: marker, _namespace: None })
    }
    pub(crate) fn validate_namespace(installation: &Path) -> MaintenanceResult<()> { namespace(installation, false).map(|_| ()) }
    fn open_session(request: &MaintenanceRequest) -> MaintenanceResult<Lease> {
        let namespace = namespace(request.installation_root(), false)?;
        let directory = namespace.directory.open_directory(OsStr::new(&session_name(request))).map_err(failure)?;
        let record: Session = read(&directory, MARKER)?;
        if record.schema_version != 1 || record.request != *request
            || !record.directory.same_entity(&Stamp::of(directory.snapshot().map_err(failure)?)?) {
            return Err("maintenance.automatic_backup_owner_mismatch".into());
        }
        let marker = directory.open_file(OsStr::new(MARKER), false).map_err(failure)?;
        Ok(Lease { directory, _owner: marker, _namespace: Some(Box::new(namespace)) })
    }
    pub(crate) fn verify_retained_session(request: &MaintenanceRequest) -> MaintenanceResult<()> {
        if is_root(request.installation_root(), &request.backup_root) { open_session(request)?; }
        Ok(())
    }

    pub(crate) struct RetainedSource {
        pub(crate) request: MaintenanceRequest,
        pub(crate) journal_bytes: Vec<u8>,
        pub(crate) evidence_sha256: String,
    }

    fn entry_exists(path: &Path) -> MaintenanceResult<bool> {
        match fs::symlink_metadata(path) {
            Ok(_) => Ok(true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(failure(error)),
        }
    }

    fn control_stamp(directory: &NativeDirectory, name: &str) -> Option<Stamp> {
        let file = directory.open_file(OsStr::new(name), false).ok()?;
        Stamp::of(file.snapshot().ok()?).ok()
    }

    // Only a full live slot layout needs a linked retirement offer. Bind it to
    // bounded controls without opening old payload roots or reading large indexes.
    pub(crate) fn retained_source(installation: &Path, session_id: &str) -> MaintenanceResult<Option<RetainedSource>> {
        if !crate::manifest::lower_hex(session_id, 64) { return Err("maintenance.retention_scope_invalid".into()); }
        let area = installation.join(DIRECTORY);
        let session = area.join(format!("u-{session_id}"));
        if !entry_exists(&area)? || !entry_exists(&session)? { return Ok(None); }
        let namespace = namespace(installation, false)?;
        let directory = namespace.directory.open_directory(session.file_name().ok_or("maintenance.retention_scope_invalid")?)
            .map_err(failure)?;
        let (owner_bytes, _) = read_bytes(&directory, MARKER)?;
        let record: Session = serde_json::from_slice(&owner_bytes).map_err(failure)?;
        if record.schema_version != 1 || record.request.installation_root() != installation || record.request.backup_root != area
            || record.request.session_id != session_id
            || !record.directory.same_entity(&Stamp::of(directory.snapshot().map_err(failure)?)?) {
            return Err("maintenance.retention_scope_invalid".into());
        }
        let (journal_bytes, _) = read_bytes_bounded(&directory, "maintenance-journal.json", 2 * 1024 * 1024)?;
        let journal: crate::MaintenanceJournal = serde_json::from_slice(&journal_bytes).map_err(|_| "maintenance.retention_scope_invalid")?;
        let point = journal.recovery_point.as_ref();
        let labels = payload_labels(point.is_some()).chain(journal.root_handoff.is_some().then_some(crate::transaction::handoff::SAVE));
        let records = std::iter::once("backup-inventory.json".to_owned())
            .chain(labels.map(|label| format!("owned-{label}.json")))
            .chain(point.into_iter().flat_map(reference_records).map(str::to_owned))
            .map(|name| { let stamp = control_stamp(&directory, &name); (name, stamp) }).collect::<Vec<_>>();
        let program_proof = if point.is_some() { REFERENCE_CERTIFICATE } else { "backup-inventory.json" };
        if !records.iter().any(|(name, stamp)| name == program_proof && stamp.is_some()) { return Ok(None); }
        let mut digest = Sha256::new();
        digest.update(b"yichen.backup-retention-prior-metadata.v2\0");
        digest.update(Sha256::digest(&journal_bytes));
        digest.update(Sha256::digest(&owner_bytes));
        digest.update(serde_json::to_vec(&records).map_err(failure)?);
        Ok(Some(RetainedSource { request: record.request, journal_bytes, evidence_sha256: format!("{:x}", digest.finalize()) }))
    }
    pub(crate) fn create_session(request: &MaintenanceRequest) -> MaintenanceResult<Option<Lease>> {
        if !is_root(request.installation_root(), &request.backup_root) { return Ok(None); }
        let namespace = namespace(request.installation_root(), true)?;
        let directory = namespace.directory.create_directory(&session_name(request)).map_err(failure)?;
        write_new(&directory, MARKER, &Session { schema_version: 1, request: request.clone(),
            directory: Stamp::of(directory.snapshot().map_err(failure)?)? })?;
        let marker = directory.open_file(OsStr::new(MARKER), false).map_err(failure)?;
        Ok(Some(Lease { directory, _owner: marker, _namespace: Some(Box::new(namespace)) }))
    }
    fn scan(directory: &NativeDirectory, path: &Path, prefix: &str, nodes: &mut BTreeMap<String, Stamp>) -> Result<(), CleanupFailure> {
        if nodes.len() > 250_000 { return Err("maintenance.automatic_backup_inventory_over_budget".into()); }
        for item in fs::read_dir(path).map_err(CleanupFailure::io)? {
            let name = item.map_err(CleanupFailure::io)?.file_name();
            let name_text = name.to_str().ok_or("maintenance.path_encoding_not_supported")?;
            let relative = if prefix.is_empty() { name_text.to_owned() } else { format!("{prefix}/{name_text}") };
            tree::safe_directory(path)?;
            let metadata = fs::symlink_metadata(path.join(&name)).map_err(CleanupFailure::io)?;
            if metadata.is_dir() {
                let child = directory.open_directory(&name).map_err(CleanupFailure::native)?;
                nodes.insert(relative.clone(), Stamp::of(child.snapshot().map_err(CleanupFailure::native)?)?);
                scan(&child, &path.join(&name), &relative, nodes)?;
            } else {
                let file = directory.open_file(&name, false).map_err(CleanupFailure::native)?;
                nodes.insert(relative, Stamp::of(file.snapshot().map_err(CleanupFailure::native)?)?);
            }
        }
        Ok(())
    }
    fn snapshot(directory: &NativeDirectory, path: &Path) -> Result<BTreeMap<String, Stamp>, CleanupFailure> {
        let mut nodes = BTreeMap::from([(String::new(), Stamp::of(directory.snapshot().map_err(CleanupFailure::native)?)?)]);
        scan(directory, path, "", &mut nodes)?;
        let names: BTreeSet<_> = nodes.keys().map(|name| name.to_lowercase()).collect();
        if names.len() != nodes.len() { return Err("maintenance.case_alias_not_supported".into()); }
        Ok(nodes)
    }
    pub(crate) fn record_copy(target: &Path, expected: &tree::TreeInventory) -> MaintenanceResult<()> {
        let Some(label) = target.file_name().and_then(OsStr::to_str)
            .filter(|label| LABELS.contains(label) || *label == crate::transaction::handoff::SAVE) else { return Ok(()); };
        let Some(session_path) = target.parent() else { return Ok(()); };
        let Some(area) = session_path.parent() else { return Ok(()); };
        let Some(installation) = area.parent() else { return Ok(()); };
        if !is_root(installation, area) { return Ok(()); }
        let parent = namespace(installation, false)?;
        let session = parent.directory.open_directory(session_path.file_name().ok_or("maintenance.session_invalid")?).map_err(failure)?;
        let record: Session = read(&session, MARKER)?;
        if record.schema_version != 1 || record.request.installation_root() != installation || record.request.backup_root != area
            || record.request.journal_path().parent() != Some(session_path)
            || !record.directory.same_entity(&Stamp::of(session.snapshot().map_err(failure)?)?) {
            return Err("maintenance.automatic_backup_owner_mismatch".into());
        }
        let lease = open_session(&record.request)?;
        let directory = lease.directory.open_directory(OsStr::new(label)).map_err(failure)?;
        let nodes = snapshot(&directory, target)?;
        let files = nodes.iter().filter(|(_, value)| !value.directory).map(|(path, value)| (path.as_str(), value.length)).collect::<BTreeMap<_, _>>();
        let directories = nodes.iter().filter(|(path, value)| !path.is_empty() && value.directory).map(|(path, _)| path.as_str()).collect::<BTreeSet<_>>();
        if files != expected.files.iter().map(|file| (file.path.as_str(), file.size_bytes)).collect()
            || directories != expected.directories.iter().map(String::as_str).collect() {
            return Err("maintenance.automatic_backup_unknown_entry".into());
        }
        write_new(&lease.directory, &format!("owned-{label}.json"), &Certificate { schema_version: 1,
            session_id: record.request.session_id, label: label.into(), nodes })
    }
    fn parent(root: &NativeDirectory, path: &str) -> Result<NativeDirectory, CleanupFailure> {
        let mut result = root.clone();
        for name in path.split('/').filter(|name| !name.is_empty()) { result = result.open_directory(OsStr::new(name)).map_err(CleanupFailure::native)?; }
        Ok(result)
    }
    pub(crate) fn is_snapshot_target(source: &Path, target: &Path) -> MaintenanceResult<bool> {
        if target.file_name() != Some(OsStr::new("old-program")) { return Ok(false); }
        let Some(session) = target.parent() else { return Ok(false); };
        if session.parent() != Some(source.join(DIRECTORY).as_path()) { return Ok(false); }
        let namespace = namespace(source, false)?;
        let directory = namespace.directory.open_directory(session.file_name().ok_or("maintenance.session_invalid")?).map_err(failure)?;
        let record: Session = read(&directory, MARKER)?;
        if record.request.installation_root() != source || record.request.program_root != source
            || record.request.journal_path().parent() != Some(session) { return Ok(false); }
        open_session(&record.request)?;
        Ok(true)
    }
    pub(crate) struct ApprovedCleanup {
        lease: Lease,
        certificates: Vec<Certificate>,
        records: Vec<(String, ObjectSnapshot)>,
        unused_p17_owner: Option<ObjectSnapshot>,
    }

    fn payload_labels(data_only: bool) -> impl Iterator<Item = &'static str> {
        LABELS.into_iter().filter(move |label| !data_only || *label == "old-data")
    }

    fn reference_records(point: &crate::transaction::retention::RecoveryPointV2) -> impl Iterator<Item = &'static str> {
        std::iter::once(crate::transaction::retention::CANDIDATE_MANIFEST)
            .chain(point.previous_program_certificate_sha256.as_ref().map(|_| REFERENCE_CERTIFICATE))
    }

    #[cfg(test)]
    pub(crate) fn cleanup_payloads(request: &MaintenanceRequest) -> MaintenanceResult<()> {
        let journal = crate::read_journal(&request.journal_path())?;
        Ok(settle_cleanup(qualify_cleanup(request, &journal, None)?)?)
    }

    pub(crate) fn qualify_cleanup(request: &MaintenanceRequest, journal: &crate::MaintenanceJournal,
        unused_p17_owner: Option<ObjectSnapshot>) -> Result<ApprovedCleanup, CleanupFailure> {
        if journal.retains_deferred_owner_backup() != unused_p17_owner.is_some() {
            return Err("maintenance.p17_cold_backup_must_be_retained".into());
        }
        if journal.request != *request || journal.phase != crate::MaintenancePhase::ActivatedWithoutDataMigration {
            return Err("maintenance.retention_prior_not_committed".into());
        }
        let lease = open_session(request)?;
        let session = request.journal_path().parent().ok_or("maintenance.session_invalid")?.to_path_buf();
        let root_handoff = journal.root_handoff.is_some();
        let point = journal.recovery_point.as_ref();
        let root_label = crate::transaction::handoff::SAVE;
        let labels = payload_labels(point.is_some()).chain(root_handoff.then_some(root_label)).collect::<Vec<_>>();
        let label_records = labels.iter().map(|label| format!("owned-{label}.json")).collect::<Vec<_>>();
        let root_certificate = format!("owned-{root_label}.json");
        for item in fs::read_dir(&session).map_err(CleanupFailure::io)? {
            let name = item.map_err(CleanupFailure::io)?.file_name();
            let Some(name) = name.to_str() else { return Err("maintenance.automatic_backup_unknown_entry".into()); };
            if !COMPACT_RECORDS.contains(&name) && name != "backup-inventory.json"
                && !labels.contains(&name) && !label_records.iter().any(|record| record == name)
                && !(root_handoff && (name == root_label || name == root_certificate))
                && !(unused_p17_owner.is_some() && name == "p17-recovery")
                && !point.is_some_and(|point| reference_records(point).any(|record| name == record))
            {
                return Err("maintenance.automatic_backup_unknown_entry".into());
            }
        }
        let mut certificates = Vec::new();
        let mut records = Vec::new();
        let (inventory, inventory_identity) = read_bytes(&lease.directory, "backup-inventory.json")?;
        if journal.inventory_sha256.as_deref() != Some(format!("{:x}", Sha256::digest(&inventory)).as_str()) {
            return Err("maintenance.backup_inventory_changed".into());
        }
        records.push(("backup-inventory.json".to_owned(), inventory_identity));
        if let Some(point) = point {
            for name in reference_records(point) {
                let expected = if name == REFERENCE_CERTIFICATE { point.previous_program_certificate_sha256.as_deref() }
                    else { Some(point.candidate_manifest_sha256.as_str()) };
                let (bytes, observed) = read_bytes(&lease.directory, name)?;
                if expected != Some(format!("{:x}", Sha256::digest(bytes)).as_str()) {
                    return Err("maintenance.retention_reference_changed".into());
                }
                records.push((name.into(), observed));
            }
        }
        // Validate every allowed tree before the first effect; unknown or replaced entities are retained.
        for label in labels {
            let record_name = format!("owned-{label}.json");
            let (bytes, record_identity) = read_bytes(&lease.directory, &record_name)?;
            let certificate: Certificate = serde_json::from_slice(&bytes).map_err(|_| "maintenance.automatic_backup_record_invalid")?;
            records.push((record_name, record_identity));
            let root = lease.directory.open_directory(OsStr::new(label)).map_err(CleanupFailure::native)?;
            let current = snapshot(&root, &session.join(label))?;
            if certificate.schema_version != 1 || certificate.session_id != request.session_id || certificate.label != label
                || certificate.nodes.len() != current.len() || certificate.nodes.iter().any(|(path, expected)|
                    current.get(path).is_none_or(|actual| !expected.matches(actual))) {
                return Err("maintenance.automatic_backup_unknown_or_changed_entry".into());
            }
            certificates.push(certificate);
        }
        Ok(ApprovedCleanup { lease, certificates, records, unused_p17_owner })
    }

    pub(crate) fn settle_cleanup(cleanup: ApprovedCleanup) -> Result<(), CleanupFailure> {
        let ApprovedCleanup { lease, certificates, records, unused_p17_owner } = cleanup;
        if let Some(owner) = unused_p17_owner {
            lease.directory.remove_owned_child_diagnostic(OsStr::new("p17-recovery"), owner).map_err(CleanupFailure::remove)?;
        }
        for certificate in certificates {
            remove_tree(&lease.directory, OsStr::new(&certificate.label), &certificate.nodes)?;
        }
        // Only compact owner/journal/result logs survive a completed cleanup, not per-file recovery indexes.
        for (name, expected) in records {
            lease.directory.remove_owned_child_diagnostic(OsStr::new(&name), expected).map_err(CleanupFailure::remove)?;
        }
        Ok(())
    }

    pub(crate) struct OwnedTree(BTreeMap<String, Stamp>);

    impl OwnedTree {
        pub(crate) fn verify_at(&self, root: &NativeDirectory, path: &Path) -> Result<(), CleanupFailure> {
            let actual = snapshot(root, path)?;
            if actual.len() != self.0.len() || self.0.iter().any(|(name, stamp)|
                actual.get(name).is_none_or(|observed| !stamp.matches(observed))) {
                return Err("maintenance.automatic_backup_unknown_or_changed_entry".into());
            }
            Ok(())
        }
    }

    pub(crate) fn record_program_reference(request: &MaintenanceRequest, release: &crate::manifest::PortableRelease,
        detach_legacy_models: bool, model_move: Option<&crate::builtin_models::ModelMove>)
        -> MaintenanceResult<Option<String>> {
        if request.program_root == request.installation_root() { return Ok(None); }
        let lease = open_session(request)?;
        let root = NativeDirectory::open_trusted(&request.program_root).map_err(failure)?;
        let mut nodes = snapshot(&root, &request.program_root)?;
        let manifest = crate::manifest::RELEASE_MANIFEST;
        let optional = |name: &str| crate::builtin_models::optional_installed_member(release, name, detach_legacy_models);
        let actual = nodes.iter().filter(|(name, stamp)| !stamp.directory && !optional(name))
            .filter(|(name, _)| !name.eq_ignore_ascii_case(manifest) && !name.eq_ignore_ascii_case("SHA256SUMS.txt"))
            .map(|(name, stamp)| (name.to_lowercase(), stamp.length)).collect::<BTreeMap<_, _>>();
        let expected = release.program_files.iter().filter(|row| !optional(&row.path))
            .map(|entry| (entry.path.to_lowercase(), entry.size_bytes)).collect::<BTreeMap<_, _>>();
        if actual != expected || !nodes.iter().any(|(name, stamp)| name.eq_ignore_ascii_case(manifest) && !stamp.directory) {
            return Err("maintenance.program_extensions_require_manual_preservation".into());
        }
        // These exact file objects are about to leave the slot. No other
        // optional or unrecognized entry is omitted from reclaim evidence.
        if let Some(movement) = model_move {
            for (path, volume, id, created) in movement.legacy_objects() {
                nodes.remove(path).filter(|stamp| !stamp.directory
                    && (stamp.volume, stamp.id, stamp.created) == (volume, id, created))
                    .ok_or("maintenance.builtin_models.move_reconciliation_required")?;
            }
        }
        let bytes = serde_json::to_vec_pretty(&Certificate { schema_version: 1, session_id: request.session_id.clone(),
            label: "previous-program-reference".into(), nodes }).map_err(|_| "maintenance.automatic_backup_record_invalid")?;
        write_new_bytes(&lease.directory, REFERENCE_CERTIFICATE, &bytes)?;
        Ok(Some(format!("{:x}", Sha256::digest(bytes))))
    }

    pub(crate) fn qualify_program_reference(request: &MaintenanceRequest, expected: &str, path: &Path) -> MaintenanceResult<OwnedTree> {
        if request.program_root != path { return Err("maintenance.retention_reference_changed".into()); }
        let lease = open_session(request)?;
        let (bytes, _) = read_bytes(&lease.directory, REFERENCE_CERTIFICATE)?;
        if format!("{:x}", Sha256::digest(&bytes)) != expected { return Err("maintenance.retention_reference_changed".into()); }
        let proof: Certificate = serde_json::from_slice(&bytes).map_err(|_| "maintenance.automatic_backup_record_invalid")?;
        let actual = snapshot(&NativeDirectory::open_trusted(path).map_err(failure)?, path)?;
        if proof.schema_version != 1 || proof.session_id != request.session_id || proof.label != "previous-program-reference"
            || actual.len() != proof.nodes.len() || proof.nodes.iter().any(|(name, stamp)| actual.get(name).is_none_or(|actual| !stamp.matches(actual))) {
            return Err("maintenance.retention_reference_changed".into());
        }
        Ok(OwnedTree(proof.nodes))
    }

    pub(crate) fn verify_data_snapshot_identity(request: &MaintenanceRequest) -> Result<(), CleanupFailure> {
        let lease = open_session(request)?;
        let path = request.journal_path().parent().ok_or("maintenance.session_invalid")?.join("old-data");
        let certificate: Certificate = read(&lease.directory, "owned-old-data.json")?;
        let root = lease.directory.open_directory(OsStr::new("old-data")).map_err(CleanupFailure::native)?;
        let actual = snapshot(&root, &path)?;
        if certificate.schema_version != 1 || certificate.session_id != request.session_id || certificate.label != "old-data"
            || actual.len() != certificate.nodes.len() || certificate.nodes.iter().any(|(name, expected)|
                actual.get(name).is_none_or(|actual| !expected.matches(actual))) {
            return Err("maintenance.recovery_point_data_changed".into());
        }
        Ok(())
    }

    pub(crate) fn qualify_program_tree(path: &Path, files: &[crate::manifest::ReleaseFile], directories: &[String]) -> MaintenanceResult<OwnedTree> {
        let root = NativeDirectory::open_trusted(path).map_err(failure)?;
        let nodes = snapshot(&root, path)?;
        if nodes.len() != files.len() + directories.len() + 1
            || directories.iter().any(|name| nodes.get(name).is_none_or(|stamp| !stamp.directory)) {
            return Err("maintenance.retention_inactive_inventory_changed".into());
        }
        for expected in files {
            let stamp = nodes.get(&expected.path).filter(|stamp| !stamp.directory && stamp.length == expected.size_bytes)
                .ok_or("maintenance.retention_inactive_inventory_changed")?;
            let (directory, name) = expected.path.rsplit_once('/').unwrap_or(("", expected.path.as_str()));
            let parent = parent(&root, directory)?;
            let mut file = parent.open_file(OsStr::new(name), false).map_err(failure)?;
            let observed = file.snapshot().map_err(failure)?;
            if !stamp.matches(&Stamp::of(observed)?) { return Err("maintenance.retention_inactive_inventory_changed".into()); }
            let mut hash = Sha256::new();
            let mut offset = 0;
            while offset < observed.length {
                let count = (observed.length - offset).min(1024 * 1024) as u32;
                hash.update(file.read_range(observed, offset, count).map_err(failure)?);
                offset += u64::from(count);
            }
            if format!("{:x}", hash.finalize()) != expected.sha256 {
                return Err("maintenance.retention_inactive_inventory_changed".into());
            }
        }
        Ok(OwnedTree(nodes))
    }

    pub(crate) fn retire_tree(parent: &NativeDirectory, name: &OsStr, proof: OwnedTree) -> Result<(), CleanupFailure> {
        remove_tree(parent, name, &proof.0)
    }

    fn remove_tree(owner: &NativeDirectory, label: &OsStr, nodes: &BTreeMap<String, Stamp>) -> Result<(), CleanupFailure> {
        let changed = "maintenance.automatic_backup_unknown_or_changed_entry";
        let root = owner.open_directory(label).map_err(CleanupFailure::native)?;
        if !nodes[""].same_entity(&Stamp::of(root.snapshot().map_err(CleanupFailure::native)?)?) { return Err(changed.into()); }
        for (path, stamp) in nodes.iter().filter(|(_, stamp)| !stamp.directory) {
            let (directory, name) = path.rsplit_once('/').unwrap_or(("", path));
            let parent = parent(&root, directory)?;
            let file = parent.open_file(OsStr::new(name), false).map_err(CleanupFailure::native)?;
            let expected = file.snapshot().map_err(CleanupFailure::native)?;
            if !stamp.matches(&Stamp::of(expected)?) { return Err(changed.into()); }
            drop(file);
            parent.remove_owned_child_diagnostic(OsStr::new(name), expected).map_err(CleanupFailure::remove)?;
        }
        let mut directories = nodes.iter().filter(|(path, stamp)| !path.is_empty() && stamp.directory).collect::<Vec<_>>();
        directories.sort_by_key(|(path, _)| std::cmp::Reverse(path.matches('/').count()));
        for (path, stamp) in directories {
            let (directory, name) = path.rsplit_once('/').unwrap_or(("", path));
            let parent = parent(&root, directory)?;
            let child = parent.open_directory(OsStr::new(name)).map_err(CleanupFailure::native)?;
            let expected = child.snapshot().map_err(CleanupFailure::native)?;
            if !stamp.same_entity(&Stamp::of(expected)?) { return Err(changed.into()); }
            drop(child);
            parent.remove_owned_child_diagnostic(OsStr::new(name), expected).map_err(CleanupFailure::remove)?;
        }
        let expected = root.snapshot().map_err(CleanupFailure::native)?;
        if !nodes[""].same_entity(&Stamp::of(expected)?) { return Err(changed.into()); }
        drop(root);
        owner.remove_owned_child_diagnostic(label, expected).map_err(CleanupFailure::remove)
    }
    pub(crate) fn persist_result(request: &MaintenanceRequest, result: &mut crate::installer_upgrade::InstallerUpgradeResult) -> MaintenanceResult<()> {
        let lease = open_session(request)?;
        let path = request.journal_path().parent().ok_or("maintenance.session_invalid")?.join("installer-result.json");
        result.retained_result_path = Some(path);
        let written = write_new(&lease.directory, "installer-result.json", result);
        if written.is_err() { result.retained_result_path = None; }
        written
    }
}
