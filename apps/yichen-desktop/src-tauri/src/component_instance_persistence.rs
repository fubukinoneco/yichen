use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use yichen_components::ComponentInstancePersistenceRecord;
use yichen_contracts::{ComponentInstanceRecord, ComponentInstanceState};

use crate::ipc::{random_hex, unix_time_ms};

const METADATA_SCHEMA_VERSION: u16 = 2;
const LEGACY_METADATA_SCHEMA_VERSION: u16 = 1;
const PRIMARY_FILE_NAME: &str = "instances-v2.json";
const RECOVERY_FILE_NAME: &str = "instances-v2.recovery.json";
const MAX_METADATA_BYTES: u64 = 1_048_576;
const QUARANTINE_KEEP_PER_CANDIDATE: usize = 2;
pub const MAX_PERSISTED_COMPONENT_INSTANCES: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComponentMetadataLoadSource {
    Empty,
    Primary,
    Recovery,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComponentMetadataLoadIssue {
    VersionUnsupported,
    SnapshotInvalid,
    ReadFailed,
}

impl ComponentMetadataLoadIssue {
    #[must_use]
    pub const fn cause_code(self) -> &'static str {
        match self {
            Self::VersionUnsupported => "component.metadata_version_unsupported",
            Self::SnapshotInvalid => "component.metadata_snapshot_invalid",
            Self::ReadFailed => "component.metadata_read_failed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComponentMetadataLoad {
    pub records: Vec<ComponentInstancePersistenceRecord>,
    pub source: ComponentMetadataLoadSource,
    pub had_invalid_candidate: bool,
    pub write_protected: bool,
    pub issue: Option<ComponentMetadataLoadIssue>,
}

#[derive(Clone)]
pub struct ComponentInstanceMetadataStore {
    identities_root: PathBuf,
    #[cfg(test)]
    fail_next_write: std::sync::Arc<std::sync::atomic::AtomicBool>,
    #[cfg(test)]
    fail_next_recovery_write: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ComponentMetadataSnapshot {
    schema_version: u16,
    generation: u64,
    person_id: String,
    saved_at_unix_ms: u64,
    records: Vec<ComponentInstancePersistenceRecord>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyComponentMetadataSnapshot {
    schema_version: u16,
    generation: u64,
    person_id: String,
    records: Vec<ComponentInstanceRecord>,
}

#[derive(Deserialize)]
struct VersionProbe {
    schema_version: u16,
}

struct Candidate {
    snapshot: ComponentMetadataSnapshot,
    source: ComponentMetadataLoadSource,
}

impl ComponentInstanceMetadataStore {
    pub fn new(identities_root: PathBuf) -> Result<Self, &'static str> {
        if !identities_root.is_absolute() || !identities_root.is_dir() {
            return Err("component.metadata_root_invalid");
        }
        let identities_root = identities_root
            .canonicalize()
            .map_err(|_| "component.metadata_root_invalid")?;
        Ok(Self {
            identities_root,
            #[cfg(test)]
            fail_next_write: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            #[cfg(test)]
            fail_next_recovery_write: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(
                false,
            )),
        })
    }

    pub fn load(&self, person_id: &str) -> Result<ComponentMetadataLoad, &'static str> {
        let directory = self.person_directory(person_id)?;
        if !secure_component_directory(&self.identities_root, person_id, false)? {
            return Ok(ComponentMetadataLoad {
                records: Vec::new(),
                source: ComponentMetadataLoadSource::Empty,
                had_invalid_candidate: false,
                write_protected: false,
                issue: None,
            });
        }
        let primary_path = directory.join(PRIMARY_FILE_NAME);
        let recovery_path = directory.join(RECOVERY_FILE_NAME);
        let primary_exists = path_entry_exists(&primary_path)?;
        let recovery_exists = path_entry_exists(&recovery_path)?;
        let primary = read_candidate(
            &primary_path,
            person_id,
            ComponentMetadataLoadSource::Primary,
        );
        let recovery = read_candidate(
            &recovery_path,
            person_id,
            ComponentMetadataLoadSource::Recovery,
        );
        let write_protected = matches!(
            &primary,
            Err(code) if *code == "component.metadata_version_unsupported"
        ) || matches!(
            &recovery,
            Err(code) if *code == "component.metadata_version_unsupported"
        );
        let had_invalid_candidate =
            (primary_exists && primary.is_err()) || (recovery_exists && recovery.is_err());
        let issue = [
            (primary_exists, primary.as_ref()),
            (recovery_exists, recovery.as_ref()),
        ]
        .into_iter()
        .filter(|(exists, _)| *exists)
        .filter_map(|(_, candidate)| match candidate {
            Ok(_) => None,
            Err(code) => Some(*code),
        })
        .filter_map(classify_load_issue)
        .max_by_key(|issue| load_issue_priority(*issue));
        let selected = [primary.ok().flatten(), recovery.ok().flatten()]
            .into_iter()
            .flatten()
            .max_by_key(|candidate| candidate.snapshot.generation);
        let Some(selected) = selected else {
            return Ok(ComponentMetadataLoad {
                records: Vec::new(),
                source: ComponentMetadataLoadSource::Empty,
                had_invalid_candidate,
                write_protected,
                issue,
            });
        };
        Ok(ComponentMetadataLoad {
            records: selected.snapshot.records,
            source: selected.source,
            had_invalid_candidate,
            write_protected,
            issue,
        })
    }

    pub fn save(
        &self,
        person_id: &str,
        records: &[ComponentInstancePersistenceRecord],
    ) -> Result<(), &'static str> {
        validate_records(person_id, records)?;
        #[cfg(test)]
        if self
            .fail_next_write
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err("component.metadata_write_failed");
        }
        let directory = self.person_directory(person_id)?;
        secure_component_directory(&self.identities_root, person_id, true)?;
        cleanup_write_artifacts(&directory)?;
        reject_unknown_versions(&directory, person_id)?;
        quarantine_invalid_candidates(&directory, person_id)?;
        let generation = current_generation(&directory, person_id)?
            .checked_add(1)
            .ok_or("component.metadata_generation_exhausted")?;
        let snapshot = ComponentMetadataSnapshot {
            schema_version: METADATA_SCHEMA_VERSION,
            generation,
            person_id: person_id.to_owned(),
            saved_at_unix_ms: unix_time_ms()?,
            records: records.to_vec(),
        };
        let bytes = serde_json::to_vec_pretty(&snapshot)
            .map_err(|_| "component.metadata_snapshot_invalid")?;
        if bytes.len() as u64 > MAX_METADATA_BYTES {
            return Err("component.metadata_snapshot_too_large");
        }
        replace_verified(&directory, PRIMARY_FILE_NAME, &bytes, person_id, generation)?;
        // Primary verification is the commit point. Recovery is redundant and
        // best-effort; a failed recovery refresh must not turn a durable commit
        // into a reported failure that callers would roll back in memory.
        #[cfg(test)]
        let skip_recovery = self
            .fail_next_recovery_write
            .swap(false, std::sync::atomic::Ordering::SeqCst);
        #[cfg(not(test))]
        let skip_recovery = false;
        if !skip_recovery {
            let _ = replace_verified(
                &directory,
                RECOVERY_FILE_NAME,
                &bytes,
                person_id,
                generation,
            );
        }
        Ok(())
    }

    fn person_directory(&self, person_id: &str) -> Result<PathBuf, &'static str> {
        if !valid_path_identifier(person_id) {
            return Err("component.metadata_person_invalid");
        }
        Ok(self.identities_root.join(person_id).join("components"))
    }

    pub(crate) fn activation_directory(
        &self,
        person_id: &str,
        create: bool,
    ) -> Result<Option<PathBuf>, &'static str> {
        let directory = self.person_directory(person_id)?;
        let person = directory.parent().ok_or("component.metadata_path_unsafe")?;
        for path in [person, directory.as_path()] {
            if !ensure_plain_directory(path, create)? {
                return Ok(None);
            }
            let metadata = fs::symlink_metadata(path).map_err(|_| "component.metadata_read_failed")?;
            if activation_unsafe_entry(&metadata) {
                return Err("component.metadata_path_unsafe");
            }
        }
        Ok(Some(directory))
    }

    pub(crate) fn inspiration_session_directory(
        &self,
        person_id: &str,
        create: bool,
    ) -> Result<Option<PathBuf>, &'static str> {
        let Some(components) = self.activation_directory(person_id, create)? else {
            return Ok(None);
        };
        let directory = components.join("inspiration-sessions");
        if !ensure_plain_directory(&directory, create)? {
            return Ok(None);
        }
        if activation_unsafe_entry(&fs::symlink_metadata(&directory).map_err(|_| "component.metadata_read_failed")?) {
            return Err("component.metadata_path_unsafe");
        }
        Ok(Some(directory))
    }

    #[cfg(test)]
    pub fn fail_next_write_for_test(&self) {
        self.fail_next_write
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    #[cfg(test)]
    pub fn fail_next_recovery_write_for_test(&self) {
        self.fail_next_recovery_write
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

fn classify_load_issue(code: &'static str) -> Option<ComponentMetadataLoadIssue> {
    match code {
        "component.metadata_version_unsupported" => {
            Some(ComponentMetadataLoadIssue::VersionUnsupported)
        }
        "component.metadata_read_failed" => Some(ComponentMetadataLoadIssue::ReadFailed),
        "component.metadata_snapshot_invalid" | "component.metadata_record_invalid" => {
            Some(ComponentMetadataLoadIssue::SnapshotInvalid)
        }
        _ => None,
    }
}

const fn load_issue_priority(issue: ComponentMetadataLoadIssue) -> u8 {
    match issue {
        ComponentMetadataLoadIssue::SnapshotInvalid => 1,
        ComponentMetadataLoadIssue::ReadFailed => 2,
        ComponentMetadataLoadIssue::VersionUnsupported => 3,
    }
}

fn reject_unknown_versions(directory: &Path, person_id: &str) -> Result<(), &'static str> {
    for (name, source) in [
        (PRIMARY_FILE_NAME, ComponentMetadataLoadSource::Primary),
        (RECOVERY_FILE_NAME, ComponentMetadataLoadSource::Recovery),
    ] {
        if matches!(
            read_candidate(&directory.join(name), person_id, source),
            Err("component.metadata_version_unsupported")
        ) {
            return Err("component.metadata_version_unsupported");
        }
    }
    Ok(())
}

fn quarantine_invalid_candidates(directory: &Path, person_id: &str) -> Result<(), &'static str> {
    for (name, source) in [
        (PRIMARY_FILE_NAME, ComponentMetadataLoadSource::Primary),
        (RECOVERY_FILE_NAME, ComponentMetadataLoadSource::Recovery),
    ] {
        let path = directory.join(name);
        cleanup_legacy_quarantine(directory, name)?;
        if path_entry_exists(&path)? && read_candidate(&path, person_id, source).is_err() {
            rotate_quarantine(directory, name)?;
            quarantine_candidate(&path, &quarantine_path(directory, name, 0))?;
        }
    }
    Ok(())
}

fn quarantine_candidate(path: &Path, quarantine: &Path) -> Result<(), &'static str> {
    let metadata = fs::symlink_metadata(path).map_err(|_| "component.metadata_read_failed")?;
    if !metadata.file_type().is_symlink() && !metadata.is_file() {
        return Err("component.metadata_path_unsafe");
    }
    fs::rename(path, quarantine).map_err(|_| "component.metadata_write_failed")
}

fn cleanup_legacy_quarantine(directory: &Path, file_name: &str) -> Result<(), &'static str> {
    let legacy_prefix = format!("{file_name}.rejected-");
    for entry in fs::read_dir(directory).map_err(|_| "component.metadata_read_failed")? {
        let entry = entry.map_err(|_| "component.metadata_read_failed")?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if name.starts_with(&legacy_prefix) {
            remove_quarantine_entry(&entry.path())?;
        }
    }
    Ok(())
}

fn rotate_quarantine(directory: &Path, file_name: &str) -> Result<(), &'static str> {
    for index in (0..QUARANTINE_KEEP_PER_CANDIDATE).rev() {
        let current = quarantine_path(directory, file_name, index);
        if !path_entry_exists(&current)? {
            continue;
        }
        if index + 1 == QUARANTINE_KEEP_PER_CANDIDATE {
            remove_quarantine_entry(&current)?;
        } else {
            let next = quarantine_path(directory, file_name, index + 1);
            if path_entry_exists(&next)? {
                remove_quarantine_entry(&next)?;
            }
            fs::rename(&current, next).map_err(|_| "component.metadata_write_failed")?;
        }
    }
    Ok(())
}

fn quarantine_path(directory: &Path, file_name: &str, index: usize) -> PathBuf {
    directory.join(format!("{file_name}.rejected.{index}"))
}

fn remove_quarantine_entry(path: &Path) -> Result<(), &'static str> {
    let metadata = fs::symlink_metadata(path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            "component.metadata_quarantine_missing"
        } else {
            "component.metadata_write_failed"
        }
    })?;
    if metadata.file_type().is_symlink() || metadata.is_file() {
        fs::remove_file(path).map_err(|_| "component.metadata_write_failed")
    } else {
        // Never recursively delete an attacker-controlled directory.
        Err("component.metadata_quarantine_unsafe")
    }
}

fn current_generation(directory: &Path, person_id: &str) -> Result<u64, &'static str> {
    let primary = read_candidate(
        &directory.join(PRIMARY_FILE_NAME),
        person_id,
        ComponentMetadataLoadSource::Primary,
    )
    .ok()
    .flatten();
    let recovery = read_candidate(
        &directory.join(RECOVERY_FILE_NAME),
        person_id,
        ComponentMetadataLoadSource::Recovery,
    )
    .ok()
    .flatten();
    Ok([primary, recovery]
        .into_iter()
        .flatten()
        .map(|candidate| candidate.snapshot.generation)
        .max()
        .unwrap_or(0))
}

fn read_candidate(
    path: &Path,
    expected_person_id: &str,
    source: ComponentMetadataLoadSource,
) -> Result<Option<Candidate>, &'static str> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("component.metadata_read_failed"),
    };
    if metadata.file_type().is_symlink()
        || !metadata.is_file()
        || metadata.len() > MAX_METADATA_BYTES
    {
        return Err("component.metadata_snapshot_invalid");
    }
    let bytes = fs::read(path).map_err(|_| "component.metadata_read_failed")?;
    let probe: VersionProbe =
        serde_json::from_slice(&bytes).map_err(|_| "component.metadata_snapshot_invalid")?;
    let snapshot = match probe.schema_version {
        METADATA_SCHEMA_VERSION => serde_json::from_slice::<ComponentMetadataSnapshot>(&bytes)
            .map_err(|_| "component.metadata_snapshot_invalid")?,
        LEGACY_METADATA_SCHEMA_VERSION => {
            let legacy = serde_json::from_slice::<LegacyComponentMetadataSnapshot>(&bytes)
                .map_err(|_| "component.metadata_snapshot_invalid")?;
            migrate_legacy(legacy)?
        }
        _ => return Err("component.metadata_version_unsupported"),
    };
    validate_snapshot(&snapshot, expected_person_id)?;
    Ok(Some(Candidate { snapshot, source }))
}

fn migrate_legacy(
    legacy: LegacyComponentMetadataSnapshot,
) -> Result<ComponentMetadataSnapshot, &'static str> {
    if legacy.schema_version != LEGACY_METADATA_SCHEMA_VERSION {
        return Err("component.metadata_version_unsupported");
    }
    Ok(ComponentMetadataSnapshot {
        schema_version: METADATA_SCHEMA_VERSION,
        generation: legacy.generation,
        person_id: legacy.person_id,
        saved_at_unix_ms: 1,
        records: legacy
            .records
            .into_iter()
            .map(|record| {
                let desired_state = match record.state {
                    ComponentInstanceState::Suspended => ComponentInstanceState::Suspended,
                    _ => ComponentInstanceState::Active,
                };
                ComponentInstancePersistenceRecord {
                    record,
                    desired_state,
                }
            })
            .collect(),
    })
}

fn validate_snapshot(
    snapshot: &ComponentMetadataSnapshot,
    expected_person_id: &str,
) -> Result<(), &'static str> {
    if snapshot.schema_version != METADATA_SCHEMA_VERSION
        || snapshot.generation == 0
        || snapshot.saved_at_unix_ms == 0
        || snapshot.person_id != expected_person_id
    {
        return Err("component.metadata_snapshot_invalid");
    }
    validate_records(&snapshot.person_id, &snapshot.records)
}

fn validate_records(
    person_id: &str,
    records: &[ComponentInstancePersistenceRecord],
) -> Result<(), &'static str> {
    if records.len() > MAX_PERSISTED_COMPONENT_INSTANCES {
        return Err("component.metadata_instance_limit_exceeded");
    }
    let mut ids = std::collections::BTreeSet::new();
    for persisted in records {
        persisted
            .record
            .validate()
            .map_err(|_| "component.metadata_record_invalid")?;
        if persisted.record.person_id != person_id
            || !matches!(
                persisted.desired_state,
                ComponentInstanceState::Active | ComponentInstanceState::Suspended
            )
            || !ids.insert(persisted.record.instance_id.as_str())
        {
            return Err("component.metadata_record_invalid");
        }
    }
    Ok(())
}

fn replace_verified(
    directory: &Path,
    file_name: &str,
    bytes: &[u8],
    person_id: &str,
    generation: u64,
) -> Result<(), &'static str> {
    let target = directory.join(file_name);
    let temporary = directory.join(format!(".{file_name}.{}.tmp", random_hex(8)?));
    let result = (|| {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .map_err(|_| "component.metadata_write_failed")?;
        file.write_all(bytes)
            .and_then(|()| file.sync_all())
            .map_err(|_| "component.metadata_write_failed")?;
        replace_file(directory, &temporary, &target)?;
        let persisted = read_candidate(&target, person_id, ComponentMetadataLoadSource::Primary)?
            .ok_or("component.metadata_write_verification_failed")?;
        if persisted.snapshot.generation != generation {
            return Err("component.metadata_write_verification_failed");
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = remove_owned_write_file(&temporary);
    }
    result
}

fn replace_file(directory: &Path, temporary: &Path, target: &Path) -> Result<(), &'static str> {
    if !path_entry_exists(target)? {
        return fs::rename(temporary, target).map_err(|_| "component.metadata_write_failed");
    }
    let target_name = target
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("component.metadata_write_failed")?;
    let displaced = directory.join(format!(".{target_name}.{}.bak", random_hex(8)?));
    fs::rename(target, &displaced).map_err(|_| "component.metadata_write_failed")?;
    if fs::rename(temporary, target).is_err() {
        let _ = fs::rename(&displaced, target);
        return Err("component.metadata_write_failed");
    }
    let _ = fs::remove_file(displaced);
    Ok(())
}

fn cleanup_write_artifacts(directory: &Path) -> Result<(), &'static str> {
    let mut backups = Vec::new();
    for entry in fs::read_dir(directory).map_err(|_| "component.metadata_read_failed")? {
        let entry = entry.map_err(|_| "component.metadata_read_failed")?;
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let is_temporary = [PRIMARY_FILE_NAME, RECOVERY_FILE_NAME]
            .iter()
            .any(|file_name| name.starts_with(&format!(".{file_name}.")) && name.ends_with(".tmp"));
        if is_temporary {
            remove_owned_write_file(&entry.path())?;
            continue;
        }
        for file_name in [PRIMARY_FILE_NAME, RECOVERY_FILE_NAME] {
            if name.starts_with(&format!(".{file_name}.")) && name.ends_with(".bak") {
                backups.push((file_name, entry.path()));
            }
        }
        if name.starts_with(".instances.")
            && ![PRIMARY_FILE_NAME, RECOVERY_FILE_NAME]
                .iter()
                .any(|file_name| name.starts_with(&format!(".{file_name}.")))
            && name.ends_with(".bak")
        {
            let both_targets_exist = path_entry_exists(&directory.join(PRIMARY_FILE_NAME))?
                && path_entry_exists(&directory.join(RECOVERY_FILE_NAME))?;
            if both_targets_exist {
                remove_owned_write_file(&entry.path())?;
            }
        }
    }
    backups.sort_by(|left, right| left.1.cmp(&right.1));
    for (file_name, backup) in backups {
        let target = directory.join(file_name);
        if path_entry_exists(&target)? {
            remove_owned_write_file(&backup)?;
        } else if is_plain_file_or_symlink(&backup)? {
            fs::rename(&backup, &target).map_err(|_| "component.metadata_write_failed")?;
        }
    }
    Ok(())
}

fn is_plain_file_or_symlink(path: &Path) -> Result<bool, &'static str> {
    let metadata = fs::symlink_metadata(path).map_err(|_| "component.metadata_read_failed")?;
    Ok(metadata.file_type().is_symlink() || metadata.is_file())
}

fn remove_owned_write_file(path: &Path) -> Result<(), &'static str> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() || metadata.is_file() => {
            fs::remove_file(path).map_err(|_| "component.metadata_write_failed")
        }
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err("component.metadata_write_failed"),
    }
}

fn valid_path_identifier(value: &str) -> bool {
    // PersonId is the lowercase hexadecimal SHA-256 of the identity key.
    // Enforcing the canonical contract also excludes traversal, ADS, trailing
    // dot/space aliases, and Windows device names (including extension forms).
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

fn path_entry_exists(path: &Path) -> Result<bool, &'static str> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err("component.metadata_read_failed"),
    }
}

fn secure_component_directory(
    identities_root: &Path,
    person_id: &str,
    create: bool,
) -> Result<bool, &'static str> {
    if !valid_path_identifier(person_id) {
        return Err("component.metadata_person_invalid");
    }
    let person_directory = identities_root.join(person_id);
    if !ensure_plain_directory(&person_directory, create)? {
        return Ok(false);
    }
    let component_directory = person_directory.join("components");
    ensure_plain_directory(&component_directory, create)
}

fn ensure_plain_directory(path: &Path, create: bool) -> Result<bool, &'static str> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && !create => return Ok(false),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir(path).map_err(|_| "component.metadata_write_failed")?;
            fs::symlink_metadata(path).map_err(|_| "component.metadata_write_failed")?
        }
        Err(_) => return Err("component.metadata_read_failed"),
    };
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err("component.metadata_path_unsafe");
    }
    Ok(true)
}

pub(crate) fn activation_unsafe_entry(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;
    use yichen_contracts::COMPONENT_INSTANCE_CONTRACT_VERSION;

    static NEXT_FIXTURE: AtomicU64 = AtomicU64::new(1);

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "yichen-component-metadata-{}-{}",
                std::process::id(),
                NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).expect("fixture");
            Self(path)
        }

        fn person_directory(&self, person_id: &str) -> PathBuf {
            self.0.join(person_id).join("components")
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).expect("cleanup");
        }
    }

    fn person(character: char) -> String {
        character.to_string().repeat(64)
    }

    fn persisted(person_id: &str, instance_id: &str) -> ComponentInstancePersistenceRecord {
        ComponentInstancePersistenceRecord {
            record: ComponentInstanceRecord {
                contract_version: COMPONENT_INSTANCE_CONTRACT_VERSION,
                instance_id: instance_id.to_owned(),
                component_id: "yichen.journal".to_owned(),
                component_version: "0.2.0".to_owned(),
                person_id: person_id.to_owned(),
                workspace_id: "workspace-01".to_owned(),
                desktop_session_id: "desktop-personal".to_owned(),
                instance_label: None,
                state: ComponentInstanceState::Active,
                revision: 1,
                created_at_unix_ms: 1,
            },
            desired_state: ComponentInstanceState::Active,
        }
    }

    #[test]
    fn metadata_round_trip_is_identity_scoped_and_contains_no_runtime_payload() {
        let root = Fixture::new();
        let store = ComponentInstanceMetadataStore::new(root.0.clone()).expect("store");
        let first = person('a');
        let second = person('b');
        store
            .save(&first, &[persisted(&first, "instance-first")])
            .expect("save first");
        store
            .save(&second, &[persisted(&second, "instance-second")])
            .expect("save second");
        assert_eq!(store.load(&first).expect("load first").records.len(), 1);
        assert_eq!(store.load(&second).expect("load second").records.len(), 1);
        let raw =
            fs::read_to_string(root.person_directory(&first).join(PRIMARY_FILE_NAME)).expect("raw");
        for forbidden in [
            "status",
            "commands",
            "content",
            "file_reference",
            "music_bytes",
        ] {
            assert!(
                !raw.contains(forbidden),
                "forbidden runtime payload: {forbidden}"
            );
        }
    }

    #[test]
    fn metadata_round_trip_preserves_label_and_reads_pre_label_snapshots() {
        let root = Fixture::new();
        let store = ComponentInstanceMetadataStore::new(root.0.clone()).expect("store");
        let person_id = person('f');
        let mut labeled = persisted(&person_id, "instance-labeled");
        labeled.record.instance_label = Some("我的日志".to_owned());
        store
            .save(&person_id, std::slice::from_ref(&labeled))
            .expect("save label");
        assert_eq!(
            store.load(&person_id).expect("load label").records[0]
                .record
                .instance_label
                .as_deref(),
            Some("我的日志")
        );

        let path = root.person_directory(&person_id).join(PRIMARY_FILE_NAME);
        let mut snapshot: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).expect("read snapshot")).expect("json");
        snapshot["generation"] = serde_json::json!(2);
        snapshot["records"][0]["record"]
            .as_object_mut()
            .expect("record")
            .remove("instance_label");
        fs::write(
            &path,
            serde_json::to_vec_pretty(&snapshot).expect("serialize legacy snapshot"),
        )
        .expect("write legacy snapshot");
        let loaded = store.load(&person_id).expect("load pre-label snapshot");
        assert_eq!(loaded.source, ComponentMetadataLoadSource::Primary);
        assert_eq!(loaded.records[0].record.instance_label, None);
    }

    #[test]
    fn corrupt_primary_recovers_the_last_verified_snapshot() {
        let root = Fixture::new();
        let store = ComponentInstanceMetadataStore::new(root.0.clone()).expect("store");
        let person_id = person('c');
        let expected = persisted(&person_id, "instance-recovery");
        store
            .save(&person_id, std::slice::from_ref(&expected))
            .expect("save");
        fs::write(
            root.person_directory(&person_id).join(PRIMARY_FILE_NAME),
            b"{broken",
        )
        .expect("corrupt primary");
        let loaded = store.load(&person_id).expect("recover");
        assert_eq!(loaded.source, ComponentMetadataLoadSource::Recovery);
        assert!(loaded.had_invalid_candidate);
        assert_eq!(
            loaded.issue,
            Some(ComponentMetadataLoadIssue::SnapshotInvalid)
        );
        assert_eq!(loaded.records, vec![expected]);
    }

    #[test]
    fn legacy_v1_migrates_lifecycle_intent_without_runtime_content() {
        let root = Fixture::new();
        let store = ComponentInstanceMetadataStore::new(root.0.clone()).expect("store");
        let person_id = person('d');
        let directory = root.person_directory(&person_id);
        fs::create_dir_all(&directory).expect("directory");
        let mut suspended = persisted(&person_id, "instance-legacy").record;
        suspended.state = ComponentInstanceState::Suspended;
        fs::write(
            directory.join(PRIMARY_FILE_NAME),
            serde_json::to_vec(&serde_json::json!({
                "schema_version": 1,
                "generation": 7,
                "person_id": person_id,
                "records": [suspended]
            }))
            .expect("legacy json"),
        )
        .expect("legacy");
        let loaded = store.load(&person_id).expect("migrate");
        assert_eq!(
            loaded.records[0].desired_state,
            ComponentInstanceState::Suspended
        );
    }

    #[test]
    fn unknown_future_version_is_fail_closed_and_never_overwritten() {
        let root = Fixture::new();
        let store = ComponentInstanceMetadataStore::new(root.0.clone()).expect("store");
        let person_id = person('e');
        let directory = root.person_directory(&person_id);
        fs::create_dir_all(&directory).expect("directory");
        let path = directory.join(PRIMARY_FILE_NAME);
        let future = br#"{"schema_version":3,"generation":9,"future":true}"#;
        fs::write(&path, future).expect("future");
        let loaded = store.load(&person_id).expect("load protected");
        assert!(loaded.write_protected);
        assert_eq!(
            loaded.issue,
            Some(ComponentMetadataLoadIssue::VersionUnsupported)
        );
        assert!(loaded.records.is_empty());
        assert_eq!(
            store.save(&person_id, &[]),
            Err("component.metadata_version_unsupported")
        );
        assert_eq!(fs::read(path).expect("unchanged"), future);
    }

    #[test]
    fn primary_commit_remains_successful_when_recovery_refresh_fails() {
        let root = Fixture::new();
        let store = ComponentInstanceMetadataStore::new(root.0.clone()).expect("store");
        let person_id = person('f');
        store
            .save(&person_id, &[persisted(&person_id, "instance-old")])
            .expect("initial");
        store.fail_next_recovery_write_for_test();
        let current = persisted(&person_id, "instance-current");
        store
            .save(&person_id, std::slice::from_ref(&current))
            .expect("primary is commit point");
        assert_eq!(store.load(&person_id).expect("load").records, vec![current]);
    }

    #[test]
    fn bounded_count_is_enforced_before_writing() {
        let root = Fixture::new();
        let store = ComponentInstanceMetadataStore::new(root.0.clone()).expect("store");
        let person_id = person('1');
        let records = (0..=MAX_PERSISTED_COMPONENT_INSTANCES)
            .map(|index| persisted(&person_id, &format!("instance-{index:04}")))
            .collect::<Vec<_>>();
        assert_eq!(
            store.save(&person_id, &records),
            Err("component.metadata_instance_limit_exceeded")
        );
        assert!(
            !root
                .person_directory(&person_id)
                .join(PRIMARY_FILE_NAME)
                .exists()
        );
    }

    #[test]
    fn person_path_requires_the_canonical_identity_hash() {
        let root = Fixture::new();
        let store = ComponentInstanceMetadataStore::new(root.0.clone()).expect("store");
        let invalid = [
            ".",
            "..",
            "...",
            " person",
            "person ",
            "person.",
            "person:ads",
            "CON",
            "con.json",
            "PRN",
            "AUX.txt",
            "NUL",
            "COM1",
            "com9.log",
            "LPT1",
            "lpt9.json",
        ]
        .into_iter()
        .map(str::to_owned)
        .chain(["A".repeat(64), "g".repeat(64)]);
        for invalid in invalid {
            assert_eq!(
                store.load(&invalid),
                Err("component.metadata_person_invalid"),
                "accepted unsafe identity path {invalid:?}"
            );
        }
        assert!(store.load(&person('a')).is_ok());
    }

    #[test]
    fn repeated_corruption_keeps_a_fixed_quarantine_budget() {
        let root = Fixture::new();
        let store = ComponentInstanceMetadataStore::new(root.0.clone()).expect("store");
        let person_id = person('2');
        let directory = root.person_directory(&person_id);
        store
            .save(&person_id, &[persisted(&person_id, "instance-initial")])
            .expect("initial");
        fs::write(
            directory.join(format!("{PRIMARY_FILE_NAME}.rejected-legacy")),
            b"legacy",
        )
        .expect("legacy quarantine");
        for index in 0..6 {
            fs::write(directory.join(PRIMARY_FILE_NAME), b"{broken-primary")
                .expect("corrupt primary");
            fs::write(directory.join(RECOVERY_FILE_NAME), b"{broken-recovery")
                .expect("corrupt recovery");
            store
                .save(
                    &person_id,
                    &[persisted(&person_id, &format!("instance-{index}"))],
                )
                .expect("recover and replace");
        }
        let names = fs::read_dir(&directory)
            .expect("metadata directory")
            .map(|entry| {
                entry
                    .expect("metadata entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect::<Vec<_>>();
        assert!(
            names
                .iter()
                .filter(|name| name.starts_with(&format!("{PRIMARY_FILE_NAME}.rejected.")))
                .count()
                <= QUARANTINE_KEEP_PER_CANDIDATE
        );
        assert!(
            names
                .iter()
                .filter(|name| name.starts_with(&format!("{RECOVERY_FILE_NAME}.rejected.")))
                .count()
                <= QUARANTINE_KEEP_PER_CANDIDATE
        );
        assert!(!names.iter().any(|name| name.contains("rejected-legacy")));
    }

    #[test]
    fn stale_owned_write_artifacts_are_cleaned_without_removing_directories() {
        let root = Fixture::new();
        let store = ComponentInstanceMetadataStore::new(root.0.clone()).expect("store");
        let person_id = person('3');
        let directory = root.person_directory(&person_id);
        store
            .save(&person_id, &[persisted(&person_id, "instance-initial")])
            .expect("initial");
        for index in 0..12 {
            fs::write(
                directory.join(format!(".{PRIMARY_FILE_NAME}.{index}.tmp")),
                b"stale",
            )
            .expect("temporary");
            fs::write(
                directory.join(format!(".{RECOVERY_FILE_NAME}.{index}.bak")),
                b"stale",
            )
            .expect("backup");
            fs::write(directory.join(format!(".instances.{index}.bak")), b"stale")
                .expect("legacy backup");
        }
        let attacker_directory = directory.join(format!(".{PRIMARY_FILE_NAME}.unsafe.tmp"));
        fs::create_dir(&attacker_directory).expect("attacker directory fixture");

        store
            .save(&person_id, &[persisted(&person_id, "instance-next")])
            .expect("save cleans artifacts");

        let stale_files = fs::read_dir(&directory)
            .expect("metadata directory")
            .filter_map(Result::ok)
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| {
                (name.starts_with(&format!(".{PRIMARY_FILE_NAME}."))
                    || name.starts_with(&format!(".{RECOVERY_FILE_NAME}."))
                    || name.starts_with(".instances."))
                    && (name.ends_with(".tmp") || name.ends_with(".bak"))
            })
            .collect::<Vec<_>>();
        assert!(stale_files.is_empty(), "stale artifacts: {stale_files:?}");
        assert!(attacker_directory.is_dir());
    }
}
