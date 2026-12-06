//! Temporary credential-extension commit path for direct workbench indexing.
//!
//! This is intentionally isolated so the temporary index format can be removed
//! without changing the core credential reader/writer.

use std::collections::BTreeSet;
use std::fmt;
use std::fs;
use std::path::Path;
use std::time::UNIX_EPOCH;

use yichen_contracts::{
    RESOURCE_INDEX_ARTIFACT_MAX_COUNT, RESOURCE_INDEX_ARTIFACT_SCHEMA_ID,
    RESOURCE_INDEX_DOCUMENT_SCHEMA_ID, ResourceExtensionDeclaration,
    ResourceIndexArtifactAvailability, ResourceIndexArtifactOrphan,
    ResourceIndexArtifactOrphanReason, ResourceIndexArtifactRef, ResourceIndexArtifactScope,
    ResourceIndexDocument, ResourceManagerResourceInfo,
};

#[cfg(test)]
use crate::index_artifacts::{
    RESOURCE_INDEX_ARTIFACT_EXTENSION_NAMESPACE_PREFIX,
    RESOURCE_INDEX_ARTIFACT_EXTENSION_REF_PREFIX,
};
use crate::index_artifacts::{
    ResourceIndexArtifactCandidate, embedded_artifact, omitted_capacity_reference,
    source_only_reference, validate_existing_artifact_extension,
};
use crate::resource_boundary_index::{
    ResourceBoundaryIndexProjection, verify_resource_boundary_fences,
};
use crate::{
    CredentialFileLock, ResourceItemDiscoveryProjection, decode_resource_index_document,
    discover_resource_item_candidates_with_fingerprint, prepare_resource_item_rediscovery_input,
    read_package, recover_backup, replace_package,
};

pub const TEMPORARY_INDEX_EXTENSION_NAMESPACE: &str = "yichen.resource_index";
pub const TEMPORARY_INDEX_EXTENSION_REF: &str = "extensions/yichen-resource-index.json";
const RESOURCE_INDEX_ARTIFACT_MAX_REPLACEMENT_SCOPES: usize = 512;

pub struct TemporaryIndexCommitRequest<'a> {
    pub credential_path: &'a Path,
    pub absolute_folder_path: &'a Path,
    pub resource_id: u64,
    pub expected_credential_revision: u64,
    pub expected_credential_modified_at_unix_ms: Option<u64>,
    pub expected_credential_size_bytes: Option<u64>,
    pub expected_folder_modified_at_unix_ms: Option<u64>,
    /// The unchanged catalog resource used by the bounded mechanical discovery
    /// pass. The credential itself is fenced separately and excluded from the
    /// mechanical fingerprint.
    pub source_resource: &'a ResourceManagerResourceInfo,
    pub expected_source_fingerprint: &'a str,
    pub source_inspected_at_unix_ms: u64,
    pub document: ResourceIndexDocument,
    pub artifacts: Vec<ResourceIndexArtifactCandidate>,
    pub now_unix_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResourceIndexArtifactCommitPolicy {
    Preserve,
    ReplaceScopes(Vec<ResourceIndexArtifactScope>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TemporaryIndexCommitResult {
    pub credential_revision: u64,
    pub credential_updated_at_unix_ms: u64,
    pub credential_modified_at_unix_ms: Option<u64>,
    pub credential_size_bytes: u64,
    pub folder_modified_at_unix_ms: Option<u64>,
    pub document: ResourceIndexDocument,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TemporaryIndexInspection {
    pub resource_id: u64,
    pub credential_revision: u64,
    pub credential_updated_at_unix_ms: u64,
    pub credential_modified_at_unix_ms: Option<u64>,
    pub credential_size_bytes: u64,
    pub folder_modified_at_unix_ms: Option<u64>,
    pub document: Option<ResourceIndexDocument>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TemporaryIndexCommitErrorKind {
    InvalidRequest,
    SourceChanged,
    CredentialUnavailable,
    ExistingIndexInvalid,
    DocumentInvalid,
    WriteFailed,
}

pub struct TemporaryIndexCommitError {
    kind: TemporaryIndexCommitErrorKind,
}

impl TemporaryIndexCommitError {
    #[must_use]
    pub const fn kind(&self) -> TemporaryIndexCommitErrorKind {
        self.kind
    }
}

impl fmt::Debug for TemporaryIndexCommitError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TemporaryIndexCommitError")
            .field("kind", &self.kind)
            .finish()
    }
}

impl fmt::Display for TemporaryIndexCommitError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "temporary index commit error: {:?}", self.kind)
    }
}

impl std::error::Error for TemporaryIndexCommitError {}

pub fn commit_temporary_index_document(
    request: TemporaryIndexCommitRequest<'_>,
) -> Result<TemporaryIndexCommitResult, TemporaryIndexCommitError> {
    let artifact_policy = compatibility_artifact_policy(&request.artifacts);
    commit_temporary_index_document_inner(
        request,
        artifact_policy,
        TemporaryIndexSourceVerification::LegacyDiscovery,
    )
}

/// Commits an index document with an explicit artifact ownership decision.
///
/// The compatibility entry point above never infers deletion from an empty
/// candidate list. New staged writers use this function so a field that now
/// intentionally owns zero artifacts can still replace its exact scope.
pub fn commit_temporary_index_document_with_artifact_policy(
    request: TemporaryIndexCommitRequest<'_>,
    artifact_policy: ResourceIndexArtifactCommitPolicy,
) -> Result<TemporaryIndexCommitResult, TemporaryIndexCommitError> {
    commit_temporary_index_document_inner(
        request,
        artifact_policy,
        TemporaryIndexSourceVerification::LegacyDiscovery,
    )
}

/// Commits a new staged document using the exact shallow directory fences
/// captured by boundary indexing. The credential remains the identity binding;
/// the folder name and projected items are verified independently.
pub fn commit_temporary_index_document_with_boundary_fence(
    request: TemporaryIndexCommitRequest<'_>,
    ignored_root_entry_names: &[String],
    boundary_projection: &ResourceBoundaryIndexProjection,
) -> Result<TemporaryIndexCommitResult, TemporaryIndexCommitError> {
    let artifact_policy = compatibility_artifact_policy(&request.artifacts);
    commit_temporary_index_document_inner(
        request,
        artifact_policy,
        TemporaryIndexSourceVerification::Boundary {
            ignored_root_entry_names,
            projection: boundary_projection,
        },
    )
}

enum TemporaryIndexSourceVerification<'a> {
    LegacyDiscovery,
    Boundary {
        ignored_root_entry_names: &'a [String],
        projection: &'a ResourceBoundaryIndexProjection,
    },
}

fn commit_temporary_index_document_inner(
    request: TemporaryIndexCommitRequest<'_>,
    artifact_policy: ResourceIndexArtifactCommitPolicy,
    source_verification: TemporaryIndexSourceVerification<'_>,
) -> Result<TemporaryIndexCommitResult, TemporaryIndexCommitError> {
    validate_paths(&request)?;
    validate_artifact_policy(&artifact_policy, &request.artifacts)?;
    validate_source_verification(&request, &source_verification)?;
    let source_credential_stamp = credential_stamp(request.credential_path)?;
    if source_credential_stamp.modified_at_unix_ms
        != request.expected_credential_modified_at_unix_ms
        || request
            .expected_credential_size_bytes
            .is_some_and(|expected| expected != source_credential_stamp.size_bytes)
        || directory_modified_time(request.absolute_folder_path)?
            != request.expected_folder_modified_at_unix_ms
    {
        return Err(commit_error(TemporaryIndexCommitErrorKind::SourceChanged));
    }

    let mut document = request.document.clone();
    {
        let _lock = CredentialFileLock::acquire(request.credential_path)
            .map_err(|_| commit_error(TemporaryIndexCommitErrorKind::CredentialUnavailable))?;
        recover_backup(request.credential_path)
            .map_err(|_| commit_error(TemporaryIndexCommitErrorKind::CredentialUnavailable))?;
        let locked_stamp = credential_stamp(request.credential_path)?;
        if locked_stamp.modified_at_unix_ms != request.expected_credential_modified_at_unix_ms
            || request
                .expected_credential_size_bytes
                .is_some_and(|expected| expected != locked_stamp.size_bytes)
            || directory_modified_time(request.absolute_folder_path)?
                != request.expected_folder_modified_at_unix_ms
        {
            return Err(commit_error(TemporaryIndexCommitErrorKind::SourceChanged));
        }
        let mut package = read_package(request.credential_path)
            .map_err(|_| commit_error(TemporaryIndexCommitErrorKind::CredentialUnavailable))?;
        validate_live_credential_binding(&request, &package)?;

        let existing_document = read_existing_index_document(&package)?;
        let next_document_revision = existing_document.as_ref().map_or(Ok(1), |document| {
            document
                .document_revision
                .checked_add(1)
                .ok_or_else(|| commit_error(TemporaryIndexCommitErrorKind::DocumentInvalid))
        })?;
        let next_credential_revision = request
            .expected_credential_revision
            .checked_add(1)
            .ok_or_else(|| commit_error(TemporaryIndexCommitErrorKind::DocumentInvalid))?;
        package.credential.credential_revision = next_credential_revision;
        package.credential.updated_at_unix_ms = request.now_unix_ms;
        package.manifest.credential_revision = next_credential_revision;
        document.document_revision = next_document_revision;
        stage_index_and_artifacts(
            &mut package,
            &mut document,
            existing_document.as_ref(),
            &request.artifacts,
            &artifact_policy,
        )?;
        let pre_replace_stamp = credential_stamp(request.credential_path)?;
        if pre_replace_stamp.modified_at_unix_ms != request.expected_credential_modified_at_unix_ms
            || request
                .expected_credential_size_bytes
                .is_some_and(|expected| expected != pre_replace_stamp.size_bytes)
            || directory_modified_time(request.absolute_folder_path)?
                != request.expected_folder_modified_at_unix_ms
        {
            return Err(commit_error(TemporaryIndexCommitErrorKind::SourceChanged));
        }
        match &source_verification {
            TemporaryIndexSourceVerification::LegacyDiscovery => {
                let fresh_projection = verify_mechanical_source_projection(
                    request.source_resource,
                    request.expected_source_fingerprint,
                    request.source_inspected_at_unix_ms,
                )?;
                if !index_document_matches_mechanical_projection(
                    &document,
                    request.source_resource,
                    &fresh_projection,
                ) {
                    return Err(commit_error(TemporaryIndexCommitErrorKind::DocumentInvalid));
                }
            }
            TemporaryIndexSourceVerification::Boundary {
                ignored_root_entry_names,
                projection,
            } => {
                verify_resource_boundary_fences(
                    request.absolute_folder_path,
                    ignored_root_entry_names,
                    &projection.observed_fences,
                    &projection.source_fingerprint_sha256,
                )
                .map_err(|_| commit_error(TemporaryIndexCommitErrorKind::SourceChanged))?;
                if !index_document_matches_boundary_projection(
                    &document,
                    request.source_resource,
                    projection,
                    request.source_inspected_at_unix_ms,
                ) {
                    return Err(commit_error(TemporaryIndexCommitErrorKind::DocumentInvalid));
                }
            }
        }
        replace_package(request.credential_path, &package)
            .map_err(|_| commit_error(TemporaryIndexCommitErrorKind::WriteFailed))?;
    }

    let credential_stamp = credential_stamp(request.credential_path)?;
    Ok(TemporaryIndexCommitResult {
        credential_revision: request.expected_credential_revision + 1,
        credential_updated_at_unix_ms: request.now_unix_ms,
        credential_modified_at_unix_ms: credential_stamp.modified_at_unix_ms,
        credential_size_bytes: credential_stamp.size_bytes,
        folder_modified_at_unix_ms: directory_modified_time(request.absolute_folder_path)?,
        document,
    })
}

fn compatibility_artifact_policy(
    candidates: &[ResourceIndexArtifactCandidate],
) -> ResourceIndexArtifactCommitPolicy {
    if candidates.is_empty() {
        return ResourceIndexArtifactCommitPolicy::Preserve;
    }
    let mut scopes = candidates
        .iter()
        .map(artifact_candidate_scope)
        .collect::<Vec<_>>();
    scopes.sort();
    scopes.dedup();
    ResourceIndexArtifactCommitPolicy::ReplaceScopes(scopes)
}

fn artifact_candidate_scope(
    candidate: &ResourceIndexArtifactCandidate,
) -> ResourceIndexArtifactScope {
    ResourceIndexArtifactScope {
        item_id: candidate.item_id.clone(),
        field_id: candidate.field_id.clone(),
    }
}

fn validate_artifact_policy(
    policy: &ResourceIndexArtifactCommitPolicy,
    candidates: &[ResourceIndexArtifactCandidate],
) -> Result<(), TemporaryIndexCommitError> {
    if candidates.len() > RESOURCE_INDEX_ARTIFACT_MAX_COUNT {
        return Err(commit_error(TemporaryIndexCommitErrorKind::InvalidRequest));
    }
    match policy {
        ResourceIndexArtifactCommitPolicy::Preserve => {
            if !candidates.is_empty() {
                return Err(commit_error(TemporaryIndexCommitErrorKind::InvalidRequest));
            }
        }
        ResourceIndexArtifactCommitPolicy::ReplaceScopes(scopes) => {
            if scopes.is_empty() || scopes.len() > RESOURCE_INDEX_ARTIFACT_MAX_REPLACEMENT_SCOPES {
                return Err(commit_error(TemporaryIndexCommitErrorKind::InvalidRequest));
            }
            for scope in scopes {
                scope
                    .validate()
                    .map_err(|_| commit_error(TemporaryIndexCommitErrorKind::InvalidRequest))?;
            }
            let scope_count = scopes.len();
            let scopes = scopes.iter().cloned().collect::<BTreeSet<_>>();
            if scopes.len() != scope_count {
                return Err(commit_error(TemporaryIndexCommitErrorKind::InvalidRequest));
            }
            if candidates.iter().any(|candidate| {
                let scope = artifact_candidate_scope(candidate);
                scope.validate().is_err() || !scopes.contains(&scope)
            }) {
                return Err(commit_error(TemporaryIndexCommitErrorKind::InvalidRequest));
            }
        }
    }
    Ok(())
}

pub(crate) fn stage_index_and_artifacts(
    package: &mut crate::ResourceCredentialPackage,
    document: &mut ResourceIndexDocument,
    existing_document: Option<&ResourceIndexDocument>,
    candidates: &[ResourceIndexArtifactCandidate],
    policy: &ResourceIndexArtifactCommitPolicy,
) -> Result<(), TemporaryIndexCommitError> {
    // Completion booleans are catalog read projections. The typed published
    // sections remain the only durable authority, so never persist a stale
    // marker when this shared YCR write boundary serializes the document.
    for item in &mut document.items {
        item.information_indexed = false;
        item.knowledge_indexed = false;
    }
    let existing_refs = existing_document
        .map(|document| document.artifact_refs.as_slice())
        .unwrap_or_default();
    let existing_orphans = existing_document
        .map(|document| document.orphaned_artifacts.as_slice())
        .unwrap_or_default();
    for reference in existing_refs {
        validate_existing_artifact_extension(package, reference)
            .map_err(|()| commit_error(TemporaryIndexCommitErrorKind::ExistingIndexInvalid))?;
    }
    for orphan in existing_orphans {
        validate_existing_artifact_extension(package, &orphan.reference)
            .map_err(|()| commit_error(TemporaryIndexCommitErrorKind::ExistingIndexInvalid))?;
    }

    let current_item_ids = document
        .items
        .iter()
        .map(|item| item.item_id.as_str())
        .collect::<BTreeSet<_>>();
    let mut retained_refs = Vec::with_capacity(existing_refs.len() + candidates.len());
    let mut retained_orphans = Vec::with_capacity(existing_orphans.len() + existing_refs.len());
    for reference in existing_refs {
        if reference
            .item_id
            .as_deref()
            .is_some_and(|item_id| !current_item_ids.contains(item_id))
        {
            retained_orphans.push(ResourceIndexArtifactOrphan {
                reference: reference.clone(),
                reason: ResourceIndexArtifactOrphanReason::ItemMissing,
                orphaned_at_document_revision: document.document_revision,
            });
        } else {
            retained_refs.push(reference.clone());
        }
    }
    for orphan in existing_orphans {
        let item_id = orphan
            .reference
            .item_id
            .as_deref()
            .expect("validated artifact orphan has an item ID");
        if current_item_ids.contains(item_id) {
            retained_refs.push(orphan.reference.clone());
        } else {
            retained_orphans.push(orphan.clone());
        }
    }
    retained_refs.sort_by(|left, right| left.artifact_id.cmp(&right.artifact_id));
    retained_orphans
        .sort_by(|left, right| left.reference.artifact_id.cmp(&right.reference.artifact_id));

    let ResourceIndexArtifactCommitPolicy::ReplaceScopes(scopes) = policy else {
        document.artifact_refs = retained_refs;
        document.orphaned_artifacts = retained_orphans;
        write_index_extension(package, document)?;
        crate::package_files(package)
            .map_err(|_| commit_error(TemporaryIndexCommitErrorKind::DocumentInvalid))?;
        return Ok(());
    };
    let scopes = scopes.iter().cloned().collect::<BTreeSet<_>>();

    retained_refs.retain(|reference| {
        if scopes.contains(&reference.scope()) {
            remove_existing_artifact_extension(package, reference);
            false
        } else {
            true
        }
    });
    retained_orphans.retain(|orphan| {
        if scopes.contains(&orphan.reference.scope()) {
            remove_existing_artifact_extension(package, &orphan.reference);
            false
        } else {
            true
        }
    });

    let mut candidates = candidates.to_vec();
    candidates.sort_by(|left, right| left.artifact_id.cmp(&right.artifact_id));
    if candidates
        .windows(2)
        .any(|pair| pair[0].artifact_id == pair[1].artifact_id)
    {
        return Err(commit_error(TemporaryIndexCommitErrorKind::DocumentInvalid));
    }
    let candidate_refs = candidates
        .iter()
        .map(|candidate| {
            if candidate.body.is_some() {
                omitted_capacity_reference(candidate)
            } else {
                source_only_reference(candidate)
            }
        })
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| commit_error(TemporaryIndexCommitErrorKind::DocumentInvalid))?;
    retained_refs.extend(candidate_refs);
    retained_refs.sort_by(|left, right| left.artifact_id.cmp(&right.artifact_id));
    document.artifact_refs = retained_refs;
    document.orphaned_artifacts = retained_orphans;
    write_index_extension(package, document)?;
    crate::package_files(package)
        .map_err(|_| commit_error(TemporaryIndexCommitErrorKind::DocumentInvalid))?;

    for candidate in &candidates {
        if candidate.body.is_none() {
            continue;
        }
        let (embedded_ref, artifact_bytes) = embedded_artifact(candidate)
            .map_err(|_| commit_error(TemporaryIndexCommitErrorKind::DocumentInvalid))?;
        let namespace = embedded_ref
            .extension_namespace
            .as_ref()
            .expect("validated embedded namespace")
            .clone();
        let extension_ref = embedded_ref
            .extension_ref
            .as_ref()
            .expect("validated embedded reference")
            .clone();
        if package.credential.extensions.contains_key(&namespace)
            || package.extension_metadata.contains_key(&namespace)
        {
            return Err(commit_error(TemporaryIndexCommitErrorKind::DocumentInvalid));
        }
        let index = document
            .artifact_refs
            .binary_search_by(|reference| reference.artifact_id.cmp(&candidate.artifact_id))
            .map_err(|_| commit_error(TemporaryIndexCommitErrorKind::DocumentInvalid))?;
        let omitted_ref = document.artifact_refs[index].clone();
        document.artifact_refs[index] = embedded_ref;
        package.credential.extensions.insert(
            namespace.clone(),
            ResourceExtensionDeclaration {
                metadata_ref: extension_ref,
                schema_ref: Some(RESOURCE_INDEX_ARTIFACT_SCHEMA_ID.to_owned()),
                size_bytes: artifact_bytes.len() as u64,
            },
        );
        package
            .extension_metadata
            .insert(namespace.clone(), artifact_bytes);
        if write_index_extension(package, document).is_err()
            || crate::package_files(package).is_err()
        {
            package.credential.extensions.remove(&namespace);
            package.extension_metadata.remove(&namespace);
            document.artifact_refs[index] = omitted_ref;
            write_index_extension(package, document)?;
            crate::package_files(package)
                .map_err(|_| commit_error(TemporaryIndexCommitErrorKind::DocumentInvalid))?;
        }
    }
    Ok(())
}

fn remove_existing_artifact_extension(
    package: &mut crate::ResourceCredentialPackage,
    reference: &ResourceIndexArtifactRef,
) {
    if reference.availability != ResourceIndexArtifactAvailability::Embedded {
        return;
    }
    let namespace = reference
        .extension_namespace
        .as_ref()
        .expect("embedded reference validated before removal");
    package.credential.extensions.remove(namespace);
    package.extension_metadata.remove(namespace);
}

fn write_index_extension(
    package: &mut crate::ResourceCredentialPackage,
    document: &ResourceIndexDocument,
) -> Result<(), TemporaryIndexCommitError> {
    document
        .validate()
        .map_err(|_| commit_error(TemporaryIndexCommitErrorKind::DocumentInvalid))?;
    let bytes = crate::encode_resource_index_document(document)
        .map_err(|_| commit_error(TemporaryIndexCommitErrorKind::DocumentInvalid))?;
    package.credential.extensions.insert(
        TEMPORARY_INDEX_EXTENSION_NAMESPACE.to_owned(),
        ResourceExtensionDeclaration {
            metadata_ref: TEMPORARY_INDEX_EXTENSION_REF.to_owned(),
            schema_ref: Some(RESOURCE_INDEX_DOCUMENT_SCHEMA_ID.to_owned()),
            size_bytes: bytes.len() as u64,
        },
    );
    package
        .extension_metadata
        .insert(TEMPORARY_INDEX_EXTENSION_NAMESPACE.to_owned(), bytes);
    Ok(())
}

pub fn inspect_temporary_index_document(
    credential_path: &Path,
    absolute_folder_path: &Path,
) -> Result<TemporaryIndexInspection, TemporaryIndexCommitError> {
    validate_location(credential_path, absolute_folder_path)?;
    let (resource_id, credential_revision, credential_updated_at_unix_ms, document) = {
        let _lock = CredentialFileLock::acquire(credential_path)
            .map_err(|_| commit_error(TemporaryIndexCommitErrorKind::CredentialUnavailable))?;
        recover_backup(credential_path)
            .map_err(|_| commit_error(TemporaryIndexCommitErrorKind::CredentialUnavailable))?;
        let package = read_package(credential_path)
            .map_err(|_| commit_error(TemporaryIndexCommitErrorKind::CredentialUnavailable))?;
        let document = read_existing_index_document(&package)?;
        if let Some(document) = &document {
            let authoritative_package_name = absolute_folder_path
                .file_name()
                .and_then(|name| name.to_str());
            if (document.source_snapshot.package_name != package.credential.display_name
                && authoritative_package_name
                    != Some(document.source_snapshot.package_name.as_str()))
                || document.source_snapshot.credential_revision
                    > package.credential.credential_revision
                || document.package_script_facts.boundary_kind != package.credential.boundary_kind
                || document.package_script_facts.primary_entry_ref
                    != package.credential.primary_entry
            {
                return Err(commit_error(
                    TemporaryIndexCommitErrorKind::ExistingIndexInvalid,
                ));
            }
            for reference in &document.artifact_refs {
                validate_existing_artifact_extension(&package, reference).map_err(|()| {
                    commit_error(TemporaryIndexCommitErrorKind::ExistingIndexInvalid)
                })?;
            }
            for orphan in &document.orphaned_artifacts {
                validate_existing_artifact_extension(&package, &orphan.reference).map_err(
                    |()| commit_error(TemporaryIndexCommitErrorKind::ExistingIndexInvalid),
                )?;
            }
        }
        (
            package.credential.resource_id,
            package.credential.credential_revision,
            package.credential.updated_at_unix_ms,
            document,
        )
    };
    let credential_stamp = credential_stamp(credential_path)?;
    Ok(TemporaryIndexInspection {
        resource_id,
        credential_revision,
        credential_updated_at_unix_ms,
        credential_modified_at_unix_ms: credential_stamp.modified_at_unix_ms,
        credential_size_bytes: credential_stamp.size_bytes,
        folder_modified_at_unix_ms: directory_modified_time(absolute_folder_path)?,
        document,
    })
}

pub(crate) fn read_existing_index_document(
    package: &crate::ResourceCredentialPackage,
) -> Result<Option<ResourceIndexDocument>, TemporaryIndexCommitError> {
    let declaration = package
        .credential
        .extensions
        .get(TEMPORARY_INDEX_EXTENSION_NAMESPACE);
    let bytes = package
        .extension_metadata
        .get(TEMPORARY_INDEX_EXTENSION_NAMESPACE);
    match (declaration, bytes) {
        (None, None) => Ok(None),
        (Some(declaration), Some(bytes))
            if declaration.metadata_ref == TEMPORARY_INDEX_EXTENSION_REF
                && declaration.schema_ref.as_deref() == Some(RESOURCE_INDEX_DOCUMENT_SCHEMA_ID)
                && declaration.size_bytes == bytes.len() as u64 =>
        {
            decode_resource_index_document(bytes)
                .map(Some)
                .map_err(|_| commit_error(TemporaryIndexCommitErrorKind::ExistingIndexInvalid))
        }
        _ => Err(commit_error(
            TemporaryIndexCommitErrorKind::ExistingIndexInvalid,
        )),
    }
}

fn validate_paths(
    request: &TemporaryIndexCommitRequest<'_>,
) -> Result<(), TemporaryIndexCommitError> {
    if request.resource_id == 0
        || request.expected_credential_revision == 0
        || request.source_inspected_at_unix_ms == 0
        || request.now_unix_ms == 0
        || request.expected_source_fingerprint.len() != 64
        || !request
            .expected_source_fingerprint
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
        || request.source_resource.resource_id != request.resource_id
        || Path::new(&request.source_resource.absolute_folder_path) != request.absolute_folder_path
        || Path::new(&request.source_resource.credential_absolute_path) != request.credential_path
    {
        return Err(commit_error(TemporaryIndexCommitErrorKind::InvalidRequest));
    }
    validate_location(request.credential_path, request.absolute_folder_path)
}

fn validate_source_verification(
    request: &TemporaryIndexCommitRequest<'_>,
    verification: &TemporaryIndexSourceVerification<'_>,
) -> Result<(), TemporaryIndexCommitError> {
    match verification {
        TemporaryIndexSourceVerification::LegacyDiscovery => Ok(()),
        TemporaryIndexSourceVerification::Boundary {
            ignored_root_entry_names,
            projection,
        } => {
            if ignored_root_entry_names.is_empty()
                || projection.source_fingerprint_sha256 != request.expected_source_fingerprint
                || crate::materialize_resource_boundary_projection(
                    request.source_resource,
                    projection,
                    request.source_inspected_at_unix_ms,
                )
                .is_err()
            {
                return Err(commit_error(TemporaryIndexCommitErrorKind::InvalidRequest));
            }
            Ok(())
        }
    }
}

/// Repeats the same bounded source walk used by execution and returns the
/// projection only when its complete fingerprint still matches the durable
/// checkpoint. Callers must use the returned projection for all subsequent
/// mechanical comparisons instead of performing a second, divergent walk.
pub fn verify_mechanical_source_projection(
    source_resource: &ResourceManagerResourceInfo,
    expected_source_fingerprint: &str,
    source_inspected_at_unix_ms: u64,
) -> Result<ResourceItemDiscoveryProjection, TemporaryIndexCommitError> {
    if source_inspected_at_unix_ms == 0
        || expected_source_fingerprint.len() != 64
        || !expected_source_fingerprint
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(commit_error(TemporaryIndexCommitErrorKind::InvalidRequest));
    }
    let rediscovery_input = prepare_resource_item_rediscovery_input(source_resource)
        .map_err(|_| commit_error(TemporaryIndexCommitErrorKind::SourceChanged))?;
    let projection = discover_resource_item_candidates_with_fingerprint(
        &rediscovery_input,
        source_inspected_at_unix_ms,
    )
    .map_err(|_| commit_error(TemporaryIndexCommitErrorKind::SourceChanged))?;
    if projection.source_fingerprint != expected_source_fingerprint {
        return Err(commit_error(TemporaryIndexCommitErrorKind::SourceChanged));
    }
    Ok(projection)
}

/// Compares only source-owned mechanical state. LLM semantics, artifacts, and
/// other generated values are intentionally outside this fence.
#[must_use]
pub fn index_document_matches_mechanical_projection(
    document: &ResourceIndexDocument,
    source_resource: &ResourceManagerResourceInfo,
    projection: &ResourceItemDiscoveryProjection,
) -> bool {
    let fresh = &projection.resource;
    document.source_snapshot.package_name == fresh.package_name
        && document.source_snapshot.credential_revision == fresh.credential_revision
        && document.source_snapshot.folder_modified_at_unix_ms
            == fresh.script_facts.folder_modified_at_unix_ms
        && document.source_snapshot.total_size_bytes == fresh.total_size_bytes
        && document.package_script_facts == fresh.script_facts
        && source_resource.resource_id == fresh.resource_id
        && source_resource.package_name == fresh.package_name
        && source_resource.credential_revision == fresh.credential_revision
        && source_resource.total_size_bytes == fresh.total_size_bytes
        && source_resource.script_facts == fresh.script_facts
        && mechanical_items_match(&document.items, &fresh.items)
}

#[must_use]
pub fn index_document_matches_boundary_projection(
    document: &ResourceIndexDocument,
    source_resource: &ResourceManagerResourceInfo,
    projection: &ResourceBoundaryIndexProjection,
    source_inspected_at_unix_ms: u64,
) -> bool {
    let Ok(fresh) = crate::materialize_resource_boundary_projection(
        source_resource,
        projection,
        source_inspected_at_unix_ms,
    ) else {
        return false;
    };
    document.source_snapshot.package_name == projection.package_name
        && document.source_snapshot.credential_revision == fresh.credential_revision
        && document.source_snapshot.folder_modified_at_unix_ms
            == fresh.script_facts.folder_modified_at_unix_ms
        && document.source_snapshot.total_size_bytes == fresh.total_size_bytes
        && document.package_script_facts == fresh.script_facts
        && source_resource.resource_id == fresh.resource_id
        && source_resource.credential_revision == fresh.credential_revision
        && source_resource.total_size_bytes == fresh.total_size_bytes
        && source_resource.script_facts == fresh.script_facts
        && boundary_mechanical_items_match(&document.items, &fresh.items)
}

fn mechanical_items_match(
    document_items: &[yichen_contracts::ResourceManagerResourceItem],
    fresh_items: &[yichen_contracts::ResourceManagerResourceItem],
) -> bool {
    document_items.len() == fresh_items.len()
        && document_items
            .iter()
            .zip(fresh_items)
            .all(|(document, fresh)| {
                document.item_id == fresh.item_id
                    && document.source_refs == fresh.source_refs
                    && document.script_facts == fresh.script_facts
            })
}

fn boundary_mechanical_items_match(
    document_items: &[yichen_contracts::ResourceManagerResourceItem],
    fresh_items: &[yichen_contracts::ResourceManagerResourceItem],
) -> bool {
    document_items.len() == fresh_items.len()
        && document_items
            .iter()
            .zip(fresh_items)
            .all(|(document, fresh)| {
                document.item_id == fresh.item_id
                    && document.source_labels == fresh.source_labels
                    && document.boundary_kind == fresh.boundary_kind
                    && document.containing_group == fresh.containing_group
                    && document.source_refs == fresh.source_refs
                    && document.script_facts == fresh.script_facts
            })
}

fn validate_live_credential_binding(
    request: &TemporaryIndexCommitRequest<'_>,
    package: &crate::ResourceCredentialPackage,
) -> Result<(), TemporaryIndexCommitError> {
    let source = request.source_resource;
    if package.credential.resource_id != request.resource_id
        || package.credential.resource_id != source.resource_id
        || package.credential.credential_revision != request.expected_credential_revision
        || package.credential.credential_revision != source.credential_revision
        || request.expected_credential_modified_at_unix_ms != source.credential_modified_at_unix_ms
        || request.expected_credential_size_bytes != source.credential_size_bytes
        || request.expected_folder_modified_at_unix_ms
            != source.script_facts.folder_modified_at_unix_ms
        || (package.credential.display_name != source.package_name
            && request
                .absolute_folder_path
                .file_name()
                .and_then(|name| name.to_str())
                != Some(source.package_name.as_str()))
        || package.credential.boundary_kind != source.script_facts.boundary_kind
        || package.credential.primary_entry != source.script_facts.primary_entry_ref
        || source.total_size_bytes != source.script_facts.total_size_bytes
    {
        return Err(commit_error(TemporaryIndexCommitErrorKind::SourceChanged));
    }
    Ok(())
}

fn validate_location(
    credential_path: &Path,
    absolute_folder_path: &Path,
) -> Result<(), TemporaryIndexCommitError> {
    if !credential_path.is_absolute()
        || !absolute_folder_path.is_absolute()
        || credential_path.parent() != Some(absolute_folder_path)
        || !credential_path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("ycr"))
    {
        return Err(commit_error(TemporaryIndexCommitErrorKind::InvalidRequest));
    }
    let folder_metadata = fs::symlink_metadata(absolute_folder_path)
        .map_err(|_| commit_error(TemporaryIndexCommitErrorKind::CredentialUnavailable))?;
    let credential_metadata = fs::symlink_metadata(credential_path)
        .map_err(|_| commit_error(TemporaryIndexCommitErrorKind::CredentialUnavailable))?;
    if !folder_metadata.is_dir()
        || folder_metadata.file_type().is_symlink()
        || !credential_metadata.is_file()
        || credential_metadata.file_type().is_symlink()
    {
        return Err(commit_error(
            TemporaryIndexCommitErrorKind::CredentialUnavailable,
        ));
    }
    let canonical_folder = fs::canonicalize(absolute_folder_path)
        .map_err(|_| commit_error(TemporaryIndexCommitErrorKind::CredentialUnavailable))?;
    let canonical_credential = fs::canonicalize(credential_path)
        .map_err(|_| commit_error(TemporaryIndexCommitErrorKind::CredentialUnavailable))?;
    if canonical_credential.parent() != Some(canonical_folder.as_path()) {
        return Err(commit_error(TemporaryIndexCommitErrorKind::InvalidRequest));
    }
    Ok(())
}

struct FileStamp {
    modified_at_unix_ms: Option<u64>,
    size_bytes: u64,
}

fn credential_stamp(path: &Path) -> Result<FileStamp, TemporaryIndexCommitError> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|_| commit_error(TemporaryIndexCommitErrorKind::CredentialUnavailable))?;
    if !metadata.is_file() || metadata.file_type().is_symlink() || metadata.len() == 0 {
        return Err(commit_error(
            TemporaryIndexCommitErrorKind::CredentialUnavailable,
        ));
    }
    Ok(FileStamp {
        modified_at_unix_ms: modified_time_from_metadata(&metadata),
        size_bytes: metadata.len(),
    })
}

fn directory_modified_time(path: &Path) -> Result<Option<u64>, TemporaryIndexCommitError> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|_| commit_error(TemporaryIndexCommitErrorKind::CredentialUnavailable))?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(commit_error(
            TemporaryIndexCommitErrorKind::CredentialUnavailable,
        ));
    }
    Ok(modified_time_from_metadata(&metadata))
}

fn modified_time_from_metadata(metadata: &fs::Metadata) -> Option<u64> {
    metadata
        .modified()
        .ok()
        .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
        .and_then(|duration| u64::try_from(duration.as_millis()).ok())
}

const fn commit_error(kind: TemporaryIndexCommitErrorKind) -> TemporaryIndexCommitError {
    TemporaryIndexCommitError { kind }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::SystemTime;

    use yichen_contracts::{
        RESOURCE_CREDENTIAL_SCHEMA_ID, RESOURCE_CREDENTIAL_SCHEMA_VERSION,
        RESOURCE_INDEX_DOCUMENT_SCHEMA_ID, RESOURCE_INDEX_DOCUMENT_SCHEMA_VERSION,
        RESOURCE_MANIFEST_FILE, ResourceBoundaryEntry, ResourceBoundaryEntryKind,
        ResourceBoundaryKind, ResourceBoundaryManifest, ResourceCredential,
        ResourceIndexArtifactAvailability, ResourceIndexArtifactDocument,
        ResourceIndexArtifactKind, ResourceIndexArtifactOrigin, ResourceIndexDocument,
        ResourceIndexDocumentProvenance, ResourceIndexSourceSnapshot,
        ResourceManagerFactCompleteness, ResourceManagerIndexStatus,
        ResourceManagerPackageLlmSemantics, ResourceManagerPackageScriptFacts,
        ResourceManagerResourceInfo,
    };

    use super::*;
    use crate::{
        ResourceCredentialPackage, ResourceIndexArtifactReadErrorKind, read_index_artifact,
        read_package, write_new_package,
    };

    #[test]
    fn credential_extension_commit_is_revision_fenced_and_reopenable() {
        let fixture = Fixture::new();
        let credential_stamp = credential_stamp(&fixture.credential).expect("credential stamp");
        let folder_stamp = directory_modified_time(&fixture.root).expect("folder stamp");
        let source_resource = source_resource(&fixture, folder_stamp);
        let source = discover_resource_item_candidates_with_fingerprint(&source_resource, 20)
            .expect("source projection");
        let result = commit_temporary_index_document(TemporaryIndexCommitRequest {
            credential_path: &fixture.credential,
            absolute_folder_path: &fixture.root,
            resource_id: 41,
            expected_credential_revision: 1,
            expected_credential_modified_at_unix_ms: credential_stamp.modified_at_unix_ms,
            expected_credential_size_bytes: Some(credential_stamp.size_bytes),
            expected_folder_modified_at_unix_ms: folder_stamp,
            source_resource: &source_resource,
            expected_source_fingerprint: &source.source_fingerprint,
            source_inspected_at_unix_ms: 20,
            document: document_for_projection(folder_stamp, &source),
            artifacts: Vec::new(),
            now_unix_ms: 30,
        })
        .expect("commit index extension");

        assert_eq!(result.credential_revision, 2);
        assert_eq!(result.document.document_revision, 1);
        let reopened = read_package(&fixture.credential).expect("reopen credential");
        assert_eq!(reopened.credential.credential_revision, 2);
        let stored = serde_json::from_slice::<ResourceIndexDocument>(
            reopened
                .extension_metadata
                .get(TEMPORARY_INDEX_EXTENSION_NAMESPACE)
                .expect("stored extension"),
        )
        .expect("stored document");
        assert_eq!(stored.provenance.run_id, "resource-index-run-test");
        let inspected =
            inspect_temporary_index_document(&fixture.credential, &fixture.root).expect("inspect");
        assert_eq!(inspected.credential_revision, 2);
        assert_eq!(
            inspected
                .document
                .expect("index document")
                .provenance
                .run_id,
            "resource-index-run-test"
        );
    }

    #[test]
    fn artifact_extensions_round_trip_and_source_only_bodies_are_not_exposed() {
        let fixture = Fixture::new();
        let stamp = credential_stamp(&fixture.credential).expect("credential stamp");
        let folder_stamp = directory_modified_time(&fixture.root).expect("folder stamp");
        let source_resource = source_resource(&fixture, folder_stamp);
        let source = discover_resource_item_candidates_with_fingerprint(&source_resource, 20)
            .expect("source projection");
        let artifacts = vec![
            artifact_candidate(
                "article_1",
                ResourceIndexArtifactKind::RelatedArticle,
                ResourceIndexArtifactOrigin::LocalSource,
                Some("Licensed article body"),
            ),
            artifact_candidate(
                "notes_1",
                ResourceIndexArtifactKind::StructuredJson,
                ResourceIndexArtifactOrigin::ModelGenerated,
                Some(r#"{"summary":"bounded"}"#),
            ),
            artifact_candidate(
                "source_1",
                ResourceIndexArtifactKind::RelatedArticle,
                ResourceIndexArtifactOrigin::ExternalSource,
                None,
            ),
        ];
        let result = commit_temporary_index_document(TemporaryIndexCommitRequest {
            credential_path: &fixture.credential,
            absolute_folder_path: &fixture.root,
            resource_id: 41,
            expected_credential_revision: 1,
            expected_credential_modified_at_unix_ms: stamp.modified_at_unix_ms,
            expected_credential_size_bytes: Some(stamp.size_bytes),
            expected_folder_modified_at_unix_ms: folder_stamp,
            source_resource: &source_resource,
            expected_source_fingerprint: &source.source_fingerprint,
            source_inspected_at_unix_ms: 20,
            document: document_for_projection(folder_stamp, &source),
            artifacts,
            now_unix_ms: 30,
        })
        .expect("commit artifacts");

        assert_eq!(result.document.artifact_refs.len(), 3);
        assert_eq!(
            read_index_artifact(&fixture.credential, "article_1")
                .expect("read one artifact")
                .body,
            "Licensed article body"
        );
        assert_eq!(
            read_index_artifact(&fixture.credential, "notes_1")
                .expect("read JSON artifact")
                .body,
            r#"{"summary":"bounded"}"#
        );
        assert_eq!(
            read_index_artifact(&fixture.credential, "source_1")
                .expect_err("source-only has no stored body")
                .kind(),
            ResourceIndexArtifactReadErrorKind::ArtifactUnavailable
        );
    }

    #[test]
    fn preserve_policy_keeps_existing_artifacts_byte_for_byte() {
        let fixture = Fixture::new();
        let stamp = credential_stamp(&fixture.credential).expect("credential stamp");
        let folder_stamp = directory_modified_time(&fixture.root).expect("folder stamp");
        let source_resource = source_resource(&fixture, folder_stamp);
        let source = discover_resource_item_candidates_with_fingerprint(&source_resource, 20)
            .expect("source projection");
        let first = commit_temporary_index_document(TemporaryIndexCommitRequest {
            credential_path: &fixture.credential,
            absolute_folder_path: &fixture.root,
            resource_id: 41,
            expected_credential_revision: 1,
            expected_credential_modified_at_unix_ms: stamp.modified_at_unix_ms,
            expected_credential_size_bytes: Some(stamp.size_bytes),
            expected_folder_modified_at_unix_ms: folder_stamp,
            source_resource: &source_resource,
            expected_source_fingerprint: &source.source_fingerprint,
            source_inspected_at_unix_ms: 20,
            document: document_for_projection(folder_stamp, &source),
            artifacts: vec![
                artifact_candidate_for_scope(
                    "preserved_embedded",
                    None,
                    "package.research_notes",
                    Some("Preserve this exact body."),
                ),
                artifact_candidate_for_scope(
                    "preserved_source",
                    None,
                    "package.research_notes",
                    None,
                ),
            ],
            now_unix_ms: 30,
        })
        .expect("first artifact commit");
        let before = read_package(&fixture.credential).expect("package before preserve");
        let before_artifacts = artifact_extension_state(&before);

        let stamp = credential_stamp(&fixture.credential).expect("updated credential stamp");
        let folder_stamp = directory_modified_time(&fixture.root).expect("updated folder stamp");
        let source_resource = source_resource_at_revision(&fixture, folder_stamp, 2, 30);
        let source = discover_resource_item_candidates_with_fingerprint(&source_resource, 40)
            .expect("updated source projection");
        let preserved = commit_temporary_index_document(TemporaryIndexCommitRequest {
            credential_path: &fixture.credential,
            absolute_folder_path: &fixture.root,
            resource_id: 41,
            expected_credential_revision: 2,
            expected_credential_modified_at_unix_ms: stamp.modified_at_unix_ms,
            expected_credential_size_bytes: Some(stamp.size_bytes),
            expected_folder_modified_at_unix_ms: folder_stamp,
            source_resource: &source_resource,
            expected_source_fingerprint: &source.source_fingerprint,
            source_inspected_at_unix_ms: 40,
            document: next_document(&first.document, &source, 2, folder_stamp, 40),
            artifacts: Vec::new(),
            now_unix_ms: 40,
        })
        .expect("legacy empty-candidate commit must preserve artifacts");
        let after = read_package(&fixture.credential).expect("package after preserve");

        assert_eq!(
            preserved.document.artifact_refs,
            first.document.artifact_refs
        );
        assert_eq!(artifact_extension_state(&after), before_artifacts);
    }

    #[test]
    fn missing_item_artifacts_are_tombstoned_readable_and_rebound_by_stable_id() {
        let fixture = Fixture::new();
        let stamp = credential_stamp(&fixture.credential).expect("credential stamp");
        let folder_stamp = directory_modified_time(&fixture.root).expect("folder stamp");
        let source_resource = source_resource(&fixture, folder_stamp);
        let source = discover_resource_item_candidates_with_fingerprint(&source_resource, 20)
            .expect("source projection");
        let item = source.resource.items[0].clone();
        let first = commit_temporary_index_document(TemporaryIndexCommitRequest {
            credential_path: &fixture.credential,
            absolute_folder_path: &fixture.root,
            resource_id: 41,
            expected_credential_revision: 1,
            expected_credential_modified_at_unix_ms: stamp.modified_at_unix_ms,
            expected_credential_size_bytes: Some(stamp.size_bytes),
            expected_folder_modified_at_unix_ms: folder_stamp,
            source_resource: &source_resource,
            expected_source_fingerprint: &source.source_fingerprint,
            source_inspected_at_unix_ms: 20,
            document: document_for_projection(folder_stamp, &source),
            artifacts: vec![
                artifact_candidate_for_scope(
                    "missing_item_review",
                    Some(&item.item_id),
                    "item.review",
                    Some("This item review must remain readable."),
                ),
                artifact_candidate_for_scope(
                    "package_review_old",
                    None,
                    "package.review",
                    Some("Old package review."),
                ),
            ],
            now_unix_ms: 30,
        })
        .expect("initial item artifact commit");

        let mut package = read_package(&fixture.credential).expect("package before disappearance");
        let mut missing = first.document.clone();
        missing.document_revision = 2;
        missing.items.clear();
        stage_index_and_artifacts(
            &mut package,
            &mut missing,
            Some(&first.document),
            &[],
            &ResourceIndexArtifactCommitPolicy::Preserve,
        )
        .expect("tombstone missing item artifact");
        replace_package(&fixture.credential, &package).expect("persist missing item document");

        assert_eq!(missing.artifact_refs.len(), 1);
        assert_eq!(missing.orphaned_artifacts.len(), 1);
        let orphan = &missing.orphaned_artifacts[0];
        assert_eq!(orphan.reference.artifact_id, "missing_item_review");
        assert_eq!(
            orphan.reference.item_id.as_deref(),
            Some(item.item_id.as_str())
        );
        assert_eq!(
            orphan.reason,
            ResourceIndexArtifactOrphanReason::ItemMissing
        );
        assert_eq!(orphan.orphaned_at_document_revision, 2);
        assert_eq!(
            read_index_artifact(&fixture.credential, "missing_item_review")
                .expect("orphaned body remains readable")
                .body,
            "This item review must remain readable."
        );

        let mut package = read_package(&fixture.credential).expect("package before replacement");
        let mut replaced = missing.clone();
        replaced.document_revision = 3;
        stage_index_and_artifacts(
            &mut package,
            &mut replaced,
            Some(&missing),
            &[artifact_candidate_for_scope(
                "package_review_new",
                None,
                "package.review",
                Some("New package review."),
            )],
            &ResourceIndexArtifactCommitPolicy::ReplaceScopes(vec![ResourceIndexArtifactScope {
                item_id: None,
                field_id: "package.review".to_owned(),
            }]),
        )
        .expect("replace unrelated package scope");
        replace_package(&fixture.credential, &package).expect("persist replacement");

        assert_eq!(replaced.orphaned_artifacts, missing.orphaned_artifacts);
        assert!(
            replaced
                .artifact_refs
                .iter()
                .any(|reference| reference.artifact_id == "package_review_new")
        );
        assert_eq!(
            read_index_artifact(&fixture.credential, "missing_item_review")
                .expect("replacement preserves orphaned body")
                .body,
            "This item review must remain readable."
        );

        let mut package = read_package(&fixture.credential).expect("package before rebind");
        let mut rebound = replaced.clone();
        rebound.document_revision = 4;
        rebound.items = vec![item.clone()];
        stage_index_and_artifacts(
            &mut package,
            &mut rebound,
            Some(&replaced),
            &[],
            &ResourceIndexArtifactCommitPolicy::Preserve,
        )
        .expect("rebind reappearing item artifact");
        replace_package(&fixture.credential, &package).expect("persist rebound item");

        assert!(rebound.orphaned_artifacts.is_empty());
        assert!(rebound.artifact_refs.iter().any(|reference| {
            reference.artifact_id == "missing_item_review"
                && reference.item_id.as_deref() == Some(item.item_id.as_str())
        }));
        assert_eq!(
            read_index_artifact(&fixture.credential, "missing_item_review")
                .expect("rebound body remains readable")
                .body,
            "This item review must remain readable."
        );

        let mut package = read_package(&fixture.credential).expect("package before item replace");
        let mut item_replaced = rebound.clone();
        item_replaced.document_revision = 5;
        stage_index_and_artifacts(
            &mut package,
            &mut item_replaced,
            Some(&rebound),
            &[artifact_candidate_for_scope(
                "rebound_item_review",
                Some(&item.item_id),
                "item.review",
                Some("Replacement review for the rebound item."),
            )],
            &ResourceIndexArtifactCommitPolicy::ReplaceScopes(vec![ResourceIndexArtifactScope {
                item_id: Some(item.item_id.clone()),
                field_id: "item.review".to_owned(),
            }]),
        )
        .expect("replace rebound item scope");
        replace_package(&fixture.credential, &package).expect("persist rebound replacement");

        assert!(item_replaced.orphaned_artifacts.is_empty());
        assert!(
            item_replaced
                .artifact_refs
                .iter()
                .all(|reference| reference.artifact_id != "missing_item_review")
        );
        assert_eq!(
            read_index_artifact(&fixture.credential, "missing_item_review")
                .expect_err("explicit scope replacement removes old artifact")
                .kind(),
            ResourceIndexArtifactReadErrorKind::ArtifactUnavailable
        );
        assert_eq!(
            read_index_artifact(&fixture.credential, "rebound_item_review")
                .expect("replacement body remains readable")
                .body,
            "Replacement review for the rebound item."
        );
    }

    #[test]
    fn preserve_rejects_inconsistent_existing_artifacts_without_rewriting() {
        let fixture = Fixture::new();
        let stamp = credential_stamp(&fixture.credential).expect("credential stamp");
        let folder_stamp = directory_modified_time(&fixture.root).expect("folder stamp");
        let source_resource = source_resource(&fixture, folder_stamp);
        let source = discover_resource_item_candidates_with_fingerprint(&source_resource, 20)
            .expect("source projection");
        let first = commit_temporary_index_document(TemporaryIndexCommitRequest {
            credential_path: &fixture.credential,
            absolute_folder_path: &fixture.root,
            resource_id: 41,
            expected_credential_revision: 1,
            expected_credential_modified_at_unix_ms: stamp.modified_at_unix_ms,
            expected_credential_size_bytes: Some(stamp.size_bytes),
            expected_folder_modified_at_unix_ms: folder_stamp,
            source_resource: &source_resource,
            expected_source_fingerprint: &source.source_fingerprint,
            source_inspected_at_unix_ms: 20,
            document: document_for_projection(folder_stamp, &source),
            artifacts: vec![artifact_candidate_for_scope(
                "preserve_tamper",
                None,
                "package.research_notes",
                Some("original body"),
            )],
            now_unix_ms: 30,
        })
        .expect("first artifact commit");

        let mut package = read_package(&fixture.credential).expect("package to tamper");
        let namespace = first.document.artifact_refs[0]
            .extension_namespace
            .clone()
            .expect("artifact namespace");
        let mut artifact = serde_json::from_slice::<ResourceIndexArtifactDocument>(
            package
                .extension_metadata
                .get(&namespace)
                .expect("artifact metadata"),
        )
        .expect("artifact document");
        artifact.body = "tampered body".to_owned();
        let bytes = serde_json::to_vec(&artifact).expect("tampered artifact JSON");
        package
            .credential
            .extensions
            .get_mut(&namespace)
            .expect("artifact declaration")
            .size_bytes = bytes.len() as u64;
        package.extension_metadata.insert(namespace, bytes);
        replace_package(&fixture.credential, &package)
            .expect("rewrite internally valid YCR package");
        let before = fs::read(&fixture.credential).expect("credential before rejection");

        let stamp = credential_stamp(&fixture.credential).expect("tampered credential stamp");
        let folder_stamp = directory_modified_time(&fixture.root).expect("tampered folder stamp");
        let source_resource = source_resource_at_revision(&fixture, folder_stamp, 2, 30);
        let source = discover_resource_item_candidates_with_fingerprint(&source_resource, 40)
            .expect("updated source projection");
        let error = commit_temporary_index_document(TemporaryIndexCommitRequest {
            credential_path: &fixture.credential,
            absolute_folder_path: &fixture.root,
            resource_id: 41,
            expected_credential_revision: 2,
            expected_credential_modified_at_unix_ms: stamp.modified_at_unix_ms,
            expected_credential_size_bytes: Some(stamp.size_bytes),
            expected_folder_modified_at_unix_ms: folder_stamp,
            source_resource: &source_resource,
            expected_source_fingerprint: &source.source_fingerprint,
            source_inspected_at_unix_ms: 40,
            document: next_document(&first.document, &source, 2, folder_stamp, 40),
            artifacts: Vec::new(),
            now_unix_ms: 40,
        })
        .expect_err("preserve must reject the inconsistent artifact");

        assert_eq!(
            error.kind(),
            TemporaryIndexCommitErrorKind::ExistingIndexInvalid
        );
        assert_eq!(
            fs::read(&fixture.credential).expect("credential after rejection"),
            before
        );
    }

    #[test]
    fn replacing_one_scope_preserves_item_scope_and_unowned_prefix_extensions() {
        let fixture = Fixture::new();
        let mut package = read_package(&fixture.credential).expect("credential");
        let orphan_namespace =
            format!("{RESOURCE_INDEX_ARTIFACT_EXTENSION_NAMESPACE_PREFIX}fixture_orphan");
        let orphan_ref =
            format!("{RESOURCE_INDEX_ARTIFACT_EXTENSION_REF_PREFIX}fixture-orphan.json");
        let orphan_bytes = br#"{"owned_by":"fixture"}"#.to_vec();
        package.credential.extensions.insert(
            orphan_namespace.clone(),
            ResourceExtensionDeclaration {
                metadata_ref: orphan_ref.clone(),
                schema_ref: Some("fixture.orphan".to_owned()),
                size_bytes: orphan_bytes.len() as u64,
            },
        );
        package
            .extension_metadata
            .insert(orphan_namespace.clone(), orphan_bytes.clone());
        replace_package(&fixture.credential, &package).expect("seed orphan extension");

        let stamp = credential_stamp(&fixture.credential).expect("credential stamp");
        let folder_stamp = directory_modified_time(&fixture.root).expect("folder stamp");
        let source_resource = source_resource(&fixture, folder_stamp);
        let source = discover_resource_item_candidates_with_fingerprint(&source_resource, 20)
            .expect("source projection");
        let item_id = source.resource.items[0].item_id.clone();
        let first = commit_temporary_index_document(TemporaryIndexCommitRequest {
            credential_path: &fixture.credential,
            absolute_folder_path: &fixture.root,
            resource_id: 41,
            expected_credential_revision: 1,
            expected_credential_modified_at_unix_ms: stamp.modified_at_unix_ms,
            expected_credential_size_bytes: Some(stamp.size_bytes),
            expected_folder_modified_at_unix_ms: folder_stamp,
            source_resource: &source_resource,
            expected_source_fingerprint: &source.source_fingerprint,
            source_inspected_at_unix_ms: 20,
            document: document_for_projection(folder_stamp, &source),
            artifacts: vec![
                artifact_candidate_for_scope(
                    "package_old",
                    None,
                    "shared.review",
                    Some("Old package review."),
                ),
                artifact_candidate_for_scope(
                    "item_old",
                    Some(&item_id),
                    "shared.review",
                    Some("Item review must survive."),
                ),
            ],
            now_unix_ms: 30,
        })
        .expect("first scoped commit");
        let before = read_package(&fixture.credential).expect("package before replacement");
        let item_reference = first
            .document
            .artifact_refs
            .iter()
            .find(|reference| reference.artifact_id == "item_old")
            .expect("item reference")
            .clone();
        let item_namespace = item_reference
            .extension_namespace
            .as_ref()
            .expect("item namespace");
        let item_declaration = before
            .credential
            .extensions
            .get(item_namespace)
            .expect("item declaration")
            .clone();
        let item_bytes = before
            .extension_metadata
            .get(item_namespace)
            .expect("item body")
            .clone();

        let stamp = credential_stamp(&fixture.credential).expect("updated credential stamp");
        let folder_stamp = directory_modified_time(&fixture.root).expect("updated folder stamp");
        let source_resource = source_resource_at_revision(&fixture, folder_stamp, 2, 30);
        let source = discover_resource_item_candidates_with_fingerprint(&source_resource, 40)
            .expect("updated source projection");
        let replaced = commit_temporary_index_document_with_artifact_policy(
            TemporaryIndexCommitRequest {
                credential_path: &fixture.credential,
                absolute_folder_path: &fixture.root,
                resource_id: 41,
                expected_credential_revision: 2,
                expected_credential_modified_at_unix_ms: stamp.modified_at_unix_ms,
                expected_credential_size_bytes: Some(stamp.size_bytes),
                expected_folder_modified_at_unix_ms: folder_stamp,
                source_resource: &source_resource,
                expected_source_fingerprint: &source.source_fingerprint,
                source_inspected_at_unix_ms: 40,
                document: next_document(&first.document, &source, 2, folder_stamp, 40),
                artifacts: vec![artifact_candidate_for_scope(
                    "package_new",
                    None,
                    "shared.review",
                    Some("New package review."),
                )],
                now_unix_ms: 40,
            },
            ResourceIndexArtifactCommitPolicy::ReplaceScopes(vec![ResourceIndexArtifactScope {
                item_id: None,
                field_id: "shared.review".to_owned(),
            }]),
        )
        .expect("replace package scope");
        let after = read_package(&fixture.credential).expect("package after replacement");

        assert!(
            replaced
                .document
                .artifact_refs
                .iter()
                .all(|reference| reference.artifact_id != "package_old")
        );
        assert!(
            replaced
                .document
                .artifact_refs
                .iter()
                .any(|reference| reference.artifact_id == "package_new")
        );
        assert_eq!(
            replaced
                .document
                .artifact_refs
                .iter()
                .find(|reference| reference.artifact_id == "item_old"),
            Some(&item_reference)
        );
        assert_eq!(
            after.credential.extensions.get(item_namespace),
            Some(&item_declaration)
        );
        assert_eq!(
            after.extension_metadata.get(item_namespace),
            Some(&item_bytes)
        );
        assert_eq!(
            after
                .credential
                .extensions
                .get(&orphan_namespace)
                .map(|declaration| declaration.metadata_ref.as_str()),
            Some(orphan_ref.as_str())
        );
        assert_eq!(
            after.extension_metadata.get(&orphan_namespace),
            Some(&orphan_bytes)
        );
    }

    #[test]
    fn replacing_a_declared_scope_with_zero_candidates_deletes_only_that_scope() {
        let fixture = Fixture::new();
        let stamp = credential_stamp(&fixture.credential).expect("credential stamp");
        let folder_stamp = directory_modified_time(&fixture.root).expect("folder stamp");
        let source_resource = source_resource(&fixture, folder_stamp);
        let source = discover_resource_item_candidates_with_fingerprint(&source_resource, 20)
            .expect("source projection");
        let first = commit_temporary_index_document(TemporaryIndexCommitRequest {
            credential_path: &fixture.credential,
            absolute_folder_path: &fixture.root,
            resource_id: 41,
            expected_credential_revision: 1,
            expected_credential_modified_at_unix_ms: stamp.modified_at_unix_ms,
            expected_credential_size_bytes: Some(stamp.size_bytes),
            expected_folder_modified_at_unix_ms: folder_stamp,
            source_resource: &source_resource,
            expected_source_fingerprint: &source.source_fingerprint,
            source_inspected_at_unix_ms: 20,
            document: document_for_projection(folder_stamp, &source),
            artifacts: vec![
                artifact_candidate_for_scope(
                    "delete_me",
                    None,
                    "package.delete_me",
                    Some("Delete this scope."),
                ),
                artifact_candidate_for_scope(
                    "keep_me",
                    None,
                    "package.keep_me",
                    Some("Keep this scope."),
                ),
            ],
            now_unix_ms: 30,
        })
        .expect("first artifact commit");
        let deleted_namespace = first
            .document
            .artifact_refs
            .iter()
            .find(|reference| reference.artifact_id == "delete_me")
            .and_then(|reference| reference.extension_namespace.clone())
            .expect("deleted artifact namespace");

        let stamp = credential_stamp(&fixture.credential).expect("updated credential stamp");
        let folder_stamp = directory_modified_time(&fixture.root).expect("updated folder stamp");
        let source_resource = source_resource_at_revision(&fixture, folder_stamp, 2, 30);
        let source = discover_resource_item_candidates_with_fingerprint(&source_resource, 40)
            .expect("updated source projection");
        let deleted = commit_temporary_index_document_with_artifact_policy(
            TemporaryIndexCommitRequest {
                credential_path: &fixture.credential,
                absolute_folder_path: &fixture.root,
                resource_id: 41,
                expected_credential_revision: 2,
                expected_credential_modified_at_unix_ms: stamp.modified_at_unix_ms,
                expected_credential_size_bytes: Some(stamp.size_bytes),
                expected_folder_modified_at_unix_ms: folder_stamp,
                source_resource: &source_resource,
                expected_source_fingerprint: &source.source_fingerprint,
                source_inspected_at_unix_ms: 40,
                document: next_document(&first.document, &source, 2, folder_stamp, 40),
                artifacts: Vec::new(),
                now_unix_ms: 40,
            },
            ResourceIndexArtifactCommitPolicy::ReplaceScopes(vec![ResourceIndexArtifactScope {
                item_id: None,
                field_id: "package.delete_me".to_owned(),
            }]),
        )
        .expect("delete exact scope");

        assert_eq!(deleted.document.artifact_refs.len(), 1);
        assert_eq!(deleted.document.artifact_refs[0].artifact_id, "keep_me");
        assert_eq!(
            read_index_artifact(&fixture.credential, "delete_me")
                .expect_err("deleted artifact must be unavailable")
                .kind(),
            ResourceIndexArtifactReadErrorKind::ArtifactUnavailable
        );
        assert_eq!(
            read_index_artifact(&fixture.credential, "keep_me")
                .expect("unselected scope remains readable")
                .body,
            "Keep this scope."
        );
        let package = read_package(&fixture.credential).expect("package after deletion");
        assert!(
            !package
                .credential
                .extensions
                .contains_key(&deleted_namespace)
        );
        assert!(!package.extension_metadata.contains_key(&deleted_namespace));
    }

    #[test]
    fn replacement_failure_leaves_the_credential_unchanged() {
        let fixture = Fixture::new();
        let stamp = credential_stamp(&fixture.credential).expect("credential stamp");
        let folder_stamp = directory_modified_time(&fixture.root).expect("folder stamp");
        let source_resource = source_resource(&fixture, folder_stamp);
        let source = discover_resource_item_candidates_with_fingerprint(&source_resource, 20)
            .expect("source projection");
        let first = commit_temporary_index_document(TemporaryIndexCommitRequest {
            credential_path: &fixture.credential,
            absolute_folder_path: &fixture.root,
            resource_id: 41,
            expected_credential_revision: 1,
            expected_credential_modified_at_unix_ms: stamp.modified_at_unix_ms,
            expected_credential_size_bytes: Some(stamp.size_bytes),
            expected_folder_modified_at_unix_ms: folder_stamp,
            source_resource: &source_resource,
            expected_source_fingerprint: &source.source_fingerprint,
            source_inspected_at_unix_ms: 20,
            document: document_for_projection(folder_stamp, &source),
            artifacts: vec![
                artifact_candidate_for_scope(
                    "replace_old",
                    None,
                    "package.replace",
                    Some("Old replacement body."),
                ),
                artifact_candidate_for_scope(
                    "retained_collision",
                    None,
                    "package.retained",
                    Some("Retained body."),
                ),
            ],
            now_unix_ms: 30,
        })
        .expect("first artifact commit");
        let before = fs::read(&fixture.credential).expect("credential before failure");

        let stamp = credential_stamp(&fixture.credential).expect("updated credential stamp");
        let folder_stamp = directory_modified_time(&fixture.root).expect("updated folder stamp");
        let source_resource = source_resource_at_revision(&fixture, folder_stamp, 2, 30);
        let source = discover_resource_item_candidates_with_fingerprint(&source_resource, 40)
            .expect("updated source projection");
        let error = commit_temporary_index_document_with_artifact_policy(
            TemporaryIndexCommitRequest {
                credential_path: &fixture.credential,
                absolute_folder_path: &fixture.root,
                resource_id: 41,
                expected_credential_revision: 2,
                expected_credential_modified_at_unix_ms: stamp.modified_at_unix_ms,
                expected_credential_size_bytes: Some(stamp.size_bytes),
                expected_folder_modified_at_unix_ms: folder_stamp,
                source_resource: &source_resource,
                expected_source_fingerprint: &source.source_fingerprint,
                source_inspected_at_unix_ms: 40,
                document: next_document(&first.document, &source, 2, folder_stamp, 40),
                artifacts: vec![artifact_candidate_for_scope(
                    "retained_collision",
                    None,
                    "package.replace",
                    Some("Conflicting replacement."),
                )],
                now_unix_ms: 40,
            },
            ResourceIndexArtifactCommitPolicy::ReplaceScopes(vec![ResourceIndexArtifactScope {
                item_id: None,
                field_id: "package.replace".to_owned(),
            }]),
        )
        .expect_err("duplicate retained artifact ID must fail");

        assert_eq!(error.kind(), TemporaryIndexCommitErrorKind::DocumentInvalid);
        assert_eq!(
            fs::read(&fixture.credential).expect("credential after failure"),
            before
        );
    }

    #[test]
    fn artifact_capacity_degrades_to_refs_without_corrupting_the_credential() {
        let fixture = Fixture::new();
        let mut package = read_package(&fixture.credential).expect("credential");
        for index in 0..3 {
            let namespace = format!("fixture.metadata_{index}");
            let extension_ref = format!("extensions/fixture-metadata-{index}.json");
            let bytes = serde_json::to_vec(&serde_json::json!({
                "padding": "x".repeat(240_000)
            }))
            .expect("padding");
            package.credential.extensions.insert(
                namespace.clone(),
                ResourceExtensionDeclaration {
                    metadata_ref: extension_ref,
                    schema_ref: Some("fixture.metadata".to_owned()),
                    size_bytes: bytes.len() as u64,
                },
            );
            package.extension_metadata.insert(namespace, bytes);
        }
        replace_package(&fixture.credential, &package).expect("prefill credential");
        let stamp = credential_stamp(&fixture.credential).expect("credential stamp");
        let folder_stamp = directory_modified_time(&fixture.root).expect("folder stamp");
        let source_resource = source_resource(&fixture, folder_stamp);
        let source = discover_resource_item_candidates_with_fingerprint(&source_resource, 20)
            .expect("source projection");
        let artifacts = (0..6)
            .map(|index| {
                let mut candidate = artifact_candidate(
                    &format!("large_{index}"),
                    ResourceIndexArtifactKind::LongFormText,
                    ResourceIndexArtifactOrigin::ModelGenerated,
                    Some("placeholder"),
                );
                candidate.body = Some("a".repeat(60_000));
                candidate
            })
            .collect::<Vec<_>>();
        let result = commit_temporary_index_document(TemporaryIndexCommitRequest {
            credential_path: &fixture.credential,
            absolute_folder_path: &fixture.root,
            resource_id: 41,
            expected_credential_revision: 1,
            expected_credential_modified_at_unix_ms: stamp.modified_at_unix_ms,
            expected_credential_size_bytes: Some(stamp.size_bytes),
            expected_folder_modified_at_unix_ms: folder_stamp,
            source_resource: &source_resource,
            expected_source_fingerprint: &source.source_fingerprint,
            source_inspected_at_unix_ms: 20,
            document: document_for_projection(folder_stamp, &source),
            artifacts,
            now_unix_ms: 30,
        })
        .expect("commit bounded subset");
        let embedded = result
            .document
            .artifact_refs
            .iter()
            .filter(|reference| {
                reference.availability == ResourceIndexArtifactAvailability::Embedded
            })
            .count();
        let omitted = result
            .document
            .artifact_refs
            .iter()
            .filter(|reference| {
                reference.availability == ResourceIndexArtifactAvailability::OmittedCapacity
            })
            .count();
        assert!(embedded > 0);
        assert!(omitted > 0);
        read_package(&fixture.credential).expect("credential remains valid");
    }

    #[test]
    fn artifact_reader_rejects_body_hash_tampering_even_with_valid_ycr_checksums() {
        let fixture = Fixture::new();
        let stamp = credential_stamp(&fixture.credential).expect("credential stamp");
        let folder_stamp = directory_modified_time(&fixture.root).expect("folder stamp");
        let source_resource = source_resource(&fixture, folder_stamp);
        let source = discover_resource_item_candidates_with_fingerprint(&source_resource, 20)
            .expect("source projection");
        commit_temporary_index_document(TemporaryIndexCommitRequest {
            credential_path: &fixture.credential,
            absolute_folder_path: &fixture.root,
            resource_id: 41,
            expected_credential_revision: 1,
            expected_credential_modified_at_unix_ms: stamp.modified_at_unix_ms,
            expected_credential_size_bytes: Some(stamp.size_bytes),
            expected_folder_modified_at_unix_ms: folder_stamp,
            source_resource: &source_resource,
            expected_source_fingerprint: &source.source_fingerprint,
            source_inspected_at_unix_ms: 20,
            document: document_for_projection(folder_stamp, &source),
            artifacts: vec![artifact_candidate(
                "tamper_1",
                ResourceIndexArtifactKind::LongFormText,
                ResourceIndexArtifactOrigin::ModelGenerated,
                Some("original body"),
            )],
            now_unix_ms: 30,
        })
        .expect("commit artifact");
        let mut package = read_package(&fixture.credential).expect("read package");
        let index = serde_json::from_slice::<ResourceIndexDocument>(
            package
                .extension_metadata
                .get(TEMPORARY_INDEX_EXTENSION_NAMESPACE)
                .expect("index"),
        )
        .expect("index document");
        let namespace = index.artifact_refs[0]
            .extension_namespace
            .clone()
            .expect("namespace");
        let mut artifact = serde_json::from_slice::<ResourceIndexArtifactDocument>(
            package
                .extension_metadata
                .get(&namespace)
                .expect("artifact"),
        )
        .expect("artifact document");
        artifact.body = "tampered body".to_owned();
        let bytes = serde_json::to_vec(&artifact).expect("tampered JSON");
        package
            .credential
            .extensions
            .get_mut(&namespace)
            .expect("declaration")
            .size_bytes = bytes.len() as u64;
        package.extension_metadata.insert(namespace, bytes);
        replace_package(&fixture.credential, &package)
            .expect("rewrite with internally valid YCR checksums");

        assert_eq!(
            inspect_temporary_index_document(&fixture.credential, &fixture.root)
                .expect_err("inspection must reject a corrupt embedded artifact")
                .kind(),
            TemporaryIndexCommitErrorKind::ExistingIndexInvalid
        );
        assert_eq!(
            read_index_artifact(&fixture.credential, "tamper_1")
                .expect_err("artifact hash must fail")
                .kind(),
            ResourceIndexArtifactReadErrorKind::ArtifactInvalid
        );
    }

    #[test]
    fn changed_source_fails_before_rewriting_the_credential() {
        let fixture = Fixture::new();
        let credential_stamp = credential_stamp(&fixture.credential).expect("credential stamp");
        let folder_stamp = directory_modified_time(&fixture.root).expect("folder stamp");
        let source_resource = source_resource(&fixture, folder_stamp);
        let source = discover_resource_item_candidates_with_fingerprint(&source_resource, 20)
            .expect("source projection");
        let error = commit_temporary_index_document(TemporaryIndexCommitRequest {
            credential_path: &fixture.credential,
            absolute_folder_path: &fixture.root,
            resource_id: 41,
            expected_credential_revision: 1,
            expected_credential_modified_at_unix_ms: credential_stamp.modified_at_unix_ms,
            expected_credential_size_bytes: Some(credential_stamp.size_bytes + 1),
            expected_folder_modified_at_unix_ms: folder_stamp,
            source_resource: &source_resource,
            expected_source_fingerprint: &source.source_fingerprint,
            source_inspected_at_unix_ms: 20,
            document: document_for_projection(folder_stamp, &source),
            artifacts: Vec::new(),
            now_unix_ms: 30,
        })
        .expect_err("source mismatch");

        assert_eq!(error.kind(), TemporaryIndexCommitErrorKind::SourceChanged);
        assert_eq!(
            read_package(&fixture.credential)
                .expect("unchanged credential")
                .credential
                .credential_revision,
            1
        );
    }

    #[test]
    fn credential_and_document_mechanical_mismatches_never_rewrite_the_ycr() {
        assert_mechanical_binding_rejected(
            |source, document| {
                source.package_name = "Different package".to_owned();
                document.source_snapshot.package_name = source.package_name.clone();
            },
            TemporaryIndexCommitErrorKind::SourceChanged,
        );
        assert_mechanical_binding_rejected(
            |source, document| {
                source.credential_revision = 2;
                document.source_snapshot.credential_revision = 2;
            },
            TemporaryIndexCommitErrorKind::SourceChanged,
        );
        assert_mechanical_binding_rejected(
            |source, document| {
                source.script_facts.boundary_kind = ResourceBoundaryKind::MultipleEntries;
                document.package_script_facts.boundary_kind = ResourceBoundaryKind::MultipleEntries;
            },
            TemporaryIndexCommitErrorKind::SourceChanged,
        );
        assert_mechanical_binding_rejected(
            |source, document| {
                source.script_facts.primary_entry_ref = "other.bin".to_owned();
                document.package_script_facts.primary_entry_ref = "other.bin".to_owned();
            },
            TemporaryIndexCommitErrorKind::SourceChanged,
        );
        assert_mechanical_binding_rejected(
            |_source, document| {
                document.source_snapshot.total_size_bytes = Some(513);
                document.package_script_facts.total_size_bytes = Some(513);
            },
            TemporaryIndexCommitErrorKind::DocumentInvalid,
        );
        assert_mechanical_binding_rejected(
            |_source, document| {
                document.items[0].item_id = "resource-item-mechanical-mismatch".to_owned();
            },
            TemporaryIndexCommitErrorKind::DocumentInvalid,
        );
    }

    #[test]
    fn changed_child_file_is_rejected_before_credential_replacement() {
        let fixture = Fixture::new();
        let child = fixture.root.join("notes.txt");
        fs::write(&child, b"initial").expect("initial child");
        let credential_stamp = credential_stamp(&fixture.credential).expect("credential stamp");
        let folder_stamp = directory_modified_time(&fixture.root).expect("folder stamp");
        let source_resource = source_resource(&fixture, folder_stamp);
        let source = discover_resource_item_candidates_with_fingerprint(&source_resource, 20)
            .expect("initial bounded source projection");

        fs::write(&child, b"changed-size").expect("change child in place");
        assert_eq!(
            directory_modified_time(&fixture.root).expect("folder stamp after in-place write"),
            folder_stamp,
            "the test must exercise the child-file fence rather than the directory mtime fence"
        );

        let error = commit_temporary_index_document(TemporaryIndexCommitRequest {
            credential_path: &fixture.credential,
            absolute_folder_path: &fixture.root,
            resource_id: 41,
            expected_credential_revision: 1,
            expected_credential_modified_at_unix_ms: credential_stamp.modified_at_unix_ms,
            expected_credential_size_bytes: Some(credential_stamp.size_bytes),
            expected_folder_modified_at_unix_ms: folder_stamp,
            source_resource: &source_resource,
            expected_source_fingerprint: &source.source_fingerprint,
            source_inspected_at_unix_ms: 20,
            document: document_for_projection(folder_stamp, &source),
            artifacts: Vec::new(),
            now_unix_ms: 30,
        })
        .expect_err("changed child must fail closed");

        assert_eq!(error.kind(), TemporaryIndexCommitErrorKind::SourceChanged);
        let unchanged = read_package(&fixture.credential).expect("credential remains readable");
        assert_eq!(unchanged.credential.credential_revision, 1);
        assert!(
            !unchanged
                .extension_metadata
                .contains_key(TEMPORARY_INDEX_EXTENSION_NAMESPACE)
        );
    }

    #[test]
    fn depth_limited_source_never_replaces_the_credential() {
        let fixture = Fixture::new();
        let credential_stamp = credential_stamp(&fixture.credential).expect("credential stamp");
        let initial_folder_stamp = directory_modified_time(&fixture.root).expect("folder stamp");
        let initial_resource = source_resource(&fixture, initial_folder_stamp);
        let initial_source =
            discover_resource_item_candidates_with_fingerprint(&initial_resource, 20)
                .expect("initial complete source");
        let before = fs::read(&fixture.credential).expect("credential before commit");
        let mut deepest = fixture.root.clone();
        for index in 0..17 {
            deepest = deepest.join(format!("level-{index:02}"));
        }
        fs::create_dir_all(&deepest).expect("source beyond discovery depth");
        let current_folder_stamp = directory_modified_time(&fixture.root).expect("current stamp");
        let current_resource = source_resource(&fixture, current_folder_stamp);
        let discovery_error =
            discover_resource_item_candidates_with_fingerprint(&current_resource, 20)
                .expect_err("incomplete source must not produce a fingerprint");
        assert_eq!(
            discovery_error.kind(),
            crate::ResourceItemDiscoveryErrorKind::DepthLimitExceeded
        );

        let error = commit_temporary_index_document(TemporaryIndexCommitRequest {
            credential_path: &fixture.credential,
            absolute_folder_path: &fixture.root,
            resource_id: 41,
            expected_credential_revision: 1,
            expected_credential_modified_at_unix_ms: credential_stamp.modified_at_unix_ms,
            expected_credential_size_bytes: Some(credential_stamp.size_bytes),
            expected_folder_modified_at_unix_ms: current_folder_stamp,
            source_resource: &current_resource,
            expected_source_fingerprint: &initial_source.source_fingerprint,
            source_inspected_at_unix_ms: 20,
            document: document_for_projection(current_folder_stamp, &initial_source),
            artifacts: Vec::new(),
            now_unix_ms: 30,
        })
        .expect_err("depth-limited source must fail closed");

        assert_eq!(error.kind(), TemporaryIndexCommitErrorKind::SourceChanged);
        assert_eq!(
            fs::read(&fixture.credential).expect("credential after rejected commit"),
            before
        );
    }

    #[test]
    fn inspection_without_an_index_document_preserves_the_claim_source_snapshot() {
        let fixture = Fixture::new();
        let credential_stamp = credential_stamp(&fixture.credential).expect("credential stamp");
        let folder_stamp = directory_modified_time(&fixture.root).expect("folder stamp");

        let inspection = inspect_temporary_index_document(&fixture.credential, &fixture.root)
            .expect("inspect without index document");

        assert!(inspection.document.is_none());
        assert_eq!(
            inspection.credential_modified_at_unix_ms,
            credential_stamp.modified_at_unix_ms
        );
        assert_eq!(
            inspection.credential_size_bytes,
            credential_stamp.size_bytes
        );
        assert_eq!(inspection.folder_modified_at_unix_ms, folder_stamp);
        assert_eq!(
            directory_modified_time(&fixture.root).expect("folder stamp after inspection"),
            folder_stamp
        );
    }

    struct Fixture {
        root: std::path::PathBuf,
        credential: std::path::PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            static FIXTURE_SEQUENCE: AtomicU64 = AtomicU64::new(1);
            let root = std::env::temp_dir().join(format!(
                "yichen-temporary-index-{}-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .expect("fixture clock")
                    .as_nanos(),
                FIXTURE_SEQUENCE.fetch_add(1, Ordering::Relaxed),
            ));
            fs::create_dir(&root).expect("fixture root");
            let credential = root.join("resource.ycr");
            write_new_package(&credential, &credential_package()).expect("fixture credential");
            Self { root, credential }
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn credential_package() -> ResourceCredentialPackage {
        ResourceCredentialPackage {
            credential: ResourceCredential {
                schema_id: RESOURCE_CREDENTIAL_SCHEMA_ID.to_owned(),
                schema_version: RESOURCE_CREDENTIAL_SCHEMA_VERSION,
                resource_id: 41,
                credential_revision: 1,
                created_at_unix_ms: 10,
                updated_at_unix_ms: 10,
                display_name: "Fixture".to_owned(),
                boundary_kind: ResourceBoundaryKind::Directory,
                primary_entry: ".".to_owned(),
                manifest_ref: RESOURCE_MANIFEST_FILE.to_owned(),
                extensions: BTreeMap::new(),
            },
            manifest: ResourceBoundaryManifest {
                schema_id: "yichen.resource_manifest".to_owned(),
                schema_version: RESOURCE_CREDENTIAL_SCHEMA_VERSION,
                resource_id: 41,
                credential_revision: 1,
                container_relative_root: ".".to_owned(),
                primary_entry: ".".to_owned(),
                entries: vec![ResourceBoundaryEntry {
                    relative_ref: ".".to_owned(),
                    kind: ResourceBoundaryEntryKind::Directory,
                    media_type: None,
                    size_bytes: None,
                    modified_at_unix_ms: Some(10),
                }],
                include_rules: Vec::new(),
                exclude_rules: Vec::new(),
                associated_files: Vec::new(),
            },
            extension_metadata: BTreeMap::new(),
        }
    }

    fn source_resource(
        fixture: &Fixture,
        folder_modified_at_unix_ms: Option<u64>,
    ) -> ResourceManagerResourceInfo {
        ResourceManagerResourceInfo {
            entry_id: "resource-entry-test".to_owned(),
            resource_id: 41,
            record_revision: 1,
            package_name: "Fixture".to_owned(),
            absolute_folder_path: fixture.root.to_string_lossy().into_owned(),
            credential_absolute_path: fixture.credential.to_string_lossy().into_owned(),
            credential_file_name: "resource.ycr".to_owned(),
            credential_revision: 1,
            credential_updated_at_unix_ms: 10,
            credential_modified_at_unix_ms: credential_stamp(&fixture.credential)
                .expect("credential stamp")
                .modified_at_unix_ms,
            credential_size_bytes: Some(
                credential_stamp(&fixture.credential)
                    .expect("credential stamp")
                    .size_bytes,
            ),
            status: ResourceManagerIndexStatus::Unindexed,
            source_issue: None,
            index_execution: Default::default(),
            total_size_bytes: Some(512),
            is_latest: None,
            category: None,
            keywords: Vec::new(),
            item_count: 0,
            item_summary: Vec::new(),
            script_facts: ResourceManagerPackageScriptFacts {
                boundary_kind: ResourceBoundaryKind::Directory,
                primary_entry_ref: ".".to_owned(),
                folder_modified_at_unix_ms,
                indexed_folder_modified_at_unix_ms: None,
                total_size_bytes: Some(512),
                observed_at_unix_ms: 20,
                extractor_id: "test.extractor".to_owned(),
                extractor_version: "1".to_owned(),
                completeness: ResourceManagerFactCompleteness::Complete,
            },
            llm_semantics: ResourceManagerPackageLlmSemantics::default(),
            items: Vec::new(),
            user_metadata_by_item_id: Default::default(),
            icon_descriptors_by_item_id: Default::default(),
            information_preview_by_item_id: Default::default(),
            stage2_admissions: Vec::new(),
            artifact_refs: Vec::new(),
            orphaned_artifacts: Vec::new(),
            index_document_revision: None,
            index_stage: Default::default(),
            indexed_at_unix_ms: None,
            update_detected: None,
            knowledge_indexed: false,
            information_indexed: false,
        }
    }

    fn source_resource_at_revision(
        fixture: &Fixture,
        folder_modified_at_unix_ms: Option<u64>,
        credential_revision: u64,
        credential_updated_at_unix_ms: u64,
    ) -> ResourceManagerResourceInfo {
        let mut resource = source_resource(fixture, folder_modified_at_unix_ms);
        let stamp = credential_stamp(&fixture.credential).expect("credential stamp");
        resource.credential_revision = credential_revision;
        resource.credential_updated_at_unix_ms = credential_updated_at_unix_ms;
        resource.credential_modified_at_unix_ms = stamp.modified_at_unix_ms;
        resource.credential_size_bytes = Some(stamp.size_bytes);
        resource
    }

    fn assert_mechanical_binding_rejected(
        mutate: impl FnOnce(&mut ResourceManagerResourceInfo, &mut ResourceIndexDocument),
        expected_kind: TemporaryIndexCommitErrorKind,
    ) {
        let fixture = Fixture::new();
        let stamp = credential_stamp(&fixture.credential).expect("credential stamp");
        let folder_stamp = directory_modified_time(&fixture.root).expect("folder stamp");
        let mut source_resource = source_resource(&fixture, folder_stamp);
        let source = discover_resource_item_candidates_with_fingerprint(&source_resource, 20)
            .expect("source projection");
        let mut document = document_for_projection(folder_stamp, &source);
        mutate(&mut source_resource, &mut document);
        let before = fs::read(&fixture.credential).expect("credential before rejected commit");

        let error = commit_temporary_index_document(TemporaryIndexCommitRequest {
            credential_path: &fixture.credential,
            absolute_folder_path: &fixture.root,
            resource_id: 41,
            expected_credential_revision: 1,
            expected_credential_modified_at_unix_ms: stamp.modified_at_unix_ms,
            expected_credential_size_bytes: Some(stamp.size_bytes),
            expected_folder_modified_at_unix_ms: folder_stamp,
            source_resource: &source_resource,
            expected_source_fingerprint: &source.source_fingerprint,
            source_inspected_at_unix_ms: 20,
            document,
            artifacts: Vec::new(),
            now_unix_ms: 30,
        })
        .expect_err("mechanical mismatch must fail before replacement");

        assert_eq!(error.kind(), expected_kind);
        assert_eq!(
            fs::read(&fixture.credential).expect("credential after rejected commit"),
            before
        );
    }

    fn document(folder_modified_at_unix_ms: Option<u64>) -> ResourceIndexDocument {
        let package_script_facts = ResourceManagerPackageScriptFacts {
            boundary_kind: ResourceBoundaryKind::Directory,
            primary_entry_ref: ".".to_owned(),
            folder_modified_at_unix_ms,
            indexed_folder_modified_at_unix_ms: None,
            total_size_bytes: Some(512),
            observed_at_unix_ms: 20,
            extractor_id: "test.extractor".to_owned(),
            extractor_version: "1".to_owned(),
            completeness: ResourceManagerFactCompleteness::Complete,
        };
        ResourceIndexDocument {
            schema_id: RESOURCE_INDEX_DOCUMENT_SCHEMA_ID.to_owned(),
            schema_version: RESOURCE_INDEX_DOCUMENT_SCHEMA_VERSION,
            document_revision: 1,
            source_snapshot: ResourceIndexSourceSnapshot {
                package_name: "Fixture".to_owned(),
                credential_revision: 1,
                folder_modified_at_unix_ms,
                total_size_bytes: Some(512),
                captured_at_unix_ms: 20,
            },
            package_script_facts,
            package_semantics: ResourceManagerPackageLlmSemantics::default(),
            items: Vec::new(),
            artifact_refs: Vec::new(),
            orphaned_artifacts: Vec::new(),
            published_sections: Vec::new(),
            index_stage: Default::default(),
            provenance: ResourceIndexDocumentProvenance {
                run_id: "resource-index-run-test".to_owned(),
                pipeline_id: "temporary.direct_index".to_owned(),
                pipeline_version: 1,
                script_producers: vec!["test.extractor".to_owned()],
                semantic_producers: vec!["temporary.direct_index".to_owned()],
                committed_at_unix_ms: 30,
            },
        }
    }

    fn document_for_projection(
        folder_modified_at_unix_ms: Option<u64>,
        projection: &ResourceItemDiscoveryProjection,
    ) -> ResourceIndexDocument {
        let mut document = document(folder_modified_at_unix_ms);
        document.package_script_facts = projection.resource.script_facts.clone();
        document.source_snapshot.package_name = projection.resource.package_name.clone();
        document.source_snapshot.credential_revision = projection.resource.credential_revision;
        document.source_snapshot.folder_modified_at_unix_ms =
            projection.resource.script_facts.folder_modified_at_unix_ms;
        document.source_snapshot.total_size_bytes = projection.resource.total_size_bytes;
        document.items = projection.resource.items.clone();
        document
    }

    fn next_document(
        previous: &ResourceIndexDocument,
        projection: &ResourceItemDiscoveryProjection,
        credential_revision: u64,
        folder_modified_at_unix_ms: Option<u64>,
        now_unix_ms: u64,
    ) -> ResourceIndexDocument {
        let mut document = previous.clone();
        document.package_script_facts = projection.resource.script_facts.clone();
        document.items = projection.resource.items.clone();
        document.source_snapshot.package_name = projection.resource.package_name.clone();
        document.source_snapshot.credential_revision = credential_revision;
        document.source_snapshot.folder_modified_at_unix_ms = folder_modified_at_unix_ms;
        document.source_snapshot.total_size_bytes = projection.resource.total_size_bytes;
        document.source_snapshot.captured_at_unix_ms = now_unix_ms;
        document.provenance.committed_at_unix_ms = now_unix_ms;
        document
    }

    fn artifact_extension_state(
        package: &ResourceCredentialPackage,
    ) -> BTreeMap<String, (ResourceExtensionDeclaration, Vec<u8>)> {
        package
            .credential
            .extensions
            .iter()
            .filter_map(|(namespace, declaration)| {
                if !namespace.starts_with(RESOURCE_INDEX_ARTIFACT_EXTENSION_NAMESPACE_PREFIX) {
                    return None;
                }
                package
                    .extension_metadata
                    .get(namespace)
                    .map(|bytes| (namespace.clone(), (declaration.clone(), bytes.clone())))
            })
            .collect()
    }

    fn artifact_candidate_for_scope(
        artifact_id: &str,
        item_id: Option<&str>,
        field_id: &str,
        body: Option<&str>,
    ) -> ResourceIndexArtifactCandidate {
        let mut candidate = artifact_candidate(
            artifact_id,
            ResourceIndexArtifactKind::LongFormText,
            ResourceIndexArtifactOrigin::ModelGenerated,
            body,
        );
        candidate.item_id = item_id.map(str::to_owned);
        candidate.field_id = field_id.to_owned();
        candidate
    }

    fn artifact_candidate(
        artifact_id: &str,
        kind: ResourceIndexArtifactKind,
        origin: ResourceIndexArtifactOrigin,
        body: Option<&str>,
    ) -> ResourceIndexArtifactCandidate {
        ResourceIndexArtifactCandidate {
            artifact_id: artifact_id.to_owned(),
            item_id: None,
            field_id: "package.research_notes".to_owned(),
            kind,
            origin,
            title: format!("Artifact {artifact_id}"),
            lead: "Bounded index projection.".to_owned(),
            summary: "A concise artifact summary.".to_owned(),
            source_urls: if origin == ResourceIndexArtifactOrigin::ExternalSource {
                vec![format!("https://example.com/{artifact_id}")]
            } else {
                Vec::new()
            },
            body: body.map(str::to_owned),
        }
    }
}
