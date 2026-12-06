//! Stage-one technical facts collected from OS metadata plus bounded media
//! header probes.
//!
//! Media probes read only bounded container/header prefixes. Directories are
//! enumerated at most one level, and only when the accepted boundary did not
//! already retain that count.

use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use yichen_contracts::{
    ResourceBoundaryEntryKind as ContractBoundaryEntryKind, ResourceManagerFactCompleteness,
    ResourceManagerItemLightweightTechnicalFacts, ResourceManagerItemScriptFacts,
};

use crate::resource_boundary_index::{
    ResourceBoundaryEntryKind, ResourceBoundaryItemProjection, scan_resource_boundary,
};
use crate::technical_facets::probe_resource_item_technical_facets;

pub const RESOURCE_BOUNDARY_LIGHTWEIGHT_TECHNICAL_PROBE_VERSION: u16 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResourceSourceDisposition {
    Candidate,
    AuxiliarySystemFile,
}

#[must_use]
pub fn resource_source_disposition(path: &Path) -> ResourceSourceDisposition {
    let Some(file_name) = path.file_name().and_then(|value| value.to_str()) else {
        return ResourceSourceDisposition::Candidate;
    };
    let normalized = file_name.to_ascii_lowercase();
    if matches!(
        normalized.as_str(),
        "thumbs.db"
            | "ehthumbs.db"
            | "ehthumbs_vista.db"
            | "desktop.ini"
            | ".ds_store"
            | "iconcache.db"
    ) {
        ResourceSourceDisposition::AuxiliarySystemFile
    } else {
        ResourceSourceDisposition::Candidate
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResourceBoundaryLightweightTechnicalErrorKind {
    InvalidInput,
    SourceUnavailable,
    SourceChanged,
}

#[derive(Debug)]
pub(crate) struct ResourceBoundaryLightweightTechnicalError {
    kind: ResourceBoundaryLightweightTechnicalErrorKind,
}

impl ResourceBoundaryLightweightTechnicalError {
    #[must_use]
    pub(crate) const fn kind(&self) -> ResourceBoundaryLightweightTechnicalErrorKind {
        self.kind
    }
}

pub(crate) fn collect_resource_boundary_lightweight_technical_facts(
    package_root: &Path,
    boundary: &ResourceBoundaryItemProjection,
    source_fingerprint_sha256: &str,
    inspected_at_unix_ms: u64,
) -> Result<ResourceManagerItemScriptFacts, ResourceBoundaryLightweightTechnicalError> {
    if inspected_at_unix_ms == 0
        || !valid_sha256(source_fingerprint_sha256)
        || boundary.boundary_relative_path.is_empty()
    {
        return Err(technical_error(
            ResourceBoundaryLightweightTechnicalErrorKind::InvalidInput,
        ));
    }
    let relative_path = normalized_boundary_path(&boundary.boundary_relative_path)?;
    let canonical_root = package_root.canonicalize().map_err(|_| {
        technical_error(ResourceBoundaryLightweightTechnicalErrorKind::SourceUnavailable)
    })?;
    if !canonical_root.is_dir() {
        return Err(technical_error(
            ResourceBoundaryLightweightTechnicalErrorKind::SourceUnavailable,
        ));
    }
    let unresolved = canonical_root.join(&relative_path);
    let source_metadata = fs::symlink_metadata(&unresolved).map_err(|_| {
        technical_error(ResourceBoundaryLightweightTechnicalErrorKind::SourceUnavailable)
    })?;
    if source_metadata.file_type().is_symlink() {
        return Err(technical_error(
            ResourceBoundaryLightweightTechnicalErrorKind::SourceChanged,
        ));
    }
    let canonical_source = unresolved.canonicalize().map_err(|_| {
        technical_error(ResourceBoundaryLightweightTechnicalErrorKind::SourceUnavailable)
    })?;
    if !canonical_source.starts_with(&canonical_root) {
        return Err(technical_error(
            ResourceBoundaryLightweightTechnicalErrorKind::SourceChanged,
        ));
    }

    let modified_at_unix_ms = source_metadata
        .modified()
        .ok()
        .and_then(system_time_unix_ms)
        .ok_or_else(|| {
            technical_error(ResourceBoundaryLightweightTechnicalErrorKind::SourceUnavailable)
        })?;
    if boundary
        .metadata
        .modified_at_unix_ms
        .is_some_and(|expected| expected != modified_at_unix_ms)
    {
        return Err(technical_error(
            ResourceBoundaryLightweightTechnicalErrorKind::SourceChanged,
        ));
    }

    let (kind, file_extension, file_size_bytes, direct_child_count) = match boundary.metadata.kind {
        ResourceBoundaryEntryKind::File if source_metadata.is_file() => {
            let file_size_bytes = source_metadata.len();
            let file_extension = canonical_source
                .file_name()
                .and_then(|name| Path::new(name).extension())
                .and_then(|extension| extension.to_str())
                .filter(|extension| !extension.is_empty())
                .map(str::to_ascii_lowercase);
            if boundary.metadata.size_bytes != Some(file_size_bytes)
                || boundary.metadata.file_extension != file_extension
                || boundary.metadata.immediate_entry_count.is_some()
            {
                return Err(technical_error(
                    ResourceBoundaryLightweightTechnicalErrorKind::SourceChanged,
                ));
            }
            (
                ContractBoundaryEntryKind::File,
                file_extension,
                Some(file_size_bytes),
                None,
            )
        }
        ResourceBoundaryEntryKind::Directory if source_metadata.is_dir() => {
            if boundary.metadata.size_bytes.is_some() || boundary.metadata.file_extension.is_some()
            {
                return Err(technical_error(
                    ResourceBoundaryLightweightTechnicalErrorKind::InvalidInput,
                ));
            }
            let direct_child_count = if let Some(count) = boundary.metadata.immediate_entry_count {
                count
            } else {
                let scan = scan_resource_boundary(
                    &canonical_root,
                    Path::new(&boundary.boundary_relative_path),
                )
                .map_err(|_| {
                    technical_error(
                        ResourceBoundaryLightweightTechnicalErrorKind::SourceUnavailable,
                    )
                })?;
                u32::try_from(scan.entries.len()).map_err(|_| {
                    technical_error(
                        ResourceBoundaryLightweightTechnicalErrorKind::SourceUnavailable,
                    )
                })?
            };
            (
                ContractBoundaryEntryKind::Directory,
                None,
                None,
                Some(direct_child_count),
            )
        }
        ResourceBoundaryEntryKind::File | ResourceBoundaryEntryKind::Directory => {
            return Err(technical_error(
                ResourceBoundaryLightweightTechnicalErrorKind::SourceChanged,
            ));
        }
    };

    let detected_formats = file_extension.iter().cloned().collect();
    let technical_probe = if kind == ContractBoundaryEntryKind::File {
        probe_resource_item_technical_facets(
            &canonical_source,
            file_extension.as_deref(),
            file_size_bytes.unwrap_or_default(),
        )
    } else {
        crate::technical_facets::TechnicalFacetProbeResult::no_probe()
    };
    let facts = ResourceManagerItemScriptFacts {
        total_size_bytes: file_size_bytes.unwrap_or_default(),
        modified_at_unix_ms: Some(modified_at_unix_ms),
        inspected_at_unix_ms,
        detected_formats,
        facets: technical_probe.facets,
        completeness: if technical_probe.complete {
            ResourceManagerFactCompleteness::Complete
        } else {
            ResourceManagerFactCompleteness::Partial
        },
        lightweight_technical: Some(ResourceManagerItemLightweightTechnicalFacts {
            kind,
            file_extension,
            file_size_bytes,
            modified_at_unix_ms: Some(modified_at_unix_ms),
            direct_child_count,
            probe_version: RESOURCE_BOUNDARY_LIGHTWEIGHT_TECHNICAL_PROBE_VERSION,
            source_fingerprint_sha256: source_fingerprint_sha256.to_owned(),
        }),
    };
    facts.validate().map_err(|_| {
        technical_error(ResourceBoundaryLightweightTechnicalErrorKind::InvalidInput)
    })?;
    Ok(facts)
}

fn normalized_boundary_path(
    boundary_relative_path: &str,
) -> Result<PathBuf, ResourceBoundaryLightweightTechnicalError> {
    if boundary_relative_path == "." {
        return Ok(PathBuf::new());
    }
    let path = Path::new(boundary_relative_path);
    if path.is_absolute() {
        return Err(technical_error(
            ResourceBoundaryLightweightTechnicalErrorKind::InvalidInput,
        ));
    }
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(value)
                if value.to_str().is_some_and(|value| {
                    !value.is_empty() && !value.contains(['/', '\\', '\0'])
                }) =>
            {
                normalized.push(value);
            }
            _ => {
                return Err(technical_error(
                    ResourceBoundaryLightweightTechnicalErrorKind::InvalidInput,
                ));
            }
        }
    }
    if normalized.as_os_str().is_empty() {
        return Err(technical_error(
            ResourceBoundaryLightweightTechnicalErrorKind::InvalidInput,
        ));
    }
    Ok(normalized)
}

fn system_time_unix_ms(value: SystemTime) -> Option<u64> {
    let millis = value.duration_since(UNIX_EPOCH).ok()?.as_millis();
    u64::try_from(millis).ok().filter(|value| *value > 0)
}

fn valid_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

const fn technical_error(
    kind: ResourceBoundaryLightweightTechnicalErrorKind,
) -> ResourceBoundaryLightweightTechnicalError {
    ResourceBoundaryLightweightTechnicalError { kind }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;
    use crate::resource_boundary_index::ResourceBoundaryLightweightMetadata;

    #[test]
    fn malformed_archive_is_projected_from_metadata_without_a_content_probe() {
        let root = fixture_root("file");
        fs::create_dir_all(&root).expect("fixture root");
        let path = root.join("broken.zip");
        fs::write(&path, b"not an archive header").expect("fixture file");
        let metadata = fs::metadata(&path).expect("fixture metadata");
        let modified_at_unix_ms = metadata
            .modified()
            .ok()
            .and_then(system_time_unix_ms)
            .expect("fixture mtime");
        let boundary = ResourceBoundaryItemProjection {
            source_label: "broken.zip".to_owned(),
            boundary_relative_path: "broken.zip".to_owned(),
            containing_group: None,
            metadata: ResourceBoundaryLightweightMetadata {
                kind: ResourceBoundaryEntryKind::File,
                size_bytes: Some(metadata.len()),
                modified_at_unix_ms: Some(modified_at_unix_ms),
                file_extension: Some("zip".to_owned()),
                immediate_entry_count: None,
            },
        };

        let facts = collect_resource_boundary_lightweight_technical_facts(
            &root,
            &boundary,
            &"a".repeat(64),
            1,
        )
        .expect("OS metadata should be sufficient");
        let technical = facts
            .lightweight_technical
            .expect("lightweight facts should be populated");
        assert_eq!(technical.kind, ContractBoundaryEntryKind::File);
        assert_eq!(technical.file_extension.as_deref(), Some("zip"));
        assert_eq!(technical.file_size_bytes, Some(metadata.len()));
        assert_eq!(technical.direct_child_count, None);
        assert!(facts.facets.is_empty());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn directory_collection_counts_one_level_without_descendant_reads() {
        let root = fixture_root("directory");
        let directory = root.join("accepted-folder");
        let nested = directory.join("nested");
        fs::create_dir_all(&nested).expect("nested fixture");
        fs::write(directory.join("direct.txt"), b"direct").expect("direct fixture");
        fs::write(nested.join("content.bin"), vec![7; 64 * 1_024]).expect("nested content");
        let metadata = fs::metadata(&directory).expect("directory metadata");
        let modified_at_unix_ms = metadata
            .modified()
            .ok()
            .and_then(system_time_unix_ms)
            .expect("fixture mtime");
        let boundary = ResourceBoundaryItemProjection {
            source_label: "accepted-folder".to_owned(),
            boundary_relative_path: "accepted-folder".to_owned(),
            containing_group: None,
            metadata: ResourceBoundaryLightweightMetadata {
                kind: ResourceBoundaryEntryKind::Directory,
                size_bytes: None,
                modified_at_unix_ms: Some(modified_at_unix_ms),
                file_extension: None,
                immediate_entry_count: None,
            },
        };

        let facts = collect_resource_boundary_lightweight_technical_facts(
            &root,
            &boundary,
            &"b".repeat(64),
            2,
        )
        .expect("one-level directory enumeration should succeed");
        let technical = facts
            .lightweight_technical
            .expect("lightweight facts should be populated");
        assert_eq!(technical.kind, ContractBoundaryEntryKind::Directory);
        assert_eq!(technical.file_size_bytes, None);
        assert_eq!(technical.file_extension, None);
        assert_eq!(technical.direct_child_count, Some(2));
        assert_eq!(facts.total_size_bytes, 0);
        assert!(facts.detected_formats.is_empty());
        assert!(facts.facets.is_empty());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn source_metadata_drift_is_rejected_instead_of_committing_stale_facts() {
        let root = fixture_root("drift");
        fs::create_dir_all(&root).expect("fixture root");
        let path = root.join("item.bin");
        fs::write(&path, b"now larger").expect("fixture file");
        let boundary = ResourceBoundaryItemProjection {
            source_label: "item.bin".to_owned(),
            boundary_relative_path: "item.bin".to_owned(),
            containing_group: None,
            metadata: ResourceBoundaryLightweightMetadata {
                kind: ResourceBoundaryEntryKind::File,
                size_bytes: Some(1),
                modified_at_unix_ms: None,
                file_extension: Some("bin".to_owned()),
                immediate_entry_count: None,
            },
        };

        let error = collect_resource_boundary_lightweight_technical_facts(
            &root,
            &boundary,
            &"c".repeat(64),
            3,
        )
        .expect_err("stale size must fail closed");
        assert_eq!(
            error.kind(),
            ResourceBoundaryLightweightTechnicalErrorKind::SourceChanged
        );
        let _ = fs::remove_dir_all(root);
    }

    fn fixture_root(label: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        std::env::temp_dir().join(format!(
            "yichen-resource-lightweight-technical-{label}-{}-{nonce}",
            std::process::id()
        ))
    }
}
