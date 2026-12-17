#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use getrandom::fill;
use sha2::{Digest, Sha256};
use yichen_contracts::{
    FileReferenceCapability, FileReferenceKind, RESOURCE_CHECKSUMS_FILE, RESOURCE_CREDENTIAL_FILE,
    RESOURCE_CREDENTIAL_MAX_EXTENSION_BYTES, RESOURCE_CREDENTIAL_MAX_EXTENSIONS,
    RESOURCE_CREDENTIAL_SCHEMA_VERSION, RESOURCE_INDEX_DOCUMENT_SCHEMA_ID, RESOURCE_MANIFEST_FILE,
    ResourceBoundaryManifest, ResourceCredential, ResourceCredentialChecksums,
    ResourceExtensionDeclaration,
};
use yichen_files::{ControlledFileRegistry, FileAccessScope};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

mod associated_output;
mod boundary_review_fact_transition;
mod credential_authority;
pub mod content_fields;
pub mod content_catalogue;
pub mod content_index;
mod database_index_authority;
pub mod external_collection;
mod fact_patch;
pub mod fact_research_v4;
mod fact_review_queue;
mod fact_review_refill;
mod fact_review_unit;
pub mod fact_stage;
mod fact_structure_transition;
mod facts;
mod index_artifacts;
mod index_document;
mod index_output;
mod information_package;
mod invalid_credential_resolution;
mod lightweight_technical_facts;
mod location;
mod manager;
mod obsolete_field_cleanup;
mod parse_output;
mod parsing;
mod pipeline;
mod pipeline_field_io;
mod pipeline_local;
mod pipeline_registry;
mod pipeline_runtime;
mod planner;
pub mod prompt_catalog_runtime;
pub mod resource_boundary_index;
mod resource_boundary_projection;
mod resource_classification;
pub mod resource_control_plane;
pub mod resource_control_plane_live;
mod resource_item_discovery;
pub mod resource_mutation;
pub mod resource_review;
pub mod resource_task_observation;
mod review_ipc;
mod review_only_commit;
pub mod stage1_direct;
mod stage1_direct_commit;
pub mod stage1_direct_prompts;
mod stage1_direct_publication;
mod stage1_structure_commit;
pub mod stage2;
pub mod stage2_publication;
pub mod stage2_publication_commit;
pub mod stage2_read_adapter;
pub mod stage2_review;
pub mod stage2_storage;
pub mod stage3;
pub mod stage3_service;
pub mod stage3_storage;
pub mod stage3_tool_service;
mod technical_facets;

pub use stage1_direct::{
    ResourceStructureSessionBuildInput, Stage1DirectFormalProjectionState,
    Stage1DirectPublishedRoster, Stage1DirectPublishedRosterEntry,
    Stage1DirectPublishedRosterError, Stage1DirectPublishedRosterErrorKind,
    project_stage1_direct_formal_projection_state, project_stage1_direct_published_roster,
    read_stage1_direct_formal_projection_state, read_stage1_direct_published_roster,
    stage1_workflow_presentation,
};
pub use stage1_direct_commit::{
    Stage1DirectPublicationCommitError, Stage1DirectPublicationCommitErrorKind,
    Stage1DirectPublicationCommitRequest, Stage1DirectPublicationCommitResult,
    commit_stage1_direct_publication_session,
};
pub use stage1_direct_publication::{
    Stage1DirectPublicationError, Stage1DirectPublicationErrorKind, Stage1DirectPublicationReceipt,
    Stage1DirectPublishedSectionInspection, Stage1DirectPublishedSectionMerge,
    advance_stage1_direct_publication_pair, build_stage1_direct_published_section,
    build_stage1_direct_published_section_with_sources, inspect_stage1_direct_published_section,
    mark_stage1_direct_publication_pair_error, merge_stage1_direct_published_section,
};
pub use unified_index_reader::{
    ResourceIndexReadError, ResourceIndexReadErrorKind, ResourceIndexReadService,
    stage1_field_contract_update_detected,
};
pub mod staged_execution_envelope;
pub mod staged_index_runtime;
mod storage;
pub mod temporary_direct_index;
pub mod temporary_index_commit;
mod tools;
mod unified_index_reader;
pub mod workbench_cancel_outbox;

pub use boundary_review_fact_transition::{
    ResourceIndexBoundaryFactTransitionError, ResourceIndexBoundaryFactTransitionErrorKind,
    ResourceIndexBoundaryFactTransitionRequest, ResourceIndexBoundaryFactTransitionResult,
    prepare_resource_index_boundary_fact_transition,
};
pub use credential_authority::{
    CredentialIndexMigrationOutcome, CredentialStage2Admission, CredentialStage2AdmissionError,
    CredentialStage2AdmissionErrorKind, CredentialStage2CompletionEvidence,
    read_credential_stage2_admission, read_credential_stage2_completion_evidence,
    reconcile_credential_index_authority,
};
pub use database_index_authority::{
    RESOURCE_DATABASE_COPY_DIRECTORY, RESOURCE_DATABASE_DIRECTORY, RESOURCE_DATABASE_MANAGED_ROOT,
    ResourceDatabaseAuthorityError, ResourceDatabaseAuthorityErrorKind,
    ResourceDatabaseCommitRequest, ResourceDatabaseCommitResult,
    ResourceDatabaseCompletionInspection, ResourceDatabaseGateItem, ResourceDatabasePublishRequest,
    ResourceDatabasePublishedDocument, ResourceDatabaseRelativePaths,
    commit_resource_database_index, commit_resource_database_index_with_admission, database_index_relative_paths,
    inspect_resource_database_completion, publish_resource_database_index,
    read_all_resource_database_documents, read_resource_database_document,
    read_resource_database_formal_items, read_resource_database_gate_items,
    read_resource_database_publication_head, read_resource_database_publication_heads,
    read_resource_database_published_document, resolve_current_resource_database_source,
    resource_database_item_projection_sha256, resource_database_single_file_ref,
};
pub use fact_patch::{
    ResourceIndexFactPatchCommitError, ResourceIndexFactPatchCommitErrorKind,
    ResourceIndexFactPatchCommitRequest, ResourceIndexFactPatchCommitResult,
    commit_resource_index_fact_patch,
};
pub use fact_research_v4::{
    RESOURCE_FACT_RESEARCH_V4_ENGINE_VERSION, RESOURCE_FACT_RESEARCH_V4_MAX_BUSINESS_STEPS,
    RESOURCE_FACT_RESEARCH_V4_SCHEMA_ID, RESOURCE_FACT_RESEARCH_V4_SCHEMA_VERSION,
    ResourceFactResearchApplyDisposition, ResourceFactResearchCommitUnit,
    ResourceFactResearchCommitUnitKind, ResourceFactResearchCompletedUnit,
    ResourceFactResearchItemAudit, ResourceFactResearchPromptMetadata,
    ResourceFactResearchPromptSource, ResourceFactResearchReleasePlan,
    ResourceFactResearchReleaseReason, ResourceFactResearchRestartDisposition,
    ResourceFactResearchReviewQueueGate, ResourceFactResearchStepKind,
    ResourceFactResearchToolReceipt, ResourceFactResearchV4Action,
    ResourceFactResearchV4Checkpoint, ResourceFactResearchV4Error, ResourceFactResearchV4ErrorKind,
    ResourceFactResearchV4Start, ResourceFactResearchValidationDiagnostic,
    ResourceFactResearchValidationKind, ResourceFactResearchWorkbenchSource,
};
pub use fact_review_queue::{
    RESOURCE_INDEX_PENDING_REVIEW_SCHEMA_ID, RESOURCE_INDEX_PENDING_REVIEW_SCHEMA_VERSION,
    ResourceIndexAcceptedFactReviewPayload, ResourceIndexPendingBoundaryReviewPayload,
    ResourceIndexPendingFactReviewPayload, ResourceIndexPendingReviewBody,
    ResourceIndexPendingReviewError, ResourceIndexPendingReviewErrorKind,
    ResourceIndexPendingReviewPayload, attach_resource_index_pending_fact_search_diagnostics,
    build_accepted_fact_review_payload, build_accepted_fact_review_payload_with_items,
    build_pending_boundary_review_payload, build_pending_fact_review_payload,
    build_pending_fact_review_payload_with_intent,
    project_resource_index_pending_fact_refill_draft, publish_reviewed_fact_payloads,
    resource_index_boundary_review_fence_sha256, resource_index_document_canonical_sha256,
    resource_index_pending_boundary_automatic_sha256, resource_index_pending_fact_automatic_sha256,
    resource_index_pending_review_automatic_sha256,
    validate_resource_index_pending_fact_refill_transition,
};
pub use fact_review_refill::{
    RESOURCE_INDEX_FACT_REVIEW_REFILL_PLAN_SCHEMA_ID,
    RESOURCE_INDEX_FACT_REVIEW_REFILL_PLAN_SCHEMA_VERSION, ResourceIndexFactReviewRefillCompletion,
    ResourceIndexFactReviewRefillError, ResourceIndexFactReviewRefillErrorKind,
    ResourceIndexFactReviewRefillPlan, ResourceIndexFactReviewRefillTarget,
    ResourceIndexFactReviewRefillTargetKind, build_resource_index_fact_review_refill_plan,
    merge_resource_index_fact_review_refill_completion,
    validate_resource_index_fact_review_refill_plan_against_record,
    validate_resource_index_fact_review_refill_replacement,
};
pub use fact_review_unit::{
    ResourceIndexFactReviewUnitError, ResourceIndexFactReviewUnitErrorKind,
    ResourceIndexFactReviewUnitScope, build_resource_index_fact_review_scopes,
    build_resource_index_fact_review_units, resource_index_fact_review_internal_group_key,
    resource_index_fact_review_unit_id, resource_index_fact_review_unit_sha256,
    validate_resource_index_fact_review_units,
};
pub use fact_structure_transition::{
    ResourceIndexFactStructureTransitionError, ResourceIndexFactStructureTransitionErrorKind,
    ResourceIndexFactStructureTransitionRequest, ResourceIndexFactStructureTransitionResult,
    prepare_resource_index_fact_structure_transition,
};
pub use facts::{ResourceLocalFactError, ResourceLocalFactErrorKind, ResourceLocalFactExtractor};
pub use index_artifacts::{
    RESOURCE_INDEX_ARTIFACT_EXTENSION_NAMESPACE_PREFIX,
    RESOURCE_INDEX_ARTIFACT_EXTENSION_REF_PREFIX, ResourceIndexArtifactCandidate,
    ResourceIndexArtifactReadError, ResourceIndexArtifactReadErrorKind, read_index_artifact,
};
pub use index_document::{
    ResourceIndexDocumentCodecError, ResourceIndexDocumentCodecErrorKind,
    decode_resource_index_document, encode_resource_index_document,
};
pub use index_output::{
    ResourceIndexOutputError, ResourceIndexOutputErrorKind, ResourceIndexOutputService,
};
pub use information_package::{ResourceInformationPackageBuilder, ResourceInformationPackageError};
pub use invalid_credential_resolution::{
    RESOURCE_INVALID_CREDENTIAL_RESOLUTION_CONFLICT_CODE,
    RESOURCE_INVALID_CREDENTIAL_RESOLUTION_FROZEN_FAILED_CODE,
    RESOURCE_INVALID_CREDENTIAL_RESOLUTION_PENDING_CODE,
    ResourceManagerInvalidCredentialFileReconcileResult, apply_invalid_credential_resolution_file,
    build_invalid_credential_resolution_intent, inspect_invalid_credential_resolution_file,
    invalid_credential_resolution_intent_sha256,
};
pub use lightweight_technical_facts::{ResourceSourceDisposition, resource_source_disposition};
pub use location::{
    LocalResourceLocationOpener, ResourceAccessError, ResourceAccessErrorKind,
    ResourceAccessService, ResourceLocationCache,
};
#[cfg(feature = "temporary-auth-bypass")]
pub use manager::{
    DirectoryCredentialPackageRequest, ManagedDirectoryCredentialEntry,
    build_directory_credential_package,
};
pub use manager::{
    RESOURCE_CREDENTIAL_ARCHIVE_FILE, RESOURCE_CREDENTIAL_TEMPLATE_FILE,
    RESOURCE_MANAGER_USER_METADATA_EXTENSION_NAMESPACE, ResourceManagerCredentialAcquirer,
    ResourceManagerDiscovery, ResourceManagerError, ResourceManagerErrorKind,
    ResourceManagerUserMetadataProjection, SingleFileCredentialPackageRequest,
    build_single_file_credential_package, claim_manager_credential_template, icon_media_type,
    is_manager_credential_template, normalize_manager_credential_for_index,
    read_manager_item_user_metadata, read_manager_item_user_metadata_projection,
    read_manager_resource_at_credential_path, reassign_manager_resource_identity,
    refresh_manager_known_resource, resource_manager_source_is_missing,
    update_manager_item_user_metadata,
};
pub use obsolete_field_cleanup::{
    ObsoleteFieldCleanupError, ObsoleteFieldCleanupErrorKind, ObsoleteFieldCleanupRequest,
    ObsoleteFieldCleanupResult, cleanup_obsolete_resource_fields,
};
pub use parse_output::{
    ResourceParseArtifactError, ResourceParseArtifactErrorKind, ResourceParseArtifactService,
};
pub use parsing::{
    ResourceParseBudgetLedger, ResourceParsingError, ResourceParsingErrorKind,
    ResourceParsingPlanner, ResourceTextChunk, ResourceTextSource, ResourceTextSourceService,
};
pub use pipeline::{
    RESOURCE_INDEX_PIPELINE_CATALOG_GENERATION, ResourceIndexPipelineCompileError,
    ResourceIndexPipelineCompileErrorKind, ResourceIndexPipelineOperationRegistry,
    builtin_resource_index_operation_registry, builtin_stage1_identity_field_definitions,
    compile_resource_index_pipeline_catalog,
    compile_resource_index_pipeline_catalog_with_operations,
    resource_index_pipeline_batch_snapshot, resource_index_pipeline_batch_snapshot_from_catalog,
    resource_index_pipeline_catalog,
};
pub use pipeline_field_io::{
    RESOURCE_INDEX_PIPELINE_FIELD_INPUT_MAX_BYTES, RESOURCE_INDEX_PIPELINE_FIELD_OUTPUT_MAX_BYTES,
    RESOURCE_INDEX_PIPELINE_FIELD_RECORD_MAX_BYTES, RESOURCE_INDEX_PIPELINE_JSON_VALUE_MAX_BYTES,
    RESOURCE_INDEX_PIPELINE_LONG_TEXT_MAX_BYTES, ResourceIndexEvidencePolicy,
    ResourceIndexFieldIoError, ResourceIndexFieldIoErrorKind, ResourceIndexFieldValue,
    ResourceIndexFieldValueStatus, ResourceIndexItemNodeBatchOutput,
    ResourceIndexItemNodeFieldOutput, ResourceIndexNodeFieldOutput,
    build_pipeline_field_repair_request, build_pipeline_field_request,
    build_pipeline_field_request_with_max_output_tokens, build_pipeline_item_field_request,
    build_pipeline_item_field_request_with_max_output_tokens,
    build_pipeline_semantic_completion_request, parse_pipeline_field_output,
    parse_pipeline_field_output_with_evidence_policy, parse_pipeline_item_field_output,
    validate_pipeline_node_field_values,
};
pub use pipeline_local::project_local_pipeline_field_value;
pub use pipeline_registry::{
    RESOURCE_INDEX_PIPELINE_REGISTRY_DIRECTORY,
    RESOURCE_INDEX_PIPELINE_REGISTRY_MAX_DIRECTORY_ENTRIES, ResourceIndexPipelineRegistryLoad,
    ResourceIndexPipelineRegistryRejection, load_resource_index_pipeline_registry,
};
pub use pipeline_runtime::{
    RESOURCE_INDEX_PIPELINE_CHECKPOINT_FIXED_OVERHEAD_MAX_BYTES,
    RESOURCE_INDEX_PIPELINE_CHECKPOINT_INVALID_CODE, RESOURCE_INDEX_PIPELINE_CHECKPOINT_MAX_BYTES,
    RESOURCE_INDEX_PIPELINE_CONTEXT_SCHEMA_ID, RESOURCE_INDEX_PIPELINE_CONTEXT_SCHEMA_VERSION,
    RESOURCE_INDEX_PIPELINE_ENGINE_UNKNOWN_CODE, RESOURCE_INDEX_PIPELINE_ENGINE_UNSUPPORTED_CODE,
    RESOURCE_INDEX_PIPELINE_ENGINE_VERSION, RESOURCE_INDEX_PIPELINE_MAX_LLM_WORK,
    RESOURCE_INDEX_PIPELINE_STAGED_ENGINE_VERSION,
    RESOURCE_INDEX_STAGED_LEGACY_LOGICAL_LLM_MAX_CALLS,
    RESOURCE_INDEX_STAGED_LOGICAL_LLM_MAX_CALLS, ResourceIndexPipelineCheckpointDecodeError,
    ResourceIndexPipelineCheckpointDecodeErrorKind, ResourceIndexPipelineCheckpointEngine,
    ResourceIndexPipelineCheckpointHeader, ResourceIndexPipelineFrozenNodeRoute,
    ResourceIndexPipelineFrozenRouteEntry, ResourceIndexPipelineItemMaterialization,
    ResourceIndexPipelineItemOutputCheckpoint, ResourceIndexPipelineItemSearchEvidence,
    ResourceIndexPipelineMaterializedNode, ResourceIndexPipelinePackageOutputCheckpoint,
    ResourceIndexPipelineRunCheckpoint, ResourceIndexPipelineRuntimeSelection,
    ResourceIndexPipelineSearchEvidenceCheckpoint, ResourceIndexPipelineSemanticCoverage,
    ResourceIndexPipelineStage1FactsBinding, ResourceIndexPipelineWork,
    ResourceIndexPipelineWorkKind, decode_resource_index_pipeline_v2_checkpoint,
    inspect_resource_index_item_semantic_coverage,
    inspect_resource_index_pipeline_checkpoint_header, materialize_resource_index_item_pipeline,
    materialize_resource_index_item_pipeline_before,
    materialize_resource_index_item_pipeline_before_with_stage1,
    materialize_resource_index_item_pipeline_with_stage1, pipeline_step_replaced_by_stage1_facts,
    resource_index_advance_submission_retry_request,
    resource_index_effective_logical_llm_previous_started_steps,
    resource_index_effective_logical_llm_previous_step_ids,
    resource_index_legacy_submission_semantic_step_id, resource_index_logical_llm_step_id,
    resource_index_request_matches_legacy_submission_variant,
    resource_index_request_matches_submission_variant, resource_index_submission_retry_step_id,
    resource_index_submission_semantic_step_id,
};
pub use planner::{
    ResourceBoundaryPlanner, ResourceBoundaryPlannerError, ResourceBoundaryPlannerErrorKind,
};
pub use resource_boundary_projection::{
    ResourceBoundaryProjectionError, ResourceBoundaryProjectionErrorKind,
    materialize_resource_boundary_item_projection, materialize_resource_boundary_projection,
    restore_reviewed_resource_boundary_checkpoint,
};
pub use resource_classification::{
    RESOURCE_CLASSIFICATION_CONFIRMATION_THRESHOLD_BPS, ResourceIndexClassificationDecision,
    ResourceIndexClassificationError, ResourceIndexClassificationErrorKind,
    ResourceIndexItemClassificationDecision, ResourceIndexItemClassificationResolution,
    build_resource_classification_request, build_resource_classification_request_from_snapshot,
    build_resource_classification_request_from_snapshot_with_max_output_tokens,
    parse_resource_classification_output, parse_resource_classification_output_from_snapshot,
};
pub use resource_item_discovery::{
    RESOURCE_ITEM_DISCOVERY_MAX_ITEMS, RESOURCE_ITEM_IDENTITY_BASIS_VERSION,
    ResourceItemDiscoveryError, ResourceItemDiscoveryErrorKind, ResourceItemDiscoveryProjection,
    discover_resource_item_candidates, discover_resource_item_candidates_with_fingerprint,
    discover_resource_item_candidates_with_fingerprint_controlled,
    prepare_resource_item_rediscovery_input,
};
pub use review_ipc::{
    ResourceIndexReviewConversionError, ResourceIndexReviewConversionErrorKind,
    ResourceIndexValidatedBoundaryReviewTransition, ResourceIndexValidatedFactStructureTransition,
    resource_index_accepted_fact_from_save_decision,
    resource_index_boundary_transition_from_save_decision,
    resource_index_fact_structure_transition_from_save_decision,
    resource_index_review_load_result_from_records, resource_index_review_unit_view_from_record,
};
pub use review_only_commit::{
    ResourceIndexReviewOnlyCommitError, ResourceIndexReviewOnlyCommitErrorKind,
    ResourceIndexReviewOnlyCommitRequest, ResourceIndexReviewOnlyCommitResult,
    ResourceIndexReviewPublicationInspection, commit_resource_index_reviewed_fact_unit,
    inspect_resource_index_reviewed_fact_publication, project_resource_index_review_commit,
};
pub use stage1_structure_commit::{
    Stage1StructureLoadError, build_stage1_structure_load_result,
    Stage1StructureCommitError, Stage1StructureCommitErrorKind, Stage1StructureCommitRequest,
    Stage1StructureCommitResult, commit_stage1_structure_selection,
};
pub use storage::{
    AbandonPreparedStage1DirectBindingForRecoveryRequest, BeginPendingFactReviewRefillRequest,
    CancelPreparedStage1DirectBindingForIndexRunRequest,
    CompareAndSwapStage1DirectPublicationPairRequest,
    CreateStage1DirectSessionForClaimedRunRequest,
    CreateStage1DirectSessionFromFormalStructureForClaimedRunRequest,
    CreateStage1DirectSessionFromPublishedRosterForClaimedRunRequest,
    DiscardPendingReviewUnitRequest, DiscardPendingReviewUnitResult,
    EnqueuePendingReviewUnitRequest, EnqueuePendingReviewUnitResult,
    FinalizeInvalidCredentialResolutionRequest, FinalizeInvalidCredentialResolutionResult,
    FinishPendingFactReviewRefillRequest, MarkStage1DirectPublicationSourceChangedRequest,
    PostgresResourceIdentityStore, PrepareInvalidCredentialResolutionRequest,
    PrepareInvalidCredentialResolutionResult, RESOURCE_INDEX_RESTART_FROZEN_CODE,
    RESOURCE_INDEX_REVIEW_PENDING_CODE, RESOURCE_INDEX_REVIEW_REFILL_RESTART_DISCARDED_CODE,
    ReconcileInvalidCredentialResolutionRequest, ReconcileInvalidCredentialResolutionResult,
    ReconcileStage1DirectWorkbenchForIndexRunRequest, ReplacePendingBoundaryWithFactUnitsRequest,
    ReplacePendingBoundaryWithFactUnitsResult, ReplacePendingFactReviewFromRefillRequest,
    ReplacePendingFactReviewFromRefillResult, ReplacePendingFactSetWithFactUnitsRequest,
    ReplacePendingFactSetWithFactUnitsResult, ResourceCredentialLocationRecord,
    ResourceIdentityError, ResourceIdentityErrorKind, ResourceIdentityRecord,
    ResourceIdentityState, ResourceIndexPendingReviewDraftRef,
    ResourceIndexPendingReviewLoadedRecord, ResourceIndexPendingReviewPublicationReceipt,
    ResourceIndexPendingReviewPublishReconciliation, ResourceIndexPendingReviewPublishStart,
    ResourceIndexPendingReviewRecord, ResourceIndexPendingReviewResilientLoad,
    ResourceIndexPendingReviewStatus, ResourceIndexPendingReviewUnitKind,
    ResourceIndexReviewRefillCheckpointRecord, ResourceIndexReviewRefillCheckpointStatus,
    ResourceLogicExternalPackageLocationRecord, ResourceLogicFolderDeleteRecord,
    ResourceLogicPackageLocationRecord, ResourceLogicPackageMoveDisposition,
    ResourceManagerCatalogLocatorRecord, ResourceManagerCatalogRecord,
    ResourceManagerCatalogRuntimeRecord, ResourceManagerCatalogTryLoadError,
    ResourceManagerIndexBatchRecord, ResourceManagerIndexClaim, ResourceManagerIndexClaimSource,
    ResourceManagerRecoverableIndexRun, ResourceManagerRecoverableIndexRunOrigin,
    ResourceStructureRunReceipt, ResourceStructureTaskDiagnostic, ResourceStructureTaskPhase,
    ResourceStructureTaskRecord, SavePendingReviewDraftRequest,
    SavePendingReviewDraftResult,
    Stage1DirectBindingRevisionHead, Stage1DirectParentRuntimeDiagnostic,
    Stage1DirectPublicationClaim, Stage1DirectPublicationSessionDisposition,
    Stage1DirectPublicationSessionReconcileResult, Stage1DirectReviewLoadResult,
    Stage1DirectReviewOpenResult, Stage1DirectReviewSaveResult, Stage1DirectRuntimeSnapshot,
    Stage1DirectSessionIndexRunLookup, Stage1DirectStructureReviewEnsureResult,
    Stage1DirectWorkbenchHandoffResult, Stage1PreSessionTimeoutDisposition, StageIndexBatchRequest,
    StageIndexBatchesRequest, SubmitStage1DirectBindingForIndexRunRequest,
    UpdatePendingFactReviewRefillCheckpointRequest, resource_migration_set,
};
pub use tools::{
    RESOURCE_ASSOCIATED_PREVIEW_TOOL_ID, RESOURCE_CREDENTIAL_READ_TOOL_ID,
    RESOURCE_FACTS_READ_TOOL_ID, RESOURCE_PRIMARY_PREVIEW_TOOL_ID, ResourceToolError,
    ResourceToolErrorKind, ResourceToolService, resource_tool_package,
};

const MAX_PACKAGE_BYTES: u64 = 2_097_152;
const MAX_CORE_FILE_BYTES: u64 = 524_288;
// This directory is internal coordination state and cannot itself contain credentials.
const CREDENTIAL_LOCK_DIRECTORY_NAME: &str = "yichen-resource-credential-locks-v1";
#[cfg(windows)]
const STALE_LOCK_AGE: Duration = Duration::from_secs(15);
#[cfg(not(windows))]
const STALE_LOCK_AGE: Duration = Duration::from_secs(300);

#[derive(Clone)]
pub struct ResourceCredentialPackage {
    pub credential: ResourceCredential,
    pub manifest: ResourceBoundaryManifest,
    pub extension_metadata: BTreeMap<String, Vec<u8>>,
}

pub(crate) fn rebind_package_index_document(
    package: &mut ResourceCredentialPackage,
    package_name: &str,
    credential_revision: u64,
) -> Result<(), ResourceCredentialError> {
    use temporary_index_commit::{
        TEMPORARY_INDEX_EXTENSION_NAMESPACE, TEMPORARY_INDEX_EXTENSION_REF,
    };

    let declaration = package
        .credential
        .extensions
        .get(TEMPORARY_INDEX_EXTENSION_NAMESPACE);
    let bytes = package
        .extension_metadata
        .get(TEMPORARY_INDEX_EXTENSION_NAMESPACE);
    let (Some(declaration), Some(bytes)) = (declaration, bytes) else {
        if declaration.is_some() || bytes.is_some() {
            return Err(error(ResourceCredentialErrorKind::InvalidPackage));
        }
        return Ok(());
    };
    if declaration.metadata_ref != TEMPORARY_INDEX_EXTENSION_REF
        || declaration.schema_ref.as_deref() != Some(RESOURCE_INDEX_DOCUMENT_SCHEMA_ID)
        || declaration.size_bytes != bytes.len() as u64
    {
        return Err(error(ResourceCredentialErrorKind::InvalidPackage));
    }

    let document = decode_resource_index_document(bytes)
        .map_err(|_| error(ResourceCredentialErrorKind::InvalidPackage))?;
    let rebound = index_document::rebind_resource_index_document_source(
        &document,
        package_name,
        package.credential.resource_id,
        credential_revision,
    )
    .map_err(|_| error(ResourceCredentialErrorKind::InvalidPackage))?;
    let encoded = encode_resource_index_document(&rebound)
        .map_err(|_| error(ResourceCredentialErrorKind::InvalidPackage))?;
    package.credential.extensions.insert(
        TEMPORARY_INDEX_EXTENSION_NAMESPACE.to_owned(),
        ResourceExtensionDeclaration {
            metadata_ref: TEMPORARY_INDEX_EXTENSION_REF.to_owned(),
            schema_ref: Some(RESOURCE_INDEX_DOCUMENT_SCHEMA_ID.to_owned()),
            size_bytes: encoded.len() as u64,
        },
    );
    package
        .extension_metadata
        .insert(TEMPORARY_INDEX_EXTENSION_NAMESPACE.to_owned(), encoded);
    Ok(())
}

pub fn reassign_imported_package(
    package: &ResourceCredentialPackage,
    new_resource_id: u64,
    now_unix_ms: u64,
) -> Result<ResourceCredentialPackage, ResourceCredentialError> {
    package
        .credential
        .validate()
        .map_err(|_| error(ResourceCredentialErrorKind::InvalidPackage))?;
    package
        .manifest
        .validate_with(&package.credential)
        .map_err(|_| error(ResourceCredentialErrorKind::InvalidPackage))?;
    if new_resource_id == 0 || now_unix_ms == 0 {
        return Err(error(ResourceCredentialErrorKind::InvalidPackage));
    }
    let mut reassigned = package.clone();
    reassigned.credential.resource_id = new_resource_id;
    reassigned.credential.credential_revision = 1;
    reassigned.credential.created_at_unix_ms = now_unix_ms;
    reassigned.credential.updated_at_unix_ms = now_unix_ms;
    reassigned.manifest.resource_id = new_resource_id;
    reassigned.manifest.credential_revision = 1;
    let display_name = reassigned.credential.display_name.clone();
    rebind_package_index_document(&mut reassigned, &display_name, 1)?;
    package_files(&reassigned)?;
    Ok(reassigned)
}

impl fmt::Debug for ResourceCredentialPackage {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ResourceCredentialPackage")
            .field("resource_id", &self.credential.resource_id)
            .field("credential_revision", &self.credential.credential_revision)
            .field("extension_count", &self.extension_metadata.len())
            .finish()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResourceCredentialReadStatus {
    Valid,
    Corrupt,
    UnsupportedVersion,
}

#[derive(Debug)]
pub struct ResourceCredentialReadReport {
    pub status: ResourceCredentialReadStatus,
    pub package: Option<ResourceCredentialPackage>,
    pub error_kind: Option<ResourceCredentialErrorKind>,
}

impl ResourceCredentialReadReport {
    #[must_use]
    pub fn valid(package: ResourceCredentialPackage) -> Self {
        Self {
            status: ResourceCredentialReadStatus::Valid,
            package: Some(package),
            error_kind: None,
        }
    }

    #[must_use]
    pub const fn failed(
        status: ResourceCredentialReadStatus,
        error_kind: ResourceCredentialErrorKind,
    ) -> Self {
        Self {
            status,
            package: None,
            error_kind: Some(error_kind),
        }
    }
}

pub struct ResourceCredentialService<'a> {
    registry: &'a ControlledFileRegistry,
    writer: Mutex<()>,
}

impl<'a> ResourceCredentialService<'a> {
    #[must_use]
    pub const fn new(registry: &'a ControlledFileRegistry) -> Self {
        Self {
            registry,
            writer: Mutex::new(()),
        }
    }

    pub fn create(
        &self,
        target_reference_id: &str,
        scope: &FileAccessScope,
        package: &ResourceCredentialPackage,
        now_unix_ms: u64,
    ) -> Result<(), ResourceCredentialError> {
        let _writer = self.writer()?;
        let target = self
            .registry
            .resolve(
                target_reference_id,
                scope,
                FileReferenceCapability::Create,
                now_unix_ms,
            )
            .map_err(|_| error(ResourceCredentialErrorKind::ReferenceRejected))?;
        require_ycr_file(target.as_path(), target.kind())?;
        let _file_lock = CredentialFileLock::acquire(target.as_path())?;
        write_new_package(target.as_path(), package)?;
        self.registry
            .commit_created(target_reference_id, scope, now_unix_ms)
            .map_err(|_| error(ResourceCredentialErrorKind::CommitFailed))?;
        Ok(())
    }

    pub fn read(
        &self,
        reference_id: &str,
        scope: &FileAccessScope,
        now_unix_ms: u64,
    ) -> Result<ResourceCredentialReadReport, ResourceCredentialError> {
        let _writer = self.writer()?;
        let target = self.existing_path(
            reference_id,
            scope,
            FileReferenceCapability::Read,
            now_unix_ms,
        )?;
        let _file_lock = CredentialFileLock::acquire(&target)?;
        recover_backup(&target)?;
        Ok(match read_package(&target) {
            Ok(package) => ResourceCredentialReadReport::valid(package),
            Err(failure) if failure.kind == ResourceCredentialErrorKind::UnsupportedVersion => {
                ResourceCredentialReadReport::failed(
                    ResourceCredentialReadStatus::UnsupportedVersion,
                    failure.kind,
                )
            }
            Err(failure) => ResourceCredentialReadReport::failed(
                ResourceCredentialReadStatus::Corrupt,
                failure.kind,
            ),
        })
    }

    pub fn inspect(
        &self,
        reference_id: &str,
        scope: &FileAccessScope,
        now_unix_ms: u64,
    ) -> Result<ResourceCredentialReadReport, ResourceCredentialError> {
        let target = self.existing_path(
            reference_id,
            scope,
            FileReferenceCapability::Read,
            now_unix_ms,
        )?;
        Ok(match read_package(&target) {
            Ok(package) => ResourceCredentialReadReport::valid(package),
            Err(failure) if failure.kind == ResourceCredentialErrorKind::UnsupportedVersion => {
                ResourceCredentialReadReport::failed(
                    ResourceCredentialReadStatus::UnsupportedVersion,
                    failure.kind,
                )
            }
            Err(failure) => ResourceCredentialReadReport::failed(
                ResourceCredentialReadStatus::Corrupt,
                failure.kind,
            ),
        })
    }

    pub fn revise(
        &self,
        reference_id: &str,
        scope: &FileAccessScope,
        expected_revision: u64,
        package: &ResourceCredentialPackage,
        now_unix_ms: u64,
    ) -> Result<(), ResourceCredentialError> {
        let _writer = self.writer()?;
        let target = self.existing_path(
            reference_id,
            scope,
            FileReferenceCapability::Write,
            now_unix_ms,
        )?;
        let _file_lock = CredentialFileLock::acquire(&target)?;
        recover_backup(&target)?;
        let current = read_package(&target)?;
        if current.credential.credential_revision != expected_revision
            || package.credential.resource_id != current.credential.resource_id
            || package.credential.created_at_unix_ms != current.credential.created_at_unix_ms
            || package.credential.credential_revision != expected_revision.saturating_add(1)
        {
            return Err(error(ResourceCredentialErrorKind::RevisionConflict));
        }
        replace_package(&target, package)
    }

    /// Internal recovery primitive for a credential whose archive can no
    /// longer be revised because the current package is unreadable. The caller
    /// must supply the complete reconstructed package and bind it to the
    /// durable resource identity it is recovering. No desktop command exposes
    /// this operation during the current test phase.
    #[doc(hidden)]
    pub fn regenerate(
        &self,
        reference_id: &str,
        scope: &FileAccessScope,
        expected_resource_id: u64,
        package: &ResourceCredentialPackage,
        now_unix_ms: u64,
    ) -> Result<(), ResourceCredentialError> {
        if expected_resource_id == 0
            || package.credential.resource_id != expected_resource_id
            || package.manifest.resource_id != expected_resource_id
        {
            return Err(error(ResourceCredentialErrorKind::InvalidPackage));
        }
        package_files(package)?;
        let _writer = self.writer()?;
        let target = self.existing_path(
            reference_id,
            scope,
            FileReferenceCapability::Write,
            now_unix_ms,
        )?;
        let _file_lock = CredentialFileLock::acquire(&target)?;
        recover_backup(&target)?;
        if let Ok(current) = read_package(&target)
            && current.credential.resource_id != expected_resource_id
        {
            return Err(error(ResourceCredentialErrorKind::RevisionConflict));
        }
        replace_package(&target, package)
    }

    fn writer(&self) -> Result<std::sync::MutexGuard<'_, ()>, ResourceCredentialError> {
        self.writer
            .lock()
            .map_err(|_| error(ResourceCredentialErrorKind::StateUnavailable))
    }

    fn existing_path(
        &self,
        reference_id: &str,
        scope: &FileAccessScope,
        capability: FileReferenceCapability,
        now_unix_ms: u64,
    ) -> Result<PathBuf, ResourceCredentialError> {
        let resolved = self
            .registry
            .resolve(reference_id, scope, capability, now_unix_ms)
            .or_else(|_| {
                self.registry
                    .resolve_recovery_file(reference_id, scope, now_unix_ms)
            })
            .map_err(|_| error(ResourceCredentialErrorKind::ReferenceRejected))?;
        require_ycr_file(resolved.as_path(), resolved.kind())?;
        Ok(resolved.as_path().to_path_buf())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResourceCredentialErrorKind {
    InvalidPackage,
    ReferenceRejected,
    NotCredentialFile,
    ArchiveTooLarge,
    ArchiveStructureInvalid,
    ChecksumMismatch,
    UnsupportedVersion,
    RevisionConflict,
    IoFailure,
    CommitFailed,
    RandomUnavailable,
    StateUnavailable,
    WriteLocked,
}

pub struct ResourceCredentialError {
    kind: ResourceCredentialErrorKind,
}

impl ResourceCredentialError {
    #[must_use]
    pub const fn kind(&self) -> ResourceCredentialErrorKind {
        self.kind
    }
}

impl fmt::Debug for ResourceCredentialError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ResourceCredentialError")
            .field("kind", &self.kind)
            .finish()
    }
}

impl fmt::Display for ResourceCredentialError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "YiChen resource credential error: {:?}",
            self.kind
        )
    }
}

impl std::error::Error for ResourceCredentialError {}

fn write_new_package(
    target: &Path,
    package: &ResourceCredentialPackage,
) -> Result<(), ResourceCredentialError> {
    let target = canonical_credential_parent_path(target)?;
    let target = target.as_path();
    if existing_backup_path(target)?.is_some() {
        return Err(error(ResourceCredentialErrorKind::CommitFailed));
    }
    write_and_verify(target, package)?
        .persist_noclobber(target)
        .map_err(|_| error(ResourceCredentialErrorKind::CommitFailed))
}

struct CredentialFileLock {
    path: PathBuf,
    file: Option<File>,
}

impl CredentialFileLock {
    fn acquire(target: &Path) -> Result<Self, ResourceCredentialError> {
        Self::acquire_with_stale_age(target, STALE_LOCK_AGE)
    }

    fn acquire_with_stale_age(
        target: &Path,
        stale_age: Duration,
    ) -> Result<Self, ResourceCredentialError> {
        let path = lock_path(target)?;
        for attempt in 0..2 {
            match open_lock_file(&path, true) {
                Ok(mut file) => {
                    if writeln!(file, "{}", std::process::id())
                        .and_then(|()| file.sync_all())
                        .is_err()
                    {
                        drop(file);
                        let _ = fs::remove_file(&path);
                        return Err(error(ResourceCredentialErrorKind::IoFailure));
                    }
                    return Ok(Self {
                        path,
                        file: Some(file),
                    });
                }
                Err(failure) if failure.kind() == std::io::ErrorKind::AlreadyExists => {
                    if attempt == 0 && remove_stale_lock(&path, stale_age)? {
                        continue;
                    }
                    return Err(error(ResourceCredentialErrorKind::WriteLocked));
                }
                Err(_) => return Err(error(ResourceCredentialErrorKind::IoFailure)),
            }
        }
        Err(error(ResourceCredentialErrorKind::WriteLocked))
    }
}

impl Drop for CredentialFileLock {
    fn drop(&mut self) {
        drop(self.file.take());
        let _ = fs::remove_file(&self.path);
    }
}

fn open_lock_file(path: &Path, create_new: bool) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true);
    if create_new {
        options.create_new(true);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;

        options.share_mode(0);
    }
    options.open(path)
}

#[cfg(windows)]
fn remove_stale_lock(path: &Path, stale_age: Duration) -> Result<bool, ResourceCredentialError> {
    let marker_metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(failure) if failure.kind() == std::io::ErrorKind::NotFound => return Ok(true),
        Err(_) => return Ok(false),
    };
    if !marker_metadata.is_file() || metadata_is_link_like(&marker_metadata) {
        return Ok(false);
    }
    let file = match open_lock_file(path, false) {
        Ok(file) => file,
        Err(failure) if failure.kind() == std::io::ErrorKind::NotFound => return Ok(true),
        Err(_) => return Ok(false),
    };
    let is_stale = file
        .metadata()
        .ok()
        .is_some_and(|metadata| metadata_is_stale(&metadata, stale_age));
    if !is_stale {
        return Ok(false);
    }
    drop(file);
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(failure) if failure.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(_) => Ok(false),
    }
}

#[cfg(not(windows))]
fn remove_stale_lock(path: &Path, stale_age: Duration) -> Result<bool, ResourceCredentialError> {
    let is_stale = match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if !metadata.is_file() || metadata_is_link_like(&metadata) {
                return Ok(false);
            }
            metadata_is_stale(&metadata, stale_age)
        }
        Err(failure) if failure.kind() == std::io::ErrorKind::NotFound => return Ok(true),
        Err(_) => return Ok(false),
    };
    if !is_stale {
        return Ok(false);
    }
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(failure) if failure.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(_) => Ok(false),
    }
}

fn metadata_is_stale(metadata: &fs::Metadata, stale_age: Duration) -> bool {
    metadata
        .modified()
        .ok()
        .and_then(|modified| SystemTime::now().duration_since(modified).ok())
        .is_some_and(|age| age >= stale_age)
}

#[cfg(windows)]
fn metadata_is_link_like(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;

    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
    metadata.file_type().is_symlink()
        || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn metadata_is_link_like(metadata: &fs::Metadata) -> bool {
    metadata.file_type().is_symlink()
}

fn replace_package(
    target: &Path,
    package: &ResourceCredentialPackage,
) -> Result<(), ResourceCredentialError> {
    let replacement = begin_replace_package(target, package)?;
    replacement.finalize();
    Ok(())
}

/// Keeps the exact previous archive as a rollback journal until the caller has
/// committed every other durable projection that belongs to the same change.
/// Dropping the guard restores the old bytes while `finalize` makes the new
/// archive authoritative.
pub(crate) struct PendingPackageReplacement {
    target: PathBuf,
    backup: PathBuf,
    finished: bool,
}

impl PendingPackageReplacement {
    pub(crate) fn finalize(mut self) {
        self.finished = true;
        // A valid target wins recovery. Failure to remove the journal is safe:
        // the normal backup recovery path removes it on the next locked write.
        let _ = fs::remove_file(&self.backup);
    }

    fn rollback(&mut self) -> Result<(), ResourceCredentialError> {
        if self.finished {
            return Ok(());
        }
        if self.target.exists() {
            fs::remove_file(&self.target)
                .map_err(|_| error(ResourceCredentialErrorKind::IoFailure))?;
        }
        fs::rename(&self.backup, &self.target)
            .map_err(|_| error(ResourceCredentialErrorKind::CommitFailed))?;
        read_package(&self.target).map_err(|_| error(ResourceCredentialErrorKind::CommitFailed))?;
        self.finished = true;
        Ok(())
    }
}

impl Drop for PendingPackageReplacement {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.rollback();
        }
    }
}

pub(crate) fn begin_replace_package(
    target: &Path,
    package: &ResourceCredentialPackage,
) -> Result<PendingPackageReplacement, ResourceCredentialError> {
    let target = canonical_credential_parent_path(target)?;
    let target = target.as_path();
    if existing_backup_path(target)?.is_some() {
        return Err(error(ResourceCredentialErrorKind::CommitFailed));
    }
    let temporary = write_and_verify(target, package)?;
    let backup = backup_path(target)?;
    if existing_backup_path(target)?.is_some() || fs::rename(target, &backup).is_err() {
        return Err(error(ResourceCredentialErrorKind::CommitFailed));
    }
    if temporary.persist_noclobber(target).is_err() {
        // Leave the journal intact if another writer installed an entry.
        if matches!(entry_exists(target), Ok(false)) {
            let _ = fs::rename(&backup, target);
        }
        return Err(error(ResourceCredentialErrorKind::CommitFailed));
    }
    if read_package(target).is_err() {
        let _ = fs::remove_file(target);
        let _ = fs::rename(&backup, target);
        return Err(error(ResourceCredentialErrorKind::CommitFailed));
    }
    Ok(PendingPackageReplacement {
        target: target.to_path_buf(),
        backup,
        finished: false,
    })
}

fn recover_backup(target: &Path) -> Result<(), ResourceCredentialError> {
    let Some(backup) = existing_backup_path(target)? else {
        return Ok(());
    };
    if target.exists() && read_package(target).is_ok() {
        fs::remove_file(backup).map_err(|_| error(ResourceCredentialErrorKind::IoFailure))?;
        return Ok(());
    }
    if target.exists() {
        fs::remove_file(target).map_err(|_| error(ResourceCredentialErrorKind::IoFailure))?;
    }
    fs::rename(backup, target).map_err(|_| error(ResourceCredentialErrorKind::CommitFailed))
}

/// Resolves a replacement journal against the catalog's authoritative
/// credential revision. This is the crash-recovery half of a cross-store
/// commit: the live file wins only after its revision is visible in the DB;
/// otherwise the exact backup is restored.
pub(crate) fn recover_backup_for_credential_revision(
    target: &Path,
    expected_revision: u64,
) -> Result<(), ResourceCredentialError> {
    let Some(backup) = existing_backup_path(target)? else {
        return Ok(());
    };
    let revision = |path: &Path| {
        read_package(path).ok().and_then(|package| {
            (package.credential.credential_revision == package.manifest.credential_revision)
                .then_some(package.credential.credential_revision)
        })
    };
    if revision(target) == Some(expected_revision) {
        fs::remove_file(backup).map_err(|_| error(ResourceCredentialErrorKind::IoFailure))?;
        return Ok(());
    }
    if revision(&backup) != Some(expected_revision) {
        return Err(error(ResourceCredentialErrorKind::CommitFailed));
    }
    if target.exists() {
        fs::remove_file(target).map_err(|_| error(ResourceCredentialErrorKind::IoFailure))?;
    }
    fs::rename(backup, target).map_err(|_| error(ResourceCredentialErrorKind::CommitFailed))
}

fn write_and_verify(
    target: &Path,
    package: &ResourceCredentialPackage,
) -> Result<tempfile::TempPath, ResourceCredentialError> {
    let bytes = package_archive_bytes(package)?;
    let mut stage = tempfile::TempPath::try_from_path(temporary_sibling(target)?)
        .map_err(|_| error(ResourceCredentialErrorKind::IoFailure))?;
    // A failed exclusive create must not remove somebody else's file.
    stage.disable_cleanup(true);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&stage)
        .map_err(|_| error(ResourceCredentialErrorKind::IoFailure))?;
    stage.disable_cleanup(false);
    file.write_all(&bytes)
        .map_err(|_| error(ResourceCredentialErrorKind::IoFailure))?;
    file.sync_all()
        .map_err(|_| error(ResourceCredentialErrorKind::IoFailure))?;
    drop(file);
    read_package(&stage)?;
    Ok(stage)
}

pub(crate) fn package_archive_bytes(
    package: &ResourceCredentialPackage,
) -> Result<Vec<u8>, ResourceCredentialError> {
    let files = package_files(package)?;
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    for (name, bytes) in files {
        writer
            .start_file(name, options)
            .and_then(|()| writer.write_all(&bytes).map_err(Into::into))
            .map_err(|_| error(ResourceCredentialErrorKind::IoFailure))?;
    }
    let cursor = writer
        .finish()
        .map_err(|_| error(ResourceCredentialErrorKind::IoFailure))?;
    Ok(cursor.into_inner())
}

fn package_files(
    package: &ResourceCredentialPackage,
) -> Result<BTreeMap<String, Vec<u8>>, ResourceCredentialError> {
    package
        .credential
        .validate()
        .map_err(|_| error(ResourceCredentialErrorKind::InvalidPackage))?;
    package
        .manifest
        .validate_with(&package.credential)
        .map_err(|_| error(ResourceCredentialErrorKind::InvalidPackage))?;
    if package.extension_metadata.len() != package.credential.extensions.len() {
        return Err(error(ResourceCredentialErrorKind::InvalidPackage));
    }
    let credential = serde_json::to_vec(&package.credential)
        .map_err(|_| error(ResourceCredentialErrorKind::InvalidPackage))?;
    let manifest = serde_json::to_vec(&package.manifest)
        .map_err(|_| error(ResourceCredentialErrorKind::InvalidPackage))?;
    let mut metadata = BTreeMap::from([
        (RESOURCE_CREDENTIAL_FILE.to_owned(), credential),
        (RESOURCE_MANIFEST_FILE.to_owned(), manifest),
    ]);
    for (namespace, declaration) in &package.credential.extensions {
        let bytes = package
            .extension_metadata
            .get(namespace)
            .ok_or_else(|| error(ResourceCredentialErrorKind::InvalidPackage))?;
        if bytes.len() as u64 != declaration.size_bytes
            || serde_json::from_slice::<serde_json::Map<String, serde_json::Value>>(bytes).is_err()
        {
            return Err(error(ResourceCredentialErrorKind::InvalidPackage));
        }
        metadata.insert(declaration.metadata_ref.clone(), bytes.clone());
    }
    let checksums = ResourceCredentialChecksums {
        algorithm: "sha256".to_owned(),
        files: metadata
            .iter()
            .map(|(name, bytes)| (name.clone(), sha256_hex(bytes)))
            .collect(),
    };
    checksums
        .validate_with(&package.credential)
        .map_err(|_| error(ResourceCredentialErrorKind::InvalidPackage))?;
    metadata.insert(
        RESOURCE_CHECKSUMS_FILE.to_owned(),
        serde_json::to_vec(&checksums)
            .map_err(|_| error(ResourceCredentialErrorKind::InvalidPackage))?,
    );
    let total = metadata
        .values()
        .try_fold(0_u64, |sum, bytes| sum.checked_add(bytes.len() as u64))
        .ok_or_else(|| error(ResourceCredentialErrorKind::ArchiveTooLarge))?;
    if total > MAX_PACKAGE_BYTES {
        return Err(error(ResourceCredentialErrorKind::ArchiveTooLarge));
    }
    Ok(metadata)
}

fn read_package(path: &Path) -> Result<ResourceCredentialPackage, ResourceCredentialError> {
    let file = File::open(path).map_err(|_| error(ResourceCredentialErrorKind::IoFailure))?;
    if file
        .metadata()
        .map_err(|_| error(ResourceCredentialErrorKind::IoFailure))?
        .len()
        > MAX_PACKAGE_BYTES
    {
        return Err(error(ResourceCredentialErrorKind::ArchiveTooLarge));
    }
    let mut archive = ZipArchive::new(file)
        .map_err(|_| error(ResourceCredentialErrorKind::ArchiveStructureInvalid))?;
    if archive.len() < 3 || archive.len() > RESOURCE_CREDENTIAL_MAX_EXTENSIONS + 3 {
        return Err(error(ResourceCredentialErrorKind::ArchiveStructureInvalid));
    }
    let mut files = BTreeMap::new();
    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|_| error(ResourceCredentialErrorKind::ArchiveStructureInvalid))?;
        let enclosed = entry
            .enclosed_name()
            .ok_or_else(|| error(ResourceCredentialErrorKind::ArchiveStructureInvalid))?;
        let name = enclosed.to_string_lossy().replace('\\', "/");
        let limit = if name.starts_with("extensions/") {
            RESOURCE_CREDENTIAL_MAX_EXTENSION_BYTES
        } else {
            MAX_CORE_FILE_BYTES
        };
        if entry.is_dir()
            || entry.compression() != CompressionMethod::Stored
            || entry.size() == 0
            || entry.size() > limit
            || files.contains_key(&name)
        {
            return Err(error(ResourceCredentialErrorKind::ArchiveStructureInvalid));
        }
        let mut bytes = Vec::with_capacity(entry.size() as usize);
        entry
            .by_ref()
            .take(limit + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| error(ResourceCredentialErrorKind::IoFailure))?;
        if bytes.len() as u64 != entry.size() {
            return Err(error(ResourceCredentialErrorKind::ArchiveStructureInvalid));
        }
        files.insert(name, bytes);
    }
    parse_files(files)
}

fn parse_files(
    mut files: BTreeMap<String, Vec<u8>>,
) -> Result<ResourceCredentialPackage, ResourceCredentialError> {
    let credential: ResourceCredential = serde_json::from_slice(
        files
            .get(RESOURCE_CREDENTIAL_FILE)
            .ok_or_else(|| error(ResourceCredentialErrorKind::ArchiveStructureInvalid))?,
    )
    .map_err(|_| error(ResourceCredentialErrorKind::ArchiveStructureInvalid))?;
    if credential.schema_version > RESOURCE_CREDENTIAL_SCHEMA_VERSION {
        return Err(error(ResourceCredentialErrorKind::UnsupportedVersion));
    }
    credential
        .validate()
        .map_err(|_| error(ResourceCredentialErrorKind::ArchiveStructureInvalid))?;
    let manifest: ResourceBoundaryManifest = serde_json::from_slice(
        files
            .get(RESOURCE_MANIFEST_FILE)
            .ok_or_else(|| error(ResourceCredentialErrorKind::ArchiveStructureInvalid))?,
    )
    .map_err(|_| error(ResourceCredentialErrorKind::ArchiveStructureInvalid))?;
    manifest
        .validate_with(&credential)
        .map_err(|_| error(ResourceCredentialErrorKind::ArchiveStructureInvalid))?;
    let checksums: ResourceCredentialChecksums = serde_json::from_slice(
        files
            .get(RESOURCE_CHECKSUMS_FILE)
            .ok_or_else(|| error(ResourceCredentialErrorKind::ArchiveStructureInvalid))?,
    )
    .map_err(|_| error(ResourceCredentialErrorKind::ArchiveStructureInvalid))?;
    checksums
        .validate_with(&credential)
        .map_err(|_| error(ResourceCredentialErrorKind::ArchiveStructureInvalid))?;
    for (name, expected) in &checksums.files {
        let bytes = files
            .get(name)
            .ok_or_else(|| error(ResourceCredentialErrorKind::ArchiveStructureInvalid))?;
        if sha256_hex(bytes) != *expected {
            return Err(error(ResourceCredentialErrorKind::ChecksumMismatch));
        }
    }
    let expected_names = checksums
        .files
        .keys()
        .cloned()
        .chain([RESOURCE_CHECKSUMS_FILE.to_owned()])
        .collect::<BTreeSet<_>>();
    if files.keys().cloned().collect::<BTreeSet<_>>() != expected_names {
        return Err(error(ResourceCredentialErrorKind::ArchiveStructureInvalid));
    }
    let extension_metadata = credential
        .extensions
        .iter()
        .map(|(namespace, declaration)| {
            let bytes = files
                .remove(&declaration.metadata_ref)
                .ok_or_else(|| error(ResourceCredentialErrorKind::ArchiveStructureInvalid))?;
            if bytes.len() as u64 != declaration.size_bytes
                || serde_json::from_slice::<serde_json::Map<String, serde_json::Value>>(&bytes)
                    .is_err()
            {
                return Err(error(ResourceCredentialErrorKind::ArchiveStructureInvalid));
            }
            Ok((namespace.clone(), bytes))
        })
        .collect::<Result<BTreeMap<_, _>, ResourceCredentialError>>()?;
    Ok(ResourceCredentialPackage {
        credential,
        manifest,
        extension_metadata,
    })
}

fn require_ycr_file(path: &Path, kind: FileReferenceKind) -> Result<(), ResourceCredentialError> {
    if kind != FileReferenceKind::File
        || !path
            .extension()
            .and_then(|value| value.to_str())
            .is_some_and(|value| value.eq_ignore_ascii_case("ycr"))
    {
        return Err(error(ResourceCredentialErrorKind::NotCredentialFile));
    }
    Ok(())
}

fn canonical_credential_parent_path(target: &Path) -> Result<PathBuf, ResourceCredentialError> {
    let parent = target
        .parent()
        .ok_or_else(|| error(ResourceCredentialErrorKind::IoFailure))?;
    let name = target
        .file_name()
        .ok_or_else(|| error(ResourceCredentialErrorKind::IoFailure))?;
    fs::canonicalize(parent)
        .map(|parent| parent.join(name))
        .map_err(|_| error(ResourceCredentialErrorKind::IoFailure))
}

fn temporary_sibling(target: &Path) -> Result<PathBuf, ResourceCredentialError> {
    let parent = target
        .parent()
        .ok_or_else(|| error(ResourceCredentialErrorKind::IoFailure))?;
    let mut random = [0_u8; 16];
    fill(&mut random).map_err(|_| error(ResourceCredentialErrorKind::RandomUnavailable))?;
    let suffix = random
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    Ok(parent.join(format!(".yc-{suffix}.tmp")))
}

fn backup_path(target: &Path) -> Result<PathBuf, ResourceCredentialError> {
    let name = credential_file_label(target)?;
    if name.len() <= 24 {
        return Ok(target.with_file_name(format!(".{name}.bak")));
    }
    let digest = sha256_hex(name.as_bytes());
    Ok(target.with_file_name(format!(".yb-{}.bak", &digest[..32])))
}

fn credential_file_label(target: &Path) -> Result<&str, ResourceCredentialError> {
    target
        .file_name()
        .and_then(|value| value.to_str())
        .ok_or_else(|| error(ResourceCredentialErrorKind::IoFailure))
}

fn legacy_backup_path(target: &Path) -> Result<PathBuf, ResourceCredentialError> {
    let name = credential_file_label(target)?;
    let backup_name = format!(".{name}.yichen-backup");
    #[cfg(windows)]
    let backup_name_units = backup_name.encode_utf16().count();
    #[cfg(not(windows))]
    let backup_name_units = backup_name.len();
    if backup_name_units <= 255 {
        return Ok(target.with_file_name(backup_name));
    }
    let digest = sha256_hex(name.as_bytes());
    Ok(target.with_file_name(format!(".yichen-resource-{digest}.yichen-backup")))
}

fn entry_exists(path: &Path) -> Result<bool, ResourceCredentialError> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(failure) if failure.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(error(ResourceCredentialErrorKind::IoFailure)),
    }
}

fn existing_backup_path(target: &Path) -> Result<Option<PathBuf>, ResourceCredentialError> {
    let mut existing = None;
    for path in [backup_path(target)?, legacy_backup_path(target)?] {
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_file() && !metadata_is_link_like(&metadata)
                && existing.is_none() => existing = Some(path),
            Ok(_) => return Err(error(ResourceCredentialErrorKind::CommitFailed)),
            Err(failure) if failure.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(error(ResourceCredentialErrorKind::IoFailure)),
        }
    }
    Ok(existing)
}

fn credential_destination_is_reserved(target: &Path) -> Result<bool, ResourceCredentialError> {
    Ok(entry_exists(target)?
        || entry_exists(&backup_path(target)?)?
        || entry_exists(&legacy_backup_path(target)?)?)
}

fn lock_path(target: &Path) -> Result<PathBuf, ResourceCredentialError> {
    let canonical_target = canonical_lock_target(target)?;
    let lock_directory = credential_lock_directory()?;
    if canonical_target.parent() == Some(lock_directory.as_path()) {
        return Err(error(ResourceCredentialErrorKind::IoFailure));
    }
    let identity = canonical_lock_identity(&canonical_target);
    Ok(lock_directory.join(format!("{}.lock", sha256_hex(&identity))))
}

fn canonical_lock_target(target: &Path) -> Result<PathBuf, ResourceCredentialError> {
    let file_name = target
        .file_name()
        .ok_or_else(|| error(ResourceCredentialErrorKind::IoFailure))?;
    match fs::symlink_metadata(target) {
        Ok(metadata) => {
            if !metadata.is_file() || metadata_is_link_like(&metadata) {
                return Err(error(ResourceCredentialErrorKind::IoFailure));
            }
            fs::canonicalize(target).map_err(|_| error(ResourceCredentialErrorKind::IoFailure))
        }
        Err(failure) if failure.kind() == std::io::ErrorKind::NotFound => {
            let parent = target
                .parent()
                .ok_or_else(|| error(ResourceCredentialErrorKind::IoFailure))?;
            let canonical_parent = fs::canonicalize(parent)
                .map_err(|_| error(ResourceCredentialErrorKind::IoFailure))?;
            let metadata = fs::symlink_metadata(&canonical_parent)
                .map_err(|_| error(ResourceCredentialErrorKind::IoFailure))?;
            if !metadata.is_dir() || metadata_is_link_like(&metadata) {
                return Err(error(ResourceCredentialErrorKind::IoFailure));
            }
            Ok(canonical_parent.join(file_name))
        }
        Err(_) => Err(error(ResourceCredentialErrorKind::IoFailure)),
    }
}

fn credential_lock_directory() -> Result<PathBuf, ResourceCredentialError> {
    let temporary_root = fs::canonicalize(std::env::temp_dir())
        .map_err(|_| error(ResourceCredentialErrorKind::IoFailure))?;
    let root_metadata = fs::symlink_metadata(&temporary_root)
        .map_err(|_| error(ResourceCredentialErrorKind::IoFailure))?;
    if !root_metadata.is_dir() || metadata_is_link_like(&root_metadata) {
        return Err(error(ResourceCredentialErrorKind::IoFailure));
    }
    let directory = temporary_root.join(CREDENTIAL_LOCK_DIRECTORY_NAME);
    match fs::create_dir(&directory) {
        Ok(()) => {}
        Err(failure) if failure.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(_) => return Err(error(ResourceCredentialErrorKind::IoFailure)),
    }
    let metadata = fs::symlink_metadata(&directory)
        .map_err(|_| error(ResourceCredentialErrorKind::IoFailure))?;
    if !metadata.is_dir() || metadata_is_link_like(&metadata) {
        return Err(error(ResourceCredentialErrorKind::IoFailure));
    }
    let canonical_directory =
        fs::canonicalize(&directory).map_err(|_| error(ResourceCredentialErrorKind::IoFailure))?;
    if canonical_directory.parent() != Some(temporary_root.as_path()) {
        return Err(error(ResourceCredentialErrorKind::IoFailure));
    }
    Ok(canonical_directory)
}

#[cfg(windows)]
fn canonical_lock_identity(path: &Path) -> Vec<u8> {
    path.to_string_lossy()
        .to_lowercase()
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect()
}

#[cfg(unix)]
fn canonical_lock_identity(path: &Path) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;

    path.as_os_str().as_bytes().to_vec()
}

#[cfg(not(any(unix, windows)))]
fn canonical_lock_identity(path: &Path) -> Vec<u8> {
    path.to_string_lossy().as_bytes().to_vec()
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

const fn error(kind: ResourceCredentialErrorKind) -> ResourceCredentialError {
    ResourceCredentialError { kind }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    use yichen_contracts::{
        FileReferenceRootKind, ResourceBoundaryEntry, ResourceBoundaryEntryKind,
        ResourceBoundaryKind,
    };
    use yichen_files::{AllowedRootAccess, FileReferenceLifetime, TrustedAllowedRootRegistration};

    use super::*;
    use crate::location::CachedResourceLocation;

    static SEQUENCE: AtomicU64 = AtomicU64::new(1);

    fn fixture() -> (PathBuf, FileAccessScope, ControlledFileRegistry, String) {
        let root = std::env::temp_dir().join(format!(
            "yichen-resource-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).expect("root");
        fs::write(root.join("paper.pdf"), b"not credential content").expect("resource file");
        let root = root.canonicalize().expect("canonical root");
        let scope = FileAccessScope::new("person-01".to_owned(), Some("workspace-01".to_owned()))
            .expect("scope");
        let registry = ControlledFileRegistry::default();
        let root_id = registry
            .register_root(TrustedAllowedRootRegistration {
                scope: scope.clone(),
                kind: FileReferenceRootKind::Workspace,
                path: root.clone(),
                access: AllowedRootAccess::ReadWrite,
            })
            .expect("root registration");
        let reference = registry
            .issue_new_file_target(
                &root_id,
                Path::new("paper.ycr"),
                FileReferenceLifetime::Persistent,
                1,
            )
            .expect("credential target");
        (root, scope, registry, reference.reference_id)
    }

    fn package(revision: u64) -> ResourceCredentialPackage {
        ResourceCredentialPackage {
            credential: ResourceCredential {
                schema_id: "yichen.resource_credential".to_owned(),
                schema_version: 1,
                resource_id: 1,
                credential_revision: revision,
                created_at_unix_ms: 1_000,
                updated_at_unix_ms: 1_000 + revision,
                display_name: "示例论文".to_owned(),
                boundary_kind: ResourceBoundaryKind::SingleFile,
                primary_entry: "paper.pdf".to_owned(),
                manifest_ref: "manifest.json".to_owned(),
                extensions: BTreeMap::new(),
            },
            manifest: ResourceBoundaryManifest {
                schema_id: "yichen.resource_manifest".to_owned(),
                schema_version: 1,
                resource_id: 1,
                credential_revision: revision,
                container_relative_root: ".".to_owned(),
                primary_entry: "paper.pdf".to_owned(),
                entries: vec![ResourceBoundaryEntry {
                    relative_ref: "paper.pdf".to_owned(),
                    kind: ResourceBoundaryEntryKind::File,
                    media_type: Some("application/pdf".to_owned()),
                    size_bytes: Some(22),
                    modified_at_unix_ms: Some(1_000),
                }],
                include_rules: vec!["paper.pdf".to_owned()],
                exclude_rules: Vec::new(),
                associated_files: Vec::new(),
            },
            extension_metadata: BTreeMap::new(),
        }
    }

    #[test]
    fn pending_package_replacement_is_exactly_rolled_back_until_finalized() {
        let root = std::env::temp_dir().join(format!(
            "yichen-resource-replacement-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).expect("root");
        let credential = root.join("paper.ycr");
        write_new_package(&credential, &package(1)).expect("initial credential");
        let original_bytes = fs::read(&credential).expect("original bytes");

        let replacement = begin_replace_package(&credential, &package(2))
            .expect("begin transactional replacement");
        assert_eq!(
            read_package(&credential)
                .expect("replacement readback")
                .credential
                .credential_revision,
            2
        );
        drop(replacement);
        assert_eq!(
            fs::read(&credential).expect("rolled-back bytes"),
            original_bytes,
            "rollback must restore the exact archive, not a re-encoded approximation"
        );

        let replacement =
            begin_replace_package(&credential, &package(2)).expect("begin final replacement");
        replacement.finalize();
        assert_eq!(
            read_package(&credential)
                .expect("final readback")
                .credential
                .credential_revision,
            2
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn replacement_crash_recovery_follows_the_catalog_revision() {
        let root = std::env::temp_dir().join(format!(
            "yichen-resource-recovery-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).expect("root");
        let credential = root.join("paper.ycr");
        write_new_package(&credential, &package(1)).expect("initial credential");
        let original_bytes = fs::read(&credential).expect("original bytes");

        let pending = begin_replace_package(&credential, &package(2)).expect("pending replacement");
        std::mem::forget(pending);
        recover_backup_for_credential_revision(&credential, 1).expect("catalog rollback recovery");
        assert_eq!(
            fs::read(&credential).expect("restored bytes"),
            original_bytes
        );

        let pending =
            begin_replace_package(&credential, &package(2)).expect("committed replacement");
        std::mem::forget(pending);
        recover_backup_for_credential_revision(&credential, 2).expect("catalog commit recovery");
        assert_eq!(
            read_package(&credential)
                .expect("committed readback")
                .credential
                .credential_revision,
            2
        );
        assert!(!backup_path(&credential).expect("backup path").exists());
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn authorized_index_output_updates_the_visible_credential_and_local_facts() {
        let root = std::env::temp_dir().join(format!(
            "yichen-resource-index-output-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).expect("root");
        fs::write(root.join("paper.pdf"), b"not credential content").expect("primary");
        write_new_package(&root.join("paper.ycr"), &package(1)).expect("credential");
        let root = root.canonicalize().expect("canonical root");
        let scope = FileAccessScope::new("person-01".to_owned(), None).expect("scope");
        let registry = Arc::new(ControlledFileRegistry::default());
        let root_reference = registry
            .register_user_selection(scope.clone(), &root, 10, 1_000_000)
            .expect("selected resource library");
        let credential_reference = registry
            .issue_readonly_descendant(
                &root_reference.reference_id,
                &scope,
                Path::new("paper.ycr"),
                FileReferenceLifetime::Session {
                    expires_at_unix_ms: 1_000_000,
                },
                20,
            )
            .expect("credential read reference");
        let facts = ResourceLocalFactExtractor::new(&registry)
            .extract(&credential_reference.reference_id, &scope, 20)
            .expect("initial facts");
        let locations = Arc::new(ResourceLocationCache::default());
        locations
            .replace_library(
                "library-01",
                BTreeMap::from([(
                    "a".repeat(64),
                    CachedResourceLocation {
                        library_id: "library-01".to_owned(),
                        resource_id: 1,
                        root_reference_id: root_reference.reference_id,
                        credential_relative_path: PathBuf::from("paper.ycr"),
                        primary_relative_path: PathBuf::from("paper.pdf"),
                        associated_files: BTreeMap::new(),
                        local_facts: facts,
                    },
                )]),
            )
            .expect("location cache");
        let result = ResourceIndexOutputService::new(Arc::clone(&registry), locations)
            .write(
                &yichen_contracts::ResourceIndexOutputWriteRequest {
                    resource_id: 1,
                    expected_credential_revision: 1,
                    association_id: "xingshi-index-1".to_owned(),
                    relative_ref: "paper-index.json".to_owned(),
                    display_name: "论文索引".to_owned(),
                    run_id: "resource-index-test".to_owned(),
                    bytes: br#"{"schema_id":"test.index","result":[]}"#.to_vec(),
                },
                &scope,
                2_000,
            )
            .expect("write index output");
        assert_eq!(result.credential_revision, 2);
        assert_eq!(result.local_facts.credential_revision, 2);
        assert!(root.join("paper-index.json").is_file());
        let report = ResourceCredentialService::new(&registry)
            .inspect(&credential_reference.reference_id, &scope, 2_001)
            .expect("revised credential");
        let revised = report.package.expect("valid package");
        assert_eq!(revised.credential.credential_revision, 2);
        assert_eq!(revised.manifest.associated_files.len(), 1);
        assert_eq!(
            revised.manifest.associated_files[0].relation_type,
            "xingshi.index_output"
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn text_source_and_parse_artifact_form_one_container_bound_round_trip() {
        let root = std::env::temp_dir().join(format!(
            "yichen-resource-text-parse-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).expect("root");
        fs::write(root.join("book.txt"), "第一章\r\n正文").expect("primary");
        let mut credential = package(1);
        credential.credential.display_name = "示例文本".to_owned();
        credential.credential.primary_entry = "book.txt".to_owned();
        credential.credential.boundary_kind = ResourceBoundaryKind::SingleFile;
        credential.manifest.primary_entry = "book.txt".to_owned();
        credential.manifest.entries[0].relative_ref = "book.txt".to_owned();
        credential.manifest.entries[0].media_type = Some("text/plain".to_owned());
        credential.manifest.include_rules = vec!["book.txt".to_owned()];
        write_new_package(&root.join("book.ycr"), &credential).expect("credential");
        let root = root.canonicalize().expect("canonical root");
        let scope = FileAccessScope::new("person-01".to_owned(), None).expect("scope");
        let registry = Arc::new(ControlledFileRegistry::default());
        let root_reference = registry
            .register_user_selection(scope.clone(), &root, 10, 1_000_000)
            .expect("selected resource library");
        let credential_reference = registry
            .issue_readonly_descendant(
                &root_reference.reference_id,
                &scope,
                Path::new("book.ycr"),
                FileReferenceLifetime::Session {
                    expires_at_unix_ms: 1_000_000,
                },
                20,
            )
            .expect("credential read reference");
        let facts = ResourceLocalFactExtractor::new(&registry)
            .extract(&credential_reference.reference_id, &scope, 20)
            .expect("initial facts");
        let locations = Arc::new(ResourceLocationCache::default());
        locations
            .replace_library(
                "library-01",
                BTreeMap::from([(
                    "b".repeat(64),
                    CachedResourceLocation {
                        library_id: "library-01".to_owned(),
                        resource_id: 1,
                        root_reference_id: root_reference.reference_id,
                        credential_relative_path: PathBuf::from("book.ycr"),
                        primary_relative_path: PathBuf::from("book.txt"),
                        associated_files: BTreeMap::new(),
                        local_facts: facts,
                    },
                )]),
            )
            .expect("location cache");
        let policy = yichen_contracts::ResourceParseNodePolicy {
            policy_version: yichen_contracts::RESOURCE_PARSE_POLICY_VERSION,
            content_mode: yichen_contracts::ResourceParseContentMode::Utf8Text,
            supported_media_types: vec!["text/plain".to_owned()],
            extractor_capability_id: None,
            unsupported_policy: yichen_contracts::ResourceParseUnsupportedPolicy::MetadataOnly,
            max_files: 1,
            max_single_file_bytes: 65_536,
            max_total_read_bytes: 65_536,
            read_chunk_bytes: 4_096,
        };
        let source = ResourceTextSourceService::new(Arc::clone(&registry), Arc::clone(&locations))
            .read_primary(1, 1, &policy, &scope, 2_030)
            .expect("read text source");
        assert_eq!(source.chunks.len(), 1);
        assert_eq!(source.chunks[0].text, "第一章\r\n正文");
        let output = ResourceParseArtifactService::new(Arc::clone(&registry), locations)
            .write(
                &yichen_contracts::ResourceParseArtifactWriteRequest {
                    resource_id: 1,
                    expected_credential_revision: 1,
                    artifact_id: "parse-segments-1".to_owned(),
                    relative_ref: "book-segments.json".to_owned(),
                    display_name: "文本切片".to_owned(),
                    relation_type: "xingshi.parse.text_segments".to_owned(),
                    media_type: "application/json".to_owned(),
                    schema_ref: Some("yichen.xingshi.resource_text_segments.v1".to_owned()),
                    source_refs: vec!["book.txt".to_owned()],
                    bytes: br#"{"segments":[]}"#.to_vec(),
                },
                &scope,
                2_040,
            )
            .expect("write parse artifact");
        assert_eq!(output.credential_revision, 2);
        assert_eq!(output.local_facts.file_count, 1);
        assert!(root.join("book-segments.json").is_file());
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn create_read_and_revisioned_replace_preserve_the_old_valid_package() {
        let (root, scope, registry, reference_id) = fixture();
        let service = ResourceCredentialService::new(&registry);
        service
            .create(&reference_id, &scope, &package(1), 2)
            .expect("create credential");
        let report = service.read(&reference_id, &scope, 3).expect("read");
        assert_eq!(report.status, ResourceCredentialReadStatus::Valid);
        assert_eq!(
            report
                .package
                .expect("package")
                .credential
                .credential_revision,
            1
        );

        let mut invalid = package(2);
        invalid.manifest.resource_id = 2;
        assert_eq!(
            service
                .revise(&reference_id, &scope, 1, &invalid, 4)
                .expect_err("invalid replacement")
                .kind(),
            ResourceCredentialErrorKind::InvalidPackage
        );
        assert_eq!(
            service
                .read(&reference_id, &scope, 5)
                .expect("old package")
                .package
                .expect("package")
                .credential
                .credential_revision,
            1
        );
        service
            .revise(&reference_id, &scope, 1, &package(2), 6)
            .expect("revise");
        assert_eq!(
            service
                .read(&reference_id, &scope, 7)
                .expect("new package")
                .package
                .expect("package")
                .credential
                .credential_revision,
            2
        );
        assert_no_transaction_files(&root);
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn corrupt_archive_returns_a_report_without_exposing_partial_data() {
        let (root, scope, registry, reference_id) = fixture();
        let service = ResourceCredentialService::new(&registry);
        service
            .create(&reference_id, &scope, &package(1), 2)
            .expect("create credential");
        fs::write(root.join("paper.ycr"), b"not a zip").expect("corrupt archive");
        let report = service
            .read(&reference_id, &scope, 3)
            .expect("damage report");
        assert_eq!(report.status, ResourceCredentialReadStatus::Corrupt);
        assert!(report.package.is_none());
        assert_eq!(
            report.error_kind,
            Some(ResourceCredentialErrorKind::ArchiveStructureInvalid)
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn internal_regeneration_replaces_a_corrupt_archive_with_a_complete_bound_package() {
        let (root, scope, registry, reference_id) = fixture();
        let service = ResourceCredentialService::new(&registry);
        service
            .create(&reference_id, &scope, &package(1), 2)
            .expect("create credential");
        fs::write(root.join("paper.ycr"), b"not a zip").expect("corrupt archive");

        let mut rebuilt = package(4);
        rebuilt.credential.updated_at_unix_ms = 4_000;
        service
            .regenerate(&reference_id, &scope, 1, &rebuilt, 4)
            .expect("regenerate complete credential");

        let recovered = service
            .read(&reference_id, &scope, 5)
            .expect("read recovered credential")
            .package
            .expect("valid recovered package");
        assert_eq!(recovered.credential, rebuilt.credential);
        assert_eq!(recovered.manifest, rebuilt.manifest);
        assert_eq!(recovered.extension_metadata, rebuilt.extension_metadata);
        assert_no_transaction_files(&root);
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn internal_regeneration_rejects_a_package_for_another_resource() {
        let (root, scope, registry, reference_id) = fixture();
        let service = ResourceCredentialService::new(&registry);
        service
            .create(&reference_id, &scope, &package(1), 2)
            .expect("create credential");
        let mut wrong = package(2);
        wrong.credential.resource_id = 2;
        wrong.manifest.resource_id = 2;

        assert_eq!(
            service
                .regenerate(&reference_id, &scope, 1, &wrong, 3)
                .expect_err("identity mismatch")
                .kind(),
            ResourceCredentialErrorKind::InvalidPackage
        );
        assert_eq!(
            service
                .read(&reference_id, &scope, 4)
                .expect("original credential")
                .package
                .expect("valid original")
                .credential
                .resource_id,
            1
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn interrupted_replace_restores_the_registered_file_from_backup() {
        for journal_name in [".paper.ycr.bak", ".paper.ycr.yichen-backup"] {
            let (root, scope, registry, reference_id) = fixture();
            let service = ResourceCredentialService::new(&registry);
            service
                .create(&reference_id, &scope, &package(1), 2)
                .expect("create credential");
            let target = root.join("paper.ycr");
            let backup = root.join(journal_name);
            fs::rename(&target, &backup).expect("simulate interrupted replacement");
            let report = service
                .read(&reference_id, &scope, 3)
                .expect("recover backup");
            assert_eq!(report.status, ResourceCredentialReadStatus::Valid);
            assert!(target.exists());
            assert!(!backup.exists());
            fs::remove_dir_all(root).expect("cleanup");
        }
    }

    #[test]
    fn long_credential_backup_is_distinct_in_one_directory_and_recoverable() {
        let (root, _, _, _) = fixture();
        let target = root.join(format!("{}-A.ycr", "x".repeat(245)));
        let near_name = root.join(format!("{}-a.ycr", "x".repeat(245)));
        let backup = backup_path(&target).expect("long name backup path");
        assert_ne!(backup, backup_path(&near_name).expect("distinct backup path"));
        assert_eq!(backup.parent(), target.parent());
        assert!(backup.file_name().unwrap().len() <= 40);

        write_new_package(&target, &package(1)).expect("original");
        for backup in [backup, legacy_backup_path(&target).expect("historical hashed path")] {
            fs::rename(&target, &backup).expect("simulate interrupted replacement");
            recover_backup(&target).expect("recover using the same exact credential filename");
            assert_eq!(read_package(&target).expect("restored credential").credential.resource_id, 1);
            assert!(!backup.exists());
        }
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn credential_publication_preserves_occupied_targets_and_ambiguous_journals() {
        let (root, _, _, _) = fixture();
        let target = root.join("42.ycr");
        fs::write(&target, b"user file").expect("occupied target");
        assert_eq!(
            write_new_package(&target, &package(1)).expect_err("no overwrite").kind(),
            ResourceCredentialErrorKind::CommitFailed,
        );
        assert_eq!(fs::read(&target).expect("untouched target"), b"user file");
        assert_no_transaction_files(&root);

        let new_backup = backup_path(&target).expect("new journal path");
        assert_eq!(new_backup, root.join(".42.ycr.bak"));
        let legacy_backup = legacy_backup_path(&target).expect("legacy journal path");
        write_new_package(&new_backup, &package(1)).expect("new journal");
        write_new_package(&legacy_backup, &package(2)).expect("old journal");
        assert_eq!(
            recover_backup(&target).expect_err("do not guess which journal is authoritative").kind(),
            ResourceCredentialErrorKind::CommitFailed,
        );
        assert_eq!(fs::read(&target).expect("unchanged target"), b"user file");
        assert!(new_backup.exists() && legacy_backup.exists());
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn active_file_lock_rejects_a_second_service_instance() {
        let (root, scope, registry, reference_id) = fixture();
        let service = ResourceCredentialService::new(&registry);
        service
            .create(&reference_id, &scope, &package(1), 2)
            .expect("create credential");
        let lock = lock_path(&root.join("paper.ycr")).expect("lock path");
        let active_lock =
            CredentialFileLock::acquire(&root.join("paper.ycr")).expect("first credential lock");
        assert!(lock.exists());
        assert_eq!(
            service
                .read(&reference_id, &scope, 3)
                .expect_err("active lock")
                .kind(),
            ResourceCredentialErrorKind::WriteLocked
        );
        drop(active_lock);
        assert!(!lock.exists());
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn credential_lock_is_stable_for_new_targets_and_outside_the_resource_folder() {
        let (root, scope, registry, reference_id) = fixture();
        let target = root.join("paper.ycr");
        let before_create = lock_path(&target).expect("new target lock path");
        ResourceCredentialService::new(&registry)
            .create(&reference_id, &scope, &package(1), 2)
            .expect("create credential");
        let after_create = lock_path(&target).expect("existing target lock path");

        assert_eq!(before_create, after_create);
        assert_ne!(after_create.parent(), Some(root.as_path()));
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn credential_lock_acquire_and_drop_do_not_change_the_resource_folder_mtime() {
        let (root, scope, registry, reference_id) = fixture();
        let target = root.join("paper.ycr");
        ResourceCredentialService::new(&registry)
            .create(&reference_id, &scope, &package(1), 2)
            .expect("create credential");
        let lock_path = lock_path(&target).expect("lock path");
        let before = settled_directory_modified_time(&root);

        {
            let _lock = CredentialFileLock::acquire(&target).expect("credential lock");
            assert!(lock_path.exists());
        }

        assert!(!lock_path.exists());
        assert_eq!(settled_directory_modified_time(&root), before);
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn abandoned_stale_lock_marker_is_reclaimed() {
        let (root, scope, registry, reference_id) = fixture();
        let target = root.join("paper.ycr");
        ResourceCredentialService::new(&registry)
            .create(&reference_id, &scope, &package(1), 2)
            .expect("create credential");
        let lock_path = lock_path(&target).expect("lock path");
        fs::write(&lock_path, b"abandoned marker").expect("stale marker");

        let reclaimed = CredentialFileLock::acquire_with_stale_age(&target, Duration::ZERO)
            .expect("reclaim stale marker");
        assert!(lock_path.exists());
        drop(reclaimed);
        assert!(!lock_path.exists());
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn central_lock_directory_is_reserved_from_credentials() {
        let directory = credential_lock_directory().expect("lock directory");
        let target = directory.join(format!(
            "reserved-{}-{}.ycr",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::write(&target, b"reserved").expect("reserved target");

        assert_eq!(
            lock_path(&target)
                .expect_err("reserved lock directory")
                .kind(),
            ResourceCredentialErrorKind::IoFailure
        );
        fs::remove_file(target).expect("cleanup reserved target");
    }

    #[test]
    fn imported_package_receives_only_the_new_local_identity() {
        let imported = package(7);
        let reassigned = reassign_imported_package(&imported, 42, 5_000).expect("reassign");
        assert_eq!(reassigned.credential.resource_id, 42);
        assert_eq!(reassigned.manifest.resource_id, 42);
        assert_eq!(reassigned.credential.credential_revision, 1);
        assert_eq!(reassigned.manifest.credential_revision, 1);
        assert_eq!(reassigned.credential.created_at_unix_ms, 5_000);
        let serialized =
            serde_json::to_value(&reassigned.credential).expect("serialize credential");
        assert!(serialized.get("source_resource_id").is_none());
        assert!(serialized.get("source_device_id").is_none());
        assert!(serialized.get("source_workspace_id").is_none());
    }

    fn assert_no_transaction_files(root: &Path) {
        assert!(fs::read_dir(root).expect("entries").all(|entry| {
            let name = entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned();
            !name.ends_with(".partial")
                && !name.ends_with(".yichen-backup")
                && !name.ends_with(".yichen-lock")
                && !name.ends_with(".bak")
                && !name.ends_with(".tmp")
        }));
    }

    fn settled_directory_modified_time(path: &Path) -> SystemTime {
        let mut previous = fs::metadata(path)
            .and_then(|metadata| metadata.modified())
            .expect("directory modified time");
        for _ in 0..20 {
            std::thread::sleep(Duration::from_millis(25));
            let current = fs::metadata(path)
                .and_then(|metadata| metadata.modified())
                .expect("directory modified time");
            if current == previous {
                return current;
            }
            previous = current;
        }
        previous
    }
}
