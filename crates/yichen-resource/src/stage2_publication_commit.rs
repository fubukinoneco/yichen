use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;
use sha2::{Digest, Sha256};
use yichen_contracts::{
    RESOURCE_INDEX_PUBLISHED_SECTION_SCHEMA_ID, RESOURCE_STAGE2_PUBLISHED_SECTION_SCHEMA_ID,
    ResourceIndexArtifactAvailability, ResourceIndexArtifactScope, ResourceIndexDocument,
    ResourceIndexPublishedSection, ResourceManagerIndexStatus, ResourceManagerResourceInfo,
    ResourceStage2AcceptedFieldStatus, ResourceStage2AcceptedReviewRecord,
    ResourceStage2InformationPublicationReceipt, ResourceStage2PublishedSection,
};

use crate::credential_authority::project_resource_stage2_information_previews;
use crate::index_artifacts::{
    ResourceIndexArtifactCandidate, embedded_artifact, validate_existing_artifact_extension,
};
use crate::index_document::rebind_resource_index_document_source;
use crate::stage2_publication::{
    Stage2PublicationArtifacts, validate_stage2_publication_artifacts,
};
use crate::temporary_index_commit::{
    ResourceIndexArtifactCommitPolicy, read_existing_index_document, stage_index_and_artifacts,
};
use crate::{
    CredentialFileLock, encode_resource_index_document, read_package, recover_backup,
    replace_package,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage2PublicationCommitErrorKind {
    InvalidRequest,
    SourceChanged,
    CredentialUnavailable,
    ExistingIndexInvalid,
    DocumentInvalid,
    WriteFailed,
    Overflow,
    Conflict,
}

impl Stage2PublicationCommitErrorKind {
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::InvalidRequest => "resource.stage2.publish.request_invalid",
            Self::SourceChanged => "resource.stage2.publish.source_changed",
            Self::CredentialUnavailable => "resource.stage2.publish.credential_unavailable",
            Self::ExistingIndexInvalid => "resource.stage2.publish.existing_index_invalid",
            Self::DocumentInvalid => "resource.stage2.publish.document_invalid",
            Self::WriteFailed => "resource.stage2.publish.write_failed",
            Self::Overflow => "resource.stage2.publish.overflow",
            Self::Conflict => "resource.stage2.publish.conflict",
        }
    }
}

#[derive(Debug)]
pub struct Stage2PublicationCommitError {
    kind: Stage2PublicationCommitErrorKind,
}

impl Stage2PublicationCommitError {
    #[must_use]
    pub const fn kind(&self) -> Stage2PublicationCommitErrorKind {
        self.kind
    }

    #[must_use]
    pub const fn code(&self) -> &'static str {
        self.kind.code()
    }
}

impl fmt::Display for Stage2PublicationCommitError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.code())
    }
}

impl std::error::Error for Stage2PublicationCommitError {}

fn commit_error(kind: Stage2PublicationCommitErrorKind) -> Stage2PublicationCommitError {
    Stage2PublicationCommitError { kind }
}

pub struct Stage2PublicationCommitRequest<'a> {
    pub credential_path: &'a Path,
    pub source_resource: &'a ResourceManagerResourceInfo,
    pub artifacts: &'a Stage2PublicationArtifacts,
    pub artifact_candidates: &'a [ResourceIndexArtifactCandidate],
    pub now_unix_ms: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Stage2PublicationCommitResult {
    pub credential_revision: u64,
    pub credential_updated_at_unix_ms: u64,
    pub credential_modified_at_unix_ms: Option<u64>,
    pub credential_size_bytes: u64,
    pub document_sha256: String,
    pub document: ResourceIndexDocument,
    pub catalog_resource: ResourceManagerResourceInfo,
    pub receipt: ResourceStage2InformationPublicationReceipt,
}

/// Appends one accepted Stage 2 section to the existing YCR and projects the
/// accepted fields plus the "stage2" completion marker into the unified
/// catalog resource. The caller is responsible for the catalog CAS after this
/// function returns, exactly like the Stage 1 publication flow.
pub fn commit_stage2_publication(
    request: Stage2PublicationCommitRequest<'_>,
) -> Result<Stage2PublicationCommitResult, Stage2PublicationCommitError> {
    let context = validate_request(&request)?;
    let _lock = CredentialFileLock::acquire(request.credential_path)
        .map_err(|_| commit_error(Stage2PublicationCommitErrorKind::CredentialUnavailable))?;
    recover_backup(request.credential_path)
        .map_err(|_| commit_error(Stage2PublicationCommitErrorKind::CredentialUnavailable))?;

    let source_stamp = file_stamp(request.credential_path)?;
    let mut package = read_package(request.credential_path)
        .map_err(|_| commit_error(Stage2PublicationCommitErrorKind::CredentialUnavailable))?;
    let existing = read_existing_index_document(&package)
        .map_err(|_| commit_error(Stage2PublicationCommitErrorKind::ExistingIndexInvalid))?
        .ok_or_else(|| commit_error(Stage2PublicationCommitErrorKind::ExistingIndexInvalid))?;

    let all_present =
        stage2_section_present(&existing.published_sections, &request.artifacts.section)
            && stage2_artifacts_present(&package, &existing, request.artifact_candidates);
    let document = if all_present {
        existing
    } else {
        let next_credential_revision = package
            .credential
            .credential_revision
            .checked_add(1)
            .ok_or_else(|| commit_error(Stage2PublicationCommitErrorKind::Overflow))?;
        if package.credential.credential_revision != request.source_resource.credential_revision
            || package.credential.updated_at_unix_ms
                != request.source_resource.credential_updated_at_unix_ms
            || !catalog_stamp_matches(request.source_resource, &source_stamp)
        {
            return Err(commit_error(
                Stage2PublicationCommitErrorKind::SourceChanged,
            ));
        }
        package.credential.credential_revision = next_credential_revision;
        package.credential.updated_at_unix_ms = request.artifacts.publishing.started_at_unix_ms;
        package.manifest.credential_revision = next_credential_revision;

        let mut document = rebind_resource_index_document_source(
            &existing,
            &request.source_resource.package_name,
            package.credential.resource_id,
            next_credential_revision,
        )
        .map_err(|_| commit_error(Stage2PublicationCommitErrorKind::DocumentInvalid))?;
        merge_stage2_published_section(
            &mut document.published_sections,
            &request.artifacts.section,
        )?;
        document
            .validate()
            .map_err(|_| commit_error(Stage2PublicationCommitErrorKind::DocumentInvalid))?;
        let artifact_policy = stage2_artifact_commit_policy(request.artifact_candidates)?;
        stage_index_and_artifacts(
            &mut package,
            &mut document,
            Some(&existing),
            request.artifact_candidates,
            &artifact_policy,
        )
        .map_err(|_| commit_error(Stage2PublicationCommitErrorKind::DocumentInvalid))?;
        if !stage2_artifacts_present(&package, &document, request.artifact_candidates) {
            return Err(commit_error(
                Stage2PublicationCommitErrorKind::DocumentInvalid,
            ));
        }
        if file_stamp(request.credential_path)? != source_stamp {
            return Err(commit_error(
                Stage2PublicationCommitErrorKind::SourceChanged,
            ));
        }
        replace_package(request.credential_path, &package)
            .map_err(|_| commit_error(Stage2PublicationCommitErrorKind::WriteFailed))?;
        document
    };

    document
        .validate()
        .map_err(|_| commit_error(Stage2PublicationCommitErrorKind::DocumentInvalid))?;
    let credential_stamp = file_stamp(request.credential_path)?;
    let document_sha256 = document_sha256(&document)?;
    let catalog_resource = project_catalog_resource(
        request.source_resource,
        &package,
        &credential_stamp,
        &document,
        &request.artifacts.section,
        &request.artifacts.catalog_patch.item_id,
        request.artifacts.publishing.started_at_unix_ms,
    )?;
    let receipt = ResourceStage2InformationPublicationReceipt {
        pending_id: context.pending_id,
        publication_id: context.publication_id,
        record_id: request.artifacts.section.data.key.record_id.clone(),
        publication_revision: request.artifacts.section.data.key.publication_revision,
        data_digest: request.artifacts.section.data.data_digest.clone(),
        index_digest: request.artifacts.section.index.index_digest.clone(),
        ycr_document_revision: document.document_revision,
        catalog_revision: catalog_resource.record_revision,
        completed_at_unix_ms: request.now_unix_ms,
    };
    Ok(Stage2PublicationCommitResult {
        credential_revision: package.credential.credential_revision,
        credential_updated_at_unix_ms: package.credential.updated_at_unix_ms,
        credential_modified_at_unix_ms: credential_stamp.modified_at_unix_ms,
        credential_size_bytes: credential_stamp.size_bytes,
        document_sha256,
        document,
        catalog_resource,
        receipt,
    })
}

struct PublicationContext {
    pending_id: String,
    publication_id: String,
}

fn validate_request(
    request: &Stage2PublicationCommitRequest<'_>,
) -> Result<PublicationContext, Stage2PublicationCommitError> {
    request
        .source_resource
        .validate()
        .map_err(|_| commit_error(Stage2PublicationCommitErrorKind::InvalidRequest))?;
    validate_stage2_publication_artifacts(request.artifacts)
        .map_err(|_| commit_error(Stage2PublicationCommitErrorKind::InvalidRequest))?;
    if request.now_unix_ms == 0
        || !request.credential_path.is_absolute()
        || request.source_resource.status != ResourceManagerIndexStatus::Indexed
        || request.artifacts.catalog_patch.expected_resource_revision
            != request.source_resource.record_revision
        || !request
            .source_resource
            .items
            .iter()
            .any(|item| item.item_id == request.artifacts.catalog_patch.item_id)
    {
        return Err(commit_error(
            Stage2PublicationCommitErrorKind::InvalidRequest,
        ));
    }
    if request.source_resource.resource_id != request.artifacts.catalog_patch.resource_id
        || request.source_resource.resource_id != request.artifacts.section.data.key.resource_id
    {
        return Err(commit_error(
            Stage2PublicationCommitErrorKind::InvalidRequest,
        ));
    }
    let current_artifact_prefix = format!(
        "stage2_artifact_{}_",
        request.artifacts.section.data.accepted.session_id
    );
    let accepted_refs = request
        .artifacts
        .section
        .data
        .accepted
        .fields
        .iter()
        .flat_map(|field| field.source_refs.iter())
        .filter(|reference| reference.starts_with(&current_artifact_prefix))
        .map(String::as_str)
        .collect::<std::collections::BTreeSet<_>>();
    let candidate_refs = request
        .artifact_candidates
        .iter()
        .map(|candidate| candidate.artifact_id.as_str())
        .collect::<std::collections::BTreeSet<_>>();
    if candidate_refs.len() != request.artifact_candidates.len()
        || accepted_refs.len() != candidate_refs.len()
        || accepted_refs
            .iter()
            .any(|reference| !candidate_refs.contains(reference))
        || request.artifact_candidates.iter().any(|candidate| {
            candidate.item_id.as_deref() != Some(request.artifacts.catalog_patch.item_id.as_str())
                || candidate.body.is_none()
        })
    {
        return Err(commit_error(
            Stage2PublicationCommitErrorKind::InvalidRequest,
        ));
    }
    Ok(PublicationContext {
        pending_id: request.artifacts.publishing.claim.pending_id.clone(),
        publication_id: request.artifacts.publishing.publication_id.clone(),
    })
}

fn stage2_artifact_commit_policy(
    candidates: &[ResourceIndexArtifactCandidate],
) -> Result<ResourceIndexArtifactCommitPolicy, Stage2PublicationCommitError> {
    if candidates.is_empty() {
        return Ok(ResourceIndexArtifactCommitPolicy::Preserve);
    }
    let mut scopes = candidates
        .iter()
        .map(|candidate| ResourceIndexArtifactScope {
            item_id: candidate.item_id.clone(),
            field_id: candidate.field_id.clone(),
        })
        .collect::<Vec<_>>();
    scopes.sort();
    scopes.dedup();
    if scopes.iter().any(|scope| scope.validate().is_err()) {
        return Err(commit_error(
            Stage2PublicationCommitErrorKind::InvalidRequest,
        ));
    }
    Ok(ResourceIndexArtifactCommitPolicy::ReplaceScopes(scopes))
}

fn stage2_artifacts_present(
    package: &crate::ResourceCredentialPackage,
    document: &ResourceIndexDocument,
    candidates: &[ResourceIndexArtifactCandidate],
) -> bool {
    candidates.iter().all(|candidate| {
        let Ok((expected, _)) = embedded_artifact(candidate) else {
            return false;
        };
        document
            .artifact_refs
            .iter()
            .find(|reference| reference.artifact_id == candidate.artifact_id)
            .is_some_and(|reference| {
                *reference == expected
                    && reference.availability == ResourceIndexArtifactAvailability::Embedded
                    && validate_existing_artifact_extension(package, reference).is_ok()
            })
    })
}

fn stage2_section_present(sections: &[Value], section: &ResourceStage2PublishedSection) -> bool {
    sections.iter().any(|raw| {
        published_section_schema_id(raw) == Some(RESOURCE_STAGE2_PUBLISHED_SECTION_SCHEMA_ID)
            && serde_json::from_value::<ResourceStage2PublishedSection>(raw.clone())
                .is_ok_and(|existing| existing == *section)
    })
}

fn published_section_schema_id(section: &Value) -> Option<&str> {
    section.get("schema_id").and_then(Value::as_str)
}

fn merge_stage2_published_section(
    sections: &mut Vec<Value>,
    section: &ResourceStage2PublishedSection,
) -> Result<(), Stage2PublicationCommitError> {
    section
        .validate()
        .map_err(|_| commit_error(Stage2PublicationCommitErrorKind::DocumentInvalid))?;
    let raw = serde_json::to_value(section)
        .map_err(|_| commit_error(Stage2PublicationCommitErrorKind::DocumentInvalid))?;
    for existing in sections.iter() {
        if published_section_schema_id(existing)
            != Some(RESOURCE_STAGE2_PUBLISHED_SECTION_SCHEMA_ID)
        {
            continue;
        }
        let Ok(existing) =
            serde_json::from_value::<ResourceStage2PublishedSection>(existing.clone())
        else {
            return Err(commit_error(
                Stage2PublicationCommitErrorKind::ExistingIndexInvalid,
            ));
        };
        if existing.data.key.record_id != section.data.key.record_id
            || existing.data.key.publication_revision != section.data.key.publication_revision
        {
            continue;
        }
        if existing == *section {
            return Ok(());
        }
        return Err(commit_error(Stage2PublicationCommitErrorKind::Conflict));
    }
    sections.push(raw);
    Ok(())
}

fn project_catalog_resource(
    source: &ResourceManagerResourceInfo,
    package: &crate::ResourceCredentialPackage,
    stamp: &FileStamp,
    document: &ResourceIndexDocument,
    current_section: &ResourceStage2PublishedSection,
    item_id: &str,
    now_unix_ms: u64,
) -> Result<ResourceManagerResourceInfo, Stage2PublicationCommitError> {
    current_section
        .validate()
        .map_err(|_| commit_error(Stage2PublicationCommitErrorKind::DocumentInvalid))?;
    if current_section.data.key.resource_id != source.resource_id
        || current_section.data.key.item_id != item_id
        || current_section.data.key.stage_id != crate::stage2::RESOURCE_STAGE2_PUBLICATION_STAGE_ID
    {
        return Err(commit_error(
            Stage2PublicationCommitErrorKind::InvalidRequest,
        ));
    }
    let (legacy_stage2_field_ids, stage2_stable_field_keys) =
        stage2_projection_keys(document, current_section, source.resource_id, item_id)?;
    let stage1_field_ids = stage1_projection_field_ids(document, source.resource_id, item_id);
    let accepted = &current_section.data.accepted;
    let mut next = source.clone();
    next.record_revision = next
        .record_revision
        .checked_add(1)
        .ok_or_else(|| commit_error(Stage2PublicationCommitErrorKind::Overflow))?;
    next.credential_revision = package.credential.credential_revision;
    next.credential_updated_at_unix_ms = package.credential.updated_at_unix_ms;
    next.credential_modified_at_unix_ms = stamp.modified_at_unix_ms;
    next.credential_size_bytes = Some(stamp.size_bytes);
    next.index_document_revision = Some(document.document_revision);
    next.indexed_at_unix_ms = Some(now_unix_ms);
    next.information_preview_by_item_id =
        project_resource_stage2_information_previews(document, source.resource_id);
    if let Some(item) = next.items.iter_mut().find(|item| item.item_id == item_id) {
        item.llm_semantics.tags = accepted_tags(accepted);
        let preserved_stage1_values = legacy_stage2_field_ids
            .intersection(&stage1_field_ids)
            .filter_map(|field_id| {
                item.llm_semantics
                    .pipeline_fields
                    .get(field_id)
                    .cloned()
                    .map(|value| (field_id.clone(), value))
            })
            .collect::<BTreeMap<_, _>>();
        for field_id in &legacy_stage2_field_ids {
            item.llm_semantics.pipeline_fields.remove(field_id);
        }
        for stable_field_key in &stage2_stable_field_keys {
            item.llm_semantics.pipeline_fields.remove(stable_field_key);
        }
        item.llm_semantics
            .pipeline_fields
            .extend(preserved_stage1_values);
        for field in &accepted.fields {
            if field.status != ResourceStage2AcceptedFieldStatus::Accepted {
                continue;
            }
            let indexed = current_section
                .index
                .fields
                .iter()
                .find(|indexed| indexed.field_id == field.field_id)
                .ok_or_else(|| commit_error(Stage2PublicationCommitErrorKind::DocumentInvalid))?;
            item.llm_semantics.pipeline_fields.insert(
                indexed.stable_field_key.clone(),
                serde_json::json!({
                    "classification_id": accepted.classification_id,
                    "status": "accepted",
                    "values": field.values,
                    "source_refs": field.source_refs,
                    "decision_reason": field.decision_reason,
                }),
            );
        }
        let mut all_tags = next
            .items
            .iter()
            .flat_map(|item| item.llm_semantics.tags.iter().cloned())
            .collect::<Vec<_>>();
        all_tags.sort();
        all_tags.dedup();
        next.llm_semantics.tags = all_tags;
    } else {
        return Err(commit_error(
            Stage2PublicationCommitErrorKind::InvalidRequest,
        ));
    }
    next.validate()
        .map_err(|_| commit_error(Stage2PublicationCommitErrorKind::DocumentInvalid))?;
    Ok(next)
}

fn stage2_projection_keys(
    document: &ResourceIndexDocument,
    current_section: &ResourceStage2PublishedSection,
    resource_id: u64,
    item_id: &str,
) -> Result<(BTreeSet<String>, BTreeSet<String>), Stage2PublicationCommitError> {
    let mut legacy_field_ids = BTreeSet::new();
    let mut stable_field_keys = BTreeSet::new();
    let mut collect = |section: &ResourceStage2PublishedSection| {
        if section.data.key.resource_id != resource_id || section.data.key.item_id != item_id {
            return;
        }
        legacy_field_ids.extend(
            section
                .data
                .accepted
                .fields
                .iter()
                .map(|field| field.field_id.clone()),
        );
        stable_field_keys.extend(
            section
                .index
                .fields
                .iter()
                .map(|field| field.stable_field_key.clone()),
        );
    };
    collect(current_section);
    for raw in &document.published_sections {
        if published_section_schema_id(raw) != Some(RESOURCE_STAGE2_PUBLISHED_SECTION_SCHEMA_ID) {
            continue;
        }
        let section = serde_json::from_value::<ResourceStage2PublishedSection>(raw.clone())
            .map_err(|_| commit_error(Stage2PublicationCommitErrorKind::ExistingIndexInvalid))?;
        section
            .validate()
            .map_err(|_| commit_error(Stage2PublicationCommitErrorKind::ExistingIndexInvalid))?;
        if section.data.key.stage_id != crate::stage2::RESOURCE_STAGE2_PUBLICATION_STAGE_ID {
            return Err(commit_error(
                Stage2PublicationCommitErrorKind::ExistingIndexInvalid,
            ));
        }
        collect(&section);
    }
    Ok((legacy_field_ids, stable_field_keys))
}

fn stage1_projection_field_ids(
    document: &ResourceIndexDocument,
    resource_id: u64,
    item_id: &str,
) -> BTreeSet<String> {
    document
        .published_sections
        .iter()
        .filter(|raw| {
            published_section_schema_id(raw) == Some(RESOURCE_INDEX_PUBLISHED_SECTION_SCHEMA_ID)
        })
        .filter_map(|raw| serde_json::from_value::<ResourceIndexPublishedSection>(raw.clone()).ok())
        .filter(|section| {
            section.validate().is_ok()
                && section.data.key.resource_id == resource_id
                && section.data.key.item_id == item_id
                && section.data.key.stage_id == crate::stage2::RESOURCE_STAGE1_PUBLICATION_STAGE_ID
        })
        .flat_map(|section| {
            section
                .data
                .accepted
                .fields
                .into_iter()
                .map(|field| field.field_id)
        })
        .collect()
}

fn accepted_tags(accepted: &ResourceStage2AcceptedReviewRecord) -> Vec<String> {
    let mut tags = accepted
        .fields
        .iter()
        .filter(|field| {
            field.status == ResourceStage2AcceptedFieldStatus::Accepted && field.field_id == "tags"
        })
        .flat_map(|field| {
            field
                .values
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
        })
        .collect::<Vec<_>>();
    tags.sort();
    tags.dedup();
    tags
}

fn document_sha256(
    document: &ResourceIndexDocument,
) -> Result<String, Stage2PublicationCommitError> {
    let bytes = encode_resource_index_document(document)
        .map_err(|_| commit_error(Stage2PublicationCommitErrorKind::DocumentInvalid))?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileStamp {
    modified_at_unix_ms: Option<u64>,
    size_bytes: u64,
}

fn file_stamp(path: &Path) -> Result<FileStamp, Stage2PublicationCommitError> {
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|_| commit_error(Stage2PublicationCommitErrorKind::CredentialUnavailable))?;
    if !metadata.is_file() || metadata.file_type().is_symlink() || metadata.len() == 0 {
        return Err(commit_error(
            Stage2PublicationCommitErrorKind::CredentialUnavailable,
        ));
    }
    Ok(FileStamp {
        modified_at_unix_ms: metadata
            .modified()
            .ok()
            .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
            .map(|duration| duration.as_millis().min(u128::from(u64::MAX)) as u64),
        size_bytes: metadata.len(),
    })
}

fn catalog_stamp_matches(source: &ResourceManagerResourceInfo, actual: &FileStamp) -> bool {
    source.credential_size_bytes == Some(actual.size_bytes)
        && (source.credential_modified_at_unix_ms.is_none()
            || source.credential_modified_at_unix_ms == actual.modified_at_unix_ms)
}

#[allow(dead_code)]
fn current_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(1)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use serde_json::json;
    use yichen_contracts::{
        RESOURCE_INDEX_DOCUMENT_SCHEMA_ID, RESOURCE_INDEX_DOCUMENT_SCHEMA_VERSION,
        RESOURCE_INDEX_PUBLISHED_SECTION_SCHEMA_ID,
        RESOURCE_INDEX_PUBLISHED_SECTION_SCHEMA_VERSION,
        RESOURCE_STAGE1_REVIEW_PROJECTION_SCHEMA_ID,
        RESOURCE_STAGE1_REVIEW_PROJECTION_SCHEMA_VERSION, RESOURCE_STAGE2_SCHEMA_ID,
        RESOURCE_STAGE2_SCHEMA_VERSION, ResourceBoundaryEntryKind, ResourceBoundaryKind,
        ResourceIndexArtifactKind, ResourceIndexArtifactOrigin, ResourceIndexDocument,
        ResourceIndexDocumentProvenance, ResourceIndexPublicationPairState,
        ResourceIndexPublishedDataRecord, ResourceIndexPublishedFieldIndex,
        ResourceIndexPublishedIndexRecord, ResourceIndexPublishedRecordKey,
        ResourceIndexPublishedSection, ResourceIndexSchemaManifest, ResourceIndexSourceLocator,
        ResourceIndexSourceSnapshot, ResourceManagerFactCompleteness, ResourceManagerIndexStatus,
        ResourceManagerItemScriptFacts, ResourceManagerPackageScriptFacts,
        ResourceManagerResourceInfo, ResourceManagerResourceItem, ResourceManagerSourceRef,
        ResourceStage1AcceptedField, ResourceStage1AcceptedFieldStatus,
        ResourceStage1AcceptedReviewRecord, ResourceStage1BoundaryState,
        ResourceStage1PendingResource, ResourceStage1PendingResourceRelation,
        ResourceStage1PendingResourceTargetKind, ResourceStage1PendingResourceVersionState,
        ResourceStage2AcceptedField, ResourceStage2AcceptedFieldStatus,
        ResourceStage2AcceptedReviewRecord, ResourceStage2Stage1SourceRef,
        resource_index_classification_catalog_sha256, resource_index_field_catalog_sha256,
        resource_index_published_data_digest, resource_index_published_field_sha256,
        resource_index_published_index_digest, resource_index_schema_manifest_sha256,
        resource_index_stable_field_key, resource_stage1_accepted_canonical_content_sha256,
        resource_stage2_accepted_canonical_content_sha256, resource_stage2_source_digest,
    };

    use crate::manager::directory_root_package;
    use crate::stage2::{
        RESOURCE_STAGE1_PUBLICATION_STAGE_ID, RESOURCE_STAGE2_PUBLICATION_STAGE_ID,
        resolve_stage2_pipeline, seed_stage2_catalogs,
    };
    use crate::stage2_publication::{
        BuildStage2PublicationRequest, Stage2PublicationPairReceipt,
        advance_stage2_publication_pair, build_stage2_publication,
    };
    use crate::temporary_index_commit::{
        ResourceIndexArtifactCommitPolicy, stage_index_and_artifacts,
    };
    use crate::{read_index_artifact, write_new_package};

    use super::*;

    fn digest(seed: &[u8]) -> String {
        format!("{:x}", Sha256::digest(seed))
    }

    fn stage1_pending_resource_sha256(value: &ResourceStage1PendingResource) -> String {
        let mut hashable = value.clone();
        hashable.row_sha256.clear();
        digest(&serde_json::to_vec(&hashable).expect("Stage 1 boundary serializes"))
    }

    fn valid_stage1_section() -> ResourceIndexPublishedSection {
        valid_stage1_section_with_field_id(None)
    }

    fn valid_stage1_section_with_field_id(field_id: Option<&str>) -> ResourceIndexPublishedSection {
        let fixture = crate::stage1_direct::test_fixtures::session(
            yichen_contracts::ResourceStage1SessionStage::Review,
        );
        let mut field_contract = fixture.field_catalog[0].clone();
        if let Some(field_id) = field_id {
            field_contract.field_id = field_id.to_owned();
        }
        let classification = fixture.classification_definitions[0].clone();
        let mut manifest = ResourceIndexSchemaManifest {
            schema_manifest_sha256: String::new(),
            stage_id: RESOURCE_STAGE1_PUBLICATION_STAGE_ID.to_owned(),
            schema_id: RESOURCE_STAGE1_REVIEW_PROJECTION_SCHEMA_ID.to_owned(),
            schema_version: u64::from(RESOURCE_STAGE1_REVIEW_PROJECTION_SCHEMA_VERSION),
            field_definitions: vec![field_contract.clone()],
            classification_definitions: vec![classification.clone()],
            created_at_unix_ms: 1,
        };
        manifest.schema_manifest_sha256 =
            resource_index_schema_manifest_sha256(&manifest).expect("Stage 1 manifest hashes");

        let mut boundary = ResourceStage1PendingResource {
            session_id: "stage1-session-1".to_owned(),
            generation: 1,
            candidate_id: "resource-item-document".to_owned(),
            draft_revision: 1,
            version_state: ResourceStage1PendingResourceVersionState::Confirmed,
            target_kind: ResourceStage1PendingResourceTargetKind::Item,
            parent_candidate_id: Some("package-root".to_owned()),
            mechanical_label: "Document".to_owned(),
            relation: ResourceStage1PendingResourceRelation::Primary,
            containing_group: None,
            source_node_refs: vec!["node-document".to_owned()],
            component_refs: Vec::new(),
            attachment_refs: Vec::new(),
            excluded_refs: Vec::new(),
            snapshot_selectors: Vec::new(),
            boundary_state: ResourceStage1BoundaryState::Ready,
            boundary_note: None,
            source_fence_sha256: digest(b"stage1-source-fence"),
            schema_id: "resource.stage1.pending".to_owned(),
            schema_version: 1,
            writer_run_id: "stage1-run-1".to_owned(),
            writer_revision: 1,
            row_sha256: String::new(),
        };
        boundary.row_sha256 = stage1_pending_resource_sha256(&boundary);

        let accepted_field = ResourceStage1AcceptedField {
            field_id: field_contract.field_id.clone(),
            status: ResourceStage1AcceptedFieldStatus::NotAvailable,
            value: None,
            provenance: Vec::new(),
            human_decision_ref: None,
        };
        let mut accepted = ResourceStage1AcceptedReviewRecord {
            record_id: "stage1-record-1".to_owned(),
            session_id: "stage1-session-1".to_owned(),
            generation: 1,
            resource_id: 1,
            item_id: "resource-item-document".to_owned(),
            stage_id: RESOURCE_STAGE1_PUBLICATION_STAGE_ID.to_owned(),
            publication_revision: 1,
            source_draft_revision: 1,
            expected_source_revision: 1,
            source_fence_sha256: boundary.source_fence_sha256.clone(),
            automatic_payload_sha256: digest(b"stage1-automatic-payload"),
            schema_manifest_sha256: manifest.schema_manifest_sha256.clone(),
            canonical_content_sha256: String::new(),
            boundary,
            identity: json!({"original_name": "Document", "author": "Author"}),
            identity_provenance: Vec::new(),
            identity_human_decision_ref: None,
            classification_id: classification.classification_id,
            classification_provenance: Vec::new(),
            classification_human_decision_ref: None,
            fields: vec![accepted_field.clone()],
            reviewed_at_unix_ms: 10,
        };
        accepted.canonical_content_sha256 =
            resource_stage1_accepted_canonical_content_sha256(&accepted)
                .expect("Stage 1 accepted record hashes");
        let key = ResourceIndexPublishedRecordKey {
            record_id: accepted.record_id.clone(),
            resource_id: accepted.resource_id,
            item_id: accepted.item_id.clone(),
            stage_id: accepted.stage_id.clone(),
            schema_id: manifest.schema_id.clone(),
            schema_version: manifest.schema_version,
            publication_revision: accepted.publication_revision,
            source_digest: accepted.source_fence_sha256.clone(),
            canonical_content_sha256: accepted.canonical_content_sha256.clone(),
            field_catalog_sha256: resource_index_field_catalog_sha256(&manifest)
                .expect("Stage 1 field catalog hashes"),
            classification_catalog_sha256: resource_index_classification_catalog_sha256(&manifest)
                .expect("Stage 1 classification catalog hashes"),
            schema_manifest_sha256: manifest.schema_manifest_sha256.clone(),
        };
        let mut data = ResourceIndexPublishedDataRecord {
            key: key.clone(),
            data_revision: 1,
            accepted: accepted.clone(),
            representative_image_ref: None,
            source_locators: vec![ResourceIndexSourceLocator {
                relative_ref: "document.pdf".to_owned(),
                kind: ResourceBoundaryEntryKind::File,
                size_bytes: Some(1),
                modified_at_unix_ms: None,
            }],
            data_digest: String::new(),
        };
        data.data_digest =
            resource_index_published_data_digest(&data).expect("Stage 1 data hashes");
        let indexed_field = ResourceIndexPublishedFieldIndex {
            stable_field_key: resource_index_stable_field_key(
                &key.stage_id,
                &key.schema_id,
                &accepted_field.field_id,
            ),
            field_id: accepted_field.field_id.clone(),
            projection: field_contract.index_projection,
            data_field_sha256: resource_index_published_field_sha256(&accepted_field)
                .expect("Stage 1 field hashes"),
            searchable_value: None,
        };
        let mut index = ResourceIndexPublishedIndexRecord {
            key,
            index_revision: 1,
            data_digest: data.data_digest.clone(),
            identity: accepted.identity,
            classification_id: accepted.classification_id,
            fields: vec![indexed_field],
            index_digest: String::new(),
        };
        index.index_digest =
            resource_index_published_index_digest(&index).expect("Stage 1 index hashes");
        let section = ResourceIndexPublishedSection {
            schema_id: RESOURCE_INDEX_PUBLISHED_SECTION_SCHEMA_ID.to_owned(),
            schema_version: RESOURCE_INDEX_PUBLISHED_SECTION_SCHEMA_VERSION,
            manifest,
            data,
            index,
        };
        section.validate().expect("Stage 1 section validates");
        section
    }

    #[test]
    fn source_fence_batch_single_stage2_commit_does_not_complete_resource() {
        let outer = std::env::temp_dir().join(format!(
            "yichen-stage2-commit-{}-{}",
            std::process::id(),
            current_unix_ms()
        ));
        fs::create_dir_all(outer.join("Package")).expect("package folder");
        let credential_path = outer.join("Package").join("resource.ycr");

        let mut package = directory_root_package(1, "Package".to_owned(), 10);
        let mut document = minimal_document();
        let stage1_raw = serde_json::to_value(valid_stage1_section()).expect("Stage 1 serializes");
        let future_raw = json!({
            "schema_id": "yichen.resource.index.published.future",
            "schema_version": 1,
            "payload": {"preserve": true}
        });
        document.published_sections = vec![stage1_raw.clone(), future_raw.clone()];
        stage_index_and_artifacts(
            &mut package,
            &mut document,
            None,
            &[],
            &ResourceIndexArtifactCommitPolicy::Preserve,
        )
        .expect("stage index");
        write_new_package(&credential_path, &package).expect("write fixture YCR");

        let stamp = file_stamp(&credential_path).expect("credential stamp");
        let source = source_resource(&outer, &credential_path, stamp);
        let artifacts = stage2_artifacts(&source);
        let committed = commit_stage2_publication(Stage2PublicationCommitRequest {
            credential_path: &credential_path,
            source_resource: &source,
            artifacts: &artifacts,
            artifact_candidates: &[],
            now_unix_ms: 20,
        })
        .expect("stage2 commit");

        assert!(
            !committed
                .catalog_resource
                .index_execution
                .completed_stages
                .contains(&"stage2".to_owned())
        );
        assert_eq!(committed.document.document_revision, 2);
        assert_eq!(committed.receipt.ycr_document_revision, 2);
        assert_eq!(committed.document.published_sections[0], stage1_raw);
        assert_eq!(committed.document.published_sections[1], future_raw);
        assert!(committed.document.published_sections.iter().any(|raw| {
            raw.get("schema_id").and_then(Value::as_str)
                == Some("yichen.resource.index.published.stage2")
        }));
        let item = committed
            .catalog_resource
            .items
            .iter()
            .find(|item| item.item_id == "resource-item-document")
            .expect("published item");
        assert!(item.llm_semantics.tags.contains(&"音乐".to_owned()));
        let tags_key = artifacts
            .section
            .index
            .fields
            .iter()
            .find(|field| field.field_id == "tags")
            .expect("tags index field")
            .stable_field_key
            .as_str();
        assert!(item.llm_semantics.pipeline_fields.contains_key(tags_key));
        assert!(!item.llm_semantics.pipeline_fields.contains_key("tags"));

        let second = commit_stage2_publication(Stage2PublicationCommitRequest {
            credential_path: &credential_path,
            source_resource: &source,
            artifacts: &artifacts,
            artifact_candidates: &[],
            now_unix_ms: 200,
        })
        .expect("idempotent second commit");
        assert_eq!(second.document.document_revision, 2);
        assert_eq!(second.catalog_resource, committed.catalog_resource);
        assert_eq!(
            second.credential_updated_at_unix_ms,
            artifacts.publishing.started_at_unix_ms
        );
        assert_eq!(second.receipt.completed_at_unix_ms, 200);

        fs::remove_dir_all(outer).expect("cleanup");
    }

    #[test]
    fn stage2_merge_is_idempotent_and_conflicts_only_with_the_same_stage2_identity() {
        let source = source_resource(
            Path::new("C:\\stage2-merge-test"),
            Path::new("C:\\stage2-merge-test\\resource.ycr"),
            FileStamp {
                modified_at_unix_ms: Some(1),
                size_bytes: 1,
            },
        );
        let section = stage2_artifacts(&source).section;
        let stage1_raw = serde_json::to_value(valid_stage1_section()).expect("Stage 1 serializes");
        let future_raw = json!({
            "schema_id": "yichen.resource.index.published.future",
            "schema_version": 1,
            "payload": {"preserve": true}
        });
        let mut sections = vec![stage1_raw.clone(), future_raw.clone()];

        merge_stage2_published_section(&mut sections, &section).expect("append Stage 2");
        assert_eq!(sections[0], stage1_raw);
        assert_eq!(sections[1], future_raw);
        let appended = sections.clone();
        merge_stage2_published_section(&mut sections, &section).expect("idempotent Stage 2");
        assert_eq!(sections, appended);

        let conflict =
            stage2_artifacts_with_source_ref(&source, "https://example.com/different-review")
                .section;
        let error = merge_stage2_published_section(&mut sections, &conflict)
            .expect_err("same Stage 2 identity with different content conflicts");
        assert_eq!(error.kind(), Stage2PublicationCommitErrorKind::Conflict);
        assert_eq!(sections, appended);
    }

    #[test]
    fn malformed_stage2_section_is_rejected_without_parsing_other_stage_sections() {
        let source = source_resource(
            Path::new("C:\\stage2-malformed-test"),
            Path::new("C:\\stage2-malformed-test\\resource.ycr"),
            FileStamp {
                modified_at_unix_ms: Some(1),
                size_bytes: 1,
            },
        );
        let section = stage2_artifacts(&source).section;
        let mut sections = vec![
            serde_json::to_value(valid_stage1_section()).expect("Stage 1 serializes"),
            json!({
                "schema_id": RESOURCE_STAGE2_PUBLISHED_SECTION_SCHEMA_ID,
                "schema_version": 1
            }),
        ];
        let before = sections.clone();

        let error = merge_stage2_published_section(&mut sections, &section)
            .expect_err("malformed Stage 2 is an invalid existing index");
        assert_eq!(
            error.kind(),
            Stage2PublicationCommitErrorKind::ExistingIndexInvalid
        );
        assert_eq!(sections, before);
    }

    #[test]
    fn catalog_projection_replaces_only_the_current_stage2_field_set() {
        let mut source = source_resource(
            Path::new("C:\\stage2-projection-test"),
            Path::new("C:\\stage2-projection-test\\resource.ycr"),
            FileStamp {
                modified_at_unix_ms: Some(1),
                size_bytes: 1,
            },
        );
        let artifacts = stage2_artifacts(&source);
        let not_applicable_field = artifacts
            .section
            .data
            .accepted
            .fields
            .iter()
            .find(|field| field.status == ResourceStage2AcceptedFieldStatus::NotApplicable)
            .expect("fixture includes a not-applicable Stage 2 field")
            .field_id
            .clone();
        let not_applicable_stable_key = artifacts
            .section
            .index
            .fields
            .iter()
            .find(|field| field.field_id == not_applicable_field)
            .expect("not-applicable index field")
            .stable_field_key
            .clone();
        let stage1_field_id = "stage1_identity_original_name";
        assert!(
            !artifacts
                .section
                .data
                .accepted
                .fields
                .iter()
                .any(|field| field.field_id == stage1_field_id)
        );
        let item = source.items.first_mut().expect("fixture item");
        item.llm_semantics.pipeline_fields.insert(
            not_applicable_field.clone(),
            json!({"status": "accepted", "values": ["stale Stage 2 value"]}),
        );
        item.llm_semantics.pipeline_fields.insert(
            not_applicable_stable_key.clone(),
            json!({"status": "accepted", "values": ["stale stable Stage 2 value"]}),
        );
        let stage1_value = json!({"status": "accepted", "values": ["Document"]});
        item.llm_semantics
            .pipeline_fields
            .insert(stage1_field_id.to_owned(), stage1_value.clone());
        let same_named_stage1_value = json!({"status": "value", "value": ["Stage 1 tag"]});
        item.llm_semantics
            .pipeline_fields
            .insert("tags".to_owned(), same_named_stage1_value.clone());
        let future_field_id = "future_stage_field";
        let future_value = json!({"owner": "future-stage", "value": 7});
        item.llm_semantics
            .pipeline_fields
            .insert(future_field_id.to_owned(), future_value.clone());

        let package = directory_root_package(1, "Package".to_owned(), 10);
        let mut document = minimal_document();
        document.published_sections = vec![
            serde_json::to_value(valid_stage1_section_with_field_id(Some("tags")))
                .expect("same-named Stage 1 section serializes"),
            serde_json::to_value(&artifacts.section).expect("Stage 2 section serializes"),
        ];
        let projected = project_catalog_resource(
            &source,
            &package,
            &FileStamp {
                modified_at_unix_ms: Some(1),
                size_bytes: 1,
            },
            &document,
            &artifacts.section,
            &artifacts.catalog_patch.item_id,
            20,
        )
        .expect("catalog projection");
        let projected_item = projected.items.first().expect("projected item");

        assert!(
            !projected_item
                .llm_semantics
                .pipeline_fields
                .contains_key(&not_applicable_field),
            "a current Stage 2 NotApplicable field must remove its old projection"
        );
        assert!(
            !projected_item
                .llm_semantics
                .pipeline_fields
                .contains_key(&not_applicable_stable_key),
            "a historical Stage 2 stable field key must be cleared"
        );
        assert_eq!(
            projected_item
                .llm_semantics
                .pipeline_fields
                .get(stage1_field_id),
            Some(&stage1_value),
            "Stage 1-owned fields outside the current Stage 2 record stay untouched"
        );
        assert!(
            projected_item.llm_semantics.pipeline_fields.contains_key(
                &artifacts
                    .section
                    .index
                    .fields
                    .iter()
                    .find(|field| field.field_id == "tags")
                    .expect("tags index field")
                    .stable_field_key
            ),
            "the accepted Stage 2 field is projected after the old field set is cleared"
        );
        assert_eq!(
            projected_item.llm_semantics.pipeline_fields.get("tags"),
            Some(&same_named_stage1_value),
            "a same-named Stage 1 field stays at its existing owner key while Stage 2 uses its stable key"
        );
        assert_eq!(
            projected_item
                .llm_semantics
                .pipeline_fields
                .get(future_field_id),
            Some(&future_value),
            "an unknown stage-owned key outside the Stage 2 history stays untouched"
        );
    }

    #[test]
    fn stage2_publication_promotes_referenced_artifacts_in_the_same_ycr_commit() {
        let outer = std::env::temp_dir().join(format!(
            "yichen-stage2-artifact-{}-{}",
            std::process::id(),
            current_unix_ms()
        ));
        fs::create_dir_all(outer.join("Package")).expect("package folder");
        let credential_path = outer.join("Package").join("resource.ycr");
        let mut package = directory_root_package(1, "Package".to_owned(), 10);
        let mut document = minimal_document();
        stage_index_and_artifacts(
            &mut package,
            &mut document,
            None,
            &[],
            &ResourceIndexArtifactCommitPolicy::Preserve,
        )
        .expect("stage index");
        write_new_package(&credential_path, &package).expect("write fixture YCR");

        let stamp = file_stamp(&credential_path).expect("credential stamp");
        let source = source_resource(&outer, &credential_path, stamp);
        let artifact_id = "stage2_artifact_session-1_7";
        let artifacts = stage2_artifacts_with_source_ref(&source, artifact_id);
        let candidates = [ResourceIndexArtifactCandidate {
            artifact_id: artifact_id.to_owned(),
            item_id: Some("resource-item-document".to_owned()),
            field_id: "resource.index.stage2.session-1".to_owned(),
            kind: ResourceIndexArtifactKind::LongFormText,
            origin: ResourceIndexArtifactOrigin::ModelGenerated,
            title: "Stage 2 evidence".to_owned(),
            lead: "Evidence retained with the accepted field.".to_owned(),
            summary: "Managed Stage 2 evidence".to_owned(),
            source_urls: Vec::new(),
            body: Some("durable artifact body".to_owned()),
        }];
        let committed = commit_stage2_publication(Stage2PublicationCommitRequest {
            credential_path: &credential_path,
            source_resource: &source,
            artifacts: &artifacts,
            artifact_candidates: &candidates,
            now_unix_ms: 20,
        })
        .expect("commit section and artifact together");
        assert_eq!(committed.document.document_revision, 2);
        let artifact = read_index_artifact(&credential_path, artifact_id)
            .expect("formal artifact reader resolves the promoted reference");
        assert_eq!(artifact.body, "durable artifact body");

        let second = commit_stage2_publication(Stage2PublicationCommitRequest {
            credential_path: &credential_path,
            source_resource: &source,
            artifacts: &artifacts,
            artifact_candidates: &candidates,
            now_unix_ms: 30,
        })
        .expect("artifact commit is idempotent");
        assert_eq!(second.document.document_revision, 2);
        assert_eq!(
            second.document.artifact_refs,
            committed.document.artifact_refs
        );

        fs::remove_dir_all(outer).expect("cleanup");
    }

    #[test]
    fn stage2_pair_advances_only_through_durable_write_receipts() {
        let source = source_resource(
            Path::new("C:\\stage2-pair-test"),
            Path::new("C:\\stage2-pair-test\\resource.ycr"),
            FileStamp {
                modified_at_unix_ms: Some(1),
                size_bytes: 1,
            },
        );
        let artifacts = stage2_artifacts(&source);
        let pair = advance_stage2_publication_pair(
            &artifacts.pair,
            &artifacts,
            Stage2PublicationPairReceipt::YcrWritten {
                document_revision: 2,
                document_digest: "d".repeat(64),
            },
            16,
        )
        .expect("record YCR receipt");
        let pair = advance_stage2_publication_pair(
            &pair,
            &artifacts,
            Stage2PublicationPairReceipt::DataWritten {
                catalog_revision: source.record_revision + 1,
            },
            17,
        )
        .expect("record catalog receipt");
        let pair = advance_stage2_publication_pair(
            &pair,
            &artifacts,
            Stage2PublicationPairReceipt::IndexWritten,
            18,
        )
        .expect("record index receipt");
        let pair = advance_stage2_publication_pair(
            &pair,
            &artifacts,
            Stage2PublicationPairReceipt::Verified,
            19,
        )
        .expect("verify pair");
        assert_eq!(pair.state, ResourceIndexPublicationPairState::Verified);
        assert_eq!(
            pair.data_digest.as_deref(),
            Some(artifacts.section.data.data_digest.as_str())
        );
        assert_eq!(
            pair.index_digest.as_deref(),
            Some(artifacts.section.index.index_digest.as_str())
        );
        assert!(
            advance_stage2_publication_pair(
                &artifacts.pair,
                &artifacts,
                Stage2PublicationPairReceipt::Verified,
                16,
            )
            .is_err()
        );
    }

    fn minimal_document() -> ResourceIndexDocument {
        ResourceIndexDocument {
            schema_id: RESOURCE_INDEX_DOCUMENT_SCHEMA_ID.to_owned(),
            schema_version: RESOURCE_INDEX_DOCUMENT_SCHEMA_VERSION,
            document_revision: 1,
            source_snapshot: ResourceIndexSourceSnapshot {
                package_name: "Package".to_owned(),
                credential_revision: 1,
                folder_modified_at_unix_ms: None,
                total_size_bytes: Some(0),
                captured_at_unix_ms: 10,
            },
            package_script_facts: ResourceManagerPackageScriptFacts {
                boundary_kind: ResourceBoundaryKind::Directory,
                primary_entry_ref: ".".to_owned(),
                folder_modified_at_unix_ms: None,
                indexed_folder_modified_at_unix_ms: None,
                total_size_bytes: Some(0),
                observed_at_unix_ms: 10,
                extractor_id: "stage2.commit.test".to_owned(),
                extractor_version: "1".to_owned(),
                completeness: ResourceManagerFactCompleteness::Complete,
            },
            package_semantics: Default::default(),
            items: vec![ResourceManagerResourceItem {
                item_id: "resource-item-document".to_owned(),
                source_labels: vec!["notes.pdf".to_owned()],
                boundary_kind: Some(ResourceBoundaryKind::SingleFile),
                containing_group: None,
                indexing_note: String::new(),
                source_refs: vec![ResourceManagerSourceRef {
                    relative_ref: "notes.pdf".to_owned(),
                    role: "primary".to_owned(),
                }],
                script_facts: ResourceManagerItemScriptFacts {
                    total_size_bytes: 0,
                    modified_at_unix_ms: None,
                    inspected_at_unix_ms: 10,
                    detected_formats: vec!["pdf".to_owned()],
                    facets: Vec::new(),
                    completeness: ResourceManagerFactCompleteness::Complete,
                    lightweight_technical: None,
                },
                llm_semantics: Default::default(),
                knowledge_indexed: false,
                information_indexed: false,
            }],
            artifact_refs: Vec::new(),
            orphaned_artifacts: Vec::new(),
            published_sections: Vec::new(),
            index_stage: Default::default(),
            provenance: ResourceIndexDocumentProvenance {
                run_id: "run-1".to_owned(),
                pipeline_id: "resource.stage1_direct.publication".to_owned(),
                pipeline_version: 1,
                script_producers: vec!["metadata".to_owned()],
                semantic_producers: vec!["resource.stage1_direct.publication".to_owned()],
                committed_at_unix_ms: 10,
            },
        }
    }

    fn source_resource(
        outer: &std::path::Path,
        credential_path: &std::path::Path,
        stamp: FileStamp,
    ) -> ResourceManagerResourceInfo {
        let folder = outer.join("Package");
        let absolute_folder_path = folder.to_string_lossy().into_owned();
        let credential_absolute_path = credential_path.to_string_lossy().into_owned();
        ResourceManagerResourceInfo {
            entry_id: "resource-entry-stage2".to_owned(),
            resource_id: 1,
            record_revision: 1,
            package_name: "Package".to_owned(),
            absolute_folder_path,
            credential_absolute_path,
            credential_file_name: "resource.ycr".to_owned(),
            credential_revision: 1,
            credential_updated_at_unix_ms: 10,
            credential_modified_at_unix_ms: stamp.modified_at_unix_ms,
            credential_size_bytes: Some(stamp.size_bytes),
            status: ResourceManagerIndexStatus::Indexed,
            source_issue: None,
            index_execution: Default::default(),
            total_size_bytes: Some(0),
            is_latest: None,
            category: None,
            keywords: Vec::new(),
            item_count: 1,
            item_summary: Vec::new(),
            script_facts: ResourceManagerPackageScriptFacts {
                boundary_kind: ResourceBoundaryKind::Directory,
                primary_entry_ref: ".".to_owned(),
                folder_modified_at_unix_ms: None,
                indexed_folder_modified_at_unix_ms: None,
                total_size_bytes: Some(0),
                observed_at_unix_ms: 10,
                extractor_id: "stage2.commit.test".to_owned(),
                extractor_version: "1".to_owned(),
                completeness: ResourceManagerFactCompleteness::Complete,
            },
            llm_semantics: Default::default(),
            items: vec![ResourceManagerResourceItem {
                item_id: "resource-item-document".to_owned(),
                source_labels: vec!["notes.pdf".to_owned()],
                boundary_kind: Some(ResourceBoundaryKind::SingleFile),
                containing_group: None,
                indexing_note: String::new(),
                source_refs: vec![ResourceManagerSourceRef {
                    relative_ref: "notes.pdf".to_owned(),
                    role: "primary".to_owned(),
                }],
                script_facts: ResourceManagerItemScriptFacts {
                    total_size_bytes: 0,
                    modified_at_unix_ms: None,
                    inspected_at_unix_ms: 10,
                    detected_formats: vec!["pdf".to_owned()],
                    facets: Vec::new(),
                    completeness: ResourceManagerFactCompleteness::Complete,
                    lightweight_technical: None,
                },
                llm_semantics: Default::default(),
                knowledge_indexed: false,
                information_indexed: false,
            }],
            user_metadata_by_item_id: Default::default(),
            icon_descriptors_by_item_id: Default::default(),
            information_preview_by_item_id: Default::default(),
            stage2_admissions: Vec::new(),
            artifact_refs: Vec::new(),
            orphaned_artifacts: Vec::new(),
            index_document_revision: Some(1),
            index_stage: Default::default(),
            indexed_at_unix_ms: Some(10),
            update_detected: None,
            knowledge_indexed: false,
            information_indexed: false,
        }
    }

    fn stage2_artifacts(source: &ResourceManagerResourceInfo) -> Stage2PublicationArtifacts {
        stage2_artifacts_with_source_ref(source, "https://example.com/review")
    }

    fn stage2_artifacts_with_source_ref(
        source: &ResourceManagerResourceInfo,
        accepted_source_ref: &str,
    ) -> Stage2PublicationArtifacts {
        let (classifications, pipelines) = seed_stage2_catalogs(1).expect("seed catalogs");
        let resolved = resolve_stage2_pipeline(
            &classifications,
            &pipelines,
            crate::stage2::RESOURCE_STAGE2_SEED_DEFAULT_CLASSIFICATION_ID,
        )
        .expect("resolved pipeline");
        let manifest = resolved.pipeline.output_manifest.clone();
        let source_ref = ResourceStage2Stage1SourceRef {
            record_id: "stage1-record-1".to_owned(),
            publication_revision: 1,
            data_revision: 1,
            index_revision: 1,
            stage_id: RESOURCE_STAGE1_PUBLICATION_STAGE_ID.to_owned(),
            schema_manifest_sha256: "a".repeat(64),
        };
        let accepted = ResourceStage2AcceptedReviewRecord {
            pending_id: "pending-1".to_owned(),
            session_id: "session-1".to_owned(),
            source: source_ref.clone(),
            classification_id: crate::stage2::RESOURCE_STAGE2_SEED_DEFAULT_CLASSIFICATION_ID
                .to_owned(),
            classification_explanation: resolved.classification.explanation.clone(),
            output_manifest_sha256: manifest.schema_manifest_sha256.clone(),
            accepted_revision: 1,
            fields: manifest
                .field_definitions
                .iter()
                .map(|contract| {
                    let accepted = contract.field_id == "tags";
                    ResourceStage2AcceptedField {
                        field_id: contract.field_id.clone(),
                        field_contract: contract.clone(),
                        status: if accepted {
                            ResourceStage2AcceptedFieldStatus::Accepted
                        } else {
                            ResourceStage2AcceptedFieldStatus::NotApplicable
                        },
                        values: if accepted {
                            vec![Value::String("音乐".to_owned())]
                        } else {
                            Vec::new()
                        },
                        source_refs: if accepted {
                            vec![accepted_source_ref.to_owned()]
                        } else {
                            Vec::new()
                        },
                        candidate_writer_run_id: Some("run-1".to_owned()),
                        verification_writer_run_id: Some("run-2".to_owned()),
                        human_modified: false,
                        decision_reason: String::new(),
                    }
                })
                .collect(),
            accepted_at_unix_ms: 15,
        };
        let key = ResourceIndexPublishedRecordKey {
            record_id: "stage2-record-1".to_owned(),
            resource_id: source.resource_id,
            item_id: "resource-item-document".to_owned(),
            stage_id: RESOURCE_STAGE2_PUBLICATION_STAGE_ID.to_owned(),
            schema_id: RESOURCE_STAGE2_SCHEMA_ID.to_owned(),
            schema_version: u64::from(RESOURCE_STAGE2_SCHEMA_VERSION),
            publication_revision: 1,
            source_digest: resource_stage2_source_digest(&source_ref).expect("source digest"),
            canonical_content_sha256: resource_stage2_accepted_canonical_content_sha256(&accepted)
                .expect("content digest"),
            field_catalog_sha256: resource_index_field_catalog_sha256(&manifest)
                .expect("field catalog digest"),
            classification_catalog_sha256: resource_index_classification_catalog_sha256(&manifest)
                .expect("classification catalog digest"),
            schema_manifest_sha256: manifest.schema_manifest_sha256.clone(),
        };
        build_stage2_publication(BuildStage2PublicationRequest {
            owner_id: "owner-1".to_owned(),
            publication_id: "pub-1".to_owned(),
            pending_revision: 1,
            key,
            data_revision: 1,
            index_revision: 1,
            manifest,
            accepted,
            identity: serde_json::json!({}),
            source_locators: Vec::new(),
            expected_catalog_generation: 1,
            expected_resource_revision: source.record_revision,
            expected_source_revision: 1,
            idempotency_key: "idem-1".to_owned(),
            now_unix_ms: 15,
        })
        .expect("build artifacts")
    }
}
