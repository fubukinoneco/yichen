#![forbid(unsafe_code)]

//! Formal runtime primitives for the default Xingshi memory graph.
//!
//! This crate owns the deterministic host-side boundary: durable run state,
//! typed proposal validation, PostgreSQL commits, job-queue integration, and
//! stable, verifiable JSONL recovery snapshots. Restore is an offline-only,
//! transactional operation: Desktop must stop and join the workspace workers,
//! provide an external manifest hash and a stable fence identifier, and the
//! runtime then locks every mutable table and rejects any remaining active run,
//! step, or job. The exporting run is excluded and every other persisted run
//! must already be terminal. Job-queue rows, host artifacts, target-local
//! restore receipts, and rebuildable indexes/active leases are deliberately
//! excluded; formal memory and other durable Xingshi records are included.
//! This crate does not invoke a model directly.

mod backup;
mod batching;
mod business_mutation;
mod canonical;
mod channel_identities;
mod cognition_query;
mod error;
mod formal_memory_maintenance;
mod formal_memory_repair;
mod governance;
mod history_maintenance;
mod jobs;
mod journal_availability;
mod knowledge;
mod migration;
mod migration_capture;
mod migration_authorization;
mod migration_memory;
mod migration_owner;
mod model;
mod organizer;
mod proposals;
mod repair_structure;
mod self_identity;
mod source;
mod store;

pub use self_identity::BEICHEN_SELF_PERSON_ID;

pub use backup::{
    BackupCreateDisposition, BackupRequest, IncrementalBackupCreateDisposition,
    MAX_XINGSHI_BACKUP_JSONL_LINE_BYTES, MAX_XINGSHI_BACKUP_MANIFEST_BYTES,
    XINGSHI_FORMAL_BACKUP_TABLES, XINGSHI_JSONL_BACKUP_SCHEMA_VERSION, XingshiBackupAnchor,
    XingshiBackupAvailability, XingshiBackupExportPurpose, XingshiBackupManifest,
    XingshiBackupNonterminalPolicy, XingshiBackupPeriodKeySemantics, XingshiBackupReceipt,
    XingshiBackupReceiptPathSemantics, XingshiBackupRecoveryCapability, XingshiBackupTableManifest,
    XingshiBackupVerificationReceipt, XingshiIncrementalBackupManifest,
    XingshiIncrementalBackupReceipt, XingshiJsonlBackupService, XingshiOfflineRestoreRequest,
    XingshiRestoreDiagnosticEvent, XingshiRestoreDiagnosticOutcome, XingshiRestoreDisposition,
    XingshiRestoreMode, XingshiRestoreReceipt, XingshiRestoreReceiptPolicy,
    XingshiRowRestoreDisposition, XingshiRowRestoreExpectedCurrent, XingshiRowRestoreReceipt,
    XingshiRowRestoreRequest,
    XingshiReferenceRowRestoreProvenance, XingshiReferenceRowRestoreRequest, XingshiReferenceRowRestoreReceipt,
    VerifiedXingshiReferenceRow,
    XINGSHI_REFERENCE_ROW_REPAIR_TABLES,
};
pub use batching::{
    DEFAULT_BATCH_MAX_BYTES, MAX_SOURCE_FRAGMENT_BYTES, SourceBatch, SourceFragment,
    SourceManifest, SourceManifestEntry, SourceRecord, build_source_batches, build_source_manifest,
};
pub use business_mutation::{
    BusinessMutationReceipt, BusinessMutationRequest, FORMAL_BUSINESS_SAVE_REAUTH_PURPOSE,
    FormalBusinessSaveRequest, FormalBusinessSaveResult, VerifiedFormalBusinessSaveReauth,
    formal_business_save_candidate_sha256,
};
pub use knowledge::{
    KnowledgeCustomFields, KnowledgeEntry, KnowledgeFieldKind, KnowledgeFieldSchema,
    KnowledgeInternalizeRequest, KnowledgeListRequest, KnowledgePage,
    KnowledgeReadRequest, KnowledgeReadResult, KnowledgeRecord, KnowledgeRevision, KnowledgeScope,
    KnowledgeWriteRequest, KnowledgeWriteResult,
};
pub use channel_identities::{
    ChannelAccountIdentity, ChannelIdentities, ChannelIdentityDetails, channel_identity_group_key,
};
pub use cognition_query::{
    CognitionSemanticDirection, CognitionSemanticHit, CognitionSemanticSearch,
    CognitionSemanticSearchError, CognitionSemanticSearchRequest, PostgresCognitionQueryService,
    RelatedCognitionSnapshot, RelatedInputCoverageRule, TaskBoundCognitionCandidate,
    TaskBoundCognitionChannelCounts, TaskBoundCognitionMatchChannel,
    TaskBoundCognitionPrepareRequest, TaskBoundCognitionPrepareResult,
    TaskBoundRelatedCognitionMatch,
};
pub use error::{XingshiFormalError, XingshiFormalErrorKind};
pub use repair_structure::ROW_RESTORE_RECEIPTS_WORKSPACE_INDEX;
pub use formal_memory_maintenance::{
    FORMAL_MEMORY_MAINTENANCE_REAUTH_PURPOSE, FormalMemoryMaintenanceAction,
    FormalMemoryMaintenanceReceipt, FormalMemoryMaintenanceRequest, FormalMemoryMaintenanceResult,
    FormalMemoryMaintenanceTarget, VerifiedFormalMemoryMaintenanceReauth,
    PrivilegedReauthAuthenticationSource,
    formal_memory_maintenance_candidate_sha256,
};
pub use formal_memory_repair::{
    AuthenticatedFormalMemoryMaterial, FORMAL_MEMORY_REPAIR_RELATIONS,
    FormalMemoryRepairDisposition, FormalMemoryRepairInspection,
    FormalMemoryRepairMaterialProvenance, FormalMemoryRepairReceipt, FormalMemoryRepairRequest,
    FormalMemoryRepairSourceProvenance, VerifiedFormalMemoryRepairSource,
    formal_memory_repair_candidate_sha256, formal_memory_repair_migration_set,
};
pub use governance::{
    AssignPersonGroupRequest, BEICHEN_GOVERNANCE_DATABASE_MIGRATION_VERSION,
    BEICHEN_NATIVE_STABLE_ENDPOINT, BLACKLIST_GROUP_ID, BindNativePrincipalRequest,
    BindVerifiedChannelAccountRequest, BindVerifiedPersonalChannelAliasesRequest, BootstrapInstallationRootRequest,
    BootstrapObjectiveRepairDisposition, CORE_ADMIN_GROUP_ID, ChannelIdentity,
    ChannelIdentityAction, CreateGovernanceProposalRequest, CreatePermissionGroupRequest,
    CurrentInstallationPersonRead,
    DeletePermissionGroupRequest, EnrollPendingExternalCoreRequest, ExternalCoreAdminRecord,
    ExternalCoreAdminStatus, ForceActivateExternalCoreRequest, GovernanceApplyCommand,
    GovernanceApplyReceiptRecord, GovernanceAuthorizationDecision, GovernanceBeichenVoteOutcome,
    GovernanceCredentialState, GovernanceGroupProjection, GovernanceOverrideAdoptionOutcome,
    GovernanceProposalKind, GovernanceProposalRecord, GovernanceProposalState,
    GovernanceReauthPurpose, GovernanceSettingsPage, GovernanceVoteDecision, GovernanceVoteRecord,
    GovernanceVoteRule, GovernanceVoterSnapshot, HardPermission, InstallationRootBinding,
    ManageOwnChannelIdentitiesReceipt, ManageOwnChannelIdentitiesRequest, NORMAL_ADMIN_GROUP_ID,
    NativePrincipalBindingReceipt, NativePrincipalBindingTarget, PermissionGroupRecord,
    PostgresGovernanceStore, ReadCurrentInstallationPersonRequest,
    RecordGovernanceApplyReceiptRequest, STRANGER_GROUP_ID, USER_GROUP_ID,
    UpdatePermissionGroupRequest, UpsertExternalCoreAdminRequest, VerifiedExternalVoteReceipt,
    YICHEN_NATIVE_INGRESS_DOMAIN, beichen_governance_migration_set, new_permission_group_id,
    new_person_id,
};
pub use history_maintenance::{XINGSHI_HISTORY_RETENTION_MS, XingshiHistoryMaintenanceResult};
pub use jobs::{build_formal_job, enqueue_formal_job};
pub use migration::{XINGSHI_FORMAL_DATABASE_MIGRATION_VERSION, xingshi_formal_migration_set};
pub use migration_capture::{
    MigrationCaptureBudget, MigrationRelationSource, MigrationSourceCaptureReceipt,
    PostgresXingshiMigrationCapture,
};
pub use migration_authorization::{
    MIGRATION_MEMORY_REPLACE_REAUTH_PURPOSE, MigrationMemoryCandidate, migration_target_request_sha256,
    VerifiedMigrationMemoryReplaceReauth,
};
pub use migration_memory::{MigrationMemoryActivationReceipt, MigrationMemoryHistoryVersion, MigrationMemorySourceBinding};
pub use migration_owner::{
    MigrationExportReceipt, MigrationLedgerArtifact, MigrationLedgerOperation,
    PostgresXingshiMigrationStore, XINGSHI_MIGRATION_DATABASE_VERSION,
    xingshi_migration_migration_set,
};
pub use model::{
    FORMAL_MEMORY_PAYLOAD_SEGMENT_BYTES, MAX_FORMAL_MEMORY_DERIVED_PAYLOAD_BYTES,
    MAX_FORMAL_MEMORY_LOGICAL_BYTES, MAX_FORMAL_MEMORY_PHYSICAL_ROW_BYTES,
    BarrierReceipt, BarrierStatus, ClaimPeriodDisposition, ClaimPeriodRequest, ClaimPeriodResult,
    FinishStepRequest, FormalBarrierKind, FormalPeriodHeadRecord, FormalPeriodHeadResult,
    FormalRunReceipt, FormalRunRecord, FormalRunStatus, FormalRunSupersessionKind,
    FormalRuntimeHealth, FormalSettingsRecord, FormalSourceSelection, FormalStepKind,
    FormalStepRecord, FormalStepStatus, FormalTaskKind, RecordBarrierRequest, StartStepRequest,
    UpsertFormalSettingsRequest,
};
pub use organizer::{
    AuditOnlyConsumptionReadbackReceipt, AuditOnlyOriginCandidate,
    BindOrganizerPlanRunRequest, ClaimNextOrganizerPlanRequest, CompleteOrganizerPlanRequest,
    EnsureOrganizerPlanRequest, FORMAL_MEMORY_M01_SOURCE, FORMAL_MEMORY_PROJECTION_VERSION,
    FORMAL_MEMORY_RENDERER_VERSION, FORMAL_MEMORY_ZONE_SCHEMA_VERSION, FailOrganizerPlanRequest,
    FormalMemoryInitialRevision, FormalMemoryM01IngestResult, FormalMemoryM01PageEntry,
    FormalMemoryM01PageRequest, FormalMemoryMaintenanceMetadata, FormalMemoryOrganizerInput,
    FormalMemoryPathZone, FormalMemoryRecoveryReadbackReceipt, FormalMemorySourceIdentityZone,
    FormalMemorySourceReceipt, FormalMemoryStatusState, FormalMemoryStatusZone, FormalMemoryZones,
    MIN_ORGANIZER_LEASE_MS, ORGANIZER_USER_QUIET_WINDOW_MS, OrganizerClaimDisposition,
    OrganizerClaimResult, OrganizerPlanRecord, OrganizerPlanStatus, OrganizerScheduleStatus,
    OrganizerTaskKind, OrganizerTaskScheduleStatus, OrganizerUserActivityRequest,
    OrganizerWriteLeaseRecord, OrganizerWriteLeaseRequest, OrganizerWriteScope,
    ReadingIncrementFenceDisposition, ReadingIncrementFenceRequest, ReadingIncrementFenceResult,
    ReadingIncrementSnapshotRequest, ReadingIncrementSnapshotResult,
    RecoverFailedOrganizerPlanRequest, RecoverFailedOrganizerPlanResult,
    ReleaseOrganizerWriteLeaseRequest, ReleaseReadingIncrementFenceRequest,
    SettleFormalOrganizerPlanRequest, TemporaryKnowledgeWriteRequest, format_canonical_memory_id,
    render_formal_memory_zones, validate_canonical_memory_id, validate_memory_id_or_alias,
};
pub use journal_availability::{
    earliest_journal_available_at_unix_ms, first_formal_memory_at_unix_ms,
    journal_initial_period_rejection, journal_period_window_unix_ms,
};
pub use proposals::{
    ChannelIdentitySelector, CognitionOldRef, CognitionOperation, CognitionOperationKind,
    CognitionPayload, CognitionProposal, CognitionRevisionProposal, EventProposal, JournalKind,
    JournalProposal, PersonRelationshipEdgePatchProposal, PersonRelationshipEdgeProposal,
    PersonRelationshipPatchOperation, ProposalEnvelope, ProposalMode, RelationshipProposal,
    SocialOrganizationMembershipProposal, SocialOrganizationProposal,
    TaskBoundReflectionDisposition, TaskBoundReflectionDraft, TemporaryKnowledgeOperation,
    TemporaryKnowledgeProposal,
    ValidatedCommitBatch, validate_proposal_envelope,
};
pub use source::{
    AcceptedFormalMemoryBundleReceipt, AcceptedFormalPrepareRequest,
    AcceptedHostBusinessBundleReceipt, BindFormalSourceRequest, FormalMemoryBundleReceipt,
    FormalMemorySourceRecord, FormalOrganizerInputManifest, FormalOrganizerInputManifestMember,
    FormalPrepareHostBundle, FormalPrepareMemoryBundle, FormalPrepareRequest,
    FormalPrepareResponse, FormalSourceBindingReceipt, HostBusinessBundleFreezeRequest,
    HostBusinessBundleReceipt, HostBusinessJournalKind, HostBusinessJournalSnapshot,
    HostCommitReceiptRef, HostRunReceiptRef, MAX_FORMAL_BATCH_STORED_BYTES,
    FORMAL_JOURNAL_SOURCE_DELETED_SQL, validate_current_journal_source,
    MAX_FORMAL_FRAGMENT_BYTES, P0_READING_VIEW_POLICY_ID, P0_TOOL_RATIO_HARD_LIMIT_MICROS,
    P0_TOOL_RATIO_TARGET_MICROS, PostgresHostBusinessBundleService, ReadingViewTier,
    RestrictedReadingViewReceipt, SidecarManifestBatchReceipt, SidecarManifestReceipt,
    ValidatedSidecarManifestReceipt, XingshiTargetJournalBinding, XingshiTargetJournalSnapshot,
    expected_target_journal, host_business_source_coverage_sha256,
    host_business_source_coverage_sha256_for_version, YearlyJournalPeriodBasis,
    yearly_journal_effective_period_key, yearly_journal_period_basis, yearly_journal_source_window,
    yearly_journal_plan_window,
    restricted_reading_view_receipt_sha256, sidecar_manifest_receipt_sha256,
    target_journal_absence_proof_sha256, target_journal_binding_sha256,
    validate_formal_memory_bundle, validate_host_business_bundle, validate_restricted_reading_view,
    validate_sidecar_manifest_receipt, validate_sidecar_manifest_receipt_for_accepted_request,
    validate_target_journal_binding,
};
pub use store::{
    BUSINESS_QUERY_MAX_OUTPUT_BYTES, BUSINESS_QUERY_MIN_OUTPUT_BYTES,
    FORMAL_TARGET_ARTIFACT_MAX_BYTES, FormalRelationshipAccountFreezeRequest,
    FormalRelationshipSnapshotEntry, formal_target_artifact_json_size,
    CommitReceipt, DailySelfReflectionEvidenceKind, DailySelfReflectionEvidenceSnapshot,
    DailySelfReflectionSupportingRecord, FormalExecutionLeaseFence, FormalMemoryRecallSourcePath,
    FormalRunSourceActivation,
    OFFLINE_REPAIR_FORMAL_CANCELLATION_REASON, OfflineRepairCancelledFormalJob,
    OfflineRepairFormalSettlement, OfflineRepairFormalSettlementRequest,
    PostgresXingshiFormalClientHealth, PostgresXingshiFormalStore, RelationshipCandidateMatches,
    RuntimeBusinessGetRequest, RuntimeBusinessQueryRequest, RuntimeCognitionAuditRequest,
    RuntimeCognitionChunkRequest, RuntimeCognitionReadRequest, RuntimeCognitionRecord,
    RuntimeFastMapHit, RuntimeIdentityLookup, RuntimeIdentityResolution, RuntimeIdentityResolveRequest,
    RuntimeReadProjection, RuntimeReadRequest, RuntimeRelationshipHit, StagedProposalNode,
    runtime_identity_account_key, staged_proposal_aggregate_sha256,
};

pub const XINGSHI_FORMAL_SCHEMA_VERSION: u32 = 1;
pub const XINGSHI_FORMAL_BINDING_PROFILE_ID: &str = "xingshi.default.formal.v2.long_task";
