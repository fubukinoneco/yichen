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
pub(crate) use windows::{create_session, validate_namespace, record_copy, cleanup_payloads, persist_result, is_snapshot_target};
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
pub(crate) fn cleanup_payloads(_: &MaintenanceRequest) -> MaintenanceResult<()> { Err("maintenance.automatic_backup_platform_unsupported".into()) }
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
    use yichen_file_native::{NativeDirectory, NativeFile, ObjectSnapshot};

    const MARKER: &str = "owner.json";
    const LABELS: [&str; 3] = ["new-program", "old-program", "old-data"];
    fn failure(_: impl std::fmt::Display) -> String { "maintenance.automatic_backup_identity_unproved".into() }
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
            self.volume == other.volume && self.id == other.id && self.created == other.created
                && self.directory == other.directory && self.attributes == other.attributes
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
    fn read_bytes(directory: &NativeDirectory, name: &str) -> MaintenanceResult<(Vec<u8>, ObjectSnapshot)> {
        let mut file = directory.open_file(OsStr::new(name), false).map_err(failure)?;
        let snapshot = file.snapshot().map_err(failure)?;
        let maximum = if name == MARKER { 65_536 } else { 128 * 1024 * 1024 };
        if snapshot.length == 0 || snapshot.length > maximum { return Err("maintenance.automatic_backup_record_invalid".into()); }
        let mut bytes = Vec::new();
        while (bytes.len() as u64) < snapshot.length {
            bytes.extend(file.read_range(snapshot, bytes.len() as u64, (snapshot.length - bytes.len() as u64).min(1024 * 1024) as u32).map_err(failure)?);
        }
        Ok((bytes, snapshot))
    }
    fn read<T: for<'de> Deserialize<'de>>(directory: &NativeDirectory, name: &str) -> MaintenanceResult<T> {
        serde_json::from_slice(&read_bytes(directory, name)?.0).map_err(|_| "maintenance.automatic_backup_record_invalid".into())
    }
    fn write_new(directory: &NativeDirectory, name: &str, value: &impl Serialize) -> MaintenanceResult<()> {
        let bytes = serde_json::to_vec_pretty(value).map_err(|_| "maintenance.automatic_backup_record_invalid")?;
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
    pub(crate) fn create_session(request: &MaintenanceRequest) -> MaintenanceResult<Option<Lease>> {
        if !is_root(request.installation_root(), &request.backup_root) { return Ok(None); }
        let namespace = namespace(request.installation_root(), true)?;
        let directory = namespace.directory.create_directory(&session_name(request)).map_err(failure)?;
        write_new(&directory, MARKER, &Session { schema_version: 1, request: request.clone(),
            directory: Stamp::of(directory.snapshot().map_err(failure)?)? })?;
        let marker = directory.open_file(OsStr::new(MARKER), false).map_err(failure)?;
        Ok(Some(Lease { directory, _owner: marker, _namespace: Some(Box::new(namespace)) }))
    }
    fn scan(directory: &NativeDirectory, path: &Path, prefix: &str, nodes: &mut BTreeMap<String, Stamp>) -> MaintenanceResult<()> {
        if nodes.len() > 250_000 { return Err("maintenance.automatic_backup_inventory_over_budget".into()); }
        for item in fs::read_dir(path).map_err(|_| "maintenance.automatic_backup_unavailable")? {
            let name = item.map_err(|_| "maintenance.automatic_backup_unavailable")?.file_name();
            let name_text = name.to_str().ok_or("maintenance.path_encoding_not_supported")?;
            let relative = if prefix.is_empty() { name_text.to_owned() } else { format!("{prefix}/{name_text}") };
            tree::safe_directory(path)?;
            let metadata = fs::symlink_metadata(path.join(&name)).map_err(|_| "maintenance.automatic_backup_unavailable")?;
            if metadata.is_dir() {
                let child = directory.open_directory(&name).map_err(failure)?;
                nodes.insert(relative.clone(), Stamp::of(child.snapshot().map_err(failure)?)?);
                scan(&child, &path.join(&name), &relative, nodes)?;
            } else {
                let file = directory.open_file(&name, false).map_err(failure)?;
                nodes.insert(relative, Stamp::of(file.snapshot().map_err(failure)?)?);
            }
        }
        Ok(())
    }
    fn snapshot(directory: &NativeDirectory, path: &Path) -> MaintenanceResult<BTreeMap<String, Stamp>> {
        let mut nodes = BTreeMap::from([(String::new(), Stamp::of(directory.snapshot().map_err(failure)?)?)]);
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
    fn parent(root: &NativeDirectory, path: &str) -> MaintenanceResult<NativeDirectory> {
        let mut result = root.clone();
        for name in path.split('/').filter(|name| !name.is_empty()) { result = result.open_directory(OsStr::new(name)).map_err(failure)?; }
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
    pub(crate) fn cleanup_payloads(request: &MaintenanceRequest) -> MaintenanceResult<()> {
        let lease = open_session(request)?;
        let session = request.journal_path().parent().ok_or("maintenance.session_invalid")?.to_path_buf();
        let journal = crate::read_journal(&request.journal_path())?;
        let root_handoff = journal.root_handoff.is_some();
        let root_label = crate::transaction::handoff::SAVE;
        let labels = LABELS.into_iter().chain(root_handoff.then_some(root_label));
        let root_certificate = format!("owned-{root_label}.json");
        for item in fs::read_dir(&session).map_err(|_| "maintenance.automatic_backup_unavailable")? {
            let name = item.map_err(|_| "maintenance.automatic_backup_unavailable")?.file_name();
            let Some(name) = name.to_str() else { return Err("maintenance.automatic_backup_unknown_entry".into()); };
            if ![MARKER, "maintenance-journal.json", "maintenance-journal.previous.json", "backup-inventory.json",
                "owned-new-program.json", "owned-old-program.json", "owned-old-data.json", "new-program", "old-program", "old-data"].contains(&name)
                && !(root_handoff && (name == root_label || name == root_certificate))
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
        // Validate every allowed tree before the first effect; unknown or replaced entities are retained.
        for label in labels {
            let record_name = format!("owned-{label}.json");
            let (bytes, record_identity) = read_bytes(&lease.directory, &record_name)?;
            let certificate: Certificate = serde_json::from_slice(&bytes).map_err(|_| "maintenance.automatic_backup_record_invalid")?;
            records.push((record_name, record_identity));
            let root = lease.directory.open_directory(OsStr::new(label)).map_err(failure)?;
            let current = snapshot(&root, &session.join(label))?;
            if certificate.schema_version != 1 || certificate.session_id != request.session_id || certificate.label != label
                || certificate.nodes.len() != current.len() || certificate.nodes.iter().any(|(path, expected)|
                    current.get(path).is_none_or(|actual| !expected.matches(actual))) {
                return Err("maintenance.automatic_backup_unknown_or_changed_entry".into());
            }
            certificates.push(certificate);
        }
        for certificate in certificates {
            let root = lease.directory.open_directory(OsStr::new(&certificate.label)).map_err(failure)?;
            for (path, stamp) in certificate.nodes.iter().filter(|(_, stamp)| !stamp.directory) {
                let (directory, name) = path.rsplit_once('/').unwrap_or(("", path));
                let parent = parent(&root, directory)?;
                let file = parent.open_file(OsStr::new(name), false).map_err(failure)?;
                let expected = file.snapshot().map_err(failure)?;
                if !stamp.matches(&Stamp::of(expected)?) { return Err("maintenance.automatic_backup_unknown_or_changed_entry".into()); }
                drop(file);
                parent.remove_owned_child(OsStr::new(name), expected).map_err(failure)?;
            }
            let mut directories = certificate.nodes.iter().filter(|(path, stamp)| !path.is_empty() && stamp.directory).collect::<Vec<_>>();
            directories.sort_by_key(|(path, _)| std::cmp::Reverse(path.matches('/').count()));
            for (path, stamp) in directories {
                let (directory, name) = path.rsplit_once('/').unwrap_or(("", path));
                let parent = parent(&root, directory)?;
                let child = parent.open_directory(OsStr::new(name)).map_err(failure)?;
                let expected = child.snapshot().map_err(failure)?;
                if !stamp.same_entity(&Stamp::of(expected)?) { return Err("maintenance.automatic_backup_unknown_or_changed_entry".into()); }
                drop(child);
                parent.remove_owned_child(OsStr::new(name), expected).map_err(failure)?;
            }
            let expected = root.snapshot().map_err(failure)?;
            if !certificate.nodes[""].same_entity(&Stamp::of(expected)?) { return Err("maintenance.automatic_backup_owner_mismatch".into()); }
            drop(root);
            lease.directory.remove_owned_child(OsStr::new(&certificate.label), expected).map_err(failure)?;
        }
        // Only compact owner/journal/result logs survive a completed cleanup, not per-file recovery indexes.
        for (name, expected) in records { lease.directory.remove_owned_child(OsStr::new(&name), expected).map_err(failure)?; }
        Ok(())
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
