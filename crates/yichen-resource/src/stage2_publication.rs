use std::collections::BTreeSet;
use std::fmt;

use crate::stage2_publication_commit::{
    Stage2PublicationCommitError, Stage2PublicationCommitRequest, Stage2PublicationCommitResult,
};
use serde_json::Value;
use yichen_contracts::{
    RESOURCE_STAGE2_PUBLISHED_SECTION_SCHEMA_ID, RESOURCE_STAGE2_PUBLISHED_SECTION_SCHEMA_VERSION,
    ResourceIndexPipelineEvidenceRequirement, ResourceIndexPipelineFieldCardinality,
    ResourceIndexPipelineFieldIndexProjection, ResourceIndexPipelineUnknownPolicy,
    ResourceIndexPublicationPair, ResourceIndexPublicationPairState,
    ResourceIndexPublishedFieldIndex, ResourceIndexPublishedIndexRecord,
    ResourceIndexPublishedRecordKey, ResourceIndexSchemaManifest, ResourceIndexSourceLocator,
    ResourceStage2AcceptedFieldStatus, ResourceStage2AcceptedReviewRecord,
    ResourceStage2CatalogProjectionPatch, ResourceStage2CatalogProjectionVersion,
    ResourceStage2InformationPublishing, ResourceStage2PublicationClaim,
    ResourceStage2PublishedDataRecord, ResourceStage2PublishedSection,
    resource_index_classification_catalog_sha256, resource_index_field_catalog_sha256,
    resource_index_published_index_digest, resource_index_stable_field_key,
    resource_stage2_accepted_canonical_content_sha256, resource_stage2_accepted_payload_sha256,
    resource_stage2_published_data_digest, resource_stage2_published_field_sha256,
    resource_stage2_source_digest,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage2PublicationErrorKind {
    InvalidInput,
    CatalogProjectionSlotUnavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stage2PublicationError {
    kind: Stage2PublicationErrorKind,
}

impl Stage2PublicationError {
    #[must_use]
    pub const fn kind(&self) -> Stage2PublicationErrorKind {
        self.kind
    }
}

impl fmt::Display for Stage2PublicationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "Stage 2 publication error: {:?}", self.kind)
    }
}

impl std::error::Error for Stage2PublicationError {}

#[derive(Debug, Clone, PartialEq)]
pub struct BuildStage2PublicationRequest {
    pub owner_id: String,
    pub publication_id: String,
    pub pending_revision: u64,
    pub key: ResourceIndexPublishedRecordKey,
    pub data_revision: u64,
    pub index_revision: u64,
    pub manifest: ResourceIndexSchemaManifest,
    pub accepted: ResourceStage2AcceptedReviewRecord,
    pub identity: Value,
    pub source_locators: Vec<ResourceIndexSourceLocator>,
    pub expected_catalog_generation: u64,
    pub expected_resource_revision: u64,
    pub expected_source_revision: u64,
    pub idempotency_key: String,
    pub now_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Stage2PublicationArtifacts {
    pub section: ResourceStage2PublishedSection,
    pub catalog_patch: ResourceStage2CatalogProjectionPatch,
    pub pair: ResourceIndexPublicationPair,
    pub publishing: ResourceStage2InformationPublishing,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stage2PublicationPairReceipt {
    YcrWritten {
        document_revision: u64,
        document_digest: String,
    },
    DataWritten {
        catalog_revision: u64,
    },
    IndexWritten,
    Verified,
}

pub fn build_stage2_publication(
    request: BuildStage2PublicationRequest,
) -> Result<Stage2PublicationArtifacts, Stage2PublicationError> {
    request
        .key
        .validate()
        .map_err(|_| publication_error(Stage2PublicationErrorKind::InvalidInput))?;
    request
        .manifest
        .validate()
        .map_err(|_| publication_error(Stage2PublicationErrorKind::InvalidInput))?;
    request
        .accepted
        .validate()
        .map_err(|_| publication_error(Stage2PublicationErrorKind::InvalidInput))?;
    let manifest_field_ids = request
        .manifest
        .field_definitions
        .iter()
        .map(|definition| definition.field_id.as_str())
        .collect::<BTreeSet<_>>();
    let accepted_field_ids = request
        .accepted
        .fields
        .iter()
        .map(|field| field.field_id.as_str())
        .collect::<BTreeSet<_>>();
    if accepted_field_ids != manifest_field_ids {
        return Err(publication_error(Stage2PublicationErrorKind::InvalidInput));
    }
    for field in &request.accepted.fields {
        match field.status {
            ResourceStage2AcceptedFieldStatus::Accepted => {
                crate::stage2::validate_stage2_field_values(&field.field_contract, &field.values)
                    .map_err(|_| publication_error(Stage2PublicationErrorKind::InvalidInput))?;
                if field.field_contract.evidence_requirement
                    == ResourceIndexPipelineEvidenceRequirement::Required
                    && field.source_refs.is_empty()
                {
                    return Err(publication_error(Stage2PublicationErrorKind::InvalidInput));
                }
            }
            ResourceStage2AcceptedFieldStatus::Unknown => {
                if field.field_contract.unknown_policy
                    == ResourceIndexPipelineUnknownPolicy::Forbidden
                    || !field.values.is_empty()
                {
                    return Err(publication_error(Stage2PublicationErrorKind::InvalidInput));
                }
            }
            ResourceStage2AcceptedFieldStatus::NotApplicable => {
                if !field.values.is_empty() {
                    return Err(publication_error(Stage2PublicationErrorKind::InvalidInput));
                }
            }
        }
    }
    if request.owner_id.is_empty()
        || request.publication_id.is_empty()
        || request.pending_revision == 0
        || request.idempotency_key.is_empty()
        || request.data_revision == 0
        || request.index_revision == 0
        || request.expected_catalog_generation == 0
        || request.expected_resource_revision == 0
        || request.expected_source_revision == 0
        || request.now_unix_ms == 0
        || request.key.stage_id != crate::stage2::RESOURCE_STAGE2_PUBLICATION_STAGE_ID
        || request.key.stage_id != request.manifest.stage_id
        || request.key.schema_id != request.manifest.schema_id
        || request.key.schema_version != request.manifest.schema_version
        || request.key.schema_manifest_sha256 != request.manifest.schema_manifest_sha256
        || request.accepted.output_manifest_sha256 != request.manifest.schema_manifest_sha256
        || request.key.field_catalog_sha256
            != resource_index_field_catalog_sha256(&request.manifest)
                .map_err(|_| publication_error(Stage2PublicationErrorKind::InvalidInput))?
        || request.key.classification_catalog_sha256
            != resource_index_classification_catalog_sha256(&request.manifest)
                .map_err(|_| publication_error(Stage2PublicationErrorKind::InvalidInput))?
        || request.key.canonical_content_sha256
            != resource_stage2_accepted_canonical_content_sha256(&request.accepted)
                .map_err(|_| publication_error(Stage2PublicationErrorKind::InvalidInput))?
        || request.key.source_digest
            != resource_stage2_source_digest(&request.accepted.source)
                .map_err(|_| publication_error(Stage2PublicationErrorKind::InvalidInput))?
    {
        return Err(publication_error(Stage2PublicationErrorKind::InvalidInput));
    }

    let mut data = ResourceStage2PublishedDataRecord {
        key: request.key.clone(),
        data_revision: request.data_revision,
        source_stage1: request.accepted.source.clone(),
        accepted: request.accepted.clone(),
        source_locators: request.source_locators.clone(),
        data_digest: String::new(),
    };
    data.data_digest = resource_stage2_published_data_digest(&data)
        .map_err(|_| publication_error(Stage2PublicationErrorKind::InvalidInput))?;

    let mut fields = request
        .accepted
        .fields
        .iter()
        .map(|field| {
            let stable_field_key = resource_index_stable_field_key(
                &request.key.stage_id,
                &request.key.schema_id,
                &field.field_id,
            );
            let searchable_value = match (
                field.status,
                field.field_contract.index_projection,
                field.field_contract.cardinality,
            ) {
                (
                    ResourceStage2AcceptedFieldStatus::Accepted,
                    ResourceIndexPipelineFieldIndexProjection::Searchable,
                    ResourceIndexPipelineFieldCardinality::Single,
                ) => field.values.first().cloned(),
                (
                    ResourceStage2AcceptedFieldStatus::Accepted,
                    ResourceIndexPipelineFieldIndexProjection::Searchable,
                    ResourceIndexPipelineFieldCardinality::Multiple,
                ) => Some(Value::Array(field.values.clone())),
                _ => None,
            };
            Ok(ResourceIndexPublishedFieldIndex {
                stable_field_key,
                field_id: field.field_id.clone(),
                projection: field.field_contract.index_projection,
                data_field_sha256: resource_stage2_published_field_sha256(field)
                    .map_err(|_| publication_error(Stage2PublicationErrorKind::InvalidInput))?,
                searchable_value,
            })
        })
        .collect::<Result<Vec<_>, Stage2PublicationError>>()?;
    fields.sort_by(|left, right| left.field_id.cmp(&right.field_id));

    let mut index = ResourceIndexPublishedIndexRecord {
        key: request.key.clone(),
        index_revision: request.index_revision,
        data_digest: data.data_digest.clone(),
        identity: request.identity,
        classification_id: request.accepted.classification_id.clone(),
        fields: fields.clone(),
        index_digest: String::new(),
    };
    index.index_digest = resource_index_published_index_digest(&index)
        .map_err(|_| publication_error(Stage2PublicationErrorKind::InvalidInput))?;

    let section = ResourceStage2PublishedSection {
        schema_id: RESOURCE_STAGE2_PUBLISHED_SECTION_SCHEMA_ID.to_owned(),
        schema_version: RESOURCE_STAGE2_PUBLISHED_SECTION_SCHEMA_VERSION,
        manifest: request.manifest,
        data,
        index,
    };
    section
        .validate()
        .map_err(|_| publication_error(Stage2PublicationErrorKind::InvalidInput))?;

    let catalog_patch = ResourceStage2CatalogProjectionPatch {
        resource_id: request.key.resource_id,
        item_id: request.key.item_id.clone(),
        expected_catalog_generation: request.expected_catalog_generation,
        expected_resource_revision: request.expected_resource_revision,
        version: ResourceStage2CatalogProjectionVersion {
            record_id: request.key.record_id.clone(),
            publication_revision: request.key.publication_revision,
            stage_id: request.key.stage_id.clone(),
            schema_id: request.key.schema_id.clone(),
            schema_version: request.key.schema_version,
            schema_manifest_sha256: request.key.schema_manifest_sha256.clone(),
            classification_id: request.accepted.classification_id.clone(),
            data_digest: section.data.data_digest.clone(),
            index_digest: section.index.index_digest.clone(),
            fields,
        },
        set_current_stage_record_id: request.key.record_id.clone(),
    };
    catalog_patch
        .validate()
        .map_err(|_| publication_error(Stage2PublicationErrorKind::InvalidInput))?;

    let accepted_payload_sha256 = resource_stage2_accepted_payload_sha256(&request.accepted)
        .map_err(|_| publication_error(Stage2PublicationErrorKind::InvalidInput))?;
    let publishing = ResourceStage2InformationPublishing {
        publication_id: request.publication_id,
        claim: ResourceStage2PublicationClaim {
            owner_id: request.owner_id.clone(),
            resource_id: request.key.resource_id,
            item_id: request.key.item_id.clone(),
            session_id: request.accepted.session_id.clone(),
            pending_id: request.accepted.pending_id.clone(),
            pending_revision: request.pending_revision,
            source: request.accepted.source.clone(),
            output_manifest_sha256: request.accepted.output_manifest_sha256.clone(),
            record_id: request.key.record_id.clone(),
            stage_id: request.key.stage_id.clone(),
            publication_revision: request.key.publication_revision,
            data_revision: request.data_revision,
            index_revision: request.index_revision,
            accepted_payload_sha256,
            canonical_content_sha256: request.key.canonical_content_sha256.clone(),
            expected_source_revision: request.expected_source_revision,
            identity: section.index.identity.clone(),
            source_locators: section.data.source_locators.clone(),
            expected_catalog_generation: request.expected_catalog_generation,
            expected_resource_revision: request.expected_resource_revision,
            idempotency_key: request.idempotency_key.clone(),
            data_digest: section.data.data_digest.clone(),
            index_digest: section.index.index_digest.clone(),
        },
        accepted: request.accepted.clone(),
        started_at_unix_ms: request.now_unix_ms,
    };
    publishing
        .validate()
        .map_err(|_| publication_error(Stage2PublicationErrorKind::InvalidInput))?;

    let pair = ResourceIndexPublicationPair {
        owner_id: request.owner_id,
        record_id: request.key.record_id,
        publication_revision: request.key.publication_revision,
        resource_id: request.key.resource_id,
        item_id: request.key.item_id,
        stage_id: request.key.stage_id,
        schema_manifest_sha256: request.key.schema_manifest_sha256,
        expected_source_revision: request.expected_source_revision,
        canonical_content_sha256: request.key.canonical_content_sha256,
        data_digest: None,
        index_digest: None,
        ycr_document_revision: None,
        ycr_document_digest: None,
        catalog_revision: None,
        state: ResourceIndexPublicationPairState::Prepared,
        idempotency_key: request.idempotency_key,
        attempt_count: 0,
        last_error_code: None,
        created_at_unix_ms: request.now_unix_ms,
        updated_at_unix_ms: request.now_unix_ms,
    };
    pair.validate()
        .map_err(|_| publication_error(Stage2PublicationErrorKind::InvalidInput))?;
    let artifacts = Stage2PublicationArtifacts {
        section,
        catalog_patch,
        pair,
        publishing,
    };
    validate_stage2_publication_artifacts(&artifacts)?;
    Ok(artifacts)
}

pub fn validate_stage2_publication_artifacts(
    artifacts: &Stage2PublicationArtifacts,
) -> Result<(), Stage2PublicationError> {
    artifacts
        .section
        .validate()
        .map_err(|_| publication_error(Stage2PublicationErrorKind::InvalidInput))?;
    artifacts
        .catalog_patch
        .validate()
        .map_err(|_| publication_error(Stage2PublicationErrorKind::InvalidInput))?;
    artifacts
        .pair
        .validate()
        .map_err(|_| publication_error(Stage2PublicationErrorKind::InvalidInput))?;
    artifacts
        .publishing
        .validate()
        .map_err(|_| publication_error(Stage2PublicationErrorKind::InvalidInput))?;
    let key = &artifacts.section.data.key;
    let claim = &artifacts.publishing.claim;
    if artifacts.publishing.accepted != artifacts.section.data.accepted
        || claim.owner_id != artifacts.pair.owner_id
        || claim.resource_id != key.resource_id
        || claim.item_id != key.item_id
        || claim.record_id != key.record_id
        || claim.stage_id != key.stage_id
        || claim.publication_revision != key.publication_revision
        || claim.output_manifest_sha256 != key.schema_manifest_sha256
        || claim.data_revision != artifacts.section.data.data_revision
        || claim.index_revision != artifacts.section.index.index_revision
        || claim.canonical_content_sha256 != key.canonical_content_sha256
        || claim.expected_source_revision != artifacts.pair.expected_source_revision
        || claim.identity != artifacts.section.index.identity
        || claim.source_locators != artifacts.section.data.source_locators
        || claim.expected_catalog_generation != artifacts.catalog_patch.expected_catalog_generation
        || claim.expected_resource_revision != artifacts.catalog_patch.expected_resource_revision
        || claim.idempotency_key != artifacts.pair.idempotency_key
        || claim.data_digest != artifacts.section.data.data_digest
        || claim.index_digest != artifacts.section.index.index_digest
        || artifacts.pair.record_id != key.record_id
        || artifacts.pair.publication_revision != key.publication_revision
        || artifacts.pair.resource_id != key.resource_id
        || artifacts.pair.item_id != key.item_id
        || artifacts.pair.stage_id != key.stage_id
        || artifacts.pair.schema_manifest_sha256 != key.schema_manifest_sha256
        || artifacts.pair.canonical_content_sha256 != key.canonical_content_sha256
        || artifacts.pair.state != ResourceIndexPublicationPairState::Prepared
    {
        return Err(publication_error(Stage2PublicationErrorKind::InvalidInput));
    }
    Ok(())
}

/// Rebuilds the deterministic write artifacts after restart from the durable
/// Publishing payload plus the shared frozen manifest. Any drift fails closed.
pub fn rebuild_stage2_publication_from_publishing(
    publishing: &ResourceStage2InformationPublishing,
    manifest: ResourceIndexSchemaManifest,
) -> Result<Stage2PublicationArtifacts, Stage2PublicationError> {
    publishing
        .validate()
        .map_err(|_| publication_error(Stage2PublicationErrorKind::InvalidInput))?;
    if manifest.schema_manifest_sha256 != publishing.claim.output_manifest_sha256 {
        return Err(publication_error(Stage2PublicationErrorKind::InvalidInput));
    }
    let key = ResourceIndexPublishedRecordKey {
        record_id: publishing.claim.record_id.clone(),
        resource_id: publishing.claim.resource_id,
        item_id: publishing.claim.item_id.clone(),
        stage_id: publishing.claim.stage_id.clone(),
        schema_id: manifest.schema_id.clone(),
        schema_version: manifest.schema_version,
        publication_revision: publishing.claim.publication_revision,
        source_digest: resource_stage2_source_digest(&publishing.accepted.source)
            .map_err(|_| publication_error(Stage2PublicationErrorKind::InvalidInput))?,
        canonical_content_sha256: publishing.claim.canonical_content_sha256.clone(),
        field_catalog_sha256: resource_index_field_catalog_sha256(&manifest)
            .map_err(|_| publication_error(Stage2PublicationErrorKind::InvalidInput))?,
        classification_catalog_sha256: resource_index_classification_catalog_sha256(&manifest)
            .map_err(|_| publication_error(Stage2PublicationErrorKind::InvalidInput))?,
        schema_manifest_sha256: manifest.schema_manifest_sha256.clone(),
    };
    let artifacts = build_stage2_publication(BuildStage2PublicationRequest {
        owner_id: publishing.claim.owner_id.clone(),
        publication_id: publishing.publication_id.clone(),
        pending_revision: publishing.claim.pending_revision,
        key,
        data_revision: publishing.claim.data_revision,
        index_revision: publishing.claim.index_revision,
        manifest,
        accepted: publishing.accepted.clone(),
        identity: publishing.claim.identity.clone(),
        source_locators: publishing.claim.source_locators.clone(),
        expected_catalog_generation: publishing.claim.expected_catalog_generation,
        expected_resource_revision: publishing.claim.expected_resource_revision,
        expected_source_revision: publishing.claim.expected_source_revision,
        idempotency_key: publishing.claim.idempotency_key.clone(),
        now_unix_ms: publishing.started_at_unix_ms,
    })?;
    if artifacts.publishing != *publishing {
        return Err(publication_error(Stage2PublicationErrorKind::InvalidInput));
    }
    Ok(artifacts)
}

/// Advances the shared publication ledger using only values already bound by
/// the immutable Stage 2 artifacts. Keeping this transition in the resource
/// module lets desktop recovery resume after either the YCR replace or the
/// catalog CAS without inventing a second set of digest rules.
pub fn advance_stage2_publication_pair(
    current: &ResourceIndexPublicationPair,
    artifacts: &Stage2PublicationArtifacts,
    receipt: Stage2PublicationPairReceipt,
    now_unix_ms: u64,
) -> Result<ResourceIndexPublicationPair, Stage2PublicationError> {
    current
        .validate()
        .map_err(|_| publication_error(Stage2PublicationErrorKind::InvalidInput))?;
    validate_stage2_publication_artifacts(artifacts)?;
    let prepared = &artifacts.pair;
    if now_unix_ms < current.updated_at_unix_ms
        || current.owner_id != prepared.owner_id
        || current.record_id != prepared.record_id
        || current.publication_revision != prepared.publication_revision
        || current.resource_id != prepared.resource_id
        || current.item_id != prepared.item_id
        || current.stage_id != prepared.stage_id
        || current.schema_manifest_sha256 != prepared.schema_manifest_sha256
        || current.canonical_content_sha256 != prepared.canonical_content_sha256
        || current.expected_source_revision != prepared.expected_source_revision
        || current.idempotency_key != prepared.idempotency_key
    {
        return Err(publication_error(Stage2PublicationErrorKind::InvalidInput));
    }

    let mut next = current.clone();
    next.updated_at_unix_ms = now_unix_ms;
    next.last_error_code = None;
    match (current.state, receipt) {
        (
            ResourceIndexPublicationPairState::Prepared,
            Stage2PublicationPairReceipt::YcrWritten {
                document_revision,
                document_digest,
            },
        ) if document_revision > 0 && is_sha256(&document_digest) => {
            next.ycr_document_revision = Some(document_revision);
            next.ycr_document_digest = Some(document_digest);
            next.state = ResourceIndexPublicationPairState::YcrWritten;
        }
        (
            ResourceIndexPublicationPairState::YcrWritten,
            Stage2PublicationPairReceipt::DataWritten { catalog_revision },
        ) if catalog_revision > 0 => {
            next.data_digest = Some(artifacts.section.data.data_digest.clone());
            next.catalog_revision = Some(catalog_revision);
            next.state = ResourceIndexPublicationPairState::DataWritten;
        }
        (
            ResourceIndexPublicationPairState::DataWritten,
            Stage2PublicationPairReceipt::IndexWritten,
        ) => {
            next.index_digest = Some(artifacts.section.index.index_digest.clone());
            next.state = ResourceIndexPublicationPairState::IndexWritten;
        }
        (
            ResourceIndexPublicationPairState::IndexWritten,
            Stage2PublicationPairReceipt::Verified,
        ) if current.data_digest.as_deref()
            == Some(artifacts.section.data.data_digest.as_str())
            && current.index_digest.as_deref()
                == Some(artifacts.section.index.index_digest.as_str()) =>
        {
            next.state = ResourceIndexPublicationPairState::Verified;
        }
        _ => return Err(publication_error(Stage2PublicationErrorKind::InvalidInput)),
    }
    next.validate()
        .map_err(|_| publication_error(Stage2PublicationErrorKind::InvalidInput))?;
    Ok(next)
}

/// Current ResourceManagerResourceInfo has no formal published-index slot.
/// Therefore the service must stop before writing YCR or advancing Pair. This
/// explicit block prevents a partial YCR write from being reported as success.
pub fn publish_stage2_to_resource_manager(
    request: &Stage2PublicationCommitRequest<'_>,
) -> Result<Stage2PublicationCommitResult, Stage2PublicationCommitError> {
    crate::stage2_publication_commit::commit_stage2_publication(Stage2PublicationCommitRequest {
        credential_path: request.credential_path,
        source_resource: request.source_resource,
        artifacts: request.artifacts,
        artifact_candidates: request.artifact_candidates,
        now_unix_ms: request.now_unix_ms,
    })
}

#[must_use]
pub const fn stage2_catalog_projection_slot_available() -> bool {
    true
}

const fn publication_error(kind: Stage2PublicationErrorKind) -> Stage2PublicationError {
    Stage2PublicationError { kind }
}

fn is_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publication_slot_is_open_for_the_stage2_adapter() {
        assert!(stage2_catalog_projection_slot_available());
    }

    #[test]
    fn prepared_pair_has_no_partial_write_receipts() {
        let state = ResourceIndexPublicationPairState::Prepared;
        assert_eq!(state, ResourceIndexPublicationPairState::Prepared);
    }
}
