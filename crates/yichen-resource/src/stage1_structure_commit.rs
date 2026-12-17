use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::path::Path;
use std::time::UNIX_EPOCH;

use sha2::{Digest, Sha256};
use yichen_contracts::{
    RESOURCE_INDEX_DOCUMENT_SCHEMA_ID, RESOURCE_INDEX_DOCUMENT_SCHEMA_VERSION,
    RESOURCE_INDEX_FACT_SNAPSHOT_SCHEMA_ID, RESOURCE_INDEX_PUBLISHED_SECTION_SCHEMA_ID,
    RESOURCE_INDEX_STAGE_SCHEMA_VERSION, RESOURCE_MANAGER_MAX_ITEM_SUMMARY,
    ResourceExtensionDeclaration, ResourceIndexArtifactAvailability,
    ResourceIndexClassificationFact, ResourceIndexClassificationValue, ResourceIndexDocument,
    ResourceIndexDocumentProvenance, ResourceIndexFactProvenance, ResourceIndexFactProvenanceKind,
    ResourceIndexFactSnapshot, ResourceIndexFieldValueStatus, ResourceIndexPublishedSection,
    ResourceIndexSourceSnapshot, ResourceIndexStageExecutionMode, ResourceIndexStageState,
    ResourceManagerIconFallbackKind, ResourceManagerIndexStatus, ResourceManagerItemIconDescriptor,
    ResourceManagerItemSummary, ResourceManagerResourceInfo, ResourceManagerResourceItem,
    ResourceManagerStage1StructureLoadResult, ResourceManagerStage1StructureNode,
    ResourceManagerStage1StructureNodeKind, ResourceManagerStage1StructureReplaceRequest,
};

use crate::credential_authority::{
    project_resource_information_completion_item_ids, project_resource_stage2_admissions,
    project_resource_stage2_information_previews,
};
use crate::database_index_authority::project_resource_database_gate_items;
use crate::resource_boundary_index::{
    ResourceBoundaryEntryKind, ResourceBoundaryIndexError, ResourceBoundaryIndexErrorKind,
    ResourceBoundaryItemProjection, ResourceBoundaryLightweightMetadata,
    canonical_stage1_structure_root, resolve_stage1_structure_entry,
    stage1_structure_entry_metadata_is_selectable, stage1_structure_entry_name_is_excluded,
};
use crate::resource_boundary_projection::materialize_resource_boundary_item_projection;
use crate::temporary_index_commit::{
    TEMPORARY_INDEX_EXTENSION_NAMESPACE, TEMPORARY_INDEX_EXTENSION_REF,
    read_existing_index_document,
};
use crate::{
    CredentialFileLock, PendingPackageReplacement, begin_replace_package,
    decode_resource_index_document, encode_resource_index_document, package_files, read_package,
    recover_backup_for_credential_revision,
};

const RESOURCE_BOUNDARY_SOURCE_ROLE: &str = "resource_boundary";
const STRUCTURE_PIPELINE_ID: &str = "resource.stage1.structure";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage1StructureLoadError {
    SourceUnavailable,
    SourceUnsafe,
    ResultInvalid,
}

/// Builds the manual selection view for an already authorized catalog row.
pub fn build_stage1_structure_load_result(
    resource: &ResourceManagerResourceInfo,
) -> Result<ResourceManagerStage1StructureLoadResult, Stage1StructureLoadError> {
    use Stage1StructureLoadError::{ResultInvalid, SourceUnavailable, SourceUnsafe};

    let canonical_root = canonical_stage1_structure_root(Path::new(&resource.absolute_folder_path))
        .map_err(|error| match error.kind() {
            ResourceBoundaryIndexErrorKind::BoundaryOutsideRoot => SourceUnsafe,
            _ => SourceUnavailable,
        })?;
    let presentation = crate::read_manager_item_user_metadata_projection(resource)
        .map_err(|_| SourceUnavailable)?;
    let mut formal_items = BTreeMap::new();
    for item in &resource.items {
        for source in &item.source_refs {
            if source.role == RESOURCE_BOUNDARY_SOURCE_ROLE {
                formal_items.entry(source.relative_ref.as_str()).or_insert(item);
            }
        }
    }
    let formal_icons = crate::manager::project_manager_item_icon_descriptors(resource, &presentation);
    let revision = presentation.presentation_revision;
    let mut nodes = vec![ResourceManagerStage1StructureNode {
        item_id: None,
        relative_path: ".".to_owned(),
        parent_relative_path: String::new(),
        display_name: resource.package_name.clone(),
        kind: ResourceManagerStage1StructureNodeKind::Directory,
        size_bytes: None,
        selected: false,
        selectable: false,
        icon: ResourceManagerItemIconDescriptor {
            fallback_kind: ResourceManagerIconFallbackKind::Archive,
            has_custom_icon: false,
            presentation_revision: revision,
        },
    }];
    let ignored_root_entry_names = std::slice::from_ref(&resource.credential_file_name);
    let mut directories = vec![(canonical_root, ".".to_owned())];
    while let Some((directory, parent)) = directories.pop() {
        for entry in fs::read_dir(&directory).map_err(|_| SourceUnavailable)? {
            let entry = entry.map_err(|_| SourceUnavailable)?;
            let name = entry.file_name().into_string().map_err(|_| SourceUnsafe)?;
            if stage1_structure_entry_name_is_excluded(&name, parent == ".", ignored_root_entry_names) {
                continue;
            }
            let metadata = entry.metadata().map_err(|_| SourceUnavailable)?;
            if !stage1_structure_entry_metadata_is_selectable(&metadata) {
                continue;
            }
            let relative_path = if parent == "." {
                name.clone()
            } else {
                format!("{parent}/{name}")
            };
            let (kind, size_bytes) = if metadata.is_dir() {
                directories.push((entry.path(), relative_path.clone()));
                (ResourceManagerStage1StructureNodeKind::Directory, None)
            } else {
                (ResourceManagerStage1StructureNodeKind::File, Some(metadata.len()))
            };
            let item = formal_items.get(relative_path.as_str());
            let fallback_kind = if kind == ResourceManagerStage1StructureNodeKind::Directory {
                ResourceManagerIconFallbackKind::Archive
            } else {
                crate::manager::icon_fallback_kind_for_source_name(Some(&relative_path))
            };
            let icon = item.and_then(|item| formal_icons.get(&item.item_id)).map_or(
                ResourceManagerItemIconDescriptor {
                    fallback_kind,
                    has_custom_icon: false,
                    presentation_revision: revision,
                },
                |icon| icon.clone(),
            );
            let item_id = item.map(|item| item.item_id.clone());
            let has_custom_icon = item_id.as_ref().is_some_and(|item_id| {
                presentation.items.get(item_id).is_some_and(|metadata| metadata.icon_source_path.is_some())
            });
            nodes.push(ResourceManagerStage1StructureNode {
                item_id,
                relative_path,
                parent_relative_path: parent.clone(),
                display_name: name,
                kind,
                size_bytes,
                selected: false,
                selectable: true,
                icon: ResourceManagerItemIconDescriptor { has_custom_icon, ..icon },
            });
        }
    }
    nodes.sort_by(|left, right| left.relative_path.cmp(&right.relative_path));
    let mut selected = BTreeSet::new();
    for node in &mut nodes {
        if node.selectable
            && node.item_id.is_some()
            && !node.relative_path.match_indices('/').any(|(length, _)| {
                selected.contains(&node.relative_path[..length])
            })
        {
            node.selected = true;
            selected.insert(node.relative_path.as_str());
        }
    }
    let result = ResourceManagerStage1StructureLoadResult {
        entry_id: resource.entry_id.clone(),
        package_name: resource.package_name.clone(),
        selected_paths: selected.into_iter().map(str::to_owned).collect(),
        nodes,
    };
    result.validate().map_err(|_| ResultInvalid)?;
    Ok(result)
}

pub struct Stage1StructureCommitRequest<'a> {
    pub credential_path: &'a Path,
    pub source_resource: &'a ResourceManagerResourceInfo,
    pub selected_paths: &'a [String],
    /// Sparse, already picker-resolved presentation edits. Missing paths keep
    /// their current icon; `None` clears one selected boundary's icon.
    pub icon_source_paths_by_relative_path: &'a BTreeMap<String, Option<String>>,
    pub now_unix_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stage1StructureCommitResult {
    pub resource: ResourceManagerResourceInfo,
    pub selected_paths: Vec<String>,
    pub added_item_ids: Vec<String>,
    pub removed_item_ids: Vec<String>,
    pub changed: bool,
    pub presentation_changed: bool,
}

/// One two-phase YCR replacement. The file lock remains held while the caller
/// updates its catalog and cleanup tables. Unless `finalize` is called, Drop
/// restores the exact pre-write archive from the replacement journal.
pub(crate) struct Stage1StructureCommitTransaction {
    result: Stage1StructureCommitResult,
    replacement: Option<PendingPackageReplacement>,
    _lock: Option<CredentialFileLock>,
}

impl Stage1StructureCommitTransaction {
    pub(crate) fn result(&self) -> &Stage1StructureCommitResult {
        &self.result
    }

    pub(crate) fn finalize(mut self) {
        if let Some(replacement) = self.replacement.take() {
            replacement.finalize();
        }
        self._lock.take();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage1StructureCommitErrorKind {
    InvalidRequest,
    CredentialUnavailable,
    ResourceIdentityChanged,
    SourceChanged,
    SourceUnsafe,
    ExistingIndexInvalid,
    DocumentInvalid,
    WriteFailed,
}

pub struct Stage1StructureCommitError {
    kind: Stage1StructureCommitErrorKind,
}

impl Stage1StructureCommitError {
    #[must_use]
    pub const fn kind(&self) -> Stage1StructureCommitErrorKind {
        self.kind
    }
}

impl fmt::Debug for Stage1StructureCommitError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Stage1StructureCommitError")
            .field("kind", &self.kind)
            .finish()
    }
}

impl fmt::Display for Stage1StructureCommitError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "Stage 1 structure commit error: {:?}", self.kind)
    }
}

impl std::error::Error for Stage1StructureCommitError {}

/// Replaces one package's formal resource-item structure with the complete
/// operator-selected path set. Every selected boundary is rematerialized from
/// the locked live projection; retained items contribute only human/model
/// semantics that are allowed to cross source generations.
pub fn commit_stage1_structure_selection(
    request: Stage1StructureCommitRequest<'_>,
) -> Result<Stage1StructureCommitResult, Stage1StructureCommitError> {
    let transaction = begin_stage1_structure_selection(request)?;
    let result = transaction.result().clone();
    transaction.finalize();
    Ok(result)
}

pub(crate) fn begin_stage1_structure_selection(
    request: Stage1StructureCommitRequest<'_>,
) -> Result<Stage1StructureCommitTransaction, Stage1StructureCommitError> {
    validate_request(&request)?;
    let package_root = request
        .credential_path
        .parent()
        .ok_or_else(|| commit_error(Stage1StructureCommitErrorKind::InvalidRequest))?;
    let current_by_path = formal_items_by_path(&request.source_resource.items)?;
    let current_by_id = request
        .source_resource
        .items
        .iter()
        .map(|item| (item.item_id.as_str(), item))
        .collect::<BTreeMap<_, _>>();
    let ignored_root_entry_names = std::slice::from_ref(&request.source_resource.credential_file_name);
    let canonical_root = canonical_stage1_structure_root(package_root).map_err(map_structure_source_error)?;
    let projections = request
        .selected_paths
        .iter()
        .map(|path| build_live_boundary_projection(&canonical_root, path, ignored_root_entry_names))
        .collect::<Result<BTreeMap<_, _>, _>>()?;
    let prelock_source_fingerprint_sha256 = structure_source_fingerprint(
        request.source_resource.resource_id,
        request.selected_paths,
        &projections,
    );

    let lock = CredentialFileLock::acquire(request.credential_path)
        .map_err(|_| commit_error(Stage1StructureCommitErrorKind::CredentialUnavailable))?;
    recover_backup_for_credential_revision(
        request.credential_path,
        request.source_resource.credential_revision,
    )
    .map_err(|_| commit_error(Stage1StructureCommitErrorKind::CredentialUnavailable))?;
    credential_stamp(request.credential_path)?;
    let mut package = read_package(request.credential_path)
        .map_err(|_| commit_error(Stage1StructureCommitErrorKind::CredentialUnavailable))?;
    if package.credential.resource_id != request.source_resource.resource_id
        || package.manifest.resource_id != request.source_resource.resource_id
        || package.credential.credential_revision != request.source_resource.credential_revision
        || package.manifest.credential_revision != request.source_resource.credential_revision
    {
        return Err(commit_error(
            Stage1StructureCommitErrorKind::ResourceIdentityChanged,
        ));
    }
    if canonical_stage1_structure_root(package_root).map_err(map_structure_source_error)? != canonical_root {
        return Err(commit_error(Stage1StructureCommitErrorKind::SourceChanged));
    }
    let locked_projections = request
        .selected_paths
        .iter()
        .map(|path| build_live_boundary_projection(&canonical_root, path, ignored_root_entry_names))
        .collect::<Result<BTreeMap<_, _>, _>>()?;
    if structure_source_fingerprint(
        request.source_resource.resource_id,
        request.selected_paths,
        &locked_projections,
    ) != prelock_source_fingerprint_sha256
    {
        return Err(commit_error(Stage1StructureCommitErrorKind::SourceChanged));
    }
    let source_fingerprint_sha256 = structure_source_fingerprint(
        request.source_resource.resource_id,
        request.selected_paths,
        &locked_projections,
    );
    let (items, added_item_ids, removed_item_ids, live_projection_changed) =
        materialize_selected_items(
            request.source_resource.resource_id,
            package_root,
            request.selected_paths,
            &locked_projections,
            &current_by_path,
            &source_fingerprint_sha256,
            request.now_unix_ms,
        )?;
    let (presentation, presentation_changed) =
        crate::manager::merge_manager_item_icon_sources_by_relative_path(
            &mut package,
            request.source_resource.resource_id,
            &items,
            request.icon_source_paths_by_relative_path,
        )
        .map_err(|_| commit_error(Stage1StructureCommitErrorKind::InvalidRequest))?;

    let existing_document = read_existing_index_document(&package)
        .map_err(|_| commit_error(Stage1StructureCommitErrorKind::ExistingIndexInvalid))?;
    if existing_document.as_ref().is_some_and(|document| {
        document.items.len() != current_by_id.len()
            || document.items.iter().any(|item| {
                current_by_id
                    .get(item.item_id.as_str())
                    .is_none_or(|catalog_item| !same_portable_item(catalog_item, item))
            })
    }) {
        return Err(commit_error(Stage1StructureCommitErrorKind::SourceChanged));
    }
    if existing_document.is_none()
        && (!request.source_resource.items.is_empty()
            || !request.source_resource.artifact_refs.is_empty()
            || !request.source_resource.orphaned_artifacts.is_empty())
    {
        return Err(commit_error(
            Stage1StructureCommitErrorKind::ExistingIndexInvalid,
        ));
    }
    if added_item_ids.is_empty()
        && removed_item_ids.is_empty()
        && !live_projection_changed
        && !presentation_changed
    {
        return Ok(Stage1StructureCommitTransaction {
            result: Stage1StructureCommitResult {
                resource: request.source_resource.clone(),
                selected_paths: request.selected_paths.to_vec(),
                added_item_ids: Vec::new(),
                removed_item_ids: Vec::new(),
                changed: false,
                presentation_changed: false,
            },
            replacement: None,
            _lock: Some(lock),
        });
    }

    if added_item_ids.is_empty() && removed_item_ids.is_empty() && !live_projection_changed {
        package_files(&package)
            .map_err(|_| commit_error(Stage1StructureCommitErrorKind::DocumentInvalid))?;
        let replacement = begin_replace_package(request.credential_path, &package)
            .map_err(|_| commit_error(Stage1StructureCommitErrorKind::WriteFailed))?;
        let stamp = credential_stamp(request.credential_path)?;
        let mut resource = request.source_resource.clone();
        let old_size = resource.credential_size_bytes.unwrap_or(0);
        resource.credential_modified_at_unix_ms = stamp.modified_at_unix_ms;
        resource.credential_size_bytes = Some(stamp.size_bytes);
        resource.total_size_bytes = resource.total_size_bytes.map(|total| {
            total
                .saturating_sub(old_size)
                .saturating_add(stamp.size_bytes)
        });
        resource.script_facts.total_size_bytes = resource.total_size_bytes;
        resource.script_facts.folder_modified_at_unix_ms = fs::symlink_metadata(package_root)
            .ok()
            .as_ref()
            .and_then(modified_time);
        resource.user_metadata_by_item_id = presentation.items.clone();
        resource.icon_descriptors_by_item_id =
            crate::manager::project_manager_item_icon_descriptors(&resource, &presentation);
        resource
            .validate()
            .map_err(|_| commit_error(Stage1StructureCommitErrorKind::DocumentInvalid))?;
        return Ok(Stage1StructureCommitTransaction {
            result: Stage1StructureCommitResult {
                resource,
                selected_paths: request.selected_paths.to_vec(),
                added_item_ids: Vec::new(),
                removed_item_ids: Vec::new(),
                changed: false,
                presentation_changed: true,
            },
            replacement: Some(replacement),
            _lock: Some(lock),
        });
    }

    let next_credential_revision = package
        .credential
        .credential_revision
        .checked_add(1)
        .ok_or_else(|| commit_error(Stage1StructureCommitErrorKind::DocumentInvalid))?;
    let document = next_document(
        request.source_resource,
        existing_document,
        items,
        &removed_item_ids,
        &source_fingerprint_sha256,
        next_credential_revision,
        request.now_unix_ms,
    )?;
    remove_deleted_item_artifact_extensions(&mut package, &removed_item_ids);
    document
        .validate()
        .map_err(|_| commit_error(Stage1StructureCommitErrorKind::DocumentInvalid))?;

    package.credential.credential_revision = next_credential_revision;
    package.credential.updated_at_unix_ms = request.now_unix_ms;
    package.manifest.credential_revision = next_credential_revision;
    let index_bytes = encode_resource_index_document(&document)
        .map_err(|_| commit_error(Stage1StructureCommitErrorKind::DocumentInvalid))?;
    let portable_document = decode_resource_index_document(&index_bytes)
        .map_err(|_| commit_error(Stage1StructureCommitErrorKind::DocumentInvalid))?;
    package.credential.extensions.insert(
        TEMPORARY_INDEX_EXTENSION_NAMESPACE.to_owned(),
        ResourceExtensionDeclaration {
            metadata_ref: TEMPORARY_INDEX_EXTENSION_REF.to_owned(),
            schema_ref: Some(RESOURCE_INDEX_DOCUMENT_SCHEMA_ID.to_owned()),
            size_bytes: index_bytes.len() as u64,
        },
    );
    package
        .extension_metadata
        .insert(TEMPORARY_INDEX_EXTENSION_NAMESPACE.to_owned(), index_bytes);
    package_files(&package)
        .map_err(|_| commit_error(Stage1StructureCommitErrorKind::DocumentInvalid))?;
    let replacement = begin_replace_package(request.credential_path, &package)
        .map_err(|_| commit_error(Stage1StructureCommitErrorKind::WriteFailed))?;
    let persisted_package = read_package(request.credential_path)
        .map_err(|_| commit_error(Stage1StructureCommitErrorKind::WriteFailed))?;
    let persisted_document = read_existing_index_document(&persisted_package)
        .map_err(|_| commit_error(Stage1StructureCommitErrorKind::WriteFailed))?
        .ok_or_else(|| commit_error(Stage1StructureCommitErrorKind::WriteFailed))?;
    if persisted_package.credential.credential_revision != next_credential_revision
        || persisted_package.manifest.credential_revision != next_credential_revision
        || persisted_document != portable_document
    {
        return Err(commit_error(Stage1StructureCommitErrorKind::WriteFailed));
    }

    let stamp = credential_stamp(request.credential_path)?;
    let mut resource = project_catalog_resource(
        request.source_resource,
        &persisted_document,
        next_credential_revision,
        request.now_unix_ms,
        stamp,
    )?;
    resource.user_metadata_by_item_id = presentation.items.clone();
    resource.icon_descriptors_by_item_id =
        crate::manager::project_manager_item_icon_descriptors(&resource, &presentation);
    resource
        .validate()
        .map_err(|_| commit_error(Stage1StructureCommitErrorKind::DocumentInvalid))?;
    Ok(Stage1StructureCommitTransaction {
        result: Stage1StructureCommitResult {
            resource,
            selected_paths: request.selected_paths.to_vec(),
            added_item_ids,
            removed_item_ids,
            changed: true,
            presentation_changed,
        },
        replacement: Some(replacement),
        _lock: Some(lock),
    })
}

fn validate_request(
    request: &Stage1StructureCommitRequest<'_>,
) -> Result<(), Stage1StructureCommitError> {
    let contract = ResourceManagerStage1StructureReplaceRequest {
        entry_id: request.source_resource.entry_id.clone(),
        selected_paths: request.selected_paths.to_vec(),
        continuation: None,
        icon_changes_by_relative_path: BTreeMap::new(),
    };
    if request.now_unix_ms == 0
        || request.source_resource.validate().is_err()
        || contract.validate().is_err()
        || !request.credential_path.is_absolute()
        || Path::new(&request.source_resource.credential_absolute_path) != request.credential_path
        || request.credential_path.parent()
            != Some(Path::new(&request.source_resource.absolute_folder_path))
    {
        return Err(commit_error(Stage1StructureCommitErrorKind::InvalidRequest));
    }
    Ok(())
}

fn formal_items_by_path(
    items: &[ResourceManagerResourceItem],
) -> Result<BTreeMap<String, &ResourceManagerResourceItem>, Stage1StructureCommitError> {
    let mut by_path = BTreeMap::new();
    for item in items {
        let mut refs = item
            .source_refs
            .iter()
            .filter(|source| source.role == RESOURCE_BOUNDARY_SOURCE_ROLE);
        let path = refs
            .next()
            .map(|source| source.relative_ref.clone())
            .filter(|_| refs.next().is_none())
            .ok_or_else(|| commit_error(Stage1StructureCommitErrorKind::ExistingIndexInvalid))?;
        if by_path.insert(path, item).is_some() {
            return Err(commit_error(
                Stage1StructureCommitErrorKind::ExistingIndexInvalid,
            ));
        }
    }
    Ok(by_path)
}

fn build_live_boundary_projection(
    canonical_root: &Path,
    relative_path: &str,
    ignored_root_entry_names: &[String],
) -> Result<(String, ResourceBoundaryItemProjection), Stage1StructureCommitError> {
    let (canonical_source, metadata) = resolve_stage1_structure_entry(
        canonical_root,
        Path::new(relative_path),
        ignored_root_entry_names,
    )
    .map_err(map_structure_source_error)?;
    let modified_at_unix_ms = modified_time(&metadata);
    let source_label = canonical_source
        .file_name()
        .and_then(|name| name.to_str())
        .map(str::to_owned)
        .ok_or_else(|| commit_error(Stage1StructureCommitErrorKind::SourceUnsafe))?;
    let containing_group = relative_path
        .rsplit_once('/')
        .and_then(|(parent, _)| parent.rsplit('/').next())
        .map(str::to_owned);
    let metadata = if metadata.is_file() {
        ResourceBoundaryLightweightMetadata {
            kind: ResourceBoundaryEntryKind::File,
            size_bytes: Some(metadata.len()),
            modified_at_unix_ms,
            file_extension: canonical_source
                .extension()
                .and_then(|extension| extension.to_str())
                .filter(|extension| !extension.is_empty())
                .map(str::to_ascii_lowercase),
            immediate_entry_count: None,
        }
    } else if metadata.is_dir() {
        ResourceBoundaryLightweightMetadata {
            kind: ResourceBoundaryEntryKind::Directory,
            size_bytes: None,
            modified_at_unix_ms,
            file_extension: None,
            immediate_entry_count: Some(safe_direct_child_count(&canonical_source)?),
        }
    } else {
        return Err(commit_error(Stage1StructureCommitErrorKind::SourceUnsafe));
    };
    Ok((
        relative_path.to_owned(),
        ResourceBoundaryItemProjection {
            source_label,
            boundary_relative_path: relative_path.to_owned(),
            containing_group,
            metadata,
        },
    ))
}

fn map_structure_source_error(error: ResourceBoundaryIndexError) -> Stage1StructureCommitError {
    commit_error(match error.kind() {
        ResourceBoundaryIndexErrorKind::InvalidBoundary
        | ResourceBoundaryIndexErrorKind::BoundaryOutsideRoot
        | ResourceBoundaryIndexErrorKind::UnsupportedEntryName => Stage1StructureCommitErrorKind::SourceUnsafe,
        _ => Stage1StructureCommitErrorKind::SourceChanged,
    })
}

fn safe_direct_child_count(directory: &Path) -> Result<u32, Stage1StructureCommitError> {
    let mut count = 0_u32;
    let entries = fs::read_dir(directory)
        .map_err(|_| commit_error(Stage1StructureCommitErrorKind::SourceChanged))?;
    for entry in entries {
        let entry =
            entry.map_err(|_| commit_error(Stage1StructureCommitErrorKind::SourceChanged))?;
        let name = entry.file_name();
        let name = name.to_str().ok_or_else(|| commit_error(Stage1StructureCommitErrorKind::SourceUnsafe))?;
        if stage1_structure_entry_name_is_excluded(name, false, &[]) {
            continue;
        }
        let metadata = entry.metadata()
            .map_err(|_| commit_error(Stage1StructureCommitErrorKind::SourceChanged))?;
        if !stage1_structure_entry_metadata_is_selectable(&metadata) {
            continue;
        }
        count = count
            .checked_add(1)
            .ok_or_else(|| commit_error(Stage1StructureCommitErrorKind::SourceChanged))?;
    }
    Ok(count)
}

fn structure_source_fingerprint(
    resource_id: u64,
    selected_paths: &[String],
    projections: &BTreeMap<String, ResourceBoundaryItemProjection>,
) -> String {
    let mut digest = Sha256::new();
    digest.update(resource_id.to_le_bytes());
    for path in selected_paths {
        digest.update(path.as_bytes());
        digest.update([0]);
        let projection = projections.get(path).expect("selected projection exists");
        digest.update(format!("{:?}", projection.metadata).as_bytes());
        digest.update([0xff]);
    }
    format!("{:x}", digest.finalize())
}

type MaterializedStructureItems = (
    Vec<ResourceManagerResourceItem>,
    Vec<String>,
    Vec<String>,
    bool,
);

fn materialize_selected_items(
    resource_id: u64,
    package_root: &Path,
    selected_paths: &[String],
    projections: &BTreeMap<String, ResourceBoundaryItemProjection>,
    current_by_path: &BTreeMap<String, &ResourceManagerResourceItem>,
    source_fingerprint_sha256: &str,
    now_unix_ms: u64,
) -> Result<MaterializedStructureItems, Stage1StructureCommitError> {
    let mut items = Vec::with_capacity(selected_paths.len());
    let mut live_projection_changed = false;
    for path in selected_paths {
        let projection = projections.get(path).expect("selected projection exists");
        let previous = current_by_path.get(path).copied();
        let mut item = materialize_resource_boundary_item_projection(
            resource_id,
            package_root,
            projection,
            source_fingerprint_sha256,
            now_unix_ms,
            previous,
        )
        .map_err(|_| commit_error(Stage1StructureCommitErrorKind::SourceChanged))?;
        if let Some(previous) = previous {
            // Structure maintenance does not migrate identity or erase later stages.
            item.item_id = previous.item_id.clone();
            item.knowledge_indexed = previous.knowledge_indexed;
            item.information_indexed = previous.information_indexed;
            live_projection_changed |= !same_item_projection(previous, &item);
        } else {
            live_projection_changed = true;
        }
        items.push(item);
    }
    items.sort_by(|left, right| left.item_id.cmp(&right.item_id));
    let current_item_ids = current_by_path
        .values()
        .map(|item| item.item_id.clone())
        .collect::<BTreeSet<_>>();
    let next_item_ids = items
        .iter()
        .map(|item| item.item_id.clone())
        .collect::<BTreeSet<_>>();
    let added_item_ids = next_item_ids
        .difference(&current_item_ids)
        .cloned()
        .collect::<Vec<_>>();
    let removed_item_ids = current_item_ids
        .difference(&next_item_ids)
        .cloned()
        .collect::<Vec<_>>();
    Ok((
        items,
        added_item_ids,
        removed_item_ids,
        live_projection_changed,
    ))
}

fn same_item_projection(
    previous: &ResourceManagerResourceItem,
    refreshed: &ResourceManagerResourceItem,
) -> bool {
    let mut normalized = refreshed.clone();
    normalized.script_facts.inspected_at_unix_ms = previous.script_facts.inspected_at_unix_ms;
    &normalized == previous
}

fn same_portable_item(
    catalog_item: &ResourceManagerResourceItem,
    portable_item: &ResourceManagerResourceItem,
) -> bool {
    // The YCR encoder strips these two derived completion flags. They are not
    // a source mutation and must not prevent maintaining an indexed item.
    let mut normalized = catalog_item.clone();
    normalized.knowledge_indexed = portable_item.knowledge_indexed;
    normalized.information_indexed = portable_item.information_indexed;
    &normalized == portable_item
}

fn next_document(
    source: &ResourceManagerResourceInfo,
    existing: Option<ResourceIndexDocument>,
    items: Vec<ResourceManagerResourceItem>,
    removed_item_ids: &[String],
    source_fingerprint_sha256: &str,
    credential_revision: u64,
    now_unix_ms: u64,
) -> Result<ResourceIndexDocument, Stage1StructureCommitError> {
    let existing = existing
        .map(|document| prepare_existing_document_for_structure(document, source.resource_id))
        .transpose()?;
    let removed = removed_item_ids.iter().collect::<BTreeSet<_>>();
    let (
        document_revision,
        package_script_facts,
        package_semantics,
        artifact_refs,
        orphaned,
        sections,
        previous_fact_snapshot,
    ) = if let Some(existing) = existing {
        let revision = existing
            .document_revision
            .checked_add(1)
            .ok_or_else(|| commit_error(Stage1StructureCommitErrorKind::DocumentInvalid))?;
        let artifact_refs = existing
            .artifact_refs
            .into_iter()
            .filter(|reference| {
                reference
                    .item_id
                    .as_ref()
                    .is_none_or(|item_id| !removed.contains(item_id))
            })
            .collect();
        let sections = retain_compatible_stage1_direct_sections(
            existing.published_sections,
            source.resource_id,
            &items,
        )?;
        let orphaned = existing
            .orphaned_artifacts
            .into_iter()
            .filter(|orphan| {
                orphan
                    .reference
                    .item_id
                    .as_ref()
                    .is_none_or(|item_id| !removed.contains(item_id))
            })
            .collect();
        let previous_fact_snapshot = existing.index_stage.fact_snapshot;
        (
            revision,
            source.script_facts.clone(),
            existing.package_semantics,
            artifact_refs,
            orphaned,
            sections,
            previous_fact_snapshot,
        )
    } else {
        (
            1,
            source.script_facts.clone(),
            source.llm_semantics.clone(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            None,
        )
    };
    let item_ids = items
        .iter()
        .map(|item| item.item_id.clone())
        .collect::<Vec<_>>();
    let pending_provenance = ResourceIndexFactProvenance {
        kind: ResourceIndexFactProvenanceKind::ReviewPending,
        producer_id: STRUCTURE_PIPELINE_ID.to_owned(),
        run_id: None,
        model_ref: None,
        source_urls: Vec::new(),
        recorded_at_unix_ms: now_unix_ms,
    };
    let selected_item_ids = item_ids.iter().map(String::as_str).collect::<BTreeSet<_>>();
    let previous_classifications = previous_fact_snapshot
        .as_ref()
        .map(|snapshot| {
            snapshot
                .classifications
                .iter()
                .map(|classification| (classification.item_id.clone(), classification.clone()))
                .collect::<BTreeMap<_, _>>()
        })
        .unwrap_or_default();
    let classifications = item_ids
        .iter()
        .map(|item_id| {
            previous_classifications
                .get(item_id.as_str())
                .cloned()
                .unwrap_or_else(|| ResourceIndexClassificationFact {
                    item_id: item_id.clone(),
                    generated: ResourceIndexClassificationValue {
                        status: ResourceIndexFieldValueStatus::Unknown,
                        classification_id: None,
                        confidence_basis_points: None,
                        rationale: None,
                        provenance: pending_provenance.clone(),
                    },
                    human_override: None,
                })
        })
        .collect();
    let item_is_retained = |item_id: &Option<String>| {
        item_id
            .as_deref()
            .is_none_or(|item_id| selected_item_ids.contains(item_id))
    };
    let (required_facts, script_values, generated_values, human_overrides) = previous_fact_snapshot
        .map_or_else(
            || (Vec::new(), Vec::new(), Vec::new(), Vec::new()),
            |snapshot| {
                (
                    snapshot
                        .required_facts
                        .into_iter()
                        .filter(|fact| item_is_retained(&fact.item_id))
                        .collect(),
                    snapshot
                        .script_values
                        .into_iter()
                        .filter(|fact| item_is_retained(&fact.item_id))
                        .collect(),
                    snapshot
                        .generated_values
                        .into_iter()
                        .filter(|fact| item_is_retained(&fact.item_id))
                        .collect(),
                    snapshot
                        .human_overrides
                        .into_iter()
                        .filter(|fact| item_is_retained(&fact.item_id))
                        .collect(),
                )
            },
        );
    let index_stage = ResourceIndexStageState {
        execution_mode: ResourceIndexStageExecutionMode::Automatic,
        fact_snapshot: Some(ResourceIndexFactSnapshot {
            schema_id: RESOURCE_INDEX_FACT_SNAPSHOT_SCHEMA_ID.to_owned(),
            schema_version: RESOURCE_INDEX_STAGE_SCHEMA_VERSION,
            revision: document_revision,
            generation: document_revision,
            credential_revision,
            source_fingerprint_sha256: source_fingerprint_sha256.to_owned(),
            item_ids,
            required_facts,
            script_values,
            generated_values,
            human_overrides,
            classifications,
            requires_review: true,
            captured_at_unix_ms: now_unix_ms,
        }),
        boundary_review: Vec::new(),
        review_units: Vec::new(),
        receipts: Default::default(),
    };
    let document = ResourceIndexDocument {
        schema_id: RESOURCE_INDEX_DOCUMENT_SCHEMA_ID.to_owned(),
        schema_version: RESOURCE_INDEX_DOCUMENT_SCHEMA_VERSION,
        document_revision,
        source_snapshot: ResourceIndexSourceSnapshot {
            package_name: source.package_name.clone(),
            credential_revision,
            folder_modified_at_unix_ms: package_script_facts.folder_modified_at_unix_ms,
            total_size_bytes: package_script_facts.total_size_bytes,
            captured_at_unix_ms: now_unix_ms,
        },
        package_script_facts,
        package_semantics,
        items,
        artifact_refs,
        orphaned_artifacts: orphaned,
        published_sections: sections,
        index_stage,
        provenance: ResourceIndexDocumentProvenance {
            run_id: format!("stage1-structure-{}-{now_unix_ms}", source.resource_id),
            pipeline_id: STRUCTURE_PIPELINE_ID.to_owned(),
            pipeline_version: 1,
            script_producers: vec![STRUCTURE_PIPELINE_ID.to_owned()],
            semantic_producers: Vec::new(),
            committed_at_unix_ms: now_unix_ms,
        },
    };
    document
        .validate()
        .map_err(|_| commit_error(Stage1StructureCommitErrorKind::DocumentInvalid))?;
    Ok(document)
}

fn prepare_existing_document_for_structure(
    mut document: ResourceIndexDocument,
    resource_id: u64,
) -> Result<ResourceIndexDocument, Stage1StructureCommitError> {
    let contains_legacy_import =
        document
            .index_stage
            .fact_snapshot
            .as_ref()
            .is_some_and(|snapshot| {
                snapshot.generated_values.iter().any(|fact| {
                    fact.provenance.kind == ResourceIndexFactProvenanceKind::LegacyImport
                }) || snapshot.classifications.iter().any(|classification| {
                    classification.generated.provenance.kind
                        == ResourceIndexFactProvenanceKind::LegacyImport
                })
            });
    let legacy_compatibility_snapshot = document.index_stage.execution_mode
        == ResourceIndexStageExecutionMode::LegacyMonolith
        && document.index_stage.fact_snapshot.is_some();
    if contains_legacy_import || legacy_compatibility_snapshot {
        // A new structure snapshot cannot inherit legacy provenance after its
        // receipts/review units are cleared. Only the existing Direct
        // migration projection can supersede that audit state without losing
        // business data or fabricating a completed review.
        crate::stage1_direct::project_stage1_direct_catalog_document(&mut document, resource_id)
            .map_err(|_| commit_error(Stage1StructureCommitErrorKind::ExistingIndexInvalid))?;
        if document.index_stage.fact_snapshot.is_some() {
            return Err(commit_error(
                Stage1StructureCommitErrorKind::ExistingIndexInvalid,
            ));
        }
    }
    Ok(document)
}

pub(crate) fn retain_compatible_stage1_direct_sections(
    sections: Vec<serde_json::Value>,
    resource_id: u64,
    formal_items: &[ResourceManagerResourceItem],
) -> Result<Vec<serde_json::Value>, Stage1StructureCommitError> {
    let formal_by_id = formal_items
        .iter()
        .map(|item| (item.item_id.as_str(), item))
        .collect::<BTreeMap<_, _>>();
    let mut retained = Vec::with_capacity(sections.len());
    for raw in sections {
        if raw.get("schema_id").and_then(serde_json::Value::as_str)
            == Some(yichen_contracts::RESOURCE_STAGE2_PUBLISHED_SECTION_SCHEMA_ID)
        {
            let section =
                serde_json::from_value::<yichen_contracts::ResourceStage2PublishedSection>(
                    raw.clone(),
                )
                .map_err(|_| commit_error(Stage1StructureCommitErrorKind::ExistingIndexInvalid))?;
            section
                .validate()
                .map_err(|_| commit_error(Stage1StructureCommitErrorKind::ExistingIndexInvalid))?;
            if section.data.key.resource_id != resource_id {
                return Err(commit_error(
                    Stage1StructureCommitErrorKind::ExistingIndexInvalid,
                ));
            }
            if formal_by_id.contains_key(section.data.key.item_id.as_str()) {
                retained.push(raw);
            }
            continue;
        }
        if raw.get("schema_id").and_then(serde_json::Value::as_str)
            != Some(RESOURCE_INDEX_PUBLISHED_SECTION_SCHEMA_ID)
        {
            retained.push(raw);
            continue;
        }
        let section = serde_json::from_value::<ResourceIndexPublishedSection>(raw.clone())
            .map_err(|_| commit_error(Stage1StructureCommitErrorKind::ExistingIndexInvalid))?;
        if section.data.key.stage_id
            != crate::stage1_direct::RESOURCE_STAGE1_DIRECT_PUBLICATION_STAGE_ID
        {
            retained.push(raw);
            continue;
        }
        if section.data.key.resource_id != resource_id {
            return Err(commit_error(
                Stage1StructureCommitErrorKind::ExistingIndexInvalid,
            ));
        }
        let accepted = &section.data.accepted;
        if accepted.boundary.target_kind
            != yichen_contracts::ResourceStage1PendingResourceTargetKind::Item
        {
            retained.push(raw);
            continue;
        }
        let Some(formal_item) = formal_by_id.get(accepted.item_id.as_str()) else {
            continue;
        };
        if crate::stage1_direct::stage1_direct_published_section_matches_formal_item(
            &section,
            resource_id,
            formal_item,
        )
        .map_err(|_| commit_error(Stage1StructureCommitErrorKind::ExistingIndexInvalid))?
        {
            retained.push(raw);
        }
    }
    Ok(retained)
}

fn remove_deleted_item_artifact_extensions(
    package: &mut crate::ResourceCredentialPackage,
    removed_item_ids: &[String],
) {
    let removed = removed_item_ids.iter().collect::<BTreeSet<_>>();
    let namespaces = package
        .credential
        .extensions
        .iter()
        .filter_map(|(namespace, declaration)| {
            if declaration.schema_ref.as_deref()
                != Some(yichen_contracts::RESOURCE_INDEX_ARTIFACT_SCHEMA_ID)
            {
                return None;
            }
            let bytes = package.extension_metadata.get(namespace)?;
            let artifact =
                serde_json::from_slice::<yichen_contracts::ResourceIndexArtifactDocument>(bytes)
                    .ok()?;
            artifact.validate().ok()?;
            let item_id = artifact.reference.item_id.as_ref()?;
            (removed.contains(item_id)
                && artifact.reference.availability == ResourceIndexArtifactAvailability::Embedded)
                .then(|| namespace.clone())
        })
        .collect::<Vec<_>>();
    for namespace in namespaces {
        package.credential.extensions.remove(&namespace);
        package.extension_metadata.remove(&namespace);
    }
}

#[derive(Clone, Copy)]
struct FileStamp {
    modified_at_unix_ms: Option<u64>,
    size_bytes: u64,
}

fn credential_stamp(path: &Path) -> Result<FileStamp, Stage1StructureCommitError> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|_| commit_error(Stage1StructureCommitErrorKind::CredentialUnavailable))?;
    if !metadata.is_file() || crate::metadata_is_link_like(&metadata) || metadata.len() == 0 {
        return Err(commit_error(
            Stage1StructureCommitErrorKind::CredentialUnavailable,
        ));
    }
    Ok(FileStamp {
        modified_at_unix_ms: modified_time(&metadata),
        size_bytes: metadata.len(),
    })
}

fn project_catalog_resource(
    source: &ResourceManagerResourceInfo,
    document: &ResourceIndexDocument,
    credential_revision: u64,
    now_unix_ms: u64,
    stamp: FileStamp,
) -> Result<ResourceManagerResourceInfo, Stage1StructureCommitError> {
    let mut next = source.clone();
    next.record_revision = next
        .record_revision
        .checked_add(1)
        .ok_or_else(|| commit_error(Stage1StructureCommitErrorKind::DocumentInvalid))?;
    next.credential_revision = credential_revision;
    next.credential_updated_at_unix_ms = now_unix_ms;
    next.credential_modified_at_unix_ms = stamp.modified_at_unix_ms;
    next.credential_size_bytes = Some(stamp.size_bytes);
    next.items = document.items.clone();
    // Completion flags are not serialized in YCR items. Use the same typed
    // evidence as a fresh credential read, not stale catalog flags.
    let information_completed =
        project_resource_information_completion_item_ids(document, source.resource_id);
    let database_completed = project_resource_database_gate_items(document, source.resource_id)
        .map(|items| {
            items
                .into_iter()
                .filter(|item| item.database_indexed)
                .map(|item| item.item.item_id)
                .collect::<BTreeSet<_>>()
        })
        .unwrap_or_default();
    for item in &mut next.items {
        item.information_indexed = information_completed.contains(&item.item_id);
        item.knowledge_indexed = database_completed.contains(&item.item_id);
    }
    next.information_indexed =
        !next.items.is_empty() && next.items.iter().all(|item| item.information_indexed);
    next.knowledge_indexed =
        !next.items.is_empty() && next.items.iter().all(|item| item.knowledge_indexed);
    next.user_metadata_by_item_id
        .retain(|item_id, _| next.items.iter().any(|item| item.item_id == *item_id));
    next.icon_descriptors_by_item_id
        .retain(|item_id, _| next.items.iter().any(|item| item.item_id == *item_id));
    next.information_preview_by_item_id =
        project_resource_stage2_information_previews(document, source.resource_id);
    next.stage2_admissions = project_resource_stage2_admissions(document, source.resource_id);
    next.item_count = u64::try_from(next.items.len())
        .map_err(|_| commit_error(Stage1StructureCommitErrorKind::DocumentInvalid))?;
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
    next.artifact_refs = document.artifact_refs.clone();
    next.orphaned_artifacts = document.orphaned_artifacts.clone();
    next.index_document_revision = Some(document.document_revision);
    next.index_stage = document.index_stage.clone();
    next.status = if next.indexed_at_unix_ms.is_some() {
        ResourceManagerIndexStatus::UpdatePending
    } else {
        ResourceManagerIndexStatus::Unindexed
    };
    next.update_detected = next.indexed_at_unix_ms.map(|_| true);
    next.index_execution.completed_stages.clear();
    next.index_execution.next_retry_at_unix_ms = None;
    next.index_execution.last_feedback_code = None;
    next.validate()
        .map_err(|_| commit_error(Stage1StructureCommitErrorKind::DocumentInvalid))?;
    Ok(next)
}

fn modified_time(metadata: &fs::Metadata) -> Option<u64> {
    metadata
        .modified()
        .ok()
        .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
        .and_then(|duration| u64::try_from(duration.as_millis()).ok())
        .filter(|value| *value > 0)
}

const fn commit_error(kind: Stage1StructureCommitErrorKind) -> Stage1StructureCommitError {
    Stage1StructureCommitError { kind }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::SystemTime;

    use yichen_contracts::{
        ResourceBoundaryKind, ResourceIndexArtifactAvailability, ResourceIndexArtifactKind,
        ResourceIndexArtifactOrigin, ResourceIndexArtifactRef, ResourceIndexFactKey,
        ResourceIndexFieldValue, ResourceIndexGeneratedFactValue, ResourceIndexScriptFactValue,
        ResourceManagerFactCompleteness, ResourceManagerItemLlmSemantics,
        ResourceManagerItemScriptFacts, ResourceManagerSourceRef,
    };

    use super::*;

    fn source() -> ResourceManagerResourceInfo {
        serde_json::from_value(serde_json::json!({
            "entry_id": "entry-1",
            "resource_id": 7,
            "record_revision": 1,
            "package_name": "舰队collection",
            "absolute_folder_path": "C:\\resources\\舰队collection",
            "credential_absolute_path": "C:\\resources\\舰队collection\\舰队collection.ycr",
            "credential_file_name": "舰队collection.ycr",
            "credential_revision": 1,
            "credential_updated_at_unix_ms": 1,
            "credential_modified_at_unix_ms": 1,
            "credential_size_bytes": 1,
            "status": 0,
            "total_size_bytes": 1,
            "is_latest": null,
            "category": null,
            "keywords": [],
            "item_count": 0,
            "item_summary": [],
            "script_facts": {
                "boundary_kind": "directory",
                "primary_entry_ref": ".",
                "folder_modified_at_unix_ms": 1,
                "indexed_folder_modified_at_unix_ms": null,
                "total_size_bytes": 1,
                "observed_at_unix_ms": 1,
                "extractor_id": "resource.test",
                "extractor_version": "1",
                "completeness": "complete"
            },
            "llm_semantics": {},
            "items": [],
            "indexed_at_unix_ms": null,
            "update_detected": null
        }))
        .expect("resource fixture")
    }

    fn item(item_id: &str, path: &str) -> ResourceManagerResourceItem {
        ResourceManagerResourceItem {
            item_id: item_id.to_owned(),
            source_labels: vec![path.rsplit('/').next().unwrap_or(path).to_owned()],
            boundary_kind: Some(ResourceBoundaryKind::SingleFile),
            containing_group: None,
            indexing_note: String::new(),
            source_refs: vec![ResourceManagerSourceRef {
                relative_ref: path.to_owned(),
                role: RESOURCE_BOUNDARY_SOURCE_ROLE.to_owned(),
            }],
            script_facts: ResourceManagerItemScriptFacts {
                total_size_bytes: 1,
                modified_at_unix_ms: Some(1),
                inspected_at_unix_ms: 1,
                detected_formats: vec!["zip".to_owned()],
                facets: Vec::new(),
                completeness: ResourceManagerFactCompleteness::Partial,
                lightweight_technical: None,
            },
            llm_semantics: ResourceManagerItemLlmSemantics::default(),
            knowledge_indexed: false,
            information_indexed: false,
        }
    }

    fn source_fixture_root(label: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("fixture clock")
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "yichen-stage1-structure-{label}-{}-{nonce}",
            std::process::id()
        ));
        fs::create_dir_all(&root).expect("fixture root");
        root
    }

    fn fixture_projections(
        root: &Path,
        credential_path: &Path,
        selected_paths: &[String],
    ) -> BTreeMap<String, ResourceBoundaryItemProjection> {
        let canonical_root = canonical_stage1_structure_root(root).expect("fixture root");
        let credential_name = credential_path
            .file_name()
            .and_then(|name| name.to_str())
            .expect("fixture credential name")
            .to_owned();
        selected_paths
            .iter()
            .map(|path| {
                build_live_boundary_projection(&canonical_root, path, std::slice::from_ref(&credential_name))
            })
            .collect::<Result<_, _>>()
            .expect("live fixture projections")
    }

    fn write_structure_package_fixture(
        label: &str,
        files: &[(&str, &[u8])],
    ) -> (PathBuf, PathBuf, ResourceManagerResourceInfo) {
        let root = source_fixture_root(label);
        for (relative_path, bytes) in files {
            fs::write(root.join(relative_path), bytes).expect("fixture source file");
        }
        let credential_path = root.join("package.ycr");
        let package = crate::manager::directory_root_package(7, "package".to_owned(), 1);
        crate::write_new_package(&credential_path, &package).expect("fixture credential");
        let root = root.canonicalize().expect("canonical fixture root");
        let credential_path = credential_path
            .canonicalize()
            .expect("canonical fixture credential");
        let credential_size = fs::symlink_metadata(&credential_path)
            .expect("credential metadata")
            .len();
        let mut resource = source();
        resource.package_name = "package".to_owned();
        resource.absolute_folder_path = root.to_string_lossy().into_owned();
        resource.credential_absolute_path = credential_path.to_string_lossy().into_owned();
        resource.credential_file_name = "package.ycr".to_owned();
        resource.credential_size_bytes = Some(credential_size);
        resource.total_size_bytes = Some(credential_size);
        resource.script_facts.total_size_bytes = Some(credential_size);
        resource
            .validate()
            .expect("valid filesystem resource fixture");
        (root, credential_path, resource)
    }

    fn source_only_artifact(item_id: &str, suffix: &str) -> ResourceIndexArtifactRef {
        ResourceIndexArtifactRef {
            artifact_id: format!("artifact-{suffix}"),
            item_id: Some(item_id.to_owned()),
            field_id: format!("field.{suffix}"),
            kind: ResourceIndexArtifactKind::StructuredJson,
            origin: ResourceIndexArtifactOrigin::LocalSource,
            title: format!("Artifact {suffix}"),
            lead: "Retained business data".to_owned(),
            summary: "Retained business data summary".to_owned(),
            source_urls: Vec::new(),
            sha256: None,
            body_bytes: None,
            extension_namespace: None,
            extension_ref: None,
            availability: ResourceIndexArtifactAvailability::SourceOnly,
        }
    }

    #[test]
    fn stage1_structure_browsing_and_commit_share_selectable_paths_and_formal_count() {
        let (root, credential_path, _) = write_structure_package_fixture(
            "shared-selection",
            &[("a-keep.txt", b"second"), ("Thumbs.db", b"excluded")],
        );
        fs::create_dir_all(root.join("a/.private")).expect("hidden directory");
        fs::create_dir_all(root.join("a/other.ycr")).expect("credential-named directory");
        for path in [
            "a/visible.txt",
            "a/nested.YCR",
            "a/.private/secret.txt",
            "a/other.ycr/secret.txt",
        ] {
            fs::write(root.join(path), b"fixture").expect("test source file");
        }
        let mut excluded = vec![
            "Thumbs.db",
            "a/nested.YCR",
            "a/.private/secret.txt",
            "a/other.ycr/secret.txt",
        ];
        if cfg!(windows) {
            fs::write(root.join("a/system.txt"), b"fixture").expect("system fixture");
            assert!(std::process::Command::new("attrib.exe")
                .args(["+H", "+S", "a\\system.txt"])
                .current_dir(&root)
                .status()
                .expect("set test-only Windows file attributes")
                .success());
            excluded.push("a/system.txt");
        }

        let source = crate::read_manager_resource_at_credential_path(&credential_path, 10)
            .expect("fresh credential projection");
        let load = build_stage1_structure_load_result(&source).expect("manual selection view");
        assert!(!load.nodes[0].selectable);
        assert_eq!(
            load.nodes.iter().filter(|node| node.selectable)
                .map(|node| node.relative_path.as_str()).collect::<Vec<_>>(),
            ["a", "a-keep.txt", "a/visible.txt"],
        );
        let auto = crate::resource_boundary_index::scan_resource_boundary_stage1_snapshot(
            &root, Path::new("a"), &[],
        ).expect("automatic shallow view");
        assert_eq!(auto.entries.len(), 1);
        assert_eq!(auto.entries[0].entry.relative_path, "a/visible.txt");
        for dir in ["a/.private", "a/other.ycr"] {
            assert!(crate::resource_boundary_index::scan_resource_boundary_stage1_snapshot(
                &root, Path::new(dir), &[],
            ).is_err());
        }
        for relative_path in excluded {
            let denied = commit_stage1_structure_selection(Stage1StructureCommitRequest {
                credential_path: &credential_path,
                source_resource: &source,
                selected_paths: &[relative_path.to_owned()],
                icon_source_paths_by_relative_path: &BTreeMap::new(),
                now_unix_ms: 11,
            }).expect_err("excluded path must not reach the credential");
            assert_eq!(denied.kind(), Stage1StructureCommitErrorKind::SourceUnsafe);
        }

        let committed = commit_stage1_structure_selection(Stage1StructureCommitRequest {
            credential_path: &credential_path,
            source_resource: &source,
            selected_paths: &["a/visible.txt".to_owned()],
            icon_source_paths_by_relative_path: &BTreeMap::new(),
            now_unix_ms: 12,
        }).expect("write the selected path");
        let readback = crate::read_manager_resource_at_credential_path(&credential_path, 13)
            .expect("read the formal roster from credential");
        assert_eq!(readback.items, committed.resource.items);
        assert_eq!(readback.items.len(), 1);
        assert_eq!(build_stage1_structure_load_result(&readback).unwrap().selected_paths,
            ["a/visible.txt"]);

        let mut legacy = readback.clone();
        legacy.items.extend([item("legacy-root", "."), item("legacy-parent", "a")]);
        legacy.items.sort_by(|left, right| left.item_id.cmp(&right.item_id));
        legacy.item_count = legacy.items.len() as u64;
        legacy.stage2_admissions.clear();
        legacy.index_stage = source.index_stage.clone();
        assert_eq!(build_stage1_structure_load_result(&legacy).unwrap().selected_paths, ["a"]);

        let cleared = commit_stage1_structure_selection(Stage1StructureCommitRequest {
            credential_path: &credential_path,
            source_resource: &committed.resource,
            selected_paths: &[],
            icon_source_paths_by_relative_path: &BTreeMap::new(),
            now_unix_ms: 14,
        }).expect("explicit manual clearing is a valid replacement");
        assert!(cleared.resource.items.is_empty());
        assert!(root.join("a/visible.txt").is_file(), "clear only the formal roster");
        let reread = crate::read_manager_resource_at_credential_path(&credential_path, 15)
            .expect("read back the empty formal roster");
        assert!(reread.source_issue.is_none());
        assert!(reread.items.is_empty());
        #[cfg(windows)]
        let _ = std::process::Command::new("attrib.exe")
            .args(["-H", "-S", "a\\system.txt"])
            .current_dir(&root)
            .status();
        fs::remove_dir_all(root).expect("remove owned test fixture");
    }

    #[test]
    fn first_structure_builds_a_valid_minimal_fact_snapshot() {
        let source = source();
        let items = vec![item("item-a", "官方漫画/甘比尔湾.zip")];
        let document = next_document(&source, None, items.clone(), &[], &"a".repeat(64), 2, 10)
            .expect("first formal structure");

        document.validate().expect("valid document");
        assert_eq!(document.items, items);
        assert_eq!(
            document.index_stage.execution_mode,
            ResourceIndexStageExecutionMode::Automatic
        );
        let snapshot = document
            .index_stage
            .fact_snapshot
            .expect("minimal fact snapshot");
        assert_eq!(snapshot.item_ids, vec!["item-a"]);
        assert_eq!(snapshot.classifications.len(), 1);
        assert_eq!(
            snapshot.classifications[0].generated.provenance.kind,
            ResourceIndexFactProvenanceKind::ReviewPending
        );
        assert!(document.index_stage.receipts.facts.is_none());
    }

    #[test]
    fn unnormalized_legacy_import_is_rejected_without_fabricating_review_completion() {
        let mut source = source();
        let formal_item = item("item-a", "a.zip");
        source.items = vec![formal_item.clone()];
        source.item_count = 1;
        let current = next_document(
            &source,
            None,
            vec![formal_item.clone()],
            &[],
            &"a".repeat(64),
            2,
            10,
        )
        .expect("current document fixture");
        let mut legacy_value = serde_json::to_value(current).expect("legacy-shaped value");
        let legacy = legacy_value.as_object_mut().expect("document object");
        legacy.insert(
            "schema_version".to_owned(),
            serde_json::json!(yichen_contracts::RESOURCE_INDEX_DOCUMENT_LEGACY_SCHEMA_VERSION),
        );
        legacy.remove("orphaned_artifacts");
        legacy.remove("published_sections");
        legacy.remove("index_stage");
        let migrated = crate::decode_resource_index_document(
            &serde_json::to_vec(&legacy_value).expect("legacy bytes"),
        )
        .expect("valid codec migration");
        assert_eq!(
            migrated.index_stage.execution_mode,
            ResourceIndexStageExecutionMode::LegacyMonolith
        );
        assert!(
            migrated
                .index_stage
                .fact_snapshot
                .as_ref()
                .expect("legacy snapshot")
                .generated_values
                .iter()
                .all(|fact| fact.provenance.kind == ResourceIndexFactProvenanceKind::LegacyImport)
        );

        let error = next_document(
            &source,
            Some(migrated),
            vec![formal_item],
            &[],
            &"b".repeat(64),
            3,
            20,
        )
        .expect_err("legacy facts require the existing lossless Direct migration");
        assert_eq!(
            error.kind(),
            Stage1StructureCommitErrorKind::ExistingIndexInvalid
        );
    }

    #[test]
    fn empty_structure_removes_every_formal_item_and_item_fact() {
        let mut source = source();
        source.items = vec![item("item-a", "a.zip"), item("item-b", "b.zip")];
        source.item_count = 2;
        let existing = next_document(
            &source,
            None,
            source.items.clone(),
            &[],
            &"a".repeat(64),
            2,
            10,
        )
        .expect("existing formal structure");
        let current_by_path = formal_items_by_path(&source.items).expect("formal path map");
        let (items, added_item_ids, removed_item_ids, live_projection_changed) =
            materialize_selected_items(
                source.resource_id,
                Path::new(&source.absolute_folder_path),
                &[],
                &BTreeMap::new(),
                &current_by_path,
                &"b".repeat(64),
                20,
            )
            .expect("empty selected structure");

        assert!(items.is_empty());
        assert!(added_item_ids.is_empty());
        assert_eq!(removed_item_ids, vec!["item-a", "item-b"]);
        assert!(!live_projection_changed);

        let next = next_document(
            &source,
            Some(existing),
            items,
            &removed_item_ids,
            &"b".repeat(64),
            3,
            20,
        )
        .expect("empty formal structure document");
        next.validate().expect("valid empty structure document");
        assert!(next.items.is_empty());
        assert!(next.published_sections.is_empty());
        let snapshot = next
            .index_stage
            .fact_snapshot
            .as_ref()
            .expect("empty structure fact snapshot");
        assert!(snapshot.item_ids.is_empty());
        assert!(snapshot.required_facts.is_empty());
        assert!(snapshot.script_values.is_empty());
        assert!(snapshot.generated_values.is_empty());
        assert!(snapshot.human_overrides.is_empty());
        assert!(snapshot.classifications.is_empty());

        let projected = project_catalog_resource(
            &source,
            &next,
            3,
            20,
            FileStamp {
                modified_at_unix_ms: Some(20),
                size_bytes: 2,
            },
        )
        .expect("empty catalog projection");
        assert_eq!(projected.item_count, 0);
        assert!(projected.items.is_empty());
        assert!(projected.item_summary.is_empty());
    }

    #[test]
    fn empty_to_empty_structure_has_no_commit_diff() {
        let (items, added_item_ids, removed_item_ids, live_projection_changed) =
            materialize_selected_items(
                7,
                Path::new(r"C:\resources\Package"),
                &[],
                &BTreeMap::new(),
                &BTreeMap::new(),
                &"a".repeat(64),
                20,
            )
            .expect("empty structure diff");

        assert!(items.is_empty());
        assert!(added_item_ids.is_empty());
        assert!(removed_item_ids.is_empty());
        assert!(!live_projection_changed);
    }

    #[test]
    fn catalog_summary_uses_the_formal_semantic_name() {
        let source = source();
        let mut named = item("item-a", "raw-name.zip");
        named.llm_semantics.name = Some("正式名称".to_owned());
        let unnamed = item("item-b", "without-semantic-name.zip");
        let document = next_document(
            &source,
            None,
            vec![named, unnamed],
            &[],
            &"a".repeat(64),
            2,
            10,
        )
        .expect("formal structure document");

        let projected = project_catalog_resource(
            &source,
            &document,
            2,
            10,
            FileStamp {
                modified_at_unix_ms: Some(2),
                size_bytes: 2,
            },
        )
        .expect("catalog projection");

        assert_eq!(projected.items.len(), 2);
        assert_eq!(projected.item_summary.len(), 1);
        assert_eq!(projected.item_summary[0].item_id, "item-a");
        assert_eq!(projected.item_summary[0].name, "正式名称");
        assert!(projected.stage2_admissions.iter().all(|admission| {
            admission.status
                == yichen_contracts::ResourceManagerStage2AdmissionStatus::FactsNotPublished
        }));
        projected.validate().expect("valid catalog projection");
    }

    #[test]
    fn exact_path_map_rejects_ambiguous_and_duplicate_formal_boundaries() {
        let mut ambiguous = item("item-a", "a.zip");
        ambiguous.source_refs.push(ResourceManagerSourceRef {
            relative_ref: "b.zip".to_owned(),
            role: RESOURCE_BOUNDARY_SOURCE_ROLE.to_owned(),
        });
        assert_eq!(
            formal_items_by_path(&[ambiguous])
                .expect_err("two formal paths are ambiguous")
                .kind(),
            Stage1StructureCommitErrorKind::ExistingIndexInvalid
        );
        assert_eq!(
            formal_items_by_path(&[item("item-a", "a.zip"), item("item-b", "a.zip")])
                .expect_err("duplicate formal path is invalid")
                .kind(),
            Stage1StructureCommitErrorKind::ExistingIndexInvalid
        );
    }

    #[test]
    fn retained_item_rebuilds_machine_facts_and_preserves_human_semantics() {
        let root = source_fixture_root("retained-refresh");
        let credential_path = root.join("package.ycr");
        fs::write(root.join("retained.txt"), b"old").expect("initial retained source");
        let initial_paths = vec!["retained.txt".to_owned()];
        let initial_projections = fixture_projections(&root, &credential_path, &initial_paths);
        let initial_fingerprint =
            structure_source_fingerprint(7, &initial_paths, &initial_projections);
        let (mut initial_items, _, _, _) = materialize_selected_items(
            7,
            &root,
            &initial_paths,
            &initial_projections,
            &BTreeMap::new(),
            &initial_fingerprint,
            10,
        )
        .expect("initial item projection");
        let mut retained = initial_items.pop().expect("retained item");
        retained.indexing_note = "human indexing guidance".to_owned();
        retained.llm_semantics.description = Some("reviewed description".to_owned());
        retained.knowledge_indexed = true;
        retained.information_indexed = true;

        fs::write(root.join("retained.txt"), b"new and longer source")
            .expect("changed retained source");
        fs::write(root.join("added.txt"), b"added").expect("added source");
        let selected_paths = vec!["added.txt".to_owned(), "retained.txt".to_owned()];
        let projections = fixture_projections(&root, &credential_path, &selected_paths);
        let fingerprint = structure_source_fingerprint(7, &selected_paths, &projections);
        let current_items = vec![retained.clone()];
        let current_by_path = formal_items_by_path(&current_items).expect("current path map");

        let (refreshed, added_item_ids, removed_item_ids, live_projection_changed) =
            materialize_selected_items(
                7,
                &root,
                &selected_paths,
                &projections,
                &current_by_path,
                &fingerprint,
                20,
            )
            .expect("refreshed item projections");

        let refreshed_retained = refreshed
            .iter()
            .find(|item| item.item_id == retained.item_id)
            .expect("refreshed retained item");
        assert!(live_projection_changed);
        assert_eq!(added_item_ids.len(), 1);
        assert!(removed_item_ids.is_empty());
        assert_eq!(refreshed_retained.script_facts.total_size_bytes, 21);
        assert_eq!(refreshed_retained.script_facts.inspected_at_unix_ms, 20);
        assert_eq!(
            refreshed_retained
                .script_facts
                .lightweight_technical
                .as_ref()
                .expect("lightweight source facts")
                .source_fingerprint_sha256,
            fingerprint
        );
        assert_eq!(refreshed_retained.indexing_note, retained.indexing_note);
        assert_eq!(refreshed_retained.llm_semantics, retained.llm_semantics);
        assert!(refreshed_retained.knowledge_indexed);
        assert!(refreshed_retained.information_indexed);
        fs::remove_dir_all(root).expect("remove fixture");
    }

    #[test]
    fn retained_path_preserves_legacy_item_identity_and_has_no_removal_diff() {
        let root = source_fixture_root("retained-legacy-id");
        let credential_path = root.join("package.ycr");
        fs::write(root.join("retained.txt"), b"retained source").expect("retained source");
        let selected_paths = vec!["retained.txt".to_owned()];
        let projections = fixture_projections(&root, &credential_path, &selected_paths);
        let fingerprint = structure_source_fingerprint(7, &selected_paths, &projections);
        let legacy = item("1", "retained.txt");
        let current_items = vec![legacy];
        let current_by_path = formal_items_by_path(&current_items).expect("legacy path map");

        let (refreshed, added_item_ids, removed_item_ids, changed) = materialize_selected_items(
            7,
            &root,
            &selected_paths,
            &projections,
            &current_by_path,
            &fingerprint,
            20,
        )
        .expect("legacy ID retention");

        assert!(changed);
        assert_eq!(refreshed[0].item_id, "1");
        assert!(added_item_ids.is_empty());
        assert!(removed_item_ids.is_empty());
        fs::remove_dir_all(root).expect("remove fixture");
    }

    #[test]
    fn unchanged_roster_noop_requires_a_current_live_machine_projection() {
        let root = source_fixture_root("same-roster-refresh");
        let credential_path = root.join("package.ycr");
        fs::write(root.join("retained.txt"), b"old").expect("initial source");
        let selected_paths = vec!["retained.txt".to_owned()];
        let initial_projections = fixture_projections(&root, &credential_path, &selected_paths);
        let initial_fingerprint =
            structure_source_fingerprint(7, &selected_paths, &initial_projections);
        let (current_items, _, _, _) = materialize_selected_items(
            7,
            &root,
            &selected_paths,
            &initial_projections,
            &BTreeMap::new(),
            &initial_fingerprint,
            10,
        )
        .expect("initial item projection");
        let current_by_path = formal_items_by_path(&current_items).expect("current path map");

        let (_, _, _, unchanged_projection) = materialize_selected_items(
            7,
            &root,
            &selected_paths,
            &initial_projections,
            &current_by_path,
            &initial_fingerprint,
            20,
        )
        .expect("unchanged source projection");
        assert!(!unchanged_projection);

        fs::write(root.join("retained.txt"), b"new and longer source")
            .expect("changed same-roster source");
        let changed_projections = fixture_projections(&root, &credential_path, &selected_paths);
        let changed_fingerprint =
            structure_source_fingerprint(7, &selected_paths, &changed_projections);
        let (refreshed, _, _, changed_projection) = materialize_selected_items(
            7,
            &root,
            &selected_paths,
            &changed_projections,
            &current_by_path,
            &changed_fingerprint,
            30,
        )
        .expect("changed same-roster projection");

        assert!(changed_projection);
        assert_eq!(refreshed[0].script_facts.total_size_bytes, 21);
        assert_eq!(refreshed[0].script_facts.inspected_at_unix_ms, 30);
        assert_eq!(
            refreshed[0]
                .script_facts
                .lightweight_technical
                .as_ref()
                .expect("changed lightweight facts")
                .source_fingerprint_sha256,
            changed_fingerprint
        );
        fs::remove_dir_all(root).expect("remove fixture");
    }

    #[test]
    fn next_document_retains_surviving_fact_data_and_drops_removed_items() {
        let mut source = source();
        let retained = item("item-a", "a.zip");
        let removed = item("item-b", "b.zip");
        source.items = vec![retained.clone(), removed.clone()];
        source.item_count = 2;
        let mut existing = next_document(
            &source,
            None,
            source.items.clone(),
            &[],
            &"b".repeat(64),
            2,
            10,
        )
        .expect("existing document");
        let snapshot = existing
            .index_stage
            .fact_snapshot
            .as_mut()
            .expect("existing snapshot");
        snapshot.required_facts = vec![
            ResourceIndexFactKey {
                item_id: None,
                field_id: "identity.package_title".to_owned(),
            },
            ResourceIndexFactKey {
                item_id: Some("item-a".to_owned()),
                field_id: "identity.original_title".to_owned(),
            },
            ResourceIndexFactKey {
                item_id: Some("item-b".to_owned()),
                field_id: "identity.original_title".to_owned(),
            },
        ];
        let generated = |item_id: Option<&str>, value: &str| ResourceIndexGeneratedFactValue {
            item_id: item_id.map(str::to_owned),
            value: ResourceIndexFieldValue {
                field_id: if item_id.is_some() {
                    "identity.original_title".to_owned()
                } else {
                    "identity.package_title".to_owned()
                },
                status: ResourceIndexFieldValueStatus::Known,
                values: vec![serde_json::Value::String(value.to_owned())],
                evidence_urls: Vec::new(),
            },
            provenance: ResourceIndexFactProvenance {
                kind: ResourceIndexFactProvenanceKind::ModelGenerated,
                producer_id: "resource.test".to_owned(),
                run_id: Some("run-test".to_owned()),
                model_ref: Some("test/model".to_owned()),
                source_urls: Vec::new(),
                recorded_at_unix_ms: 10,
            },
        };
        snapshot.generated_values = vec![
            generated(None, "package"),
            generated(Some("item-a"), "retained"),
            generated(Some("item-b"), "removed"),
        ];
        snapshot.script_values = vec![ResourceIndexScriptFactValue {
            item_id: Some("item-a".to_owned()),
            value: ResourceIndexFieldValue {
                field_id: "technical.old_probe".to_owned(),
                status: ResourceIndexFieldValueStatus::Known,
                values: vec![serde_json::Value::String("stale".to_owned())],
                evidence_urls: Vec::new(),
            },
            provenance: ResourceIndexFactProvenance {
                kind: ResourceIndexFactProvenanceKind::Script,
                producer_id: "resource.old_probe".to_owned(),
                run_id: None,
                model_ref: None,
                source_urls: Vec::new(),
                recorded_at_unix_ms: 10,
            },
        }];
        snapshot.classifications[0].generated = ResourceIndexClassificationValue {
            status: ResourceIndexFieldValueStatus::Known,
            classification_id: Some("document".to_owned()),
            confidence_basis_points: Some(9_000),
            rationale: Some("retained".to_owned()),
            provenance: ResourceIndexFactProvenance {
                kind: ResourceIndexFactProvenanceKind::ModelGenerated,
                producer_id: "resource.test".to_owned(),
                run_id: Some("run-test".to_owned()),
                model_ref: Some("test/model".to_owned()),
                source_urls: Vec::new(),
                recorded_at_unix_ms: 10,
            },
        };
        existing.published_sections = vec![
            serde_json::json!({"data": {"accepted": {"item_id": "item-a"}}}),
            serde_json::json!({"data": {"accepted": {"item_id": "item-b"}}}),
            serde_json::json!({"data": {"accepted": {"target_kind": "package"}}}),
        ];
        source.script_facts.total_size_bytes = Some(9);

        let next = next_document(
            &source,
            Some(existing),
            vec![retained.clone()],
            &["item-b".to_owned()],
            &"c".repeat(64),
            3,
            20,
        )
        .expect("replacement document");
        assert_eq!(next.items, vec![retained]);
        assert_eq!(
            next.published_sections.len(),
            3,
            "structure replacement must not erase stage-neutral or future publication sections"
        );
        let snapshot = next
            .index_stage
            .fact_snapshot
            .expect("replacement snapshot");
        assert_eq!(snapshot.item_ids, vec!["item-a"]);
        assert_eq!(snapshot.required_facts.len(), 2);
        assert_eq!(snapshot.generated_values.len(), 2);
        assert_eq!(snapshot.script_values.len(), 1);
        assert_eq!(
            snapshot.script_values[0].value.field_id,
            "technical.old_probe"
        );
        assert_eq!(next.package_script_facts.total_size_bytes, Some(9));
        assert!(snapshot.required_facts.iter().all(|fact| {
            fact.item_id
                .as_deref()
                .is_none_or(|item_id| item_id == "item-a")
        }));
        assert!(snapshot.generated_values.iter().all(|fact| {
            fact.item_id
                .as_deref()
                .is_none_or(|item_id| item_id == "item-a")
        }));
        assert_eq!(
            snapshot.classifications[0]
                .generated
                .classification_id
                .as_deref(),
            Some("document")
        );
    }

    #[test]
    fn force_rebuild_commit_preserves_survivor_data_and_deletes_removed_item_data_only() {
        let (root, credential_path, source) = write_structure_package_fixture(
            "force-retain-remove",
            &[("retained.txt", b"retained"), ("removed.txt", b"removed")],
        );
        let selected = vec!["removed.txt".to_owned(), "retained.txt".to_owned()];
        let first = commit_stage1_structure_selection(Stage1StructureCommitRequest {
            credential_path: &credential_path,
            source_resource: &source,
            selected_paths: &selected,
            icon_source_paths_by_relative_path: &BTreeMap::new(),
            now_unix_ms: 10,
        })
        .expect("initial formal roster");
        let by_path = formal_items_by_path(&first.resource.items).expect("formal path map");
        let retained_id = by_path["retained.txt"].item_id.clone();
        let removed_id = by_path["removed.txt"].item_id.clone();

        let mut package = read_package(&credential_path).expect("read initial structure package");
        let mut document = read_existing_index_document(&package)
            .expect("read initial structure document")
            .expect("initial structure document");
        let retained = document
            .items
            .iter_mut()
            .find(|item| item.item_id == retained_id)
            .expect("retained formal item");
        retained.indexing_note = "keep reviewed indexing guidance".to_owned();
        retained.llm_semantics.name = Some("Reviewed retained item".to_owned());
        retained.llm_semantics.description = Some("Keep this reviewed description".to_owned());
        retained.knowledge_indexed = true;
        retained.information_indexed = true;
        let removed = document
            .items
            .iter_mut()
            .find(|item| item.item_id == removed_id)
            .expect("removed formal item");
        removed.llm_semantics.name = Some("Removed item data".to_owned());

        let snapshot = document
            .index_stage
            .fact_snapshot
            .as_mut()
            .expect("initial fact snapshot");
        let generated = |item_id: &str, value: &str| ResourceIndexGeneratedFactValue {
            item_id: Some(item_id.to_owned()),
            value: ResourceIndexFieldValue {
                field_id: "identity.original_title".to_owned(),
                status: ResourceIndexFieldValueStatus::Known,
                values: vec![serde_json::Value::String(value.to_owned())],
                evidence_urls: Vec::new(),
            },
            provenance: ResourceIndexFactProvenance {
                kind: ResourceIndexFactProvenanceKind::ModelGenerated,
                producer_id: "resource.test".to_owned(),
                run_id: Some("run-test".to_owned()),
                model_ref: Some("test/model".to_owned()),
                source_urls: Vec::new(),
                recorded_at_unix_ms: 10,
            },
        };
        snapshot.generated_values = vec![
            generated(&retained_id, "retained fact"),
            generated(&removed_id, "removed fact"),
        ];
        snapshot.generated_values.sort_by(|left, right| {
            (&left.item_id, &left.value.field_id).cmp(&(&right.item_id, &right.value.field_id))
        });
        snapshot.required_facts = snapshot
            .generated_values
            .iter()
            .map(|fact| ResourceIndexFactKey {
                item_id: fact.item_id.clone(),
                field_id: fact.value.field_id.clone(),
            })
            .collect();
        snapshot.script_values = vec![ResourceIndexScriptFactValue {
            item_id: Some(retained_id.clone()),
            value: ResourceIndexFieldValue {
                field_id: "technical.reviewed_probe".to_owned(),
                status: ResourceIndexFieldValueStatus::Known,
                values: vec![serde_json::json!("preserved")],
                evidence_urls: Vec::new(),
            },
            provenance: ResourceIndexFactProvenance {
                kind: ResourceIndexFactProvenanceKind::Script,
                producer_id: "resource.test_probe".to_owned(),
                run_id: None,
                model_ref: None,
                source_urls: Vec::new(),
                recorded_at_unix_ms: 10,
            },
        }];
        let retained_classification = snapshot
            .classifications
            .iter_mut()
            .find(|classification| classification.item_id == retained_id)
            .expect("retained classification");
        retained_classification.generated = ResourceIndexClassificationValue {
            status: ResourceIndexFieldValueStatus::Known,
            classification_id: Some("document".to_owned()),
            confidence_basis_points: Some(9_000),
            rationale: Some("reviewed classification".to_owned()),
            provenance: ResourceIndexFactProvenance {
                kind: ResourceIndexFactProvenanceKind::ModelGenerated,
                producer_id: "resource.test".to_owned(),
                run_id: Some("run-test".to_owned()),
                model_ref: Some("test/model".to_owned()),
                source_urls: Vec::new(),
                recorded_at_unix_ms: 10,
            },
        };
        document.artifact_refs = vec![
            source_only_artifact(&retained_id, "retained"),
            source_only_artifact(&removed_id, "removed"),
        ];
        document
            .artifact_refs
            .sort_by(|left, right| left.artifact_id.cmp(&right.artifact_id));
        document.validate().expect("valid enriched source document");
        let index_bytes = encode_resource_index_document(&document).expect("encode enriched index");
        package
            .credential
            .extensions
            .get_mut(TEMPORARY_INDEX_EXTENSION_NAMESPACE)
            .expect("index extension")
            .size_bytes = index_bytes.len() as u64;
        package
            .extension_metadata
            .insert(TEMPORARY_INDEX_EXTENSION_NAMESPACE.to_owned(), index_bytes);
        crate::replace_package(&credential_path, &package).expect("persist enriched index");

        let mut current = first.resource;
        current.items = document.items.clone();
        current.artifact_refs = document.artifact_refs.clone();
        current.index_stage = document.index_stage.clone();
        current.knowledge_indexed =
            !current.items.is_empty() && current.items.iter().all(|item| item.knowledge_indexed);
        current.information_indexed =
            !current.items.is_empty() && current.items.iter().all(|item| item.information_indexed);
        let credential_size = fs::symlink_metadata(&credential_path)
            .expect("enriched credential metadata")
            .len();
        current.credential_size_bytes = Some(credential_size);
        current.total_size_bytes = Some(credential_size);
        current.script_facts.total_size_bytes = Some(credential_size);
        current
            .validate()
            .expect("valid enriched catalog projection");

        let rebuilt = commit_stage1_structure_selection(Stage1StructureCommitRequest {
            credential_path: &credential_path,
            source_resource: &current,
            selected_paths: &["retained.txt".to_owned()],
            icon_source_paths_by_relative_path: &BTreeMap::new(),
            now_unix_ms: 20,
        })
        .expect("forced structure replacement");
        assert_eq!(rebuilt.removed_item_ids, vec![removed_id.clone()]);
        assert!(rebuilt.added_item_ids.is_empty());
        assert!(
            root.join("removed.txt").exists(),
            "structure never deletes source files"
        );
        let retained = rebuilt.resource.items.first().expect("retained item");
        assert_eq!(retained.item_id, retained_id);
        assert_eq!(retained.indexing_note, "keep reviewed indexing guidance");
        assert_eq!(
            retained.llm_semantics.name.as_deref(),
            Some("Reviewed retained item")
        );
        assert!(
            !retained.knowledge_indexed,
            "cached flags are not typed evidence"
        );
        assert!(
            !retained.information_indexed,
            "cached flags are not typed evidence"
        );
        let fresh = crate::manager::read_manager_resource_at_credential_path(&credential_path, 21)
            .expect("fresh credential projection");
        let fresh_retained = fresh
            .items
            .iter()
            .find(|item| item.item_id == retained_id)
            .expect("fresh retained item");
        assert_eq!(
            retained.information_indexed,
            fresh_retained.information_indexed
        );
        assert_eq!(retained.knowledge_indexed, fresh_retained.knowledge_indexed);

        let persisted = read_existing_index_document(
            &read_package(&credential_path).expect("read rebuilt package"),
        )
        .expect("read rebuilt document")
        .expect("rebuilt document");
        let snapshot = persisted.index_stage.fact_snapshot.expect("rebuilt facts");
        assert!(snapshot.generated_values.iter().any(|fact| {
            fact.item_id.as_deref() == Some(retained_id.as_str())
                && fact.value.values == [serde_json::json!("retained fact")]
        }));
        assert!(snapshot.script_values.iter().any(|fact| {
            fact.item_id.as_deref() == Some(retained_id.as_str())
                && fact.value.field_id == "technical.reviewed_probe"
        }));
        assert!(
            snapshot
                .generated_values
                .iter()
                .all(|fact| { fact.item_id.as_deref() != Some(removed_id.as_str()) })
        );
        assert!(
            persisted
                .artifact_refs
                .iter()
                .any(|artifact| artifact.item_id.as_deref() == Some(retained_id.as_str()))
        );
        assert!(
            persisted
                .artifact_refs
                .iter()
                .all(|artifact| artifact.item_id.as_deref() != Some(removed_id.as_str()))
        );
        assert!(persisted.index_stage.review_units.is_empty());
        assert_eq!(persisted.index_stage.receipts, Default::default());
        fs::remove_dir_all(root).expect("remove fixture");
    }

    #[test]
    fn exact_live_structure_commit_is_a_byte_preserving_noop() {
        let (root, credential_path, source) =
            write_structure_package_fixture("force-noop", &[("retained.txt", b"retained")]);
        let selected = vec!["retained.txt".to_owned()];
        let first = commit_stage1_structure_selection(Stage1StructureCommitRequest {
            credential_path: &credential_path,
            source_resource: &source,
            selected_paths: &selected,
            icon_source_paths_by_relative_path: &BTreeMap::new(),
            now_unix_ms: 10,
        })
        .expect("initial structure");
        let before = fs::read(&credential_path).expect("credential before no-op");
        let second = commit_stage1_structure_selection(Stage1StructureCommitRequest {
            credential_path: &credential_path,
            source_resource: &first.resource,
            selected_paths: &selected,
            icon_source_paths_by_relative_path: &BTreeMap::new(),
            now_unix_ms: 20,
        })
        .expect("exact structure no-op");
        assert!(!second.changed);
        assert!(!second.presentation_changed);
        assert!(second.added_item_ids.is_empty());
        assert!(second.removed_item_ids.is_empty());
        assert_eq!(second.resource, first.resource);
        assert_eq!(
            fs::read(&credential_path).expect("credential after no-op"),
            before
        );
        fs::remove_dir_all(root).expect("remove fixture");
    }
}
