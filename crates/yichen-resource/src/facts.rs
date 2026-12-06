use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use yichen_contracts::{
    FileReferenceCapability, ResourceBoundaryEntryKind, ResourceFactCount, ResourceLocalFacts,
    ResourceLocalFactsStatus,
};
use yichen_files::{ControlledFileRegistry, FileAccessScope};

use crate::{
    CredentialFileLock, ResourceCredentialPackage, read_package, recover_backup, require_ycr_file,
};

const MAX_FACT_ENTRIES: u64 = 250_000;
const MAX_FACT_DEPTH: usize = 64;

pub struct ResourceLocalFactExtractor<'a> {
    registry: &'a ControlledFileRegistry,
}

impl<'a> ResourceLocalFactExtractor<'a> {
    #[must_use]
    pub const fn new(registry: &'a ControlledFileRegistry) -> Self {
        Self { registry }
    }

    pub fn extract(
        &self,
        credential_reference_id: &str,
        scope: &FileAccessScope,
        now_unix_ms: u64,
    ) -> Result<ResourceLocalFacts, ResourceLocalFactError> {
        if now_unix_ms == 0 {
            return Err(fact_error(ResourceLocalFactErrorKind::InvalidRequest));
        }
        let resolved = self
            .registry
            .resolve(
                credential_reference_id,
                scope,
                FileReferenceCapability::Read,
                now_unix_ms,
            )
            .map_err(|_| fact_error(ResourceLocalFactErrorKind::ReferenceRejected))?;
        require_ycr_file(resolved.as_path(), resolved.kind())
            .map_err(|_| fact_error(ResourceLocalFactErrorKind::ReferenceRejected))?;
        let _lock = CredentialFileLock::acquire(resolved.as_path())
            .map_err(|_| fact_error(ResourceLocalFactErrorKind::CredentialUnavailable))?;
        recover_backup(resolved.as_path())
            .map_err(|_| fact_error(ResourceLocalFactErrorKind::CredentialUnavailable))?;
        let package = read_package(resolved.as_path())
            .map_err(|_| fact_error(ResourceLocalFactErrorKind::CredentialInvalid))?;
        extract_local_facts(resolved.as_path(), &package, now_unix_ms)
    }
}

pub(crate) fn extract_local_facts(
    credential_path: &Path,
    package: &ResourceCredentialPackage,
    inspected_at_unix_ms: u64,
) -> Result<ResourceLocalFacts, ResourceLocalFactError> {
    if inspected_at_unix_ms == 0 {
        return Err(fact_error(ResourceLocalFactErrorKind::InvalidRequest));
    }
    let container = credential_path
        .parent()
        .ok_or_else(|| fact_error(ResourceLocalFactErrorKind::BoundaryUnavailable))?
        .canonicalize()
        .map_err(|_| fact_error(ResourceLocalFactErrorKind::BoundaryUnavailable))?;
    let mut excluded_index_outputs: BTreeSet<PathBuf> = package
        .manifest
        .associated_files
        .iter()
        .filter(|item| {
            item.relation_type == "xingshi.index_output"
                || item.relation_type.starts_with("xingshi.parse.")
        })
        .filter_map(|item| container.join(&item.relative_ref).canonicalize().ok())
        .filter(|path| path.starts_with(&container))
        .collect();
    if let Ok(credential) = credential_path.canonicalize()
        && credential.starts_with(&container)
    {
        excluded_index_outputs.insert(credential);
    }
    let mut accumulator = FactAccumulator {
        excluded_index_outputs,
        ..FactAccumulator::default()
    };
    for entry in &package.manifest.entries {
        if accumulator.visited_entries >= MAX_FACT_ENTRIES {
            accumulator.truncated = true;
            break;
        }
        if entry.kind == ResourceBoundaryEntryKind::Virtual {
            accumulator.missing = true;
            continue;
        }
        let unresolved = container.join(Path::new(&entry.relative_ref));
        let Ok(path) = unresolved.canonicalize() else {
            accumulator.missing = true;
            continue;
        };
        if !path.starts_with(&container) {
            accumulator.missing = true;
            continue;
        }
        match entry.kind {
            ResourceBoundaryEntryKind::File if path.is_file() => {
                accumulator.inspect_file(&path)?;
            }
            ResourceBoundaryEntryKind::Directory if path.is_dir() => {
                accumulator.inspect_directory(&path)?;
            }
            _ => accumulator.missing = true,
        }
    }
    let primary = Path::new(&package.credential.primary_entry);
    let primary_file_name = (if package.credential.primary_entry == "." {
        container.file_name()
    } else {
        primary.file_name()
    })
    .and_then(|name| name.to_str())
    .filter(|name| !name.is_empty())
    .ok_or_else(|| fact_error(ResourceLocalFactErrorKind::BoundaryUnavailable))?
    .to_owned();
    let primary_extension = normalized_extension(primary);
    let primary_media_type = package
        .manifest
        .entries
        .iter()
        .find(|entry| entry.relative_ref == package.credential.primary_entry)
        .and_then(|entry| entry.media_type.clone())
        .or_else(|| primary_extension.as_deref().map(media_type_for_extension));
    let status = if accumulator.truncated {
        ResourceLocalFactsStatus::Truncated
    } else if accumulator.missing {
        ResourceLocalFactsStatus::MissingEntries
    } else {
        ResourceLocalFactsStatus::Complete
    };
    let facts = ResourceLocalFacts {
        resource_id: package.credential.resource_id,
        credential_revision: package.credential.credential_revision,
        primary_file_name,
        primary_extension,
        primary_media_type,
        file_count: accumulator.file_count,
        directory_count: accumulator.directory_count,
        total_size_bytes: accumulator.total_size_bytes,
        earliest_created_at_unix_ms: accumulator.earliest_created_at_unix_ms,
        effective_modified_at_unix_ms: accumulator.effective_modified_at_unix_ms,
        inspected_at_unix_ms,
        extension_counts: counts(accumulator.extension_counts),
        media_type_counts: counts(accumulator.media_type_counts),
        status,
    };
    facts
        .validate()
        .map_err(|_| fact_error(ResourceLocalFactErrorKind::FactIntegrity))?;
    Ok(facts)
}

#[derive(Default)]
struct FactAccumulator {
    seen: BTreeSet<PathBuf>,
    excluded_index_outputs: BTreeSet<PathBuf>,
    visited_entries: u64,
    file_count: u64,
    directory_count: u64,
    total_size_bytes: u64,
    earliest_created_at_unix_ms: Option<u64>,
    effective_modified_at_unix_ms: Option<u64>,
    extension_counts: BTreeMap<String, u64>,
    media_type_counts: BTreeMap<String, u64>,
    missing: bool,
    truncated: bool,
}

impl FactAccumulator {
    fn inspect_file(&mut self, path: &Path) -> Result<(), ResourceLocalFactError> {
        if self.excluded_index_outputs.contains(path) {
            return Ok(());
        }
        if !self.seen.insert(path.to_path_buf()) {
            return Ok(());
        }
        if self.visited_entries >= MAX_FACT_ENTRIES {
            self.truncated = true;
            return Ok(());
        }
        let metadata = fs::metadata(path)
            .map_err(|_| fact_error(ResourceLocalFactErrorKind::BoundaryUnavailable))?;
        if !metadata.is_file() {
            self.missing = true;
            return Ok(());
        }
        self.visited_entries = self.visited_entries.saturating_add(1);
        self.file_count = self.file_count.saturating_add(1);
        self.total_size_bytes = self.total_size_bytes.saturating_add(metadata.len());
        self.record_times(&metadata);
        let extension = normalized_extension(path).unwrap_or_else(|| "none".to_owned());
        increment(&mut self.extension_counts, &extension);
        increment(
            &mut self.media_type_counts,
            &media_type_for_extension(&extension),
        );
        Ok(())
    }

    fn inspect_directory(&mut self, root: &Path) -> Result<(), ResourceLocalFactError> {
        let mut stack = vec![(root.to_path_buf(), 0_usize)];
        while let Some((directory, depth)) = stack.pop() {
            if self.excluded_index_outputs.contains(&directory) {
                continue;
            }
            if self.visited_entries >= MAX_FACT_ENTRIES {
                self.truncated = true;
                break;
            }
            if self.seen.insert(directory.clone()) {
                let metadata = fs::metadata(&directory)
                    .map_err(|_| fact_error(ResourceLocalFactErrorKind::BoundaryUnavailable))?;
                self.visited_entries = self.visited_entries.saturating_add(1);
                self.directory_count = self.directory_count.saturating_add(1);
                self.record_times(&metadata);
            }
            let mut entries = fs::read_dir(&directory)
                .map_err(|_| fact_error(ResourceLocalFactErrorKind::BoundaryUnavailable))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| fact_error(ResourceLocalFactErrorKind::BoundaryUnavailable))?;
            entries.sort_by_key(std::fs::DirEntry::file_name);
            let mut children = Vec::new();
            for entry in entries {
                if self.visited_entries >= MAX_FACT_ENTRIES {
                    self.truncated = true;
                    break;
                }
                let file_type = entry
                    .file_type()
                    .map_err(|_| fact_error(ResourceLocalFactErrorKind::BoundaryUnavailable))?;
                if file_type.is_symlink() {
                    continue;
                }
                if file_type.is_file() {
                    self.inspect_file(&entry.path())?;
                } else if file_type.is_dir() {
                    if depth < MAX_FACT_DEPTH {
                        children.push(entry.path());
                    } else {
                        self.truncated = true;
                    }
                }
            }
            children.reverse();
            stack.extend(children.into_iter().map(|path| (path, depth + 1)));
        }
        Ok(())
    }

    fn record_times(&mut self, metadata: &fs::Metadata) {
        if let Ok(created) = metadata.created().and_then(system_time_ms) {
            self.earliest_created_at_unix_ms = Some(
                self.earliest_created_at_unix_ms
                    .map_or(created, |current| current.min(created)),
            );
        }
        if let Ok(modified) = metadata.modified().and_then(system_time_ms) {
            self.effective_modified_at_unix_ms = Some(
                self.effective_modified_at_unix_ms
                    .map_or(modified, |current| current.max(modified)),
            );
        }
    }
}

fn system_time_ms(value: SystemTime) -> Result<u64, std::io::Error> {
    let duration = value.duration_since(UNIX_EPOCH).map_err(|_| {
        std::io::Error::new(std::io::ErrorKind::InvalidData, "time before unix epoch")
    })?;
    u64::try_from(duration.as_millis())
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "time overflow"))
}

fn normalized_extension(path: &Path) -> Option<String> {
    path.extension()
        .and_then(|value| value.to_str())
        .filter(|value| !value.is_empty() && value.len() <= 32)
        .map(str::to_ascii_lowercase)
}

fn media_type_for_extension(extension: &str) -> String {
    match extension {
        "txt" | "md" | "csv" | "log" => "text/plain",
        "html" | "htm" => "text/html",
        "json" => "application/json",
        "pdf" => "application/pdf",
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "flac" => "audio/flac",
        "mp4" => "video/mp4",
        "mkv" => "video/x-matroska",
        "zip" => "application/zip",
        "7z" => "application/x-7z-compressed",
        _ => "application/octet-stream",
    }
    .to_owned()
}

fn increment(counts: &mut BTreeMap<String, u64>, value: &str) {
    let count = counts.entry(value.to_owned()).or_default();
    *count = count.saturating_add(1);
}

fn counts(values: BTreeMap<String, u64>) -> Vec<ResourceFactCount> {
    values
        .into_iter()
        .map(|(value, count)| ResourceFactCount { value, count })
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResourceLocalFactErrorKind {
    InvalidRequest,
    ReferenceRejected,
    CredentialUnavailable,
    CredentialInvalid,
    BoundaryUnavailable,
    FactIntegrity,
}

pub struct ResourceLocalFactError {
    kind: ResourceLocalFactErrorKind,
}

impl ResourceLocalFactError {
    #[must_use]
    pub const fn kind(&self) -> ResourceLocalFactErrorKind {
        self.kind
    }
}

impl fmt::Debug for ResourceLocalFactError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ResourceLocalFactError")
            .field("kind", &self.kind)
            .finish()
    }
}

impl fmt::Display for ResourceLocalFactError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "YiChen resource local fact error: {:?}",
            self.kind
        )
    }
}

impl std::error::Error for ResourceLocalFactError {}

const fn fact_error(kind: ResourceLocalFactErrorKind) -> ResourceLocalFactError {
    ResourceLocalFactError { kind }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicU64, Ordering};

    use yichen_contracts::{
        ResourceAssociatedFile, ResourceBoundaryEntry, ResourceBoundaryKind,
        ResourceBoundaryManifest, ResourceCredential,
    };

    use super::*;

    static SEQUENCE: AtomicU64 = AtomicU64::new(1);

    #[test]
    fn directory_facts_count_metadata_without_reading_contents() {
        let root = std::env::temp_dir().join(format!(
            "yichen-resource-facts-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(root.join("project/src")).expect("directories");
        fs::write(root.join("project/readme.md"), b"abc").expect("readme");
        fs::write(root.join("project/src/main.rs"), b"12345").expect("source");
        fs::write(root.join("project/yichen-index.json"), b"generated").expect("index output");
        let package = ResourceCredentialPackage {
            credential: ResourceCredential {
                schema_id: "yichen.resource_credential".to_owned(),
                schema_version: 1,
                resource_id: 7,
                credential_revision: 2,
                created_at_unix_ms: 1,
                updated_at_unix_ms: 2,
                display_name: "Project".to_owned(),
                boundary_kind: ResourceBoundaryKind::Directory,
                primary_entry: "project".to_owned(),
                manifest_ref: "manifest.json".to_owned(),
                extensions: BTreeMap::new(),
            },
            manifest: ResourceBoundaryManifest {
                schema_id: "yichen.resource_manifest".to_owned(),
                schema_version: 1,
                resource_id: 7,
                credential_revision: 2,
                container_relative_root: ".".to_owned(),
                primary_entry: "project".to_owned(),
                entries: vec![ResourceBoundaryEntry {
                    relative_ref: "project".to_owned(),
                    kind: ResourceBoundaryEntryKind::Directory,
                    media_type: None,
                    size_bytes: None,
                    modified_at_unix_ms: None,
                }],
                include_rules: vec!["project/**".to_owned()],
                exclude_rules: Vec::new(),
                associated_files: vec![ResourceAssociatedFile {
                    association_id: "generated-index".to_owned(),
                    relation_type: "xingshi.index_output".to_owned(),
                    relative_ref: "project/yichen-index.json".to_owned(),
                    media_type: "application/json".to_owned(),
                    display_name: "Generated index".to_owned(),
                    created_at_unix_ms: 3,
                    updated_at_unix_ms: 3,
                    producer: "xingshi.resource_index".to_owned(),
                    schema_ref: Some("yichen.xingshi.resource_index_result.v1".to_owned()),
                    extensions: BTreeMap::new(),
                }],
            },
            extension_metadata: BTreeMap::new(),
        };
        let facts =
            extract_local_facts(&root.join("project.ycr"), &package, 10).expect("extract facts");
        assert_eq!(facts.file_count, 2);
        assert_eq!(facts.directory_count, 2);
        assert_eq!(facts.total_size_bytes, 8);
        assert_eq!(facts.status, ResourceLocalFactsStatus::Complete);
        assert_eq!(
            facts
                .extension_counts
                .iter()
                .map(|item| item.value.as_str())
                .collect::<Vec<_>>(),
            vec!["md", "rs"]
        );
        fs::remove_dir_all(root).expect("cleanup");
    }
}
