//! Atomic formal publication for one complete Stage 1 direct-review session.
//!
//! Every accepted record in a session freezes the same source revision. They
//! are therefore embedded in one YCR replace and one catalog CAS; publishing
//! them one-by-one would make the first record invalidate the remaining source
//! fences.

use std::collections::BTreeSet;
use std::fmt;
use std::fs;
use std::path::Path;
use std::time::UNIX_EPOCH;

use sha2::{Digest, Sha256};
use yichen_contracts::{
    RESOURCE_INDEX_DOCUMENT_SCHEMA_ID, RESOURCE_INDEX_DOCUMENT_SCHEMA_VERSION,
    RESOURCE_MANAGER_MAX_ITEM_SUMMARY, ResourceIndexDocument, ResourceIndexDocumentProvenance,
    ResourceIndexPublicationPairState, ResourceIndexSchemaManifest, ResourceIndexSourceSnapshot,
    ResourceManagerIndexStatus, ResourceManagerItemSummary, ResourceManagerResourceInfo,
    ResourceStage1PendingResourceTargetKind,
};

use crate::credential_authority::{
    project_resource_stage2_admissions, project_resource_stage2_information_previews,
};
use crate::resource_boundary_index::scan_resource_boundary_stage1_snapshot;
use crate::stage1_direct::{
    project_stage1_direct_catalog_document_for_items,
    project_stage1_direct_formal_projection_state, refresh_stage1_direct_catalog_technical_facts,
    stage1_direct_catalog_projection_matches_roster,
};
use crate::stage1_direct_publication::{
    Stage1DirectPublishedSectionInspection, build_stage1_direct_published_section_with_sources,
    inspect_stage1_direct_published_section, merge_stage1_direct_published_section,
};
use crate::storage::{RESOURCE_INDEX_REVIEW_PENDING_CODE, Stage1DirectPublicationClaim};
use crate::temporary_index_commit::{
    ResourceIndexArtifactCommitPolicy, read_existing_index_document, stage_index_and_artifacts,
};
use crate::{
    CredentialFileLock, encode_resource_index_document, read_package, recover_backup,
    replace_package,
};

pub struct Stage1DirectPublicationCommitRequest<'a> {
    pub credential_path: &'a Path,
    pub source_resource: &'a ResourceManagerResourceInfo,
    pub claims: &'a [Stage1DirectPublicationClaim],
    pub manifests: &'a [ResourceIndexSchemaManifest],
    pub now_unix_ms: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Stage1DirectPublicationCommitResult {
    pub credential_revision: u64,
    pub credential_updated_at_unix_ms: u64,
    pub credential_modified_at_unix_ms: Option<u64>,
    pub credential_size_bytes: u64,
    pub folder_modified_at_unix_ms: Option<u64>,
    pub document_sha256: String,
    pub document: ResourceIndexDocument,
    pub catalog_resource: ResourceManagerResourceInfo,
    pub wrote_credential: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage1DirectPublicationCommitErrorKind {
    InvalidRequest,
    StructureMissingBeforePublish,
    SourceChanged,
    CredentialUnavailable,
    ExistingIndexInvalid,
    DocumentInvalid,
    WriteFailed,
    Overflow,
}

#[derive(Debug)]
pub struct Stage1DirectPublicationCommitError {
    kind: Stage1DirectPublicationCommitErrorKind,
}

impl Stage1DirectPublicationCommitError {
    #[must_use]
    pub const fn kind(&self) -> Stage1DirectPublicationCommitErrorKind {
        self.kind
    }

    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self.kind {
            Stage1DirectPublicationCommitErrorKind::InvalidRequest => {
                "resource.stage1.publish.request_invalid"
            }
            Stage1DirectPublicationCommitErrorKind::StructureMissingBeforePublish => {
                "resource.stage1.structure_missing_before_publish"
            }
            Stage1DirectPublicationCommitErrorKind::SourceChanged => {
                "resource.stage1.publish.source_changed"
            }
            Stage1DirectPublicationCommitErrorKind::CredentialUnavailable => {
                "resource.stage1.publish.credential_unavailable"
            }
            Stage1DirectPublicationCommitErrorKind::ExistingIndexInvalid => {
                "resource.stage1.publish.existing_index_invalid"
            }
            Stage1DirectPublicationCommitErrorKind::DocumentInvalid => {
                "resource.stage1.publish.document_invalid"
            }
            Stage1DirectPublicationCommitErrorKind::WriteFailed => {
                "resource.stage1.publish.write_failed"
            }
            Stage1DirectPublicationCommitErrorKind::Overflow => "resource.stage1.publish.overflow",
        }
    }
}

impl fmt::Display for Stage1DirectPublicationCommitError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.code())
    }
}

impl std::error::Error for Stage1DirectPublicationCommitError {}

pub fn commit_stage1_direct_publication_session(
    request: Stage1DirectPublicationCommitRequest<'_>,
) -> Result<Stage1DirectPublicationCommitResult, Stage1DirectPublicationCommitError> {
    if request.source_resource.items.is_empty() {
        return Err(commit_error(
            Stage1DirectPublicationCommitErrorKind::StructureMissingBeforePublish,
        ));
    }
    let context = validate_request(&request)?;
    let root = Path::new(&request.source_resource.absolute_folder_path);
    let ignored = vec![request.source_resource.credential_file_name.clone()];
    let _lock = CredentialFileLock::acquire(request.credential_path)
        .map_err(|_| commit_error(Stage1DirectPublicationCommitErrorKind::CredentialUnavailable))?;
    recover_backup(request.credential_path)
        .map_err(|_| commit_error(Stage1DirectPublicationCommitErrorKind::CredentialUnavailable))?;
    verify_source_fence(root, &ignored, &context.source_fence_sha256)?;

    let source_stamp = file_stamp(request.credential_path)?;
    let mut package = read_package(request.credential_path)
        .map_err(|_| commit_error(Stage1DirectPublicationCommitErrorKind::CredentialUnavailable))?;
    let existing = read_existing_index_document(&package)
        .map_err(|_| commit_error(Stage1DirectPublicationCommitErrorKind::ExistingIndexInvalid))?;
    let sections = request
        .claims
        .iter()
        .map(|claim| {
            let manifest = request
                .manifests
                .iter()
                .find(|manifest| {
                    manifest.schema_manifest_sha256 == claim.pair.schema_manifest_sha256
                })
                .expect("validated direct publication manifest");
            build_stage1_direct_published_section_with_sources(
                &claim.accepted_payload,
                manifest,
                &claim.source_locators,
            )
            .map_err(|_| commit_error(Stage1DirectPublicationCommitErrorKind::DocumentInvalid))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let all_present = existing.as_ref().is_some_and(|document| {
        sections.iter().all(|section| {
            matches!(
                inspect_stage1_direct_published_section(
                    &document.published_sections,
                    &section.data.key.record_id,
                    section.data.key.publication_revision,
                ),
                Stage1DirectPublishedSectionInspection::Found(found) if found == *section
            )
        })
    });
    let projection_matches = if all_present {
        let existing = existing
            .as_ref()
            .expect("all-present publication has a document");
        stage1_direct_catalog_projection_matches_roster(
            existing,
            context.resource_id,
            root,
            &request.source_resource.items,
        )
        .map_err(|_| commit_error(Stage1DirectPublicationCommitErrorKind::DocumentInvalid))?
            && stage1_direct_claims_are_projected(
                existing,
                context.resource_id,
                &request.source_resource.items,
                request.claims,
            )?
    } else {
        false
    };
    validate_live_state(
        &request,
        &context,
        &package,
        existing.as_ref(),
        &source_stamp,
        all_present,
        projection_matches,
    )?;

    let mut wrote_credential = false;
    let document = if all_present && projection_matches {
        existing
            .clone()
            .expect("all-present publication has a document")
    } else {
        let next_credential_revision = package
            .credential
            .credential_revision
            .checked_add(1)
            .ok_or_else(|| commit_error(Stage1DirectPublicationCommitErrorKind::Overflow))?;
        package.credential.credential_revision = next_credential_revision;
        package.credential.updated_at_unix_ms = request.now_unix_ms;
        package.manifest.credential_revision = next_credential_revision;
        let mut document = match existing.as_ref() {
            Some(document) => crate::index_document::rebind_resource_index_document_source(
                document,
                &request.source_resource.package_name,
                package.credential.resource_id,
                next_credential_revision,
            )
            .map_err(|_| commit_error(Stage1DirectPublicationCommitErrorKind::DocumentInvalid))?,
            None => new_document(&request, next_credential_revision),
        };
        refresh_stage1_direct_document_source(
            &mut document,
            request.source_resource,
            &request.claims[0].pair.idempotency_key,
            next_credential_revision,
            request.now_unix_ms,
        );
        for section in &sections {
            merge_stage1_direct_published_section(&mut document.published_sections, section)
                .map_err(|_| {
                    commit_error(Stage1DirectPublicationCommitErrorKind::ExistingIndexInvalid)
                })?;
        }
        let roster = project_stage1_direct_catalog_document_for_items(
            &mut document,
            context.resource_id,
            &request.source_resource.items,
        )
        .map_err(|_| commit_error(Stage1DirectPublicationCommitErrorKind::DocumentInvalid))?;
        if !stage1_direct_item_ids_are_projected(
            request
                .claims
                .iter()
                .map(|claim| claim.accepted_payload.record.item_id.as_str()),
            roster.items.iter().map(|item| item.item_id.as_str()),
        ) {
            return Err(commit_error(
                Stage1DirectPublicationCommitErrorKind::DocumentInvalid,
            ));
        }
        refresh_stage1_direct_catalog_technical_facts(&mut document, &roster, root);
        stage_index_and_artifacts(
            &mut package,
            &mut document,
            existing.as_ref(),
            &[],
            &ResourceIndexArtifactCommitPolicy::Preserve,
        )
        .map_err(|_| commit_error(Stage1DirectPublicationCommitErrorKind::DocumentInvalid))?;
        verify_source_fence(root, &ignored, &context.source_fence_sha256)?;
        if file_stamp(request.credential_path)? != source_stamp {
            return Err(commit_error(
                Stage1DirectPublicationCommitErrorKind::SourceChanged,
            ));
        }
        replace_package(request.credential_path, &package)
            .map_err(|_| commit_error(Stage1DirectPublicationCommitErrorKind::WriteFailed))?;
        wrote_credential = true;
        document
    };

    document
        .validate()
        .map_err(|_| commit_error(Stage1DirectPublicationCommitErrorKind::DocumentInvalid))?;
    let credential_stamp = file_stamp(request.credential_path)?;
    let folder_modified_at_unix_ms = directory_modified_time(root)?;
    let document_sha256 = document_sha256(&document)?;
    let same_revision_projection = project_catalog_resource(
        request.source_resource,
        &package,
        &credential_stamp,
        folder_modified_at_unix_ms,
        &document,
        request.source_resource.record_revision,
    )?;
    let catalog_resource = if all_present
        && projection_matches
        && same_revision_projection == *request.source_resource
    {
        request.source_resource.clone()
    } else {
        let target_record_revision = stage1_direct_catalog_target_revision(
            request.source_resource,
            context.expected_source_revision,
        )?;
        project_catalog_resource(
            request.source_resource,
            &package,
            &credential_stamp,
            folder_modified_at_unix_ms,
            &document,
            target_record_revision,
        )?
    };
    Ok(Stage1DirectPublicationCommitResult {
        credential_revision: package.credential.credential_revision,
        credential_updated_at_unix_ms: package.credential.updated_at_unix_ms,
        credential_modified_at_unix_ms: credential_stamp.modified_at_unix_ms,
        credential_size_bytes: credential_stamp.size_bytes,
        folder_modified_at_unix_ms,
        document_sha256,
        document,
        catalog_resource,
        wrote_credential,
    })
}

fn stage1_direct_claims_are_projected(
    document: &ResourceIndexDocument,
    resource_id: u64,
    formal_items: &[yichen_contracts::ResourceManagerResourceItem],
    claims: &[Stage1DirectPublicationClaim],
) -> Result<bool, Stage1DirectPublicationCommitError> {
    let state = project_stage1_direct_formal_projection_state(document, resource_id, formal_items)
        .map_err(|_| commit_error(Stage1DirectPublicationCommitErrorKind::DocumentInvalid))?;
    Ok(stage1_direct_item_ids_are_projected(
        claims
            .iter()
            .map(|claim| claim.accepted_payload.record.item_id.as_str()),
        state.approved_item_ids.iter().map(String::as_str),
    ))
}

fn stage1_direct_item_ids_are_projected<'a, 'b, C, P>(
    claim_item_ids: C,
    projected_item_ids: P,
) -> bool
where
    C: IntoIterator<Item = &'a str>,
    P: IntoIterator<Item = &'b str>,
{
    let projected_item_ids = projected_item_ids.into_iter().collect::<BTreeSet<_>>();
    claim_item_ids
        .into_iter()
        .all(|item_id| projected_item_ids.contains(item_id))
}

struct PublicationContext {
    expected_source_revision: u64,
    resource_id: u64,
    session_id: String,
    source_fence_sha256: String,
}

fn validate_request(
    request: &Stage1DirectPublicationCommitRequest<'_>,
) -> Result<PublicationContext, Stage1DirectPublicationCommitError> {
    request
        .source_resource
        .validate()
        .map_err(|_| commit_error(Stage1DirectPublicationCommitErrorKind::InvalidRequest))?;
    if request.now_unix_ms == 0
        || request.claims.is_empty()
        || request.claims.len() > 4_096
        || request.manifests.is_empty()
        || Path::new(&request.source_resource.credential_absolute_path) != request.credential_path
    {
        return Err(commit_error(
            Stage1DirectPublicationCommitErrorKind::InvalidRequest,
        ));
    }
    let first = &request.claims[0];
    let context = PublicationContext {
        expected_source_revision: first.pair.expected_source_revision,
        resource_id: first.pair.resource_id,
        session_id: first.accepted_payload.record.session_id.clone(),
        source_fence_sha256: first.accepted_payload.record.source_fence_sha256.clone(),
    };
    if request.source_resource.resource_id != context.resource_id {
        return Err(commit_error(
            Stage1DirectPublicationCommitErrorKind::SourceChanged,
        ));
    }
    for claim in request.claims {
        claim
            .pair
            .validate()
            .map_err(|_| commit_error(Stage1DirectPublicationCommitErrorKind::InvalidRequest))?;
        claim
            .accepted_payload
            .validate()
            .map_err(|_| commit_error(Stage1DirectPublicationCommitErrorKind::InvalidRequest))?;
        let record = &claim.accepted_payload.record;
        if claim.pair.state == ResourceIndexPublicationPairState::Verified
            || claim.pair.resource_id != context.resource_id
            || claim.pair.expected_source_revision != context.expected_source_revision
            || record.expected_source_revision != context.expected_source_revision
            || record.session_id != context.session_id
            || record.source_fence_sha256 != context.source_fence_sha256
            || record.boundary.target_kind != ResourceStage1PendingResourceTargetKind::Item
            || claim.pair.record_id != record.record_id
            || claim.pair.publication_revision != record.publication_revision
            || !request.manifests.iter().any(|manifest| {
                manifest.validate().is_ok()
                    && manifest.schema_manifest_sha256 == claim.pair.schema_manifest_sha256
            })
        {
            return Err(commit_error(
                Stage1DirectPublicationCommitErrorKind::InvalidRequest,
            ));
        }
    }
    Ok(context)
}

fn validate_live_state(
    request: &Stage1DirectPublicationCommitRequest<'_>,
    context: &PublicationContext,
    package: &crate::ResourceCredentialPackage,
    document: Option<&ResourceIndexDocument>,
    actual_stamp: &FileStamp,
    all_present: bool,
    projection_matches: bool,
) -> Result<(), Stage1DirectPublicationCommitError> {
    if package.credential.resource_id != context.resource_id
        || package.manifest.resource_id != context.resource_id
        || package.manifest.credential_revision != package.credential.credential_revision
    {
        return Err(commit_error(
            Stage1DirectPublicationCommitErrorKind::SourceChanged,
        ));
    }
    if !all_present {
        let source_revision_owned = request.source_resource.record_revision
            == context.expected_source_revision
            || stage1_direct_owned_pending_projection(
                request.source_resource,
                context.expected_source_revision,
            );
        if !source_revision_owned
            || request
                .claims
                .iter()
                .any(|claim| claim.pair.state != ResourceIndexPublicationPairState::Prepared)
            || package.credential.credential_revision != request.source_resource.credential_revision
            || package.credential.updated_at_unix_ms
                != request.source_resource.credential_updated_at_unix_ms
            || !catalog_stamp_matches(request.source_resource, actual_stamp)
        {
            return Err(commit_error(
                Stage1DirectPublicationCommitErrorKind::SourceChanged,
            ));
        }
        return Ok(());
    }
    let document = document.expect("all-present publication has a document");
    let source_is_base =
        request.source_resource.record_revision == context.expected_source_revision;
    let source_is_pending = stage1_direct_owned_pending_projection(
        request.source_resource,
        context.expected_source_revision,
    );
    let source_is_published = stage1_direct_owned_published_projection(
        request.source_resource,
        context.expected_source_revision,
    );
    if !source_is_base && !source_is_pending && !source_is_published {
        return Err(commit_error(
            Stage1DirectPublicationCommitErrorKind::SourceChanged,
        ));
    }
    let credential_delta = package
        .credential
        .credential_revision
        .checked_sub(request.source_resource.credential_revision)
        .ok_or_else(|| commit_error(Stage1DirectPublicationCommitErrorKind::SourceChanged))?;
    let catalog_bound_to_current_ycr = credential_delta == 0
        && package.credential.updated_at_unix_ms
            == request.source_resource.credential_updated_at_unix_ms
        && catalog_stamp_matches(request.source_resource, actual_stamp)
        && request.source_resource.index_document_revision == Some(document.document_revision);
    let one_step_projection_repair_landed = credential_delta == 1
        && projection_matches
        && request
            .source_resource
            .index_document_revision
            .and_then(|revision| revision.checked_add(1))
            == Some(document.document_revision);
    let catalog_landed_after_one_repair = projection_matches
        && catalog_bound_to_current_ycr
        && request.source_resource.record_revision
            == context.expected_source_revision.saturating_add(2);
    let credential_owned = if source_is_published {
        catalog_bound_to_current_ycr || one_step_projection_repair_landed
    } else {
        credential_delta == 1 || (projection_matches && credential_delta == 2)
    };
    if (request.source_resource.record_revision
        == context.expected_source_revision.saturating_add(2)
        && !catalog_landed_after_one_repair)
        || !credential_owned
        || !stage1_direct_pair_receipts_match(
            request,
            document,
            one_step_projection_repair_landed || catalog_landed_after_one_repair,
        )?
    {
        return Err(commit_error(
            Stage1DirectPublicationCommitErrorKind::SourceChanged,
        ));
    }
    Ok(())
}

fn stage1_direct_pair_receipts_match(
    request: &Stage1DirectPublicationCommitRequest<'_>,
    document: &ResourceIndexDocument,
    allow_one_step_prior_ycr_receipt: bool,
) -> Result<bool, Stage1DirectPublicationCommitError> {
    let digest = document_sha256(document)?;
    Ok(request.claims.iter().all(|claim| {
        stage1_direct_pair_receipt_matches(
            &claim.pair,
            document.document_revision,
            &digest,
            request.source_resource.record_revision,
            allow_one_step_prior_ycr_receipt,
        )
    }))
}

fn stage1_direct_pair_receipt_matches(
    pair: &yichen_contracts::ResourceIndexPublicationPair,
    document_revision: u64,
    document_digest: &str,
    catalog_revision: u64,
    allow_one_step_prior_ycr_receipt: bool,
) -> bool {
    match pair.state {
        ResourceIndexPublicationPairState::Prepared => true,
        ResourceIndexPublicationPairState::YcrWritten
        | ResourceIndexPublicationPairState::DataWritten
        | ResourceIndexPublicationPairState::IndexWritten => {
            let current_receipt = pair.ycr_document_revision == Some(document_revision)
                && pair.ycr_document_digest.as_deref() == Some(document_digest);
            let prior_repair_receipt = allow_one_step_prior_ycr_receipt
                && pair
                    .ycr_document_revision
                    .and_then(|revision| revision.checked_add(1))
                    == Some(document_revision);
            let catalog_receipt_matches = match pair.state {
                ResourceIndexPublicationPairState::DataWritten
                | ResourceIndexPublicationPairState::IndexWritten => {
                    pair.catalog_revision == Some(catalog_revision)
                }
                _ => true,
            };
            (current_receipt || prior_repair_receipt) && catalog_receipt_matches
        }
        ResourceIndexPublicationPairState::Verified => false,
    }
}

fn stage1_direct_owned_pending_projection(
    source: &ResourceManagerResourceInfo,
    expected_source_revision: u64,
) -> bool {
    source.record_revision == expected_source_revision.saturating_add(1)
        && source.status
            == if source.indexed_at_unix_ms.is_some() {
                ResourceManagerIndexStatus::UpdatePending
            } else {
                ResourceManagerIndexStatus::Unindexed
            }
        && source.index_execution.next_retry_at_unix_ms.is_none()
        && source.index_execution.last_feedback_code.as_deref()
            == Some(RESOURCE_INDEX_REVIEW_PENDING_CODE)
}

fn stage1_direct_owned_published_projection(
    source: &ResourceManagerResourceInfo,
    expected_source_revision: u64,
) -> bool {
    matches!(
        source.record_revision.checked_sub(expected_source_revision),
        Some(1 | 2)
    ) && source.status == ResourceManagerIndexStatus::Indexed
        && source.source_issue.is_none()
        && source.index_execution.next_retry_at_unix_ms.is_none()
        && source.index_execution.last_feedback_code.as_deref()
            == Some("resource.stage1.direct_published")
        && source
            .index_execution
            .completed_stages
            .iter()
            .any(|stage| stage == "stage1")
        && source.is_latest == Some(true)
        && source.update_detected == Some(false)
}

fn new_document(
    request: &Stage1DirectPublicationCommitRequest<'_>,
    credential_revision: u64,
) -> ResourceIndexDocument {
    ResourceIndexDocument {
        schema_id: RESOURCE_INDEX_DOCUMENT_SCHEMA_ID.to_owned(),
        schema_version: RESOURCE_INDEX_DOCUMENT_SCHEMA_VERSION,
        document_revision: 1,
        source_snapshot: stage1_direct_source_snapshot(
            request.source_resource,
            credential_revision,
            request.now_unix_ms,
        ),
        package_script_facts: request.source_resource.script_facts.clone(),
        package_semantics: Default::default(),
        items: Vec::new(),
        artifact_refs: request.source_resource.artifact_refs.clone(),
        orphaned_artifacts: request.source_resource.orphaned_artifacts.clone(),
        published_sections: Vec::new(),
        index_stage: Default::default(),
        provenance: stage1_direct_document_provenance(
            &request.claims[0].pair.idempotency_key,
            request.now_unix_ms,
        ),
    }
}

fn refresh_stage1_direct_document_source(
    document: &mut ResourceIndexDocument,
    source: &ResourceManagerResourceInfo,
    run_id: &str,
    credential_revision: u64,
    now_unix_ms: u64,
) {
    document.source_snapshot =
        stage1_direct_source_snapshot(source, credential_revision, now_unix_ms);
    document
        .package_script_facts
        .clone_from(&source.script_facts);
    document.provenance = stage1_direct_document_provenance(run_id, now_unix_ms);
}

fn stage1_direct_source_snapshot(
    source: &ResourceManagerResourceInfo,
    credential_revision: u64,
    now_unix_ms: u64,
) -> ResourceIndexSourceSnapshot {
    ResourceIndexSourceSnapshot {
        package_name: source.package_name.clone(),
        credential_revision,
        folder_modified_at_unix_ms: source.script_facts.folder_modified_at_unix_ms,
        total_size_bytes: source.total_size_bytes,
        captured_at_unix_ms: now_unix_ms,
    }
}

fn stage1_direct_document_provenance(
    run_id: &str,
    now_unix_ms: u64,
) -> ResourceIndexDocumentProvenance {
    ResourceIndexDocumentProvenance {
        run_id: run_id.to_owned(),
        pipeline_id: "resource.stage1_direct.publication".to_owned(),
        pipeline_version: 1,
        script_producers: Vec::new(),
        semantic_producers: vec!["resource.stage1_direct.publication".to_owned()],
        committed_at_unix_ms: now_unix_ms,
    }
}

#[allow(clippy::too_many_arguments)]
fn project_catalog_resource(
    source: &ResourceManagerResourceInfo,
    package: &crate::ResourceCredentialPackage,
    stamp: &FileStamp,
    folder_modified_at_unix_ms: Option<u64>,
    document: &ResourceIndexDocument,
    target_record_revision: u64,
) -> Result<ResourceManagerResourceInfo, Stage1DirectPublicationCommitError> {
    let mut next = source.clone();
    if target_record_revision < source.record_revision {
        return Err(commit_error(
            Stage1DirectPublicationCommitErrorKind::SourceChanged,
        ));
    }
    next.record_revision = target_record_revision;
    next.credential_revision = package.credential.credential_revision;
    next.credential_updated_at_unix_ms = package.credential.updated_at_unix_ms;
    next.credential_modified_at_unix_ms = stamp.modified_at_unix_ms;
    next.credential_size_bytes = Some(stamp.size_bytes);
    next.llm_semantics = document.package_semantics.clone();
    next.category = next.llm_semantics.category;
    next.keywords = next.llm_semantics.keywords.clone();
    next.items = document.items.clone();
    next.user_metadata_by_item_id
        .retain(|item_id, _| next.items.iter().any(|item| item.item_id == *item_id));
    next.icon_descriptors_by_item_id
        .retain(|item_id, _| next.items.iter().any(|item| item.item_id == *item_id));
    next.information_preview_by_item_id =
        project_resource_stage2_information_previews(document, source.resource_id);
    next.stage2_admissions = project_resource_stage2_admissions(document, source.resource_id);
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
    next.indexed_at_unix_ms = Some(document.provenance.committed_at_unix_ms);
    next.script_facts = document.package_script_facts.clone();
    let adjusted_total = source
        .total_size_bytes
        .zip(source.credential_size_bytes)
        .map(|(total, old_credential)| {
            total
                .saturating_sub(old_credential)
                .saturating_add(stamp.size_bytes)
        })
        .or(source.total_size_bytes);
    next.total_size_bytes = adjusted_total;
    next.script_facts.total_size_bytes = adjusted_total;
    next.script_facts.folder_modified_at_unix_ms = folder_modified_at_unix_ms;
    next.script_facts.indexed_folder_modified_at_unix_ms = folder_modified_at_unix_ms;
    next.script_facts.observed_at_unix_ms = document.provenance.committed_at_unix_ms;
    next.status = ResourceManagerIndexStatus::Indexed;
    next.source_issue = None;
    next.index_execution.next_retry_at_unix_ms = None;
    next.index_execution.last_feedback_code = Some("resource.stage1.direct_published".to_owned());
    invalidate_downstream_completion(&mut next.index_execution.completed_stages);
    if !next
        .index_execution
        .completed_stages
        .iter()
        .any(|stage| stage == "stage1")
    {
        next.index_execution
            .completed_stages
            .push("stage1".to_owned());
    }
    next.is_latest = Some(true);
    next.update_detected = Some(false);
    next.validate()
        .map_err(|_| commit_error(Stage1DirectPublicationCommitErrorKind::DocumentInvalid))?;
    Ok(next)
}

fn stage1_direct_catalog_target_revision(
    source: &ResourceManagerResourceInfo,
    expected_source_revision: u64,
) -> Result<u64, Stage1DirectPublicationCommitError> {
    if stage1_direct_owned_pending_projection(source, expected_source_revision) {
        return Ok(source.record_revision);
    }
    source
        .record_revision
        .checked_add(1)
        .ok_or_else(|| commit_error(Stage1DirectPublicationCommitErrorKind::Overflow))
}

fn invalidate_downstream_completion(completed_stages: &mut Vec<String>) {
    completed_stages.retain(|stage| !matches!(stage.as_str(), "stage2" | "stage3"));
}

fn verify_source_fence(
    root: &Path,
    ignored: &[String],
    expected: &str,
) -> Result<(), Stage1DirectPublicationCommitError> {
    let snapshot = scan_resource_boundary_stage1_snapshot(root, Path::new("."), ignored)
        .map_err(|_| commit_error(Stage1DirectPublicationCommitErrorKind::SourceChanged))?;
    if snapshot.preview.source_fence_sha256 != expected {
        return Err(commit_error(
            Stage1DirectPublicationCommitErrorKind::SourceChanged,
        ));
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileStamp {
    modified_at_unix_ms: Option<u64>,
    size_bytes: u64,
}

fn file_stamp(path: &Path) -> Result<FileStamp, Stage1DirectPublicationCommitError> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|_| commit_error(Stage1DirectPublicationCommitErrorKind::CredentialUnavailable))?;
    if !metadata.is_file() || metadata.file_type().is_symlink() || metadata.len() == 0 {
        return Err(commit_error(
            Stage1DirectPublicationCommitErrorKind::CredentialUnavailable,
        ));
    }
    Ok(FileStamp {
        modified_at_unix_ms: modified_time(&metadata),
        size_bytes: metadata.len(),
    })
}

fn catalog_stamp_matches(source: &ResourceManagerResourceInfo, actual: &FileStamp) -> bool {
    source
        .credential_modified_at_unix_ms
        .is_none_or(|expected| Some(expected) == actual.modified_at_unix_ms)
        && source
            .credential_size_bytes
            .is_none_or(|expected| expected == actual.size_bytes)
}

fn directory_modified_time(path: &Path) -> Result<Option<u64>, Stage1DirectPublicationCommitError> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|_| commit_error(Stage1DirectPublicationCommitErrorKind::CredentialUnavailable))?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(commit_error(
            Stage1DirectPublicationCommitErrorKind::CredentialUnavailable,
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
) -> Result<String, Stage1DirectPublicationCommitError> {
    let bytes = encode_resource_index_document(document)
        .map_err(|_| commit_error(Stage1DirectPublicationCommitErrorKind::DocumentInvalid))?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

const fn commit_error(
    kind: Stage1DirectPublicationCommitErrorKind,
) -> Stage1DirectPublicationCommitError {
    Stage1DirectPublicationCommitError { kind }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use yichen_contracts::{
        RESOURCE_CREDENTIAL_SCHEMA_ID, RESOURCE_CREDENTIAL_SCHEMA_VERSION,
        RESOURCE_INDEX_DOCUMENT_SCHEMA_ID, RESOURCE_INDEX_DOCUMENT_SCHEMA_VERSION,
        RESOURCE_MANIFEST_FILE, ResourceBoundaryEntry, ResourceBoundaryEntryKind,
        ResourceBoundaryKind, ResourceBoundaryManifest, ResourceCredential, ResourceIndexDocument,
        ResourceIndexDocumentProvenance, ResourceIndexPublicationPair,
        ResourceIndexPublicationPairState, ResourceIndexSourceSnapshot,
        ResourceManagerFactCompleteness, ResourceManagerIndexExecution, ResourceManagerIndexStatus,
        ResourceManagerPackageScriptFacts, ResourceManagerResourceInfo,
    };

    use super::{
        FileStamp, invalidate_downstream_completion, project_catalog_resource,
        refresh_stage1_direct_document_source, stage1_direct_catalog_target_revision,
        stage1_direct_item_ids_are_projected, stage1_direct_owned_pending_projection,
        stage1_direct_owned_published_projection, stage1_direct_pair_receipt_matches,
    };
    use crate::storage::RESOURCE_INDEX_REVIEW_PENDING_CODE;

    fn source_resource() -> ResourceManagerResourceInfo {
        ResourceManagerResourceInfo {
            entry_id: "entry-1".to_owned(),
            resource_id: 1,
            record_revision: 2,
            package_name: "Package".to_owned(),
            absolute_folder_path: "C:\\Library\\Package".to_owned(),
            credential_absolute_path: "C:\\Library\\Package\\resource.ycr".to_owned(),
            credential_file_name: "resource.ycr".to_owned(),
            credential_revision: 1,
            credential_updated_at_unix_ms: 10,
            credential_modified_at_unix_ms: Some(11),
            credential_size_bytes: Some(12),
            status: ResourceManagerIndexStatus::Unindexed,
            source_issue: None,
            index_execution: ResourceManagerIndexExecution {
                last_feedback_code: Some(RESOURCE_INDEX_REVIEW_PENDING_CODE.to_owned()),
                ..ResourceManagerIndexExecution::default()
            },
            total_size_bytes: Some(100),
            is_latest: None,
            category: None,
            keywords: Vec::new(),
            item_count: 0,
            item_summary: Vec::new(),
            script_facts: ResourceManagerPackageScriptFacts {
                boundary_kind: ResourceBoundaryKind::Directory,
                primary_entry_ref: ".".to_owned(),
                folder_modified_at_unix_ms: Some(20),
                indexed_folder_modified_at_unix_ms: None,
                total_size_bytes: Some(100),
                observed_at_unix_ms: 21,
                extractor_id: "resource.boundary_index".to_owned(),
                extractor_version: "1".to_owned(),
                completeness: ResourceManagerFactCompleteness::Complete,
            },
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
        }
    }

    fn document(source: &ResourceManagerResourceInfo) -> ResourceIndexDocument {
        ResourceIndexDocument {
            schema_id: RESOURCE_INDEX_DOCUMENT_SCHEMA_ID.to_owned(),
            schema_version: RESOURCE_INDEX_DOCUMENT_SCHEMA_VERSION,
            document_revision: 4,
            source_snapshot: ResourceIndexSourceSnapshot {
                package_name: "Old package".to_owned(),
                credential_revision: 1,
                folder_modified_at_unix_ms: Some(1),
                total_size_bytes: Some(2),
                captured_at_unix_ms: 3,
            },
            package_script_facts: ResourceManagerPackageScriptFacts {
                total_size_bytes: Some(2),
                folder_modified_at_unix_ms: Some(1),
                observed_at_unix_ms: 3,
                ..source.script_facts.clone()
            },
            package_semantics: Default::default(),
            items: Vec::new(),
            artifact_refs: Vec::new(),
            orphaned_artifacts: Vec::new(),
            published_sections: Vec::new(),
            index_stage: Default::default(),
            provenance: ResourceIndexDocumentProvenance {
                run_id: "old-run".to_owned(),
                pipeline_id: "old.pipeline".to_owned(),
                pipeline_version: 9,
                script_producers: vec!["old.script".to_owned()],
                semantic_producers: vec!["old.semantic".to_owned()],
                committed_at_unix_ms: 3,
            },
        }
    }

    fn publication_pair() -> ResourceIndexPublicationPair {
        ResourceIndexPublicationPair {
            owner_id: "owner-1".to_owned(),
            record_id: "record-1".to_owned(),
            publication_revision: 1,
            resource_id: 1,
            item_id: "item-1".to_owned(),
            stage_id: "resource.stage1_direct".to_owned(),
            schema_manifest_sha256: "a".repeat(64),
            expected_source_revision: 1,
            canonical_content_sha256: "b".repeat(64),
            data_digest: None,
            index_digest: None,
            ycr_document_revision: None,
            ycr_document_digest: None,
            catalog_revision: None,
            state: ResourceIndexPublicationPairState::Prepared,
            idempotency_key: "stage1_publish_record_1".to_owned(),
            attempt_count: 1,
            last_error_code: None,
            created_at_unix_ms: 1,
            updated_at_unix_ms: 1,
        }
    }

    fn credential_package(credential_revision: u64) -> crate::ResourceCredentialPackage {
        crate::ResourceCredentialPackage {
            credential: ResourceCredential {
                schema_id: RESOURCE_CREDENTIAL_SCHEMA_ID.to_owned(),
                schema_version: RESOURCE_CREDENTIAL_SCHEMA_VERSION,
                resource_id: 1,
                credential_revision,
                created_at_unix_ms: 1,
                updated_at_unix_ms: 50,
                display_name: "Package".to_owned(),
                boundary_kind: ResourceBoundaryKind::Directory,
                primary_entry: ".".to_owned(),
                manifest_ref: RESOURCE_MANIFEST_FILE.to_owned(),
                extensions: BTreeMap::new(),
            },
            manifest: ResourceBoundaryManifest {
                schema_id: "yichen.resource_manifest".to_owned(),
                schema_version: RESOURCE_CREDENTIAL_SCHEMA_VERSION,
                resource_id: 1,
                credential_revision,
                container_relative_root: ".".to_owned(),
                primary_entry: ".".to_owned(),
                entries: vec![ResourceBoundaryEntry {
                    relative_ref: ".".to_owned(),
                    kind: ResourceBoundaryEntryKind::Directory,
                    media_type: None,
                    size_bytes: None,
                    modified_at_unix_ms: Some(40),
                }],
                include_rules: Vec::new(),
                exclude_rules: Vec::new(),
                associated_files: Vec::new(),
            },
            extension_metadata: BTreeMap::new(),
        }
    }

    #[test]
    fn publication_rejects_missing_formal_structure_before_credential_access() {
        let source = source_resource();
        let error = super::commit_stage1_direct_publication_session(
            super::Stage1DirectPublicationCommitRequest {
                credential_path: std::path::Path::new("Z:\\missing\\resource.ycr"),
                source_resource: &source,
                claims: &[],
                manifests: &[],
                now_unix_ms: 0,
            },
        )
        .expect_err("an empty formal item roster must block publication at the entrance");

        assert_eq!(
            error.kind(),
            super::Stage1DirectPublicationCommitErrorKind::StructureMissingBeforePublish
        );
        assert_eq!(
            error.code(),
            "resource.stage1.structure_missing_before_publish"
        );
    }

    #[test]
    fn pending_revision_is_owned_only_by_the_exact_review_pending_projection() {
        let mut source = source_resource();
        assert!(stage1_direct_owned_pending_projection(&source, 1));

        source.status = ResourceManagerIndexStatus::Indexed;
        assert!(!stage1_direct_owned_pending_projection(&source, 1));
        source.status = ResourceManagerIndexStatus::Unindexed;
        source.index_execution.last_feedback_code = Some("resource.stage2.changed".to_owned());
        assert!(!stage1_direct_owned_pending_projection(&source, 1));
        source.index_execution.last_feedback_code =
            Some(RESOURCE_INDEX_REVIEW_PENDING_CODE.to_owned());
        source.record_revision = 3;
        assert!(!stage1_direct_owned_pending_projection(&source, 1));
    }

    #[test]
    fn pending_revision_is_consumed_but_a_real_catalog_repair_advances_once() {
        let mut source = source_resource();
        assert_eq!(
            stage1_direct_catalog_target_revision(&source, 1).expect("pending reservation"),
            2
        );

        source.status = ResourceManagerIndexStatus::Indexed;
        source.indexed_at_unix_ms = Some(30);
        source.index_execution.last_feedback_code =
            Some("resource.stage1.direct_published".to_owned());
        source.index_execution.completed_stages = vec!["stage1".to_owned()];
        source.is_latest = Some(true);
        source.update_detected = Some(false);
        assert!(stage1_direct_owned_published_projection(&source, 1));
        assert_eq!(
            stage1_direct_catalog_target_revision(&source, 1).expect("one repair CAS"),
            3
        );

        source.record_revision = 3;
        assert!(stage1_direct_owned_published_projection(&source, 1));
        source.record_revision = 4;
        assert!(!stage1_direct_owned_published_projection(&source, 1));
    }

    #[test]
    fn source_fence_batch_new_stage1_publication_invalidates_downstream_completion() {
        let mut completed = vec![
            "stage1".to_owned(),
            "stage2".to_owned(),
            "stage3".to_owned(),
        ];
        invalidate_downstream_completion(&mut completed);
        assert_eq!(completed, vec!["stage1".to_owned()]);
    }

    #[test]
    fn mismatched_claim_cannot_pass_the_prewrite_projection_gate() {
        assert!(stage1_direct_item_ids_are_projected(
            ["item-b"],
            ["item-a", "item-b", "item-c"]
        ));
        assert!(!stage1_direct_item_ids_are_projected(
            ["item-stale"],
            ["item-a", "item-b"]
        ));
    }

    #[test]
    fn source_changed_reindex_replaces_snapshot_script_facts_and_provenance() {
        let mut source = source_resource();
        source.package_name = "New package".to_owned();
        source.total_size_bytes = Some(900);
        source.script_facts.folder_modified_at_unix_ms = Some(800);
        source.script_facts.total_size_bytes = Some(900);
        source.script_facts.observed_at_unix_ms = 700;
        source.script_facts.extractor_version = "2".to_owned();
        let mut document = document(&source);

        refresh_stage1_direct_document_source(
            &mut document,
            &source,
            "stage1_publish_new_record",
            9,
            1_000,
        );

        assert_eq!(document.source_snapshot.package_name, "New package");
        assert_eq!(document.source_snapshot.credential_revision, 9);
        assert_eq!(
            document.source_snapshot.folder_modified_at_unix_ms,
            Some(800)
        );
        assert_eq!(document.source_snapshot.total_size_bytes, Some(900));
        assert_eq!(document.source_snapshot.captured_at_unix_ms, 1_000);
        assert_eq!(document.package_script_facts, source.script_facts);
        assert_eq!(document.provenance.run_id, "stage1_publish_new_record");
        assert_eq!(
            document.provenance.pipeline_id,
            "resource.stage1_direct.publication"
        );
        assert_eq!(document.provenance.pipeline_version, 1);
        assert!(document.provenance.script_producers.is_empty());
        assert_eq!(
            document.provenance.semantic_producers,
            vec!["resource.stage1_direct.publication"]
        );
        assert_eq!(document.provenance.committed_at_unix_ms, 1_000);
    }

    #[test]
    fn ycr_and_catalog_crash_retries_project_one_stable_catalog_cas() {
        let source = source_resource();
        let package = credential_package(2);
        let stamp = FileStamp {
            modified_at_unix_ms: Some(40),
            size_bytes: 14,
        };
        let mut document = document(&source);
        refresh_stage1_direct_document_source(
            &mut document,
            &source,
            "stage1_publish_record_1",
            2,
            50,
        );

        let after_ycr = project_catalog_resource(
            &source,
            &package,
            &stamp,
            Some(41),
            &document,
            source.record_revision,
        )
        .expect("pending revision is consumed by the first catalog projection");
        let repeated_after_ycr = project_catalog_resource(
            &source,
            &package,
            &stamp,
            Some(41),
            &document,
            source.record_revision,
        )
        .expect("YCR-after crash retry must be deterministic");
        assert_eq!(repeated_after_ycr, after_ycr);
        assert_eq!(after_ycr.record_revision, source.record_revision);
        assert_eq!(after_ycr.indexed_at_unix_ms, Some(50));
        assert_eq!(after_ycr.script_facts.observed_at_unix_ms, 50);

        let repeated_after_catalog = project_catalog_resource(
            &after_ycr,
            &package,
            &stamp,
            Some(41),
            &document,
            after_ycr.record_revision,
        )
        .expect("catalog-after crash retry must reproduce the landed row exactly");
        assert_eq!(repeated_after_catalog, after_ycr);
    }

    #[test]
    fn crash_retry_pair_states_require_exact_ycr_and_catalog_receipts() {
        let digest = "c".repeat(64);
        let mut pair = publication_pair();
        assert!(stage1_direct_pair_receipt_matches(
            &pair, 5, &digest, 2, false
        ));

        pair.state = ResourceIndexPublicationPairState::YcrWritten;
        pair.ycr_document_revision = Some(5);
        pair.ycr_document_digest = Some(digest.clone());
        assert!(stage1_direct_pair_receipt_matches(
            &pair, 5, &digest, 2, false
        ));

        pair.state = ResourceIndexPublicationPairState::DataWritten;
        pair.catalog_revision = Some(2);
        assert!(stage1_direct_pair_receipt_matches(
            &pair, 5, &digest, 2, false
        ));
        pair.state = ResourceIndexPublicationPairState::IndexWritten;
        assert!(stage1_direct_pair_receipt_matches(
            &pair, 5, &digest, 2, false
        ));
        assert!(!stage1_direct_pair_receipt_matches(
            &pair,
            5,
            &"d".repeat(64),
            2,
            false
        ));
        assert!(!stage1_direct_pair_receipt_matches(
            &pair, 5, &digest, 3, false
        ));

        pair.state = ResourceIndexPublicationPairState::YcrWritten;
        pair.ycr_document_revision = Some(4);
        pair.ycr_document_digest = Some("e".repeat(64));
        assert!(!stage1_direct_pair_receipt_matches(
            &pair, 5, &digest, 2, false
        ));
        assert!(stage1_direct_pair_receipt_matches(
            &pair, 5, &digest, 2, true
        ));

        pair.state = ResourceIndexPublicationPairState::Verified;
        assert!(!stage1_direct_pair_receipt_matches(
            &pair, 5, &digest, 2, true
        ));
    }
}
