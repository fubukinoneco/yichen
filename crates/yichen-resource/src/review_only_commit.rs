//! Human-review-only publication path for one atomic Stage 1 fact unit.
//!
//! Automatic indexing must never call this module. Pending automatic output is
//! durable only in PostgreSQL; a YCR is created or advanced exclusively after a
//! reviewer decision has been validated and the queue row is in `Publishing`.

use std::fmt;
use std::fs;
use std::path::Path;
use std::time::UNIX_EPOCH;

use sha2::{Digest, Sha256};
use yichen_contracts::{
    RESOURCE_MANAGER_MAX_ITEM_SUMMARY, ResourceIndexDocument, ResourceIndexFactPublicationIntent,
    ResourceIndexFactReviewUnitStatus, ResourceManagerIndexStatus, ResourceManagerItemSummary,
    ResourceManagerResourceInfo,
};

use crate::fact_review_queue::{
    ResourceIndexAcceptedFactReviewPayload, ResourceIndexPendingReviewBody,
    publish_reviewed_fact_payloads, validate_published_review_document,
};
use crate::resource_boundary_index::verify_resource_boundary_fences;
use crate::staged_execution_envelope::{
    ResourceStagedExecutionEnvelope, ResourceStagedExecutionPhase,
    decode_resource_staged_execution_envelope,
};
use crate::storage::{
    ResourceIndexPendingReviewRecord, ResourceIndexPendingReviewStatus,
    ResourceIndexPendingReviewUnitKind,
};
use crate::temporary_index_commit::{
    ResourceIndexArtifactCommitPolicy, read_existing_index_document, stage_index_and_artifacts,
};
use crate::{
    CredentialFileLock, ResourceCredentialPackage, encode_resource_index_document, read_package,
    recover_backup, replace_package,
};

pub struct ResourceIndexReviewOnlyCommitRequest<'a> {
    pub credential_path: &'a Path,
    pub source_resource: &'a ResourceManagerResourceInfo,
    pub record: &'a ResourceIndexPendingReviewRecord,
    pub accepted_payload: &'a ResourceIndexAcceptedFactReviewPayload,
    pub now_unix_ms: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ResourceIndexReviewOnlyCommitResult {
    pub credential_revision: u64,
    pub credential_updated_at_unix_ms: u64,
    pub credential_modified_at_unix_ms: Option<u64>,
    pub credential_size_bytes: u64,
    pub folder_modified_at_unix_ms: Option<u64>,
    pub document_sha256: String,
    pub document: ResourceIndexDocument,
    /// Complete next catalog projection. Its `record_revision` is exactly one
    /// greater than the supplied catalog record and is suitable for an exact
    /// compare-and-swap update.
    pub catalog_resource: ResourceManagerResourceInfo,
    /// False only for an idempotent replay whose reviewed unit was already the
    /// current embedded document.
    pub wrote_credential: bool,
}

#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq)]
pub enum ResourceIndexReviewPublicationInspection {
    Published {
        document_sha256: String,
        /// Complete idempotent catalog repair projection for the inspected
        /// credential. This is the current catalog value when it was already
        /// repaired, otherwise it is the exact next CAS value.
        catalog_resource: ResourceManagerResourceInfo,
    },
    NotPublished,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResourceIndexReviewOnlyCommitErrorKind {
    InvalidRequest,
    InvalidAcceptedPayload,
    SourceChanged,
    CredentialUnavailable,
    ExistingIndexInvalid,
    DocumentInvalid,
    WriteFailed,
    Overflow,
}

#[derive(Debug)]
pub struct ResourceIndexReviewOnlyCommitError {
    kind: ResourceIndexReviewOnlyCommitErrorKind,
}

impl ResourceIndexReviewOnlyCommitError {
    #[must_use]
    pub const fn kind(&self) -> ResourceIndexReviewOnlyCommitErrorKind {
        self.kind
    }

    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self.kind {
            ResourceIndexReviewOnlyCommitErrorKind::InvalidRequest => {
                "resource.index_review_publish_invalid"
            }
            ResourceIndexReviewOnlyCommitErrorKind::InvalidAcceptedPayload => {
                "resource.index_review_payload_invalid"
            }
            ResourceIndexReviewOnlyCommitErrorKind::SourceChanged => {
                "resource.index_source_changed"
            }
            ResourceIndexReviewOnlyCommitErrorKind::CredentialUnavailable => {
                "resource.index_credential_unavailable"
            }
            ResourceIndexReviewOnlyCommitErrorKind::ExistingIndexInvalid => {
                "resource.index_existing_document_invalid"
            }
            ResourceIndexReviewOnlyCommitErrorKind::DocumentInvalid => {
                "resource.index_document_invalid"
            }
            ResourceIndexReviewOnlyCommitErrorKind::WriteFailed => "resource.index_write_failed",
            ResourceIndexReviewOnlyCommitErrorKind::Overflow => {
                "resource.index_review_publish_overflow"
            }
        }
    }
}

impl fmt::Display for ResourceIndexReviewOnlyCommitError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.code())
    }
}

impl std::error::Error for ResourceIndexReviewOnlyCommitError {}

/// Commits exactly one human-accepted Fact review unit.
///
/// The queue record must already have been claimed as `Publishing`, and its
/// durable `publish_token` is used as the document provenance run ID. This
/// function does not update PostgreSQL; the caller finishes the queue row only
/// after receiving the returned document digest.
pub fn commit_resource_index_reviewed_fact_unit(
    request: ResourceIndexReviewOnlyCommitRequest<'_>,
) -> Result<ResourceIndexReviewOnlyCommitResult, ResourceIndexReviewOnlyCommitError> {
    let context = validate_commit_request(&request)?;
    let folder_path = Path::new(&request.source_resource.absolute_folder_path);
    let _lock = CredentialFileLock::acquire(request.credential_path)
        .map_err(|_| commit_error(ResourceIndexReviewOnlyCommitErrorKind::CredentialUnavailable))?;
    recover_backup(request.credential_path)
        .map_err(|_| commit_error(ResourceIndexReviewOnlyCommitErrorKind::CredentialUnavailable))?;

    let source_stamp = file_stamp(request.credential_path)?;
    validate_live_catalog_stamp(request.source_resource, &source_stamp)?;
    verify_source_fences(request.source_resource, &context)?;

    let mut package = read_package(request.credential_path)
        .map_err(|_| commit_error(ResourceIndexReviewOnlyCommitErrorKind::CredentialUnavailable))?;
    validate_live_credential(&request, &context, &package)?;
    let existing = read_existing_index_document(&package)
        .map_err(|_| commit_error(ResourceIndexReviewOnlyCommitErrorKind::ExistingIndexInvalid))?;
    if let Some(document) = &existing {
        match request.accepted_payload.fact.publication_intent {
            ResourceIndexFactPublicationIntent::Append => {
                validate_published_review_document(document).map_err(|_| {
                    commit_error(ResourceIndexReviewOnlyCommitErrorKind::ExistingIndexInvalid)
                })?;
            }
            ResourceIndexFactPublicationIntent::ReplaceExisting(_) => {
                document.validate().map_err(|_| {
                    commit_error(ResourceIndexReviewOnlyCommitErrorKind::ExistingIndexInvalid)
                })?;
            }
        }
        validate_existing_review_context(document, request.accepted_payload)?;
    } else if package.credential.credential_revision != context.original_credential_revision {
        return Err(commit_error(
            ResourceIndexReviewOnlyCommitErrorKind::ExistingIndexInvalid,
        ));
    }

    let publish_token = request
        .record
        .publish_token
        .as_deref()
        .expect("validated publishing token");
    let mut document = publish_reviewed_fact_payloads(
        existing.as_ref(),
        std::slice::from_ref(request.accepted_payload),
        publish_token,
        request.now_unix_ms,
    )
    .map_err(|_| commit_error(ResourceIndexReviewOnlyCommitErrorKind::DocumentInvalid))?;

    let wrote_credential = existing.as_ref() != Some(&document);
    if wrote_credential {
        let next_credential_revision = package
            .credential
            .credential_revision
            .checked_add(1)
            .ok_or_else(|| commit_error(ResourceIndexReviewOnlyCommitErrorKind::Overflow))?;
        package.credential.credential_revision = next_credential_revision;
        package.credential.updated_at_unix_ms = request.now_unix_ms;
        package.manifest.credential_revision = next_credential_revision;
        stage_index_and_artifacts(
            &mut package,
            &mut document,
            existing.as_ref(),
            &[],
            &ResourceIndexArtifactCommitPolicy::Preserve,
        )
        .map_err(|_| commit_error(ResourceIndexReviewOnlyCommitErrorKind::DocumentInvalid))?;

        verify_source_fences(request.source_resource, &context)?;
        let pre_replace_stamp = file_stamp(request.credential_path)?;
        if pre_replace_stamp != source_stamp {
            return Err(commit_error(
                ResourceIndexReviewOnlyCommitErrorKind::SourceChanged,
            ));
        }
        replace_package(request.credential_path, &package)
            .map_err(|_| commit_error(ResourceIndexReviewOnlyCommitErrorKind::WriteFailed))?;
    }

    let credential_stamp = file_stamp(request.credential_path)?;
    let folder_modified_at_unix_ms = directory_modified_time(folder_path)?;
    let document_sha256 = document_sha256(&document)?;
    let credential_revision = package.credential.credential_revision;
    let credential_updated_at_unix_ms = package.credential.updated_at_unix_ms;
    let catalog_resource = project_resource_index_review_commit(
        request.source_resource,
        credential_revision,
        credential_updated_at_unix_ms,
        credential_stamp.modified_at_unix_ms,
        credential_stamp.size_bytes,
        folder_modified_at_unix_ms,
        &document,
        request.now_unix_ms,
    )?;
    Ok(ResourceIndexReviewOnlyCommitResult {
        credential_revision,
        credential_updated_at_unix_ms,
        credential_modified_at_unix_ms: credential_stamp.modified_at_unix_ms,
        credential_size_bytes: credential_stamp.size_bytes,
        folder_modified_at_unix_ms,
        document_sha256,
        document,
        catalog_resource,
        wrote_credential,
    })
}

/// Inspects the crash window between the atomic YCR replace and PostgreSQL
/// publication completion. A document is recognized only when the current
/// provenance and receipt carry this exact row's durable publish token and the
/// exact reviewed unit is present.
pub fn inspect_resource_index_reviewed_fact_publication(
    credential_path: &Path,
    source_resource: &ResourceManagerResourceInfo,
    record: &ResourceIndexPendingReviewRecord,
) -> Result<ResourceIndexReviewPublicationInspection, ResourceIndexReviewOnlyCommitError> {
    let context = validate_publishing_record(source_resource, credential_path, record)?;
    let _lock = CredentialFileLock::acquire(credential_path)
        .map_err(|_| commit_error(ResourceIndexReviewOnlyCommitErrorKind::CredentialUnavailable))?;
    recover_backup(credential_path)
        .map_err(|_| commit_error(ResourceIndexReviewOnlyCommitErrorKind::CredentialUnavailable))?;
    let package = read_package(credential_path)
        .map_err(|_| commit_error(ResourceIndexReviewOnlyCommitErrorKind::CredentialUnavailable))?;
    validate_inspection_credential(source_resource, &context, &package)?;
    let Some(document) = read_existing_index_document(&package)
        .map_err(|_| commit_error(ResourceIndexReviewOnlyCommitErrorKind::ExistingIndexInvalid))?
    else {
        return Ok(ResourceIndexReviewPublicationInspection::NotPublished);
    };
    if validate_published_review_document(&document).is_err()
        || !document_proves_publication(&document, record)
    {
        return Ok(ResourceIndexReviewPublicationInspection::NotPublished);
    }
    let credential_stamp = file_stamp(credential_path)?;
    let folder_modified_at_unix_ms =
        directory_modified_time(Path::new(&source_resource.absolute_folder_path))?;
    let mut catalog_resource = project_resource_index_review_commit(
        source_resource,
        package.credential.credential_revision,
        package.credential.updated_at_unix_ms,
        credential_stamp.modified_at_unix_ms,
        credential_stamp.size_bytes,
        folder_modified_at_unix_ms,
        &document,
        document.provenance.committed_at_unix_ms,
    )?;
    let projected_record_revision = catalog_resource.record_revision;
    catalog_resource.record_revision = source_resource.record_revision;
    if catalog_resource != *source_resource {
        catalog_resource.record_revision = projected_record_revision;
    }
    Ok(ResourceIndexReviewPublicationInspection::Published {
        document_sha256: document_sha256(&document)?,
        catalog_resource,
    })
}

/// Produces the complete catalog projection for a reviewed-only document.
///
/// This mirrors manager restoration rather than exposing a partial list of
/// fields to callers, preventing a successful unit write from leaving stale
/// items, stage receipts, artifacts, or credential stamps in the catalog.
#[allow(clippy::too_many_arguments)]
pub fn project_resource_index_review_commit(
    source_resource: &ResourceManagerResourceInfo,
    credential_revision: u64,
    credential_updated_at_unix_ms: u64,
    credential_modified_at_unix_ms: Option<u64>,
    credential_size_bytes: u64,
    folder_modified_at_unix_ms: Option<u64>,
    document: &ResourceIndexDocument,
    indexed_at_unix_ms: u64,
) -> Result<ResourceManagerResourceInfo, ResourceIndexReviewOnlyCommitError> {
    if credential_revision == 0
        || credential_updated_at_unix_ms == 0
        || credential_size_bytes == 0
        || indexed_at_unix_ms == 0
    {
        return Err(commit_error(
            ResourceIndexReviewOnlyCommitErrorKind::InvalidRequest,
        ));
    }
    validate_published_review_document(document)
        .map_err(|_| commit_error(ResourceIndexReviewOnlyCommitErrorKind::DocumentInvalid))?;
    let mut next = source_resource.clone();
    next.record_revision = next
        .record_revision
        .checked_add(1)
        .ok_or_else(|| commit_error(ResourceIndexReviewOnlyCommitErrorKind::Overflow))?;
    next.credential_revision = credential_revision;
    next.credential_updated_at_unix_ms = credential_updated_at_unix_ms;
    next.credential_modified_at_unix_ms = credential_modified_at_unix_ms;
    next.credential_size_bytes = Some(credential_size_bytes);
    next.llm_semantics = document.package_semantics.clone();
    next.category = next.llm_semantics.category;
    next.keywords = next.llm_semantics.keywords.clone();
    next.items = document.items.clone();
    next.item_count = next.items.len() as u64;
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
    next.indexed_at_unix_ms = Some(indexed_at_unix_ms);
    next.script_facts = document.package_script_facts.clone();
    let adjusted_total = source_resource
        .total_size_bytes
        .zip(source_resource.credential_size_bytes)
        .map(|(total, old_credential)| {
            total
                .saturating_sub(old_credential)
                .saturating_add(credential_size_bytes)
        })
        .or(source_resource.total_size_bytes);
    next.total_size_bytes = adjusted_total;
    next.script_facts.total_size_bytes = adjusted_total;
    next.script_facts.folder_modified_at_unix_ms = folder_modified_at_unix_ms;
    next.script_facts.indexed_folder_modified_at_unix_ms = folder_modified_at_unix_ms;
    next.script_facts.observed_at_unix_ms = indexed_at_unix_ms;
    next.status = ResourceManagerIndexStatus::Indexed;
    next.source_issue = None;
    next.index_execution.next_retry_at_unix_ms = None;
    next.index_execution.last_feedback_code =
        Some("resource.index_review_unit_published".to_owned());
    next.is_latest = Some(true);
    next.update_detected = Some(false);
    next.validate()
        .map_err(|_| commit_error(ResourceIndexReviewOnlyCommitErrorKind::DocumentInvalid))?;
    Ok(next)
}

struct ValidatedReviewContext {
    envelope: ResourceStagedExecutionEnvelope,
    original_credential_revision: u64,
}

fn validate_commit_request(
    request: &ResourceIndexReviewOnlyCommitRequest<'_>,
) -> Result<ValidatedReviewContext, ResourceIndexReviewOnlyCommitError> {
    if request.now_unix_ms == 0 {
        return Err(commit_error(
            ResourceIndexReviewOnlyCommitErrorKind::InvalidRequest,
        ));
    }
    request.accepted_payload.validate().map_err(|_| {
        commit_error(ResourceIndexReviewOnlyCommitErrorKind::InvalidAcceptedPayload)
    })?;
    let context = validate_publishing_record(
        request.source_resource,
        request.credential_path,
        request.record,
    )?;
    let pending = request
        .record
        .payload
        .as_fact()
        .ok_or_else(|| commit_error(ResourceIndexReviewOnlyCommitErrorKind::InvalidRequest))?;
    if request.accepted_payload.pending_payload_sha256 != request.record.payload_sha256
        || request.accepted_payload.fact != *pending
    {
        return Err(commit_error(
            ResourceIndexReviewOnlyCommitErrorKind::InvalidAcceptedPayload,
        ));
    }
    Ok(context)
}

fn validate_publishing_record(
    source_resource: &ResourceManagerResourceInfo,
    credential_path: &Path,
    record: &ResourceIndexPendingReviewRecord,
) -> Result<ValidatedReviewContext, ResourceIndexReviewOnlyCommitError> {
    let publish_token = record
        .publish_token
        .as_deref()
        .filter(|token| valid_identifier(token))
        .ok_or_else(|| commit_error(ResourceIndexReviewOnlyCommitErrorKind::InvalidRequest))?;
    let fact = match &record.payload.body {
        ResourceIndexPendingReviewBody::Fact(fact) => fact,
        ResourceIndexPendingReviewBody::Boundary(_) => {
            return Err(commit_error(
                ResourceIndexReviewOnlyCommitErrorKind::InvalidRequest,
            ));
        }
    };
    record
        .payload
        .validate()
        .map_err(|_| commit_error(ResourceIndexReviewOnlyCommitErrorKind::InvalidRequest))?;
    let payload_sha256 = record
        .payload
        .canonical_sha256()
        .map_err(|_| commit_error(ResourceIndexReviewOnlyCommitErrorKind::InvalidRequest))?;
    let expected_kind = if fact.review_unit.containing_group.is_some() {
        ResourceIndexPendingReviewUnitKind::ContainingGroupFact
    } else {
        ResourceIndexPendingReviewUnitKind::StandaloneFact
    };
    if record.status != ResourceIndexPendingReviewStatus::Publishing
        || publish_token.is_empty()
        || record.unit_kind != expected_kind
        || record.payload_sha256 != payload_sha256
        || record.unit_id != fact.review_unit.unit_id
        || record.group_machine_key != fact.review_unit.internal_group_key
        || record.item_ids != fact.review_unit.item_ids
        || record.source_fingerprint_sha256 != fact.review_unit.source_fingerprint_sha256
        || record.entry_id != source_resource.entry_id
        || source_resource.package_name != fact.source_snapshot.package_name
        || Path::new(&source_resource.credential_absolute_path) != credential_path
        || credential_path.parent() != Some(Path::new(&source_resource.absolute_folder_path))
        || credential_path.file_name().and_then(|name| name.to_str())
            != Some(source_resource.credential_file_name.as_str())
    {
        return Err(commit_error(
            ResourceIndexReviewOnlyCommitErrorKind::InvalidRequest,
        ));
    }
    let envelope = decode_resource_staged_execution_envelope(&record.parent_envelope)
        .map_err(|_| commit_error(ResourceIndexReviewOnlyCommitErrorKind::InvalidRequest))?;
    let (boundary, plan) = match &envelope.phase {
        ResourceStagedExecutionPhase::ReviewReady {
            boundary,
            plan,
            completed_unit_ids,
        } if completed_unit_ids
            == &plan
                .entries
                .iter()
                .map(|entry| entry.unit_id.clone())
                .collect::<Vec<_>>() =>
        {
            (boundary, plan)
        }
        _ => {
            return Err(commit_error(
                ResourceIndexReviewOnlyCommitErrorKind::InvalidRequest,
            ));
        }
    };
    let plan_entry = plan
        .entries
        .iter()
        .find(|entry| entry.unit_id == record.unit_id)
        .ok_or_else(|| commit_error(ResourceIndexReviewOnlyCommitErrorKind::InvalidRequest))?;
    if envelope.binding.run_id != record.parent_run_id
        || envelope.binding.entry_id != record.entry_id
        || envelope.binding.root.package_name != source_resource.package_name
        || Path::new(&envelope.binding.root.canonical_root)
            != Path::new(&source_resource.absolute_folder_path)
        || envelope.binding.credential.credential_file_name != source_resource.credential_file_name
        || envelope.binding.credential.credential_revision
            != fact.source_snapshot.credential_revision
        || boundary.projection.source_fingerprint_sha256 != record.source_fingerprint_sha256
        || boundary.projection.requires_review
        || !boundary.review.is_empty()
        || plan_entry.item_ids != record.item_ids
        || plan_entry.internal_group_key != record.group_machine_key
        || plan_entry.containing_group != fact.review_unit.containing_group
    {
        return Err(commit_error(
            ResourceIndexReviewOnlyCommitErrorKind::InvalidRequest,
        ));
    }
    Ok(ValidatedReviewContext {
        original_credential_revision: fact.source_snapshot.credential_revision,
        envelope,
    })
}

fn validate_live_catalog_stamp(
    source_resource: &ResourceManagerResourceInfo,
    actual: &FileStamp,
) -> Result<(), ResourceIndexReviewOnlyCommitError> {
    if source_resource
        .credential_modified_at_unix_ms
        .is_some_and(|expected| Some(expected) != actual.modified_at_unix_ms)
        || source_resource
            .credential_size_bytes
            .is_some_and(|expected| expected != actual.size_bytes)
    {
        return Err(commit_error(
            ResourceIndexReviewOnlyCommitErrorKind::SourceChanged,
        ));
    }
    Ok(())
}

fn validate_live_credential(
    request: &ResourceIndexReviewOnlyCommitRequest<'_>,
    context: &ValidatedReviewContext,
    package: &ResourceCredentialPackage,
) -> Result<(), ResourceIndexReviewOnlyCommitError> {
    let fact = request
        .record
        .payload
        .as_fact()
        .expect("validated fact record");
    if package.credential.resource_id != request.source_resource.resource_id
        || package.manifest.resource_id != request.source_resource.resource_id
        || package.credential.credential_revision != request.source_resource.credential_revision
        || package.manifest.credential_revision != package.credential.credential_revision
        || package.credential.updated_at_unix_ms
            != request.source_resource.credential_updated_at_unix_ms
        || package.credential.credential_revision < context.original_credential_revision
        || package.credential.boundary_kind != fact.package_script_facts.boundary_kind
        || package.credential.primary_entry != fact.package_script_facts.primary_entry_ref
    {
        return Err(commit_error(
            ResourceIndexReviewOnlyCommitErrorKind::SourceChanged,
        ));
    }
    Ok(())
}

fn validate_inspection_credential(
    source_resource: &ResourceManagerResourceInfo,
    context: &ValidatedReviewContext,
    package: &ResourceCredentialPackage,
) -> Result<(), ResourceIndexReviewOnlyCommitError> {
    if package.credential.resource_id != source_resource.resource_id
        || package.manifest.resource_id != source_resource.resource_id
        || package.credential.credential_revision < context.original_credential_revision
        || package.manifest.credential_revision != package.credential.credential_revision
    {
        return Err(commit_error(
            ResourceIndexReviewOnlyCommitErrorKind::SourceChanged,
        ));
    }
    Ok(())
}

fn validate_existing_review_context(
    document: &ResourceIndexDocument,
    accepted: &ResourceIndexAcceptedFactReviewPayload,
) -> Result<(), ResourceIndexReviewOnlyCommitError> {
    let fact = &accepted.fact;
    if document.source_snapshot.package_name != fact.source_snapshot.package_name
        || document.source_snapshot.credential_revision != fact.source_snapshot.credential_revision
        || document.source_snapshot.folder_modified_at_unix_ms
            != fact.source_snapshot.folder_modified_at_unix_ms
        || document.source_snapshot.total_size_bytes != fact.source_snapshot.total_size_bytes
        || document.package_script_facts.boundary_kind != fact.package_script_facts.boundary_kind
        || document.package_script_facts.primary_entry_ref
            != fact.package_script_facts.primary_entry_ref
    {
        return Err(commit_error(
            ResourceIndexReviewOnlyCommitErrorKind::ExistingIndexInvalid,
        ));
    }
    Ok(())
}

fn verify_source_fences(
    source_resource: &ResourceManagerResourceInfo,
    context: &ValidatedReviewContext,
) -> Result<(), ResourceIndexReviewOnlyCommitError> {
    let boundary = match &context.envelope.phase {
        ResourceStagedExecutionPhase::ReviewReady { boundary, .. } => boundary,
        _ => unreachable!("validated review-ready envelope"),
    };
    verify_resource_boundary_fences(
        Path::new(&source_resource.absolute_folder_path),
        std::slice::from_ref(&context.envelope.binding.credential.credential_file_name),
        &boundary.projection.observed_fences,
        &boundary.projection.source_fingerprint_sha256,
    )
    .map_err(|_| commit_error(ResourceIndexReviewOnlyCommitErrorKind::SourceChanged))
}

fn document_proves_publication(
    document: &ResourceIndexDocument,
    record: &ResourceIndexPendingReviewRecord,
) -> bool {
    let Some(token) = record.publish_token.as_deref() else {
        return false;
    };
    let Some(pending) = record.payload.as_fact() else {
        return false;
    };
    if document.provenance.run_id != token
        || document
            .index_stage
            .receipts
            .facts
            .as_ref()
            .is_none_or(|receipt| receipt.run_id != token)
        || document.source_snapshot != pending.source_snapshot
    {
        return false;
    }
    let Some(unit) = document
        .index_stage
        .review_units
        .iter()
        .find(|unit| unit.unit_id == record.unit_id)
    else {
        return false;
    };
    unit.status == ResourceIndexFactReviewUnitStatus::Reviewed
        && unit.item_ids == record.item_ids
        && unit.containing_group == pending.review_unit.containing_group
        && unit.internal_group_key == record.group_machine_key
        && unit.source_fingerprint_sha256 == record.source_fingerprint_sha256
        && record.item_ids.iter().all(|item_id| {
            document
                .items
                .binary_search_by(|item| item.item_id.cmp(item_id))
                .is_ok()
                && document
                    .index_stage
                    .fact_snapshot
                    .as_ref()
                    .is_some_and(|snapshot| snapshot.item_ids.binary_search(item_id).is_ok())
        })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileStamp {
    modified_at_unix_ms: Option<u64>,
    size_bytes: u64,
}

fn file_stamp(path: &Path) -> Result<FileStamp, ResourceIndexReviewOnlyCommitError> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|_| commit_error(ResourceIndexReviewOnlyCommitErrorKind::CredentialUnavailable))?;
    if !metadata.is_file() || metadata.file_type().is_symlink() || metadata.len() == 0 {
        return Err(commit_error(
            ResourceIndexReviewOnlyCommitErrorKind::CredentialUnavailable,
        ));
    }
    Ok(FileStamp {
        modified_at_unix_ms: modified_time(&metadata),
        size_bytes: metadata.len(),
    })
}

fn directory_modified_time(path: &Path) -> Result<Option<u64>, ResourceIndexReviewOnlyCommitError> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|_| commit_error(ResourceIndexReviewOnlyCommitErrorKind::CredentialUnavailable))?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(commit_error(
            ResourceIndexReviewOnlyCommitErrorKind::CredentialUnavailable,
        ));
    }
    Ok(modified_time(&metadata))
}

fn modified_time(metadata: &fs::Metadata) -> Option<u64> {
    metadata
        .modified()
        .ok()
        .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
        .and_then(|duration| u64::try_from(duration.as_millis()).ok())
}

fn document_sha256(
    document: &ResourceIndexDocument,
) -> Result<String, ResourceIndexReviewOnlyCommitError> {
    let bytes = encode_resource_index_document(document)
        .map_err(|_| commit_error(ResourceIndexReviewOnlyCommitErrorKind::DocumentInvalid))?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

fn valid_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 512
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b':'))
}

const fn commit_error(
    kind: ResourceIndexReviewOnlyCommitErrorKind,
) -> ResourceIndexReviewOnlyCommitError {
    ResourceIndexReviewOnlyCommitError { kind }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, SystemTime};

    use yichen_contracts::{
        LlmToolboxRoute, RESOURCE_CREDENTIAL_SCHEMA_ID, RESOURCE_CREDENTIAL_SCHEMA_VERSION,
        RESOURCE_INDEX_PIPELINE_PROFILE_QUICK, RESOURCE_MANIFEST_FILE, ResourceBoundaryEntry,
        ResourceBoundaryEntryKind, ResourceBoundaryKind, ResourceBoundaryManifest,
        ResourceCredential, ResourceIndexBoundaryExpandPatch, ResourceIndexClassificationValue,
        ResourceIndexFactProvenance, ResourceIndexFactProvenanceKind, ResourceIndexFieldValue,
        ResourceIndexFieldValueStatus, ResourceIndexHumanFactOverride,
        ResourceIndexReviewBoundaryDecision, ResourceIndexReviewDecision,
        ResourceIndexReviewUnitSaveDecision, ResourceIndexStageExecutionMode,
        ResourceManagerFactCompleteness, ResourceManagerIndexExecution,
        ResourceManagerPackageScriptFacts,
    };

    use super::*;
    use crate::boundary_review_fact_transition::{
        ResourceIndexBoundaryFactTransitionRequest, prepare_resource_index_boundary_fact_transition,
    };
    use crate::fact_review_queue::{
        ResourceIndexPendingReviewPayload, build_accepted_fact_review_payload,
        build_pending_boundary_review_payload,
    };
    use crate::resource_boundary_index::{
        ResourceBoundaryIndexProjection, ResourceBoundaryReviewEntry,
        resource_boundary_observed_fence_for_scan, resource_boundary_source_fingerprint_sha256,
        scan_resource_boundary_with_ignored_root_entry_names,
    };
    use crate::review_ipc::resource_index_boundary_transition_from_save_decision;
    use crate::staged_execution_envelope::{
        RESOURCE_STAGED_EXECUTION_ENVELOPE_ENGINE_VERSION,
        RESOURCE_STAGED_EXECUTION_ENVELOPE_SCHEMA_ID,
        RESOURCE_STAGED_EXECUTION_ENVELOPE_SCHEMA_VERSION, ResourceStagedBoundaryHandoff,
        ResourceStagedExecutionBinding, ResourceStagedExecutionCredentialBinding,
        ResourceStagedExecutionRootBinding,
    };
    use crate::{
        ResourceCredentialPackage, ResourceIndexPendingReviewRecord,
        ResourceIndexPendingReviewStatus, ResourceIndexPendingReviewUnitKind,
        resource_index_pipeline_batch_snapshot, write_new_package,
    };

    static NEXT_FIXTURE: AtomicU64 = AtomicU64::new(1);

    struct ReviewCommitFixture {
        outer: PathBuf,
        root: PathBuf,
        credential: PathBuf,
        source: ResourceManagerResourceInfo,
        records: Vec<ResourceIndexPendingReviewRecord>,
        accepted: Vec<ResourceIndexAcceptedFactReviewPayload>,
    }

    impl ReviewCommitFixture {
        fn new() -> Self {
            let outer = std::env::temp_dir().join(format!(
                "yichen-review-unit-{}-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .expect("fixture clock")
                    .as_nanos(),
                NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed),
            ));
            let root = outer.join("Package");
            fs::create_dir_all(root.join("Group A/Item One")).expect("first group item");
            fs::create_dir_all(root.join("Group A/Item Two")).expect("second group item");
            fs::create_dir_all(root.join("Group B/Item Three")).expect("third group item");
            fs::create_dir_all(root.join("Group B/Item Four")).expect("fourth group item");
            let credential = root.join("resource.ycr");
            write_new_package(&credential, &credential_package())
                .expect("valid fixture credential");
            // NTFS can publish child-directory metadata after the creating
            // handle closes. Require consecutive identical shallow samples for
            // every boundary that this fixture will freeze.
            settle_boundary_metadata(&root, Path::new("."));
            settle_boundary_metadata(&root, Path::new("Group A"));
            settle_boundary_metadata(&root, Path::new("Group B"));
            let credential_stamp = file_stamp(&credential).expect("credential stamp");

            let index_execution = ResourceManagerIndexExecution {
                attempt_count: 1,
                last_feedback_code: Some(crate::RESOURCE_INDEX_REVIEW_PENDING_CODE.to_owned()),
                ..ResourceManagerIndexExecution::default()
            };
            let source = ResourceManagerResourceInfo {
                entry_id: "entry-1".to_owned(),
                resource_id: 41,
                record_revision: 2,
                package_name: "Package".to_owned(),
                absolute_folder_path: root.to_string_lossy().into_owned(),
                credential_absolute_path: credential.to_string_lossy().into_owned(),
                credential_file_name: "resource.ycr".to_owned(),
                credential_revision: 1,
                credential_updated_at_unix_ms: 10,
                credential_modified_at_unix_ms: credential_stamp.modified_at_unix_ms,
                credential_size_bytes: Some(credential_stamp.size_bytes),
                status: ResourceManagerIndexStatus::Unindexed,
                source_issue: None,
                index_execution,
                total_size_bytes: None,
                is_latest: None,
                category: None,
                keywords: Vec::new(),
                item_count: 0,
                item_summary: Vec::new(),
                script_facts: package_script_facts(),
                llm_semantics: Default::default(),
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
            };
            source.validate().expect("source resource");

            let root_scan = scan_resource_boundary_with_ignored_root_entry_names(
                &root,
                Path::new("."),
                &["resource.ycr".to_owned()],
            )
            .expect("root scan");
            let observed_fences =
                vec![resource_boundary_observed_fence_for_scan(&root_scan).expect("root fence")];
            let projection = ResourceBoundaryIndexProjection {
                package_name: "Package".to_owned(),
                requires_review: true,
                items: Vec::new(),
                review: vec![
                    ResourceBoundaryReviewEntry {
                        boundary_relative_path: "Group A".to_owned(),
                        reason: "ambiguous group".to_owned(),
                    },
                    ResourceBoundaryReviewEntry {
                        boundary_relative_path: "Group B".to_owned(),
                        reason: "ambiguous group".to_owned(),
                    },
                ],
                source_fingerprint_sha256: resource_boundary_source_fingerprint_sha256(
                    &observed_fences,
                )
                .expect("source fingerprint"),
                observed_fences,
                excluded_entry_count: 0,
            };
            let source_snapshot = yichen_contracts::ResourceIndexSourceSnapshot {
                package_name: "Package".to_owned(),
                credential_revision: 1,
                folder_modified_at_unix_ms: None,
                total_size_bytes: None,
                captured_at_unix_ms: 10,
            };
            let boundary_payload =
                build_pending_boundary_review_payload(&source_snapshot, "run-1", projection, 20)
                    .expect("pending boundary");
            let boundary = match &boundary_payload.body {
                ResourceIndexPendingReviewBody::Boundary(boundary) => boundary,
                ResourceIndexPendingReviewBody::Fact(_) => panic!("expected boundary"),
            };
            let boundary_projection = boundary.projection.clone();
            let boundary_review_entries = boundary.review_entries.clone();
            let boundary_source_fingerprint = boundary.projection.source_fingerprint_sha256.clone();
            let boundary_envelope = ResourceStagedExecutionEnvelope {
                schema_id: RESOURCE_STAGED_EXECUTION_ENVELOPE_SCHEMA_ID.to_owned(),
                schema_version: RESOURCE_STAGED_EXECUTION_ENVELOPE_SCHEMA_VERSION,
                engine_version: RESOURCE_STAGED_EXECUTION_ENVELOPE_ENGINE_VERSION,
                state_revision: 2,
                binding: ResourceStagedExecutionBinding {
                    run_id: "run-1".to_owned(),
                    entry_id: "entry-1".to_owned(),
                    attempt_generation: 1,
                    execution_mode: ResourceIndexStageExecutionMode::Automatic,
                    credential: ResourceStagedExecutionCredentialBinding {
                        credential_file_name: "resource.ycr".to_owned(),
                        credential_revision: 1,
                    },
                    root: ResourceStagedExecutionRootBinding {
                        canonical_root: root.to_string_lossy().into_owned(),
                        package_name: "Package".to_owned(),
                    },
                    frozen_route: LlmToolboxRoute {
                        channel_id: "ollama".to_owned(),
                        model_id: "qwen".to_owned(),
                        definition_fingerprint: "0".repeat(64),
                    },
                    prompt_catalog_revision: 1,
                },
                phase: ResourceStagedExecutionPhase::BoundaryReviewReady {
                    boundary: ResourceStagedBoundaryHandoff {
                        projection: boundary_projection,
                        review: boundary_review_entries.clone(),
                    },
                },
                last_applied_work: None,
            };
            boundary_envelope.validate().expect("boundary envelope");
            let boundary_digest = boundary_payload
                .canonical_sha256()
                .expect("boundary digest");
            let boundary_record = ResourceIndexPendingReviewRecord {
                owner_id: "owner-1".to_owned(),
                unit_id: format!("boundary-review-{}", boundary.boundary_fence_sha256),
                entry_id: "entry-1".to_owned(),
                batch_id: "batch-1".to_owned(),
                parent_run_id: "run-1".to_owned(),
                runtime_session_id: "session-1".to_owned(),
                unit_kind: ResourceIndexPendingReviewUnitKind::Boundary,
                group_machine_key: format!("boundary-group-{}", boundary.boundary_fence_sha256),
                item_ids: Vec::new(),
                payload: boundary_payload,
                payload_sha256: boundary_digest.clone(),
                source_fingerprint_sha256: boundary_source_fingerprint,
                parent_envelope: serde_json::to_value(boundary_envelope)
                    .expect("boundary envelope JSON"),
                status: ResourceIndexPendingReviewStatus::Pending,
                revision: 1,
                publish_token: None,
                created_at_unix_ms: 20,
                updated_at_unix_ms: 20,
            };
            let mut expand_directories = boundary_review_entries
                .iter()
                .map(|entry| ResourceIndexBoundaryExpandPatch {
                    item_id: None,
                    review_id: Some(entry.review_id.clone()),
                    boundary_relative_path: entry.boundary_relative_path.clone(),
                })
                .collect::<Vec<_>>();
            expand_directories.sort_by(|left, right| {
                left.boundary_relative_path
                    .cmp(&right.boundary_relative_path)
            });
            let boundary_decision = ResourceIndexReviewUnitSaveDecision {
                entry_id: boundary_record.entry_id.clone(),
                unit_id: boundary_record.unit_id.clone(),
                payload_sha256: boundary_digest,
                decision: ResourceIndexReviewDecision::Boundary(
                    ResourceIndexReviewBoundaryDecision {
                        resolve_boundaries: Vec::new(),
                        expand_directories,
                        reject_item_ids: Vec::new(),
                        merge_containing_groups: Vec::new(),
                    },
                ),
            };
            let decoded_parent =
                decode_resource_staged_execution_envelope(&boundary_record.parent_envelope)
                    .expect("decode fixture parent");
            let ResourceStagedExecutionPhase::BoundaryReviewReady {
                boundary: decoded_boundary,
            } = &decoded_parent.phase
            else {
                panic!("fixture parent phase");
            };
            let record_boundary = match &boundary_record.payload.body {
                ResourceIndexPendingReviewBody::Boundary(boundary) => boundary,
                ResourceIndexPendingReviewBody::Fact(_) => panic!("fixture record kind"),
            };
            assert_eq!(decoded_parent.binding.entry_id, boundary_record.entry_id);
            assert_eq!(decoded_parent.binding.run_id, boundary_record.parent_run_id);
            assert_eq!(decoded_parent.binding.run_id, record_boundary.origin_run_id);
            assert_eq!(
                decoded_parent.binding.root.package_name,
                record_boundary.source_snapshot.package_name
            );
            assert_eq!(
                decoded_parent.binding.credential.credential_revision,
                record_boundary.source_snapshot.credential_revision
            );
            assert_eq!(decoded_boundary.projection, record_boundary.projection);
            assert_eq!(decoded_boundary.review, record_boundary.review_entries);
            let transition = resource_index_boundary_transition_from_save_decision(
                &boundary_record,
                &boundary_decision,
            )
            .expect("validated boundary transition");
            let batch_snapshot =
                resource_index_pipeline_batch_snapshot(RESOURCE_INDEX_PIPELINE_PROFILE_QUICK)
                    .expect("pipeline snapshot");
            let prompt_catalog = yichen_contracts::default_resource_index_prompt_catalog();
            let transitioned = prepare_resource_index_boundary_fact_transition(
                ResourceIndexBoundaryFactTransitionRequest {
                    transition: &transition,
                    source_resource: &source,
                    batch_snapshot: &batch_snapshot,
                    custom_fields: &[],
                    prompt_catalog: &prompt_catalog,
                    now_unix_ms: 30,
                },
            )
            .expect("fact transition");
            assert_eq!(transitioned.fact_payloads.len(), 2);
            let parent_envelope =
                serde_json::to_value(&transitioned.parent_envelope).expect("parent envelope JSON");
            let mut records = Vec::new();
            let mut accepted = Vec::new();
            for (index, payload) in transitioned.fact_payloads.into_iter().enumerate() {
                let fact = payload.as_fact().expect("fact payload");
                let unit_id = fact.review_unit.unit_id.clone();
                let unit_kind = if fact.review_unit.containing_group.is_some() {
                    ResourceIndexPendingReviewUnitKind::ContainingGroupFact
                } else {
                    ResourceIndexPendingReviewUnitKind::StandaloneFact
                };
                let group_machine_key = fact.review_unit.internal_group_key.clone();
                let item_ids = fact.review_unit.item_ids.clone();
                let source_fingerprint_sha256 = fact.review_unit.source_fingerprint_sha256.clone();
                let payload_sha256 = payload.canonical_sha256().expect("payload digest");
                let mut pending_record = ResourceIndexPendingReviewRecord {
                    owner_id: "owner-1".to_owned(),
                    unit_id,
                    entry_id: "entry-1".to_owned(),
                    batch_id: "batch-1".to_owned(),
                    parent_run_id: "run-1".to_owned(),
                    runtime_session_id: "session-1".to_owned(),
                    unit_kind,
                    group_machine_key,
                    item_ids,
                    payload,
                    payload_sha256,
                    source_fingerprint_sha256,
                    parent_envelope: parent_envelope.clone(),
                    status: ResourceIndexPendingReviewStatus::Pending,
                    revision: 1,
                    publish_token: None,
                    created_at_unix_ms: 30,
                    updated_at_unix_ms: 30,
                };
                accepted.push(accept_all_red_fields(&pending_record.payload, 40));
                pending_record.status = ResourceIndexPendingReviewStatus::Publishing;
                pending_record.revision = 2;
                pending_record.publish_token = Some(format!("publish-token-{}", index + 1));
                pending_record.updated_at_unix_ms = 40;
                records.push(pending_record);
            }
            Self {
                outer,
                root,
                credential,
                source,
                records,
                accepted,
            }
        }
    }

    impl Drop for ReviewCommitFixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.outer);
        }
    }

    fn settle_boundary_metadata(root: &Path, relative: &Path) {
        let ignored = ["resource.ycr".to_owned()];
        let mut previous = None;
        let mut stable_samples = 0_u8;
        for _ in 0..40 {
            std::thread::sleep(Duration::from_millis(25));
            let scan =
                scan_resource_boundary_with_ignored_root_entry_names(root, relative, &ignored)
                    .expect("settling boundary scan");
            let fence =
                resource_boundary_observed_fence_for_scan(&scan).expect("settling boundary fence");
            if previous.as_ref() == Some(&fence) {
                stable_samples += 1;
                if stable_samples == 3 {
                    return;
                }
            } else {
                stable_samples = 0;
            }
            previous = Some(fence);
        }
        panic!("fixture boundary metadata did not settle");
    }

    #[test]
    fn reviewed_units_publish_sequentially_and_crash_inspection_is_exact() {
        let fixture = ReviewCommitFixture::new();
        let first_request = ResourceIndexReviewOnlyCommitRequest {
            credential_path: &fixture.credential,
            source_resource: &fixture.source,
            record: &fixture.records[0],
            accepted_payload: &fixture.accepted[0],
            now_unix_ms: 50,
        };
        let first_context = validate_commit_request(&first_request).expect("request context");
        let first_stamp = file_stamp(&fixture.credential).expect("live stamp");
        validate_live_catalog_stamp(&fixture.source, &first_stamp).expect("catalog stamp");
        verify_source_fences(&fixture.source, &first_context).expect("source fences");
        let first_package = read_package(&fixture.credential).expect("live package");
        validate_live_credential(&first_request, &first_context, &first_package)
            .expect("live credential");
        assert_eq!(
            inspect_resource_index_reviewed_fact_publication(
                &fixture.credential,
                &fixture.source,
                &fixture.records[0],
            )
            .expect("inspect before write"),
            ResourceIndexReviewPublicationInspection::NotPublished
        );

        let first =
            commit_resource_index_reviewed_fact_unit(first_request).expect("publish first unit");
        assert!(first.wrote_credential);
        assert_eq!(first.credential_revision, 2);
        assert_eq!(first.document.index_stage.review_units.len(), 1);
        assert_eq!(
            inspect_resource_index_reviewed_fact_publication(
                &fixture.credential,
                &fixture.source,
                &fixture.records[0],
            )
            .expect("inspect after first write"),
            ResourceIndexReviewPublicationInspection::Published {
                document_sha256: first.document_sha256.clone(),
                catalog_resource: first.catalog_resource.clone(),
            }
        );

        let second =
            commit_resource_index_reviewed_fact_unit(ResourceIndexReviewOnlyCommitRequest {
                credential_path: &fixture.credential,
                source_resource: &first.catalog_resource,
                record: &fixture.records[1],
                accepted_payload: &fixture.accepted[1],
                now_unix_ms: 60,
            })
            .expect("publish second unit");
        assert_eq!(second.credential_revision, 3);
        assert_eq!(second.document.document_revision, 2);
        assert_eq!(second.document.index_stage.review_units.len(), 2);
        assert_eq!(second.catalog_resource.items.len(), 4);
        assert_eq!(
            inspect_resource_index_reviewed_fact_publication(
                &fixture.credential,
                &second.catalog_resource,
                &fixture.records[1],
            )
            .expect("inspect second write"),
            ResourceIndexReviewPublicationInspection::Published {
                document_sha256: second.document_sha256.clone(),
                catalog_resource: second.catalog_resource.clone(),
            }
        );
    }

    #[test]
    fn real_source_change_between_units_rejects_second_publication() {
        let fixture = ReviewCommitFixture::new();
        let first =
            commit_resource_index_reviewed_fact_unit(ResourceIndexReviewOnlyCommitRequest {
                credential_path: &fixture.credential,
                source_resource: &fixture.source,
                record: &fixture.records[0],
                accepted_payload: &fixture.accepted[0],
                now_unix_ms: 50,
            })
            .expect("publish first unit");
        fs::write(fixture.root.join("late-resource.bin"), b"changed source")
            .expect("mutate real source");

        let error =
            commit_resource_index_reviewed_fact_unit(ResourceIndexReviewOnlyCommitRequest {
                credential_path: &fixture.credential,
                source_resource: &first.catalog_resource,
                record: &fixture.records[1],
                accepted_payload: &fixture.accepted[1],
                now_unix_ms: 60,
            })
            .expect_err("source fence must reject second unit");
        assert_eq!(
            error.kind(),
            ResourceIndexReviewOnlyCommitErrorKind::SourceChanged
        );
    }

    fn accept_all_red_fields(
        pending: &ResourceIndexPendingReviewPayload,
        reviewed_at_unix_ms: u64,
    ) -> ResourceIndexAcceptedFactReviewPayload {
        let fact = pending.as_fact().expect("fact payload");
        let provenance = ResourceIndexFactProvenance {
            kind: ResourceIndexFactProvenanceKind::HumanOverride,
            producer_id: "human-review".to_owned(),
            run_id: None,
            model_ref: None,
            source_urls: Vec::new(),
            recorded_at_unix_ms: reviewed_at_unix_ms,
        };
        let mut reviewed = fact.fact_snapshot.clone();
        reviewed.human_overrides = reviewed
            .generated_values
            .iter()
            .map(|generated| ResourceIndexHumanFactOverride {
                item_id: generated.item_id.clone(),
                value: ResourceIndexFieldValue {
                    field_id: generated.value.field_id.clone(),
                    status: ResourceIndexFieldValueStatus::NotAvailable,
                    values: Vec::new(),
                    evidence_urls: Vec::new(),
                },
                provenance: provenance.clone(),
            })
            .collect();
        for classification in &mut reviewed.classifications {
            classification.human_override = Some(ResourceIndexClassificationValue {
                status: ResourceIndexFieldValueStatus::Known,
                classification_id: Some("test.category".to_owned()),
                confidence_basis_points: Some(10_000),
                rationale: Some("human reviewed".to_owned()),
                provenance: provenance.clone(),
            });
        }
        reviewed.revision += 1;
        reviewed.captured_at_unix_ms = reviewed_at_unix_ms;
        reviewed.requires_review = false;
        build_accepted_fact_review_payload(pending, reviewed).expect("accepted payload")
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
                display_name: "Package".to_owned(),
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

    fn package_script_facts() -> ResourceManagerPackageScriptFacts {
        ResourceManagerPackageScriptFacts {
            boundary_kind: ResourceBoundaryKind::Directory,
            primary_entry_ref: ".".to_owned(),
            folder_modified_at_unix_ms: None,
            indexed_folder_modified_at_unix_ms: None,
            total_size_bytes: None,
            observed_at_unix_ms: 10,
            extractor_id: "resource.boundary_index".to_owned(),
            extractor_version: "1".to_owned(),
            completeness: ResourceManagerFactCompleteness::Complete,
        }
    }
}
