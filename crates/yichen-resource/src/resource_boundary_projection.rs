//! Adapter from the provider-neutral shallow boundary result to the persisted
//! resource-manager mechanical projection.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use yichen_contracts::{
    RESOURCE_MANAGER_MAX_ITEM_SUMMARY, ResourceBoundaryKind, ResourceManagerItemSummary,
    ResourceManagerResourceInfo, ResourceManagerResourceItem, ResourceManagerSourceRef,
};

use crate::lightweight_technical_facts::{
    ResourceBoundaryLightweightTechnicalErrorKind,
    collect_resource_boundary_lightweight_technical_facts,
};
use crate::resource_boundary_index::{
    ResourceBoundaryEntryKind, ResourceBoundaryIndexCheckpoint, ResourceBoundaryIndexProjection,
    ResourceBoundaryItemProjection, ResourceBoundaryLightweightMetadata,
    ResourceBoundaryRuntimeStatus,
    initialize_resource_boundary_checkpoint_with_ignored_root_entry_names,
    resource_boundary_item_id, resource_boundary_observed_fence_for_scan,
    resource_boundary_source_fingerprint_sha256,
    scan_resource_boundary_with_ignored_root_entry_names,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResourceBoundaryProjectionErrorKind {
    InvalidSource,
    InvalidProjection,
    SourceChanged,
    TechnicalFactsUnavailable,
}

#[derive(Debug)]
pub struct ResourceBoundaryProjectionError {
    kind: ResourceBoundaryProjectionErrorKind,
}

impl ResourceBoundaryProjectionError {
    #[must_use]
    pub const fn kind(&self) -> ResourceBoundaryProjectionErrorKind {
        self.kind
    }
}

/// Replaces only source-owned item mechanics. Existing semantics and
/// item-specific operator notes survive when the stable boundary ID survives.
pub fn materialize_resource_boundary_projection(
    source: &ResourceManagerResourceInfo,
    projection: &ResourceBoundaryIndexProjection,
    inspected_at_unix_ms: u64,
) -> Result<ResourceManagerResourceInfo, ResourceBoundaryProjectionError> {
    source
        .validate()
        .map_err(|_| projection_error(ResourceBoundaryProjectionErrorKind::InvalidSource))?;
    validate_projection(source, projection, inspected_at_unix_ms)?;

    let existing = source
        .items
        .iter()
        .map(|item| (item.item_id.as_str(), item))
        .collect::<BTreeMap<_, _>>();
    let package_root = Path::new(&source.absolute_folder_path);
    let mut items = projection
        .items
        .iter()
        .map(|boundary| {
            let item_id =
                resource_boundary_item_id(source.resource_id, &boundary.boundary_relative_path)
                    .map_err(|_| {
                        projection_error(ResourceBoundaryProjectionErrorKind::InvalidProjection)
                    })?;
            let previous = existing.get(item_id.as_str()).copied();
            materialize_resource_boundary_item_projection(
                source.resource_id,
                package_root,
                boundary,
                &projection.source_fingerprint_sha256,
                inspected_at_unix_ms,
                previous,
            )
        })
        .collect::<Result<Vec<_>, ResourceBoundaryProjectionError>>()?;
    items.sort_by(|left, right| left.item_id.cmp(&right.item_id));

    let mut next = source.clone();
    next.package_name.clone_from(&projection.package_name);
    next.item_count = items.len() as u64;
    next.items = items;
    next.item_summary = next
        .items
        .iter()
        .filter_map(|item| {
            item.llm_semantics
                .name
                .as_ref()
                .map(|name| ResourceManagerItemSummary {
                    item_id: item.item_id.clone(),
                    name: name.clone(),
                    category: item.llm_semantics.category.clone(),
                })
        })
        .take(RESOURCE_MANAGER_MAX_ITEM_SUMMARY)
        .collect();
    next.artifact_refs.clear();
    next.orphaned_artifacts.clear();
    next.index_document_revision = None;
    next.index_stage = Default::default();
    next.validate()
        .map_err(|_| projection_error(ResourceBoundaryProjectionErrorKind::InvalidProjection))?;
    Ok(next)
}

/// Materializes one resource boundary without reading its contents. The
/// resource item's own relative boundary is retained as a machine-only source
/// reference so later human expand/merge decisions can be applied safely.
/// This never records or returns a descendant file inventory.
pub fn materialize_resource_boundary_item_projection(
    resource_id: u64,
    package_root: &Path,
    boundary: &ResourceBoundaryItemProjection,
    source_fingerprint_sha256: &str,
    inspected_at_unix_ms: u64,
    previous: Option<&ResourceManagerResourceItem>,
) -> Result<ResourceManagerResourceItem, ResourceBoundaryProjectionError> {
    let item_id = resource_boundary_item_id(resource_id, &boundary.boundary_relative_path)
        .map_err(|_| projection_error(ResourceBoundaryProjectionErrorKind::InvalidProjection))?;
    let script_facts = collect_resource_boundary_lightweight_technical_facts(
        package_root,
        boundary,
        source_fingerprint_sha256,
        inspected_at_unix_ms,
    )
    .map_err(|error| {
        projection_error(match error.kind() {
            ResourceBoundaryLightweightTechnicalErrorKind::SourceChanged => {
                ResourceBoundaryProjectionErrorKind::SourceChanged
            }
            ResourceBoundaryLightweightTechnicalErrorKind::InvalidInput
            | ResourceBoundaryLightweightTechnicalErrorKind::SourceUnavailable => {
                ResourceBoundaryProjectionErrorKind::TechnicalFactsUnavailable
            }
        })
    })?;
    let item = ResourceManagerResourceItem {
        item_id,
        source_labels: vec![boundary.source_label.clone()],
        boundary_kind: Some(match boundary.metadata.kind {
            ResourceBoundaryEntryKind::File => ResourceBoundaryKind::SingleFile,
            ResourceBoundaryEntryKind::Directory => ResourceBoundaryKind::Directory,
        }),
        containing_group: boundary.containing_group.clone(),
        indexing_note: previous
            .map(|item| item.indexing_note.clone())
            .unwrap_or_default(),
        source_refs: vec![ResourceManagerSourceRef {
            relative_ref: boundary.boundary_relative_path.clone(),
            role: "resource_boundary".to_owned(),
        }],
        script_facts,
        llm_semantics: previous
            .map(|item| item.llm_semantics.clone())
            .unwrap_or_default(),
        knowledge_indexed: false,
        information_indexed: false,
    };
    item.validate()
        .map_err(|_| projection_error(ResourceBoundaryProjectionErrorKind::InvalidProjection))?;
    Ok(item)
}

/// Rebuilds a completed boundary checkpoint from the exact machine-owned
/// boundary refs already accepted by human review. It shallow-scans directory
/// items and file parents only; it never asks the model to revisit structure.
pub fn restore_reviewed_resource_boundary_checkpoint(
    source: &ResourceManagerResourceInfo,
    ignored_root_entry_names: &[String],
) -> Result<ResourceBoundaryIndexCheckpoint, ResourceBoundaryProjectionError> {
    source
        .validate()
        .map_err(|_| projection_error(ResourceBoundaryProjectionErrorKind::InvalidSource))?;
    if source.items.is_empty() {
        return Err(projection_error(
            ResourceBoundaryProjectionErrorKind::InvalidProjection,
        ));
    }

    let mut boundaries = Vec::with_capacity(source.items.len());
    let mut scan_paths = BTreeSet::new();
    for item in &source.items {
        let mut refs = item
            .source_refs
            .iter()
            .filter(|source_ref| source_ref.role == "resource_boundary");
        let boundary_ref = refs
            .next()
            .map(|source_ref| source_ref.relative_ref.as_str())
            .filter(|_| refs.next().is_none())
            .ok_or_else(|| {
                projection_error(ResourceBoundaryProjectionErrorKind::InvalidProjection)
            })?;
        if resource_boundary_item_id(source.resource_id, boundary_ref)
            .ok()
            .as_deref()
            != Some(item.item_id.as_str())
        {
            return Err(projection_error(
                ResourceBoundaryProjectionErrorKind::InvalidProjection,
            ));
        }
        let scan_ref = match item.boundary_kind {
            Some(ResourceBoundaryKind::Directory) => boundary_ref.to_owned(),
            Some(ResourceBoundaryKind::SingleFile) if boundary_ref != "." => {
                boundary_parent_ref(boundary_ref)
            }
            _ => {
                return Err(projection_error(
                    ResourceBoundaryProjectionErrorKind::InvalidProjection,
                ));
            }
        };
        scan_paths.insert(scan_ref.clone());
        boundaries.push((item, boundary_ref.to_owned(), scan_ref));
    }

    let package_root = Path::new(&source.absolute_folder_path);
    let scans = scan_paths
        .into_iter()
        .map(|scan_ref| {
            let scan = scan_resource_boundary_with_ignored_root_entry_names(
                package_root,
                Path::new(&scan_ref),
                ignored_root_entry_names,
            )
            .map_err(|_| projection_error(ResourceBoundaryProjectionErrorKind::SourceChanged))?;
            Ok((scan_ref, scan))
        })
        .collect::<Result<BTreeMap<_, _>, ResourceBoundaryProjectionError>>()?;

    let mut items = Vec::with_capacity(boundaries.len());
    for (item, boundary_ref, scan_ref) in boundaries {
        let scan = scans.get(&scan_ref).ok_or_else(|| {
            projection_error(ResourceBoundaryProjectionErrorKind::InvalidProjection)
        })?;
        let projection = match item.boundary_kind {
            Some(ResourceBoundaryKind::Directory) => ResourceBoundaryItemProjection {
                source_label: if boundary_ref == "." {
                    scan.package_name.clone()
                } else {
                    boundary_label(&boundary_ref)
                },
                boundary_relative_path: boundary_ref,
                containing_group: item.containing_group.clone(),
                metadata: ResourceBoundaryLightweightMetadata {
                    kind: ResourceBoundaryEntryKind::Directory,
                    size_bytes: None,
                    modified_at_unix_ms: scan.boundary_modified_at_unix_ms,
                    file_extension: None,
                    immediate_entry_count: u32::try_from(scan.entries.len()).ok(),
                },
            },
            Some(ResourceBoundaryKind::SingleFile) => {
                let entry = scan
                    .entries
                    .iter()
                    .find(|entry| entry.relative_path == boundary_ref)
                    .filter(|entry| entry.kind == ResourceBoundaryEntryKind::File)
                    .ok_or_else(|| {
                        projection_error(ResourceBoundaryProjectionErrorKind::SourceChanged)
                    })?;
                ResourceBoundaryItemProjection {
                    source_label: entry.name.clone(),
                    boundary_relative_path: boundary_ref,
                    containing_group: item.containing_group.clone(),
                    metadata: ResourceBoundaryLightweightMetadata {
                        kind: ResourceBoundaryEntryKind::File,
                        size_bytes: entry.size_bytes,
                        modified_at_unix_ms: entry.modified_at_unix_ms,
                        file_extension: Path::new(&entry.name)
                            .extension()
                            .and_then(|extension| extension.to_str())
                            .filter(|extension| !extension.is_empty())
                            .map(str::to_ascii_lowercase),
                        immediate_entry_count: None,
                    },
                }
            }
            _ => unreachable!("boundary kind was checked before scanning"),
        };
        items.push(projection);
    }
    items.sort_by(|left, right| {
        left.boundary_relative_path
            .cmp(&right.boundary_relative_path)
    });

    let observed_fences = scans
        .values()
        .map(resource_boundary_observed_fence_for_scan)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| projection_error(ResourceBoundaryProjectionErrorKind::InvalidProjection))?;
    let mut checkpoint = initialize_resource_boundary_checkpoint_with_ignored_root_entry_names(
        package_root,
        ignored_root_entry_names,
    )
    .map_err(|_| projection_error(ResourceBoundaryProjectionErrorKind::InvalidSource))?;
    checkpoint.status = ResourceBoundaryRuntimeStatus::Complete;
    checkpoint.pending_boundaries.clear();
    checkpoint.active_boundary = None;
    checkpoint.items = items;
    checkpoint.review.clear();
    checkpoint.observed_fences = observed_fences;
    checkpoint.excluded_entry_count = 0;
    checkpoint
        .validate()
        .map_err(|_| projection_error(ResourceBoundaryProjectionErrorKind::InvalidProjection))?;
    Ok(checkpoint)
}

fn boundary_parent_ref(boundary_ref: &str) -> String {
    boundary_ref
        .rsplit_once('/')
        .map_or_else(|| ".".to_owned(), |(parent, _)| parent.to_owned())
}

fn boundary_label(boundary_ref: &str) -> String {
    boundary_ref
        .rsplit('/')
        .next()
        .unwrap_or(boundary_ref)
        .to_owned()
}

fn validate_projection(
    source: &ResourceManagerResourceInfo,
    projection: &ResourceBoundaryIndexProjection,
    inspected_at_unix_ms: u64,
) -> Result<(), ResourceBoundaryProjectionError> {
    let root_name = std::path::Path::new(&source.absolute_folder_path)
        .file_name()
        .and_then(|name| name.to_str());
    if inspected_at_unix_ms == 0
        || root_name != Some(projection.package_name.as_str())
        || resource_boundary_source_fingerprint_sha256(&projection.observed_fences)
            .ok()
            .as_deref()
            != Some(projection.source_fingerprint_sha256.as_str())
        || projection.requires_review == projection.review.is_empty()
    {
        return Err(projection_error(
            ResourceBoundaryProjectionErrorKind::InvalidProjection,
        ));
    }
    let mut paths = BTreeSet::new();
    for item in &projection.items {
        if item.source_label.trim().is_empty()
            || item.source_label.contains(['/', '\\'])
            || item
                .containing_group
                .as_deref()
                .is_some_and(|group| group.trim().is_empty() || group.contains(['/', '\\']))
            || !paths.insert(item.boundary_relative_path.as_str())
        {
            return Err(projection_error(
                ResourceBoundaryProjectionErrorKind::InvalidProjection,
            ));
        }
        resource_boundary_item_id(source.resource_id, &item.boundary_relative_path).map_err(
            |_| projection_error(ResourceBoundaryProjectionErrorKind::InvalidProjection),
        )?;
    }
    Ok(())
}

fn projection_error(kind: ResourceBoundaryProjectionErrorKind) -> ResourceBoundaryProjectionError {
    ResourceBoundaryProjectionError { kind }
}
