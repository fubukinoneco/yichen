//! Credential-owned index admission and compatibility reconciliation.
//!
//! A YCR's typed published sections are the only durable qualification for a
//! downstream stage. The resource catalog stores only the rebuildable item
//! admission projection produced here; local execution receipts never enter
//! this decision.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::Path;

use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use yichen_contracts::{
    RESOURCE_STAGE1_REVIEW_PROJECTION_SCHEMA_ID, RESOURCE_STAGE1_REVIEW_PROJECTION_SCHEMA_VERSION,
    RESOURCE_STAGE2_PUBLISHED_SECTION_SCHEMA_ID, ResourceBoundaryEntryKind, ResourceBoundaryKind,
    ResourceIndexClassificationDefinition, ResourceIndexDocument,
    ResourceIndexPipelineEvidenceRequirement, ResourceIndexPipelineFieldCardinality,
    ResourceIndexPipelineFieldContract, ResourceIndexPipelineFieldIndexProjection,
    ResourceIndexPipelineFieldProducer, ResourceIndexPipelineFieldScope,
    ResourceIndexPipelineFieldValueType, ResourceIndexPipelineJsonObjectContract,
    ResourceIndexPipelineJsonObjectPropertyContract, ResourceIndexPipelineUnknownPolicy,
    ResourceIndexSchemaManifest, ResourceIndexSourceLocator, ResourceIndexStageExecutionMode,
    ResourceIndexStageReceiptStatus, ResourceManagerItemInformationPreview,
    ResourceManagerPackageLlmSemantics, ResourceManagerQuotedSourcePreview,
    ResourceManagerResourceItem, ResourceManagerStage2AdmissionStatus,
    ResourceManagerStage2ItemAdmission, ResourceStage1AcceptedField,
    ResourceStage1AcceptedFieldStatus, ResourceStage1AcceptedReviewPayload,
    ResourceStage1AcceptedReviewRecord, ResourceStage1BoundaryState,
    ResourceStage1ClassificationDecision, ResourceStage1FieldDecision,
    ResourceStage1FieldDecisionKind, ResourceStage1IdentityDecision,
    ResourceStage1OperatorDecision, ResourceStage1PendingResource,
    ResourceStage1PendingResourceRelation, ResourceStage1PendingResourceTargetKind,
    ResourceStage1PendingResourceVersionState, ResourceStage2AcceptedFieldStatus,
    ResourceStage2PublishedSection, ResourceStage2Stage1SourceRef,
    resource_index_schema_manifest_sha256, resource_stage1_accepted_canonical_content_sha256,
};

use crate::stage1_direct::{
    RESOURCE_STAGE1_DIRECT_PUBLICATION_STAGE_ID, Stage1DirectPublishedRoster,
    project_stage1_direct_catalog_document, project_stage1_direct_published_roster,
};
use crate::temporary_index_commit::{
    ResourceIndexArtifactCommitPolicy, read_existing_index_document, stage_index_and_artifacts,
};
use crate::{CredentialFileLock, read_package, recover_backup, replace_package};

const LEGACY_ITEM_FIELD_ID: &str = "legacy.resource_item";
const LEGACY_PACKAGE_FIELD_ID: &str = "legacy.resource_package";
const LEGACY_MIGRATION_PRODUCER: &str = "resource.credential_authority.legacy_direct_v1";
const DIRECT_PROJECTION_REBUILD_PRODUCER: &str =
    "resource.credential_authority.direct_projection_v1";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CredentialStage2AdmissionErrorKind {
    InvalidRequest,
    CredentialUnavailable,
    ResourceMismatch,
    IndexInvalid,
    WriteFailed,
}

#[derive(Debug)]
pub struct CredentialStage2AdmissionError {
    kind: CredentialStage2AdmissionErrorKind,
}

impl CredentialStage2AdmissionError {
    #[must_use]
    pub const fn kind(&self) -> CredentialStage2AdmissionErrorKind {
        self.kind
    }

    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self.kind {
            CredentialStage2AdmissionErrorKind::InvalidRequest => {
                "resource.stage2.admission.request_invalid"
            }
            CredentialStage2AdmissionErrorKind::CredentialUnavailable => {
                "resource.stage2.admission.credential_unavailable"
            }
            CredentialStage2AdmissionErrorKind::ResourceMismatch => {
                "resource.stage2.admission.resource_mismatch"
            }
            CredentialStage2AdmissionErrorKind::IndexInvalid => {
                "resource.stage2.admission.index_invalid"
            }
            CredentialStage2AdmissionErrorKind::WriteFailed => {
                "resource.stage2.admission.write_failed"
            }
        }
    }
}

impl fmt::Display for CredentialStage2AdmissionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.code())
    }
}

impl std::error::Error for CredentialStage2AdmissionError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CredentialIndexMigrationOutcome {
    Current,
    RebuiltCurrentProjection {
        from_document_revision: u64,
        to_document_revision: u64,
    },
    UpgradedLegacyDirect {
        from_document_revision: u64,
        to_document_revision: u64,
        migrated_item_count: u64,
    },
    HistoricalTerminal {
        reason: ResourceManagerStage2AdmissionStatus,
        reason_code: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LegacyMigrationFailure {
    ItemsMissing,
    IdentityIncomplete,
    ClassificationUnresolved,
    FactsNotPublished,
    SourceRefsMissing,
    SourceRoleUnsupported,
    SourceRefDuplicate,
    ManifestEntryMissing,
    ManifestFileSizeMissing,
    BoundaryKindConflict,
    ItemInvalid,
    PublicationInvalid,
}

impl LegacyMigrationFailure {
    const fn status(self) -> ResourceManagerStage2AdmissionStatus {
        match self {
            Self::IdentityIncomplete => ResourceManagerStage2AdmissionStatus::IdentityIncomplete,
            Self::ClassificationUnresolved => {
                ResourceManagerStage2AdmissionStatus::ClassificationUnresolved
            }
            Self::FactsNotPublished => ResourceManagerStage2AdmissionStatus::FactsNotPublished,
            Self::PublicationInvalid | Self::ItemInvalid => {
                ResourceManagerStage2AdmissionStatus::PublicationInvalid
            }
            Self::ItemsMissing
            | Self::SourceRefsMissing
            | Self::SourceRoleUnsupported
            | Self::SourceRefDuplicate
            | Self::ManifestEntryMissing
            | Self::ManifestFileSizeMissing
            | Self::BoundaryKindConflict => {
                ResourceManagerStage2AdmissionStatus::HistoricalTerminal
            }
        }
    }

    const fn reason_code(self) -> &'static str {
        match self {
            Self::ItemsMissing => "resource.stage2.migration.legacy_items_missing",
            Self::IdentityIncomplete => "resource.stage2.migration.identity_incomplete",
            Self::ClassificationUnresolved => "resource.stage2.migration.classification_unresolved",
            Self::FactsNotPublished => "resource.stage2.migration.facts_not_published",
            Self::SourceRefsMissing => "resource.stage2.migration.source_refs_missing",
            Self::SourceRoleUnsupported => "resource.stage2.migration.source_role_unsupported",
            Self::SourceRefDuplicate => "resource.stage2.migration.source_ref_duplicate",
            Self::ManifestEntryMissing => "resource.stage2.migration.manifest_entry_missing",
            Self::ManifestFileSizeMissing => "resource.stage2.migration.manifest_file_size_missing",
            Self::BoundaryKindConflict => "resource.stage2.migration.boundary_kind_conflict",
            Self::ItemInvalid => "resource.stage2.migration.item_invalid",
            Self::PublicationInvalid => "resource.stage2.migration.publication_invalid",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CredentialStage2Admission {
    pub resource_id: u64,
    pub credential_revision: u64,
    pub document_revision: Option<u64>,
    pub migration: CredentialIndexMigrationOutcome,
    pub items: Vec<ResourceManagerStage2ItemAdmission>,
    pub roster: Option<Stage1DirectPublishedRoster>,
}

/// One current, credential-authoritative Stage 2 publication. This is a
/// read model derived from the typed YCR section rather than a local session
/// or catalog checkpoint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CredentialStage2CompletionEvidence {
    pub item_id: String,
    pub record_id: String,
    pub publication_revision: u64,
    pub canonical_content_sha256: String,
    pub accepted_at_unix_ms: u64,
}

/// Reconciles one credential under its normal file lock. A complete legacy
/// index is upgraded as one replacement package without invoking a model. An
/// incomplete legacy index is left byte-for-byte unchanged and receives only
/// a read-model reason.
pub fn reconcile_credential_index_authority(
    credential_path: &Path,
    resource_id: u64,
    now_unix_ms: u64,
) -> Result<CredentialStage2Admission, CredentialStage2AdmissionError> {
    validate_request(credential_path, resource_id, now_unix_ms)?;
    let _lock = CredentialFileLock::acquire(credential_path)
        .map_err(|_| admission_error(CredentialStage2AdmissionErrorKind::CredentialUnavailable))?;
    recover_backup(credential_path)
        .map_err(|_| admission_error(CredentialStage2AdmissionErrorKind::CredentialUnavailable))?;
    let mut package = read_package(credential_path)
        .map_err(|_| admission_error(CredentialStage2AdmissionErrorKind::CredentialUnavailable))?;
    if package.credential.resource_id != resource_id {
        return Err(admission_error(
            CredentialStage2AdmissionErrorKind::ResourceMismatch,
        ));
    }
    let Some(mut document) = read_existing_index_document(&package)
        .map_err(|_| admission_error(CredentialStage2AdmissionErrorKind::IndexInvalid))?
    else {
        return Ok(CredentialStage2Admission {
            resource_id,
            credential_revision: package.credential.credential_revision,
            document_revision: None,
            migration: CredentialIndexMigrationOutcome::Current,
            items: Vec::new(),
            roster: None,
        });
    };

    let from_document_revision = document.document_revision;
    let existing = document.clone();
    let migration = match project_stage1_direct_published_roster(&document, resource_id) {
        Ok(Some(_)) => {
            project_stage1_direct_catalog_document(&mut document, resource_id)
                .map_err(|_| admission_error(CredentialStage2AdmissionErrorKind::IndexInvalid))?;
            if document == existing {
                CredentialIndexMigrationOutcome::Current
            } else {
                CredentialIndexMigrationOutcome::RebuiltCurrentProjection {
                    from_document_revision,
                    to_document_revision: from_document_revision.saturating_add(1),
                }
            }
        }
        Ok(None) if is_legacy_compatibility_document(&document) => {
            match prepare_legacy_direct_upgrade(&mut document, &package, resource_id) {
                Ok(migrated_item_count) => {
                    project_stage1_direct_catalog_document(&mut document, resource_id).map_err(
                        |_| admission_error(CredentialStage2AdmissionErrorKind::IndexInvalid),
                    )?;
                    CredentialIndexMigrationOutcome::UpgradedLegacyDirect {
                        from_document_revision,
                        to_document_revision: from_document_revision.saturating_add(1),
                        migrated_item_count,
                    }
                }
                Err(failure) => {
                    return Ok(admission_from_document(
                        resource_id,
                        package.credential.credential_revision,
                        &document,
                        CredentialIndexMigrationOutcome::HistoricalTerminal {
                            reason: failure.status(),
                            reason_code: failure.reason_code().to_owned(),
                        },
                    ));
                }
            }
        }
        Ok(None) => {
            return Ok(admission_from_document(
                resource_id,
                package.credential.credential_revision,
                &document,
                CredentialIndexMigrationOutcome::Current,
            ));
        }
        Err(_) => {
            return Ok(admission_from_invalid_document(
                resource_id,
                package.credential.credential_revision,
                &document,
            ));
        }
    };

    if document != existing {
        let next_credential_revision = package
            .credential
            .credential_revision
            .checked_add(1)
            .ok_or_else(|| admission_error(CredentialStage2AdmissionErrorKind::WriteFailed))?;
        document.document_revision = from_document_revision
            .checked_add(1)
            .ok_or_else(|| admission_error(CredentialStage2AdmissionErrorKind::WriteFailed))?;
        document.source_snapshot.credential_revision = next_credential_revision;
        let producer = if matches!(
            &migration,
            CredentialIndexMigrationOutcome::UpgradedLegacyDirect { .. }
        ) {
            LEGACY_MIGRATION_PRODUCER
        } else {
            DIRECT_PROJECTION_REBUILD_PRODUCER
        };
        document.provenance.run_id = format!("credential_authority_{resource_id}");
        document.provenance.pipeline_id = producer.to_owned();
        document.provenance.pipeline_version = 1;
        document.provenance.semantic_producers = vec![producer.to_owned()];
        document.provenance.committed_at_unix_ms = now_unix_ms;
        package.credential.credential_revision = next_credential_revision;
        package.credential.updated_at_unix_ms = now_unix_ms;
        package.manifest.credential_revision = next_credential_revision;
        stage_index_and_artifacts(
            &mut package,
            &mut document,
            Some(&existing),
            &[],
            &ResourceIndexArtifactCommitPolicy::Preserve,
        )
        .map_err(|_| admission_error(CredentialStage2AdmissionErrorKind::WriteFailed))?;
        replace_package(credential_path, &package)
            .map_err(|_| admission_error(CredentialStage2AdmissionErrorKind::WriteFailed))?;
    }

    Ok(admission_from_document(
        resource_id,
        package.credential.credential_revision,
        &document,
        migration,
    ))
}

/// Read-only qualification. Callers performing discovery or catalog refresh
/// should invoke `reconcile_credential_index_authority` first.
pub fn read_credential_stage2_admission(
    credential_path: &Path,
    resource_id: u64,
) -> Result<CredentialStage2Admission, CredentialStage2AdmissionError> {
    if resource_id == 0 || !credential_path.is_absolute() {
        return Err(admission_error(
            CredentialStage2AdmissionErrorKind::InvalidRequest,
        ));
    }
    let _lock = CredentialFileLock::acquire(credential_path)
        .map_err(|_| admission_error(CredentialStage2AdmissionErrorKind::CredentialUnavailable))?;
    recover_backup(credential_path)
        .map_err(|_| admission_error(CredentialStage2AdmissionErrorKind::CredentialUnavailable))?;
    let package = read_package(credential_path)
        .map_err(|_| admission_error(CredentialStage2AdmissionErrorKind::CredentialUnavailable))?;
    if package.credential.resource_id != resource_id {
        return Err(admission_error(
            CredentialStage2AdmissionErrorKind::ResourceMismatch,
        ));
    }
    let Some(document) = read_existing_index_document(&package)
        .map_err(|_| admission_error(CredentialStage2AdmissionErrorKind::IndexInvalid))?
    else {
        return Ok(CredentialStage2Admission {
            resource_id,
            credential_revision: package.credential.credential_revision,
            document_revision: None,
            migration: CredentialIndexMigrationOutcome::Current,
            items: Vec::new(),
            roster: None,
        });
    };
    Ok(admission_from_document(
        resource_id,
        package.credential.credential_revision,
        &document,
        CredentialIndexMigrationOutcome::Current,
    ))
}

/// Reads the current typed Stage 2 completion evidence directly from the YCR.
/// A receipt counts only when it validates and its Stage 1 source is byte-for-
/// byte equal to the current Direct Stage 1 roster entry for the same item.
/// Historical staged receipts intentionally remain outside this API because
/// they do not carry that Direct source fence.
pub fn read_credential_stage2_completion_evidence(
    credential_path: &Path,
    resource_id: u64,
) -> Result<Vec<CredentialStage2CompletionEvidence>, CredentialStage2AdmissionError> {
    if resource_id == 0 || !credential_path.is_absolute() {
        return Err(admission_error(
            CredentialStage2AdmissionErrorKind::InvalidRequest,
        ));
    }
    let _lock = CredentialFileLock::acquire(credential_path)
        .map_err(|_| admission_error(CredentialStage2AdmissionErrorKind::CredentialUnavailable))?;
    recover_backup(credential_path)
        .map_err(|_| admission_error(CredentialStage2AdmissionErrorKind::CredentialUnavailable))?;
    let package = read_package(credential_path)
        .map_err(|_| admission_error(CredentialStage2AdmissionErrorKind::CredentialUnavailable))?;
    if package.credential.resource_id != resource_id {
        return Err(admission_error(
            CredentialStage2AdmissionErrorKind::ResourceMismatch,
        ));
    }
    let Some(document) = read_existing_index_document(&package)
        .map_err(|_| admission_error(CredentialStage2AdmissionErrorKind::IndexInvalid))?
    else {
        return Ok(Vec::new());
    };
    Ok(project_resource_stage2_completion_evidence(
        &document,
        resource_id,
    ))
}

pub(crate) fn project_resource_stage2_admissions(
    document: &ResourceIndexDocument,
    resource_id: u64,
) -> Vec<ResourceManagerStage2ItemAdmission> {
    admission_from_document(
        resource_id,
        document.source_snapshot.credential_revision,
        document,
        CredentialIndexMigrationOutcome::Current,
    )
    .items
}

/// Completion projection for the information marker. Direct documents use
/// only a validated typed Stage 2 publication bound to the current Direct
/// Stage 1 source. Legacy staged documents retain their existing completed
/// classification receipts as their compatibility authority.
pub(crate) fn project_resource_information_completion_item_ids(
    document: &ResourceIndexDocument,
    resource_id: u64,
) -> BTreeSet<String> {
    match project_stage1_direct_published_roster(document, resource_id) {
        Ok(Some(_)) => project_resource_stage2_completion_evidence(document, resource_id)
            .into_iter()
            .map(|evidence| evidence.item_id)
            .collect(),
        Ok(None) if is_legacy_compatibility_document(document) => {
            let formal_item_ids = document
                .items
                .iter()
                .map(|item| item.item_id.as_str())
                .collect::<BTreeSet<_>>();
            document
                .index_stage
                .receipts
                .classifications
                .iter()
                .filter(|receipt| receipt.status == ResourceIndexStageReceiptStatus::Completed)
                .flat_map(|receipt| receipt.item_ids.iter())
                .filter(|item_id| formal_item_ids.contains(item_id.as_str()))
                .cloned()
                .collect()
        }
        Ok(None) | Err(_) => BTreeSet::new(),
    }
}

/// Projects typed Stage 2 sections that are still current for their formal
/// item. Invalid and stale sections are deliberately ignored: they cannot
/// assert completion, but raw unknown future sections remain portable.
pub(crate) fn project_resource_stage2_completion_evidence(
    document: &ResourceIndexDocument,
    resource_id: u64,
) -> Vec<CredentialStage2CompletionEvidence> {
    let Ok(Some(roster)) = project_stage1_direct_published_roster(document, resource_id) else {
        return Vec::new();
    };
    let expected_sources = roster
        .entries()
        .map(|entry| {
            (
                entry.item_id.clone(),
                ResourceStage2Stage1SourceRef {
                    record_id: entry.record_id.clone(),
                    publication_revision: entry.publication_revision,
                    data_revision: entry.data_revision,
                    index_revision: entry.index_revision,
                    stage_id: entry.stage_id.clone(),
                    schema_manifest_sha256: entry.schema_manifest_sha256.clone(),
                },
            )
        })
        .collect::<BTreeMap<_, _>>();
    let mut evidence_by_item = BTreeMap::<String, CredentialStage2CompletionEvidence>::new();
    for raw in &document.published_sections {
        if raw.get("schema_id").and_then(Value::as_str)
            != Some(RESOURCE_STAGE2_PUBLISHED_SECTION_SCHEMA_ID)
        {
            continue;
        }
        let Ok(section) = serde_json::from_value::<ResourceStage2PublishedSection>(raw.clone())
        else {
            continue;
        };
        if section.validate().is_err()
            || section.data.key.resource_id != resource_id
            || expected_sources.get(&section.data.key.item_id) != Some(&section.data.source_stage1)
        {
            continue;
        }
        let evidence = CredentialStage2CompletionEvidence {
            item_id: section.data.key.item_id.clone(),
            record_id: section.data.key.record_id.clone(),
            publication_revision: section.data.key.publication_revision,
            canonical_content_sha256: section.data.key.canonical_content_sha256.clone(),
            accepted_at_unix_ms: section.data.accepted.accepted_at_unix_ms,
        };
        let replace = evidence_by_item
            .get(&evidence.item_id)
            .is_none_or(|current| {
                (evidence.publication_revision, evidence.record_id.as_str())
                    > (current.publication_revision, current.record_id.as_str())
            });
        if replace {
            evidence_by_item.insert(evidence.item_id.clone(), evidence);
        }
    }
    evidence_by_item.into_values().collect()
}

/// Bounded overview projection of representative current formal Stage 2
/// fields. It follows the same exact Stage 1 source binding as completion and
/// never falls back to legacy semantics. The newest valid publication wins
/// before fields are projected, so an explicit newer `unknown` value cannot
/// expose content from an older publication.
pub(crate) fn project_resource_stage2_information_previews(
    document: &ResourceIndexDocument,
    resource_id: u64,
) -> BTreeMap<String, ResourceManagerItemInformationPreview> {
    let Ok(Some(roster)) = project_stage1_direct_published_roster(document, resource_id) else {
        return BTreeMap::new();
    };
    let expected_sources = roster
        .entries()
        .map(|entry| {
            (
                entry.item_id.clone(),
                ResourceStage2Stage1SourceRef {
                    record_id: entry.record_id.clone(),
                    publication_revision: entry.publication_revision,
                    data_revision: entry.data_revision,
                    index_revision: entry.index_revision,
                    stage_id: entry.stage_id.clone(),
                    schema_manifest_sha256: entry.schema_manifest_sha256.clone(),
                },
            )
        })
        .collect::<BTreeMap<_, _>>();
    let mut winners = BTreeMap::<String, (u64, String, ResourceStage2PublishedSection)>::new();
    for raw in &document.published_sections {
        if raw.get("schema_id").and_then(Value::as_str)
            != Some(RESOURCE_STAGE2_PUBLISHED_SECTION_SCHEMA_ID)
        {
            continue;
        }
        let Ok(section) = serde_json::from_value::<ResourceStage2PublishedSection>(raw.clone())
        else {
            continue;
        };
        if section.validate().is_err()
            || section.data.key.resource_id != resource_id
            || expected_sources.get(&section.data.key.item_id) != Some(&section.data.source_stage1)
        {
            continue;
        }
        let candidate = (
            section.data.key.publication_revision,
            section.data.key.record_id.clone(),
            section,
        );
        let item_id = candidate.2.data.key.item_id.clone();
        let replace = winners.get(&item_id).is_none_or(|current| {
            (candidate.0, candidate.1.as_str()) > (current.0, current.1.as_str())
        });
        if replace {
            winners.insert(item_id, candidate);
        }
    }
    winners
        .into_iter()
        .filter_map(|(item_id, (_, _, section))| {
            let preview = project_stage2_section_information_preview(&section);
            (!preview.is_empty()).then_some((item_id, preview))
        })
        .collect()
}

fn project_stage2_section_information_preview(
    section: &ResourceStage2PublishedSection,
) -> ResourceManagerItemInformationPreview {
    let accepted_value = |field_id: &str| {
        section
            .data
            .accepted
            .fields
            .iter()
            .find(|field| {
                field.field_id == field_id
                    && field.status == ResourceStage2AcceptedFieldStatus::Accepted
            })
            .and_then(|field| field.values.first())
    };
    ResourceManagerItemInformationPreview {
        resource_definition: accepted_value("resource_definition")
            .and_then(Value::as_str)
            .and_then(bounded_preview_text),
        encyclopedia_article: accepted_value("encyclopedia")
            .and_then(Value::as_object)
            .and_then(|value| value.get("article"))
            .and_then(Value::as_str)
            .and_then(bounded_preview_text),
        comment: accepted_value("comment").and_then(project_quoted_source_preview),
        text_academic_assessment: accepted_value("text_academic_assessment")
            .and_then(project_quoted_source_preview),
    }
}

fn project_quoted_source_preview(value: &Value) -> Option<ResourceManagerQuotedSourcePreview> {
    let value = value.as_object()?;
    Some(ResourceManagerQuotedSourcePreview {
        kind: bounded_preview_text(value.get("kind")?.as_str()?)?,
        title: bounded_preview_text(value.get("title")?.as_str()?)?,
        author: value
            .get("author")
            .and_then(Value::as_str)
            .and_then(bounded_preview_text),
        url: value.get("url")?.as_str()?.trim().to_owned(),
        full_text: bounded_preview_text(value.get("full_text")?.as_str()?)?,
    })
}

fn bounded_preview_text(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    if value.len() <= 512 {
        return Some(value.to_owned());
    }
    let mut end = 509;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    Some(format!("{}...", &value[..end]))
}

fn admission_from_document(
    resource_id: u64,
    credential_revision: u64,
    document: &yichen_contracts::ResourceIndexDocument,
    migration: CredentialIndexMigrationOutcome,
) -> CredentialStage2Admission {
    match project_stage1_direct_published_roster(document, resource_id) {
        Ok(Some(roster)) => {
            let approved = roster
                .items
                .iter()
                .map(|entry| entry.item_id.as_str())
                .collect::<std::collections::BTreeSet<_>>();
            let items = document
                .items
                .iter()
                .map(|item| {
                    ResourceManagerStage2ItemAdmission::new(
                        item.item_id.clone(),
                        if approved.contains(item.item_id.as_str()) {
                            ResourceManagerStage2AdmissionStatus::Eligible
                        } else {
                            ResourceManagerStage2AdmissionStatus::FactsNotPublished
                        },
                    )
                })
                .collect();
            CredentialStage2Admission {
                resource_id,
                credential_revision,
                document_revision: Some(document.document_revision),
                migration,
                items,
                roster: Some(roster),
            }
        }
        Ok(None) => {
            let items = document
                .items
                .iter()
                .map(|item| {
                    ResourceManagerStage2ItemAdmission::new(
                        item.item_id.clone(),
                        if is_legacy_compatibility_document(document) {
                            legacy_item_ineligible_reason(item, document)
                        } else {
                            ResourceManagerStage2AdmissionStatus::FactsNotPublished
                        },
                    )
                })
                .collect();
            CredentialStage2Admission {
                resource_id,
                credential_revision,
                document_revision: Some(document.document_revision),
                migration,
                items,
                roster: None,
            }
        }
        Err(_) => admission_from_invalid_document(resource_id, credential_revision, document),
    }
}

fn is_legacy_compatibility_document(document: &yichen_contracts::ResourceIndexDocument) -> bool {
    document.index_stage.execution_mode == ResourceIndexStageExecutionMode::LegacyMonolith
        && document.index_stage.fact_snapshot.is_some()
}

fn admission_from_invalid_document(
    resource_id: u64,
    credential_revision: u64,
    document: &yichen_contracts::ResourceIndexDocument,
) -> CredentialStage2Admission {
    CredentialStage2Admission {
        resource_id,
        credential_revision,
        document_revision: Some(document.document_revision),
        migration: CredentialIndexMigrationOutcome::HistoricalTerminal {
            reason: ResourceManagerStage2AdmissionStatus::PublicationInvalid,
            reason_code: "resource.stage2.migration.publication_invalid".to_owned(),
        },
        items: document
            .items
            .iter()
            .map(|item| {
                ResourceManagerStage2ItemAdmission::new(
                    item.item_id.clone(),
                    ResourceManagerStage2AdmissionStatus::PublicationInvalid,
                )
            })
            .collect(),
        roster: None,
    }
}

fn prepare_legacy_direct_upgrade(
    document: &mut yichen_contracts::ResourceIndexDocument,
    package: &crate::ResourceCredentialPackage,
    resource_id: u64,
) -> Result<u64, LegacyMigrationFailure> {
    if document.items.is_empty() {
        return Err(LegacyMigrationFailure::ItemsMissing);
    }
    let package_id = format!("legacy_package_{resource_id}");
    let source_fence_sha256 = document
        .index_stage
        .fact_snapshot
        .as_ref()
        .map(|snapshot| snapshot.source_fingerprint_sha256.clone())
        .unwrap_or_else(|| sha256_json(&document.source_snapshot));
    let session_id = format!("legacy_direct_{resource_id}");
    let reviewed_at_unix_ms = document.provenance.committed_at_unix_ms;
    let mut normalized_items = Vec::with_capacity(document.items.len());
    let mut sections = Vec::with_capacity(document.items.len() + 1);

    for item in &document.items {
        let reason = legacy_item_ineligible_reason(item, document);
        if reason != ResourceManagerStage2AdmissionStatus::HistoricalTerminal {
            return Err(match reason {
                ResourceManagerStage2AdmissionStatus::IdentityIncomplete => {
                    LegacyMigrationFailure::IdentityIncomplete
                }
                ResourceManagerStage2AdmissionStatus::ClassificationUnresolved => {
                    LegacyMigrationFailure::ClassificationUnresolved
                }
                ResourceManagerStage2AdmissionStatus::FactsNotPublished => {
                    LegacyMigrationFailure::FactsNotPublished
                }
                _ => LegacyMigrationFailure::PublicationInvalid,
            });
        }
        let (mut normalized, locators) = normalize_legacy_formal_item(item, package)?;
        let classification_id = normalized
            .llm_semantics
            .category
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or(LegacyMigrationFailure::ClassificationUnresolved)?
            .to_owned();
        let identity =
            legacy_identity(&normalized).ok_or(LegacyMigrationFailure::IdentityIncomplete)?;
        let snapshot = json!({
            "item_id": normalized.item_id,
            // The original V1 item remains frozen verbatim. The canonical
            // companion is the deterministic Direct boundary projection used
            // by current readers; no legacy meaning is discarded.
            "resource_item": item,
            "canonical_resource_item": normalized,
        });
        let manifest = legacy_manifest(
            LEGACY_ITEM_FIELD_ID,
            "item_id",
            ResourceIndexPipelineFieldScope::ResourceItem,
            &classification_id,
            reviewed_at_unix_ms,
        )?;
        let payload = legacy_accepted_payload(LegacyAcceptedInput {
            resource_id,
            item_id: &normalized.item_id,
            parent_item_id: Some(&package_id),
            session_id: &session_id,
            source_fence_sha256: &source_fence_sha256,
            identity,
            classification_id: &classification_id,
            field_id: LEGACY_ITEM_FIELD_ID,
            field_value: snapshot,
            manifest: &manifest,
            reviewed_at_unix_ms,
            expected_source_revision: document.document_revision,
            target_kind: ResourceStage1PendingResourceTargetKind::Item,
            mechanical_label: normalized
                .source_labels
                .first()
                .map(String::as_str)
                .unwrap_or(normalized.item_id.as_str()),
            containing_group: normalized.containing_group.as_deref(),
        })?;
        let section = crate::build_stage1_direct_published_section_with_sources(
            &payload, &manifest, &locators,
        )
        .map_err(|_| LegacyMigrationFailure::PublicationInvalid)?;
        normalized.knowledge_indexed = false;
        normalized_items.push(normalized);
        sections.push(
            serde_json::to_value(section)
                .map_err(|_| LegacyMigrationFailure::PublicationInvalid)?,
        );
    }

    if document.package_semantics != ResourceManagerPackageLlmSemantics::default() {
        let classification_id = document
            .package_semantics
            .category
            .and_then(|category| serde_json::to_value(category).ok())
            .and_then(|value| value.as_str().map(str::to_owned))
            .unwrap_or_else(|| "legacy.package".to_owned());
        let manifest = legacy_manifest(
            LEGACY_PACKAGE_FIELD_ID,
            "package_name",
            ResourceIndexPipelineFieldScope::ResourcePackage,
            &classification_id,
            reviewed_at_unix_ms,
        )?;
        let payload = legacy_accepted_payload(LegacyAcceptedInput {
            resource_id,
            item_id: &package_id,
            parent_item_id: None,
            session_id: &session_id,
            source_fence_sha256: &source_fence_sha256,
            identity: json!({"package_name": document.source_snapshot.package_name}),
            classification_id: &classification_id,
            field_id: LEGACY_PACKAGE_FIELD_ID,
            field_value: json!({
                "package_name": document.source_snapshot.package_name,
                "semantics": document.package_semantics,
            }),
            manifest: &manifest,
            reviewed_at_unix_ms,
            expected_source_revision: document.document_revision,
            target_kind: ResourceStage1PendingResourceTargetKind::Package,
            mechanical_label: &document.source_snapshot.package_name,
            containing_group: None,
        })?;
        let package_locator = ResourceIndexSourceLocator {
            relative_ref: ".".to_owned(),
            kind: ResourceBoundaryEntryKind::Directory,
            size_bytes: None,
            modified_at_unix_ms: document.source_snapshot.folder_modified_at_unix_ms,
        };
        let section = crate::build_stage1_direct_published_section_with_sources(
            &payload,
            &manifest,
            &[package_locator],
        )
        .map_err(|_| LegacyMigrationFailure::PublicationInvalid)?;
        sections.push(
            serde_json::to_value(section)
                .map_err(|_| LegacyMigrationFailure::PublicationInvalid)?,
        );
    }

    normalized_items.sort_by(|left, right| left.item_id.cmp(&right.item_id));
    document.items = normalized_items;
    document.published_sections.extend(sections);
    Ok(document.items.len() as u64)
}

fn legacy_item_ineligible_reason(
    item: &ResourceManagerResourceItem,
    document: &yichen_contracts::ResourceIndexDocument,
) -> ResourceManagerStage2AdmissionStatus {
    if legacy_identity(item).is_none() {
        return ResourceManagerStage2AdmissionStatus::IdentityIncomplete;
    }
    if item
        .llm_semantics
        .category
        .as_deref()
        .map(str::trim)
        .is_none_or(str::is_empty)
    {
        return ResourceManagerStage2AdmissionStatus::ClassificationUnresolved;
    }
    if document.index_stage.fact_snapshot.is_none()
        || document
            .index_stage
            .receipts
            .facts
            .as_ref()
            .is_none_or(|receipt| {
                receipt.status != yichen_contracts::ResourceIndexStageReceiptStatus::Completed
            })
    {
        return ResourceManagerStage2AdmissionStatus::FactsNotPublished;
    }
    ResourceManagerStage2AdmissionStatus::HistoricalTerminal
}

fn legacy_identity(item: &ResourceManagerResourceItem) -> Option<Value> {
    let title = item
        .llm_semantics
        .names
        .official_original_names
        .iter()
        .chain(item.llm_semantics.name.iter())
        .chain(item.llm_semantics.names.chinese_names.iter())
        .chain(item.llm_semantics.names.english_names.iter())
        .map(String::as_str)
        .map(str::trim)
        .find(|value| !value.is_empty())?;
    if item
        .llm_semantics
        .creators
        .iter()
        .any(|creator| creator.trim().is_empty())
    {
        return None;
    }
    Some(json!({
        "original_title": title,
        "responsible_entities": item.llm_semantics.creators,
        "names": item.llm_semantics.names,
    }))
}

fn normalize_legacy_formal_item(
    item: &ResourceManagerResourceItem,
    package: &crate::ResourceCredentialPackage,
) -> Result<(ResourceManagerResourceItem, Vec<ResourceIndexSourceLocator>), LegacyMigrationFailure>
{
    if item.source_refs.is_empty() {
        return Err(LegacyMigrationFailure::SourceRefsMissing);
    }
    if item.source_refs.iter().any(|source| {
        !matches!(
            source.role.as_str(),
            "resource_boundary" | "candidate_source" | "primary" | "package_root"
        )
    }) {
        return Err(LegacyMigrationFailure::SourceRoleUnsupported);
    }
    let mut locators = Vec::with_capacity(item.source_refs.len());
    let mut seen = std::collections::BTreeSet::new();
    for source in &item.source_refs {
        if !seen.insert(source.relative_ref.as_str()) {
            return Err(LegacyMigrationFailure::SourceRefDuplicate);
        }
        let entry = package
            .manifest
            .entries
            .iter()
            .find(|entry| entry.relative_ref == source.relative_ref)
            .ok_or(LegacyMigrationFailure::ManifestEntryMissing)?;
        if entry.kind == ResourceBoundaryEntryKind::File && entry.size_bytes.is_none() {
            return Err(LegacyMigrationFailure::ManifestFileSizeMissing);
        }
        locators.push(ResourceIndexSourceLocator {
            relative_ref: entry.relative_ref.clone(),
            kind: entry.kind,
            size_bytes: entry.size_bytes,
            modified_at_unix_ms: entry.modified_at_unix_ms,
        });
    }
    locators.sort_by(|left, right| left.relative_ref.cmp(&right.relative_ref));
    let boundary_kind = match locators.as_slice() {
        [entry] => match entry.kind {
            ResourceBoundaryEntryKind::File => ResourceBoundaryKind::SingleFile,
            ResourceBoundaryEntryKind::Directory => ResourceBoundaryKind::Directory,
            ResourceBoundaryEntryKind::Virtual => ResourceBoundaryKind::Virtual,
        },
        _ => ResourceBoundaryKind::MultipleEntries,
    };
    if item.boundary_kind.is_some_and(|current| {
        current != boundary_kind
            && !(boundary_kind == ResourceBoundaryKind::MultipleEntries
                && current == ResourceBoundaryKind::Directory)
    }) {
        return Err(LegacyMigrationFailure::BoundaryKindConflict);
    }
    let mut normalized = item.clone();
    normalized.boundary_kind = Some(boundary_kind);
    normalized.source_refs = locators
        .iter()
        .map(|locator| yichen_contracts::ResourceManagerSourceRef {
            relative_ref: locator.relative_ref.clone(),
            role: "resource_boundary".to_owned(),
        })
        .collect();
    normalized
        .validate()
        .map_err(|_| LegacyMigrationFailure::ItemInvalid)?;
    Ok((normalized, locators))
}

fn legacy_manifest(
    field_id: &str,
    required_property: &str,
    scope: ResourceIndexPipelineFieldScope,
    classification_id: &str,
    created_at_unix_ms: u64,
) -> Result<ResourceIndexSchemaManifest, LegacyMigrationFailure> {
    let field_definitions = vec![ResourceIndexPipelineFieldContract {
        field_id: field_id.to_owned(),
        display_name: "Legacy credential snapshot".to_owned(),
        explanation: "Exact structured value retained by the completed legacy credential index."
            .to_owned(),
        filling_requirement: "This value is immutable compatibility evidence.".to_owned(),
        value_type: ResourceIndexPipelineFieldValueType::JsonObject,
        cardinality: ResourceIndexPipelineFieldCardinality::Single,
        minimum_values: 1,
        maximum_values: 1,
        json_object_contract: Some(ResourceIndexPipelineJsonObjectContract {
            allow_additional_properties: true,
            properties: vec![ResourceIndexPipelineJsonObjectPropertyContract {
                property_id: required_property.to_owned(),
                display_name: required_property.to_owned(),
                explanation: "Stable identity retained from the credential.".to_owned(),
                filling_requirement: "Must equal the enclosing published record.".to_owned(),
                value_type: ResourceIndexPipelineFieldValueType::Text,
                cardinality: ResourceIndexPipelineFieldCardinality::Single,
                minimum_values: 1,
                maximum_values: 1,
            }],
        }),
        scope,
        producer: ResourceIndexPipelineFieldProducer::Policy,
        unknown_policy: ResourceIndexPipelineUnknownPolicy::Forbidden,
        evidence_requirement: ResourceIndexPipelineEvidenceRequirement::None,
        index_projection: ResourceIndexPipelineFieldIndexProjection::ReferenceOnly,
        quality_rules: Vec::new(),
        activation_profiles: Vec::new(),
    }];
    let classification_definitions = vec![ResourceIndexClassificationDefinition {
        classification_id: classification_id.to_owned(),
        display_name: classification_id.to_owned(),
        explanation: "Classification retained exactly from the completed legacy credential index."
            .to_owned(),
    }];
    let mut manifest = ResourceIndexSchemaManifest {
        schema_manifest_sha256: String::new(),
        stage_id: RESOURCE_STAGE1_DIRECT_PUBLICATION_STAGE_ID.to_owned(),
        schema_id: RESOURCE_STAGE1_REVIEW_PROJECTION_SCHEMA_ID.to_owned(),
        schema_version: u64::from(RESOURCE_STAGE1_REVIEW_PROJECTION_SCHEMA_VERSION),
        field_definitions,
        classification_definitions,
        created_at_unix_ms,
    };
    manifest.schema_manifest_sha256 = resource_index_schema_manifest_sha256(&manifest)
        .map_err(|_| LegacyMigrationFailure::PublicationInvalid)?;
    manifest
        .validate()
        .map_err(|_| LegacyMigrationFailure::PublicationInvalid)?;
    Ok(manifest)
}

struct LegacyAcceptedInput<'a> {
    resource_id: u64,
    item_id: &'a str,
    parent_item_id: Option<&'a str>,
    session_id: &'a str,
    source_fence_sha256: &'a str,
    identity: Value,
    classification_id: &'a str,
    field_id: &'a str,
    field_value: Value,
    manifest: &'a ResourceIndexSchemaManifest,
    reviewed_at_unix_ms: u64,
    expected_source_revision: u64,
    target_kind: ResourceStage1PendingResourceTargetKind,
    mechanical_label: &'a str,
    containing_group: Option<&'a str>,
}

fn legacy_accepted_payload(
    input: LegacyAcceptedInput<'_>,
) -> Result<ResourceStage1AcceptedReviewPayload, LegacyMigrationFailure> {
    let automatic_payload_sha256 = sha256_json(&input.field_value);
    let mut boundary = ResourceStage1PendingResource {
        session_id: input.session_id.to_owned(),
        generation: 1,
        candidate_id: input.item_id.to_owned(),
        draft_revision: 1,
        version_state: ResourceStage1PendingResourceVersionState::Confirmed,
        target_kind: input.target_kind,
        parent_candidate_id: input.parent_item_id.map(str::to_owned),
        mechanical_label: input.mechanical_label.to_owned(),
        relation: if input.target_kind == ResourceStage1PendingResourceTargetKind::Package {
            ResourceStage1PendingResourceRelation::Standalone
        } else {
            ResourceStage1PendingResourceRelation::Primary
        },
        containing_group: input.containing_group.map(str::to_owned),
        source_node_refs: vec![format!(
            "legacy_source_{}",
            &sha256_json(&(input.item_id, input.source_fence_sha256))[..24]
        )],
        component_refs: Vec::new(),
        attachment_refs: Vec::new(),
        excluded_refs: Vec::new(),
        snapshot_selectors: Vec::new(),
        boundary_state: ResourceStage1BoundaryState::Ready,
        boundary_note: None,
        source_fence_sha256: input.source_fence_sha256.to_owned(),
        schema_id: "resource.stage1.pending".to_owned(),
        schema_version: 1,
        writer_run_id: LEGACY_MIGRATION_PRODUCER.to_owned(),
        writer_revision: 1,
        row_sha256: String::new(),
    };
    boundary.row_sha256 = sha256_json(&boundary);
    let field = ResourceStage1AcceptedField {
        field_id: input.field_id.to_owned(),
        status: ResourceStage1AcceptedFieldStatus::Value,
        value: Some(input.field_value.clone()),
        provenance: Vec::new(),
        human_decision_ref: None,
    };
    let mut record = ResourceStage1AcceptedReviewRecord {
        record_id: format!(
            "legacy_record_{}",
            &sha256_json(&(input.resource_id, input.item_id, input.source_fence_sha256))[..32]
        ),
        session_id: input.session_id.to_owned(),
        generation: 1,
        resource_id: input.resource_id,
        item_id: input.item_id.to_owned(),
        stage_id: RESOURCE_STAGE1_DIRECT_PUBLICATION_STAGE_ID.to_owned(),
        publication_revision: 1,
        source_draft_revision: 1,
        expected_source_revision: input.expected_source_revision,
        source_fence_sha256: input.source_fence_sha256.to_owned(),
        automatic_payload_sha256,
        schema_manifest_sha256: input.manifest.schema_manifest_sha256.clone(),
        canonical_content_sha256: String::new(),
        boundary,
        identity: input.identity.clone(),
        identity_provenance: Vec::new(),
        identity_human_decision_ref: None,
        classification_id: input.classification_id.to_owned(),
        classification_provenance: Vec::new(),
        classification_human_decision_ref: None,
        fields: vec![field],
        reviewed_at_unix_ms: input.reviewed_at_unix_ms,
    };
    record.canonical_content_sha256 = resource_stage1_accepted_canonical_content_sha256(&record)
        .map_err(|_| LegacyMigrationFailure::PublicationInvalid)?;
    let mut operator_decision = ResourceStage1OperatorDecision::Fact {
        confirmed_draft_revision: 1,
        identity_decision: ResourceStage1IdentityDecision::Replace {
            value: input.identity,
        },
        classification_decision: ResourceStage1ClassificationDecision::Replace {
            classification_id: input.classification_id.to_owned(),
        },
        field_decisions: vec![ResourceStage1FieldDecision {
            field_id: input.field_id.to_owned(),
            decision: ResourceStage1FieldDecisionKind::Replace {
                value: input.field_value,
            },
        }],
        operator_revision: 1,
        reviewed_record_sha256: None,
    };
    let reviewed_record_sha256 =
        ResourceStage1AcceptedReviewPayload::canonical_reviewed_record_sha256(
            &record,
            &operator_decision,
        )
        .map_err(|_| LegacyMigrationFailure::PublicationInvalid)?;
    let ResourceStage1OperatorDecision::Fact {
        reviewed_record_sha256: digest,
        ..
    } = &mut operator_decision
    else {
        unreachable!();
    };
    *digest = Some(reviewed_record_sha256.clone());
    let payload = ResourceStage1AcceptedReviewPayload {
        reviewed_record_sha256,
        record,
        operator_decision,
    };
    payload
        .validate()
        .map_err(|_| LegacyMigrationFailure::PublicationInvalid)?;
    Ok(payload)
}

fn validate_request(
    credential_path: &Path,
    resource_id: u64,
    now_unix_ms: u64,
) -> Result<(), CredentialStage2AdmissionError> {
    if resource_id == 0 || now_unix_ms == 0 || !credential_path.is_absolute() {
        return Err(admission_error(
            CredentialStage2AdmissionErrorKind::InvalidRequest,
        ));
    }
    Ok(())
}

fn sha256_json(value: &impl Serialize) -> String {
    format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(value).expect("credential values serialize"))
    )
}

const fn admission_error(
    kind: CredentialStage2AdmissionErrorKind,
) -> CredentialStage2AdmissionError {
    CredentialStage2AdmissionError { kind }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    use serde_json::json;
    use yichen_contracts::{
        RESOURCE_CREDENTIAL_SCHEMA_ID, RESOURCE_CREDENTIAL_SCHEMA_VERSION,
        RESOURCE_INDEX_DOCUMENT_LEGACY_SCHEMA_VERSION, RESOURCE_INDEX_DOCUMENT_SCHEMA_ID,
        RESOURCE_INDEX_DOCUMENT_SCHEMA_VERSION, RESOURCE_MANIFEST_FILE, RESOURCE_STAGE2_SCHEMA_ID,
        RESOURCE_STAGE2_SCHEMA_VERSION, ResourceBoundaryEntry, ResourceBoundaryManifest,
        ResourceCredential, ResourceExtensionDeclaration, ResourceIndexArtifactAvailability,
        ResourceIndexArtifactKind, ResourceIndexArtifactOrigin, ResourceIndexArtifactRef,
        ResourceIndexDocument, ResourceIndexDocumentProvenance, ResourceIndexPipelineCategory,
        ResourceIndexPublishedRecordKey, ResourceIndexSourceSnapshot,
        ResourceManagerFactCompleteness, ResourceManagerItemLlmSemantics,
        ResourceManagerItemNameSemantics, ResourceManagerItemScriptFacts,
        ResourceManagerPackageScriptFacts, ResourceManagerResourceItem, ResourceManagerSourceRef,
        ResourceStage2AcceptedField, ResourceStage2AcceptedFieldStatus,
        ResourceStage2AcceptedReviewRecord, ResourceStage2Stage1SourceRef,
    };

    use super::*;
    use crate::stage2::{
        RESOURCE_STAGE2_PUBLICATION_STAGE_ID, RESOURCE_STAGE2_SEED_DEFAULT_CLASSIFICATION_ID,
        resolve_stage2_pipeline, seed_stage2_catalogs,
    };
    use crate::stage2_publication::{BuildStage2PublicationRequest, build_stage2_publication};
    use crate::temporary_index_commit::{
        TEMPORARY_INDEX_EXTENSION_NAMESPACE, TEMPORARY_INDEX_EXTENSION_REF,
    };
    use crate::{ResourceCredentialPackage, read_package, write_new_package};

    struct Fixture {
        root: std::path::PathBuf,
        credential: std::path::PathBuf,
    }

    impl Fixture {
        fn new(label: &str, title: Option<&str>, creators: Vec<String>) -> Self {
            static SEQUENCE: AtomicU64 = AtomicU64::new(1);
            let root = std::env::temp_dir().join(format!(
                "yichen-credential-authority-{label}-{}-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .expect("fixture clock")
                    .as_nanos(),
                SEQUENCE.fetch_add(1, Ordering::Relaxed),
            ));
            fs::create_dir(&root).expect("fixture root");
            let credential = root.join("legacy.ycr");
            let index_bytes = legacy_index_bytes(title, creators);
            let package = ResourceCredentialPackage {
                credential: ResourceCredential {
                    schema_id: RESOURCE_CREDENTIAL_SCHEMA_ID.to_owned(),
                    schema_version: RESOURCE_CREDENTIAL_SCHEMA_VERSION,
                    resource_id: 41,
                    credential_revision: 1,
                    created_at_unix_ms: 10,
                    updated_at_unix_ms: 10,
                    display_name: "Legacy Book".to_owned(),
                    boundary_kind: ResourceBoundaryKind::Directory,
                    primary_entry: ".".to_owned(),
                    manifest_ref: RESOURCE_MANIFEST_FILE.to_owned(),
                    extensions: BTreeMap::from([(
                        TEMPORARY_INDEX_EXTENSION_NAMESPACE.to_owned(),
                        ResourceExtensionDeclaration {
                            metadata_ref: TEMPORARY_INDEX_EXTENSION_REF.to_owned(),
                            schema_ref: Some(RESOURCE_INDEX_DOCUMENT_SCHEMA_ID.to_owned()),
                            size_bytes: index_bytes.len() as u64,
                        },
                    )]),
                },
                manifest: ResourceBoundaryManifest {
                    schema_id: "yichen.resource_manifest".to_owned(),
                    schema_version: RESOURCE_CREDENTIAL_SCHEMA_VERSION,
                    resource_id: 41,
                    credential_revision: 1,
                    container_relative_root: ".".to_owned(),
                    primary_entry: ".".to_owned(),
                    entries: vec![
                        ResourceBoundaryEntry {
                            relative_ref: ".".to_owned(),
                            kind: ResourceBoundaryEntryKind::Directory,
                            media_type: None,
                            size_bytes: None,
                            modified_at_unix_ms: Some(10),
                        },
                        ResourceBoundaryEntry {
                            relative_ref: "book.pdf".to_owned(),
                            kind: ResourceBoundaryEntryKind::File,
                            media_type: Some("application/pdf".to_owned()),
                            size_bytes: Some(100),
                            modified_at_unix_ms: Some(10),
                        },
                    ],
                    include_rules: vec!["book.pdf".to_owned()],
                    exclude_rules: Vec::new(),
                    associated_files: Vec::new(),
                },
                extension_metadata: BTreeMap::from([(
                    TEMPORARY_INDEX_EXTENSION_NAMESPACE.to_owned(),
                    index_bytes,
                )]),
            };
            write_new_package(&credential, &package).expect("legacy credential");
            Self { root, credential }
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn legacy_index_bytes(title: Option<&str>, creators: Vec<String>) -> Vec<u8> {
        let document = ResourceIndexDocument {
            schema_id: RESOURCE_INDEX_DOCUMENT_SCHEMA_ID.to_owned(),
            schema_version: RESOURCE_INDEX_DOCUMENT_SCHEMA_VERSION,
            document_revision: 7,
            source_snapshot: ResourceIndexSourceSnapshot {
                package_name: "Legacy Book".to_owned(),
                credential_revision: 1,
                folder_modified_at_unix_ms: Some(10),
                total_size_bytes: Some(100),
                captured_at_unix_ms: 20,
            },
            package_script_facts: ResourceManagerPackageScriptFacts {
                boundary_kind: ResourceBoundaryKind::Directory,
                primary_entry_ref: ".".to_owned(),
                folder_modified_at_unix_ms: Some(10),
                indexed_folder_modified_at_unix_ms: Some(10),
                total_size_bytes: Some(100),
                observed_at_unix_ms: 20,
                extractor_id: "legacy.extractor".to_owned(),
                extractor_version: "1".to_owned(),
                completeness: ResourceManagerFactCompleteness::Complete,
            },
            package_semantics: ResourceManagerPackageLlmSemantics {
                category: Some(ResourceIndexPipelineCategory::DocumentText),
                short_summary: Some("One exact legacy package summary".to_owned()),
                ..Default::default()
            },
            items: vec![ResourceManagerResourceItem {
                item_id: "item-1".to_owned(),
                source_labels: vec![".".to_owned()],
                boundary_kind: Some(ResourceBoundaryKind::Directory),
                containing_group: None,
                indexing_note: String::new(),
                source_refs: vec![ResourceManagerSourceRef {
                    relative_ref: ".".to_owned(),
                    // This is the actual fallback role emitted by the V1
                    // temporary direct-index writer, not a current Direct
                    // fixture disguised as a legacy one.
                    role: "package_root".to_owned(),
                }],
                script_facts: ResourceManagerItemScriptFacts {
                    total_size_bytes: 100,
                    modified_at_unix_ms: Some(10),
                    inspected_at_unix_ms: 20,
                    detected_formats: vec!["pdf".to_owned()],
                    facets: Vec::new(),
                    completeness: ResourceManagerFactCompleteness::Complete,
                    lightweight_technical: None,
                },
                llm_semantics: ResourceManagerItemLlmSemantics {
                    names: ResourceManagerItemNameSemantics {
                        official_original_names: title.map(str::to_owned).into_iter().collect(),
                        ..Default::default()
                    },
                    name: title.map(str::to_owned),
                    description: Some("Exact legacy description".to_owned()),
                    category: Some("resource.document".to_owned()),
                    creators,
                    pipeline_fields: BTreeMap::from([(
                        "legacy.custom_fact".to_owned(),
                        json!({"kept": true}),
                    )]),
                    ..Default::default()
                },
                knowledge_indexed: false,
                information_indexed: false,
            }],
            artifact_refs: vec![ResourceIndexArtifactRef {
                artifact_id: "legacy-review".to_owned(),
                item_id: Some("item-1".to_owned()),
                field_id: "legacy.review".to_owned(),
                kind: ResourceIndexArtifactKind::RelatedArticle,
                origin: ResourceIndexArtifactOrigin::ExternalSource,
                title: "Legacy review".to_owned(),
                lead: "Legacy review lead".to_owned(),
                summary: "Legacy review summary".to_owned(),
                source_urls: vec!["https://example.com/legacy-review".to_owned()],
                sha256: None,
                body_bytes: None,
                extension_namespace: None,
                extension_ref: None,
                availability: ResourceIndexArtifactAvailability::SourceOnly,
            }],
            orphaned_artifacts: Vec::new(),
            published_sections: Vec::new(),
            index_stage: Default::default(),
            provenance: ResourceIndexDocumentProvenance {
                run_id: "legacy-run-1".to_owned(),
                pipeline_id: "legacy.pipeline".to_owned(),
                pipeline_version: 1,
                script_producers: vec!["legacy.extractor".to_owned()],
                semantic_producers: vec!["legacy.model".to_owned()],
                committed_at_unix_ms: 20,
            },
        };
        let mut value = serde_json::to_value(document).expect("current-shaped fixture");
        let object = value.as_object_mut().expect("document object");
        object.insert(
            "schema_version".to_owned(),
            json!(RESOURCE_INDEX_DOCUMENT_LEGACY_SCHEMA_VERSION),
        );
        object.remove("orphaned_artifacts");
        object.remove("published_sections");
        object.remove("index_stage");
        serde_json::to_vec(&value).expect("previous-build index document")
    }

    fn current_stage2_section(
        roster: &Stage1DirectPublishedRoster,
        source: ResourceStage2Stage1SourceRef,
    ) -> yichen_contracts::ResourceStage2PublishedSection {
        stage2_section(roster, source, 1, true)
    }

    fn stage2_section(
        roster: &Stage1DirectPublishedRoster,
        source: ResourceStage2Stage1SourceRef,
        publication_revision: u64,
        include_information: bool,
    ) -> yichen_contracts::ResourceStage2PublishedSection {
        let item = roster.items.first().expect("one direct item");
        let (classifications, pipelines) = seed_stage2_catalogs(1).expect("seed stage2 catalogs");
        let resolved = resolve_stage2_pipeline(
            &classifications,
            &pipelines,
            RESOURCE_STAGE2_SEED_DEFAULT_CLASSIFICATION_ID,
        )
        .expect("resolve stage2 pipeline");
        let manifest = resolved.pipeline.output_manifest.clone();
        let accepted = ResourceStage2AcceptedReviewRecord {
            pending_id: "pending-1".to_owned(),
            session_id: "session-1".to_owned(),
            source: source.clone(),
            classification_id: resolved.classification.classification_id.clone(),
            classification_explanation: resolved.classification.explanation.clone(),
            output_manifest_sha256: manifest.schema_manifest_sha256.clone(),
            accepted_revision: publication_revision,
            fields: manifest
                .field_definitions
                .iter()
                .map(|contract| {
                    let values = if include_information {
                        match contract.field_id.as_str() {
                            "resource_definition" => {
                                vec![Value::String("当前资源的正式说明".to_owned())]
                            }
                            "encyclopedia" => vec![json!({
                                "article": "当前资源的正式百科正文",
                            })],
                            "comment" => vec![json!({
                                "kind": "评论",
                                "title": "一篇正式评论",
                                "author": "评论作者",
                                "url": "https://example.com/comment",
                                "full_text": "评论正式原文",
                            })],
                            "text_academic_assessment" => vec![json!({
                                "kind": "学术评价",
                                "title": "一篇正式学术评价",
                                "author": "学术作者",
                                "url": "https://example.com/text_academic_assessment",
                                "full_text": "学术评价正式原文",
                            })],
                            _ => Vec::new(),
                        }
                    } else {
                        Vec::new()
                    };
                    ResourceStage2AcceptedField {
                        field_id: contract.field_id.clone(),
                        field_contract: contract.clone(),
                        status: if values.is_empty() {
                            ResourceStage2AcceptedFieldStatus::NotApplicable
                        } else {
                            ResourceStage2AcceptedFieldStatus::Accepted
                        },
                        source_refs: (!values.is_empty())
                            .then(|| format!("https://example.com/{}", contract.field_id))
                            .into_iter()
                            .collect(),
                        values,
                        candidate_writer_run_id: None,
                        verification_writer_run_id: None,
                        human_modified: false,
                        decision_reason: String::new(),
                    }
                })
                .collect(),
            accepted_at_unix_ms: 16 + publication_revision,
        };
        let key = ResourceIndexPublishedRecordKey {
            record_id: format!("stage2-record-{publication_revision}"),
            resource_id: roster.resource_id,
            item_id: item.item_id.clone(),
            stage_id: RESOURCE_STAGE2_PUBLICATION_STAGE_ID.to_owned(),
            schema_id: RESOURCE_STAGE2_SCHEMA_ID.to_owned(),
            schema_version: u64::from(RESOURCE_STAGE2_SCHEMA_VERSION),
            publication_revision,
            source_digest: yichen_contracts::resource_stage2_source_digest(&source)
                .expect("source digest"),
            canonical_content_sha256:
                yichen_contracts::resource_stage2_accepted_canonical_content_sha256(&accepted)
                    .expect("accepted digest"),
            field_catalog_sha256: yichen_contracts::resource_index_field_catalog_sha256(&manifest)
                .expect("field catalog digest"),
            classification_catalog_sha256:
                yichen_contracts::resource_index_classification_catalog_sha256(&manifest)
                    .expect("classification catalog digest"),
            schema_manifest_sha256: manifest.schema_manifest_sha256.clone(),
        };
        build_stage2_publication(BuildStage2PublicationRequest {
            owner_id: "owner-1".to_owned(),
            publication_id: format!("publication-{publication_revision}"),
            pending_revision: publication_revision,
            key,
            data_revision: publication_revision,
            index_revision: publication_revision,
            manifest,
            accepted,
            identity: json!({}),
            source_locators: Vec::new(),
            expected_catalog_generation: 1,
            expected_resource_revision: 1,
            expected_source_revision: 1,
            idempotency_key: format!("idempotency-{publication_revision}"),
            now_unix_ms: 16 + publication_revision,
        })
        .expect("build current stage2 publication")
        .section
    }

    fn stage2_source_from_roster(
        item: &crate::stage1_direct::Stage1DirectPublishedRosterEntry,
    ) -> ResourceStage2Stage1SourceRef {
        ResourceStage2Stage1SourceRef {
            record_id: item.record_id.clone(),
            publication_revision: item.publication_revision,
            data_revision: item.data_revision,
            index_revision: item.index_revision,
            stage_id: item.stage_id.clone(),
            schema_manifest_sha256: item.schema_manifest_sha256.clone(),
        }
    }

    #[test]
    fn previous_build_completed_fact_index_upgrades_once_without_model_work() {
        let fixture = Fixture::new(
            "complete",
            Some("The Legacy Book"),
            vec!["Example Author".to_owned()],
        );

        let first = reconcile_credential_index_authority(&fixture.credential, 41, 100)
            .expect("lossless first-import upgrade");
        assert!(matches!(
            first.migration,
            CredentialIndexMigrationOutcome::UpgradedLegacyDirect {
                from_document_revision: 7,
                to_document_revision: 8,
                migrated_item_count: 1,
            }
        ));
        assert_eq!(
            first.items,
            [ResourceManagerStage2ItemAdmission::new(
                "item-1".to_owned(),
                ResourceManagerStage2AdmissionStatus::Eligible,
            )]
        );
        assert_eq!(first.roster.as_ref().expect("direct roster").items.len(), 1);

        let upgraded_bytes = fs::read(&fixture.credential).expect("upgraded bytes");
        let package = read_package(&fixture.credential).expect("upgraded credential");
        assert_eq!(package.credential.credential_revision, 2);
        let document = read_existing_index_document(&package)
            .expect("index read")
            .expect("index document");
        assert_eq!(document.document_revision, 8);
        assert_eq!(
            document.schema_version,
            RESOURCE_INDEX_DOCUMENT_SCHEMA_VERSION
        );
        assert_eq!(document.published_sections.len(), 2);
        assert_eq!(document.index_stage, Default::default());
        assert_eq!(document.artifact_refs[0].artifact_id, "legacy-review");
        assert_eq!(
            document.items[0].llm_semantics.description.as_deref(),
            Some("Exact legacy description")
        );
        assert_eq!(
            document.items[0].llm_semantics.pipeline_fields["legacy.custom_fact"],
            json!({"kept": true})
        );
        assert_eq!(document.items[0].source_refs[0].role, "resource_boundary");
        let item_section = document
            .published_sections
            .iter()
            .filter_map(|raw| {
                serde_json::from_value::<yichen_contracts::ResourceIndexPublishedSection>(
                    raw.clone(),
                )
                .ok()
            })
            .find(|section| section.data.accepted.item_id == "item-1")
            .expect("migrated item section");
        let compatibility_value = item_section
            .data
            .accepted
            .fields
            .iter()
            .find(|field| field.field_id == LEGACY_ITEM_FIELD_ID)
            .and_then(|field| field.value.as_ref())
            .expect("frozen compatibility item");
        assert_eq!(
            compatibility_value["resource_item"]["source_refs"][0]["role"],
            json!("package_root"),
            "the exact V1 item remains frozen even though the current projection is canonical"
        );
        assert!(
            document.items[0]
                .llm_semantics
                .pipeline_fields
                .contains_key("stage1_direct.identity")
        );

        let second = reconcile_credential_index_authority(&fixture.credential, 41, 200)
            .expect("idempotent reopen");
        assert_eq!(second.migration, CredentialIndexMigrationOutcome::Current);
        assert_eq!(
            fs::read(&fixture.credential).expect("stable bytes"),
            upgraded_bytes,
            "an already-current credential must not be rewritten during refresh"
        );
    }

    #[test]
    fn incomplete_previous_build_index_stays_historical_and_names_exact_reason() {
        let fixture = Fixture::new("incomplete", None, vec!["Example Author".to_owned()]);
        let before = fs::read(&fixture.credential).expect("legacy bytes");

        let admission = reconcile_credential_index_authority(&fixture.credential, 41, 100)
            .expect("read-only historical result");

        assert!(matches!(
            admission.migration,
            CredentialIndexMigrationOutcome::HistoricalTerminal {
                reason: ResourceManagerStage2AdmissionStatus::IdentityIncomplete,
                ref reason_code,
            } if reason_code == "resource.stage2.migration.identity_incomplete"
        ));
        assert_eq!(
            admission.items[0].reason_code,
            "resource.stage2.admission.identity_incomplete"
        );
        assert!(admission.roster.is_none());
        assert_eq!(
            fs::read(&fixture.credential).expect("unchanged legacy bytes"),
            before,
            "an incomplete legacy credential must not receive fabricated Direct records"
        );
    }

    #[test]
    fn legacy_manifest_gap_is_terminal_with_exact_reason_and_no_rewrite() {
        let fixture = Fixture::new(
            "manifest-gap",
            Some("The Legacy Book"),
            vec!["Example Author".to_owned()],
        );
        let mut package = read_package(&fixture.credential).expect("legacy credential");
        let bytes = package
            .extension_metadata
            .get(TEMPORARY_INDEX_EXTENSION_NAMESPACE)
            .expect("legacy index extension");
        let mut value: Value = serde_json::from_slice(bytes).expect("legacy index json");
        value["items"][0]["source_refs"][0]["relative_ref"] = json!("missing.pdf");
        let missing_manifest_bytes = serde_json::to_vec(&value).expect("legacy index json");
        package.extension_metadata.insert(
            TEMPORARY_INDEX_EXTENSION_NAMESPACE.to_owned(),
            missing_manifest_bytes.clone(),
        );
        package
            .credential
            .extensions
            .get_mut(TEMPORARY_INDEX_EXTENSION_NAMESPACE)
            .expect("legacy index declaration")
            .size_bytes = missing_manifest_bytes.len() as u64;
        replace_package(&fixture.credential, &package).expect("fixture mutation");
        let before = fs::read(&fixture.credential).expect("legacy bytes");

        let admission = reconcile_credential_index_authority(&fixture.credential, 41, 100)
            .expect("read-only historical result");

        assert!(matches!(
            admission.migration,
            CredentialIndexMigrationOutcome::HistoricalTerminal {
                reason: ResourceManagerStage2AdmissionStatus::HistoricalTerminal,
                ref reason_code,
            } if reason_code == "resource.stage2.migration.manifest_entry_missing"
        ));
        assert_eq!(
            admission.items[0].reason_code,
            "resource.stage2.admission.historical_terminal"
        );
        assert!(admission.roster.is_none());
        assert_eq!(
            fs::read(&fixture.credential).expect("unchanged legacy bytes"),
            before,
            "a legacy credential with unprovable source identity must remain byte-for-byte unchanged"
        );
    }

    #[test]
    fn current_direct_structure_without_publication_is_facts_not_published() {
        let bytes = legacy_index_bytes(None, Vec::new());
        let mut document =
            crate::decode_resource_index_document(&bytes).expect("legacy fixture decode");
        document.index_stage = Default::default();

        let admissions = project_resource_stage2_admissions(&document, 41);

        assert_eq!(
            admissions,
            [ResourceManagerStage2ItemAdmission::new(
                "item-1".to_owned(),
                ResourceManagerStage2AdmissionStatus::FactsNotPublished,
            )]
        );
    }

    #[test]
    fn direct_information_completion_requires_a_valid_current_stage1_receipt() {
        let fixture = Fixture::new(
            "stage2-completion",
            Some("The Legacy Book"),
            vec!["Example Author".to_owned()],
        );
        reconcile_credential_index_authority(&fixture.credential, 41, 100)
            .expect("upgrade to direct authority");
        let package = read_package(&fixture.credential).expect("upgraded credential");
        let document = read_existing_index_document(&package)
            .expect("read index")
            .expect("direct index document");
        let roster = project_stage1_direct_published_roster(&document, 41)
            .expect("valid direct roster")
            .expect("direct roster present");
        let source = stage2_source_from_roster(roster.items.first().expect("one direct item"));

        let mut current = document.clone();
        current.published_sections.push(
            serde_json::to_value(current_stage2_section(&roster, source.clone()))
                .expect("section serializes"),
        );
        let evidence = project_resource_stage2_completion_evidence(&current, 41);
        assert_eq!(evidence.len(), 1);
        assert_eq!(evidence[0].item_id, "item-1");
        assert_eq!(evidence[0].record_id, "stage2-record-1");
        assert_eq!(evidence[0].accepted_at_unix_ms, 17);
        assert_eq!(
            project_resource_information_completion_item_ids(&current, 41),
            ["item-1".to_owned()].into_iter().collect()
        );
        let previews = project_resource_stage2_information_previews(&current, 41);
        let preview = previews.get("item-1").expect("current information preview");
        assert_eq!(
            preview.resource_definition.as_deref(),
            Some("当前资源的正式说明")
        );
        assert_eq!(
            preview.encyclopedia_article.as_deref(),
            Some("当前资源的正式百科正文")
        );
        assert_eq!(
            preview
                .comment
                .as_ref()
                .map(|value| value.full_text.as_str()),
            Some("评论正式原文")
        );
        assert_eq!(
            preview
                .text_academic_assessment
                .as_ref()
                .map(|value| value.full_text.as_str()),
            Some("学术评价正式原文")
        );

        let mut newer_empty = current.clone();
        newer_empty.published_sections.push(
            serde_json::to_value(stage2_section(&roster, source.clone(), 2, false))
                .expect("newer empty section serializes"),
        );
        assert!(
            project_resource_stage2_information_previews(&newer_empty, 41).is_empty(),
            "a newer explicit empty publication must not expose an older field value"
        );

        let mut stale_source = source.clone();
        stale_source.record_id = "stale-stage1-record".to_owned();
        let mut stale = document.clone();
        stale.published_sections.push(
            serde_json::to_value(current_stage2_section(&roster, stale_source))
                .expect("stale section serializes"),
        );
        assert!(project_resource_stage2_completion_evidence(&stale, 41).is_empty());
        assert!(project_resource_information_completion_item_ids(&stale, 41).is_empty());
        assert!(project_resource_stage2_information_previews(&stale, 41).is_empty());

        let mut invalid_section = current_stage2_section(&roster, source);
        invalid_section.data.accepted.accepted_at_unix_ms = 18;
        let mut invalid = document;
        invalid
            .published_sections
            .push(serde_json::to_value(invalid_section).expect("invalid section serializes"));
        assert!(project_resource_stage2_completion_evidence(&invalid, 41).is_empty());
        assert!(project_resource_information_completion_item_ids(&invalid, 41).is_empty());
    }
}
