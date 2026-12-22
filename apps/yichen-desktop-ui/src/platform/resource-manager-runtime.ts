import { isTauri } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

import type {
  ExternalIndexV2BrowserCaptureActiveTabRequest,
  ExternalIndexV2BrowserCaptureActiveTabResult,
  ExternalIndexV2BrowserDetectResult,
  ExternalIndexV2BrowserImportBookmarksRequest,
  ExternalIndexV2BrowserImportBookmarksResult,
  ExternalIndexV2CatalogResult,
  ExternalIndexV2CoverCacheCleanRequest,
  ExternalIndexV2CoverCacheCleanResult,
  ExternalIndexV2CreateWebPageRequest,
  ExternalIndexV2CreateWebPageResult,
  ExternalIndexV2DeleteRequest,
  ExternalIndexV2GetDetailRequest,
  ExternalIndexV2GetDetailResult,
  ExternalIndexV2ImportRequest,
  ExternalIndexV2ImportResult,
  ExternalIndexV2ImportSourcesRequest,
  ExternalIndexV2ImportSourcesResult,
  ExternalIndexV2LaunchPreparation,
  ExternalIndexV2ListRequest,
  ExternalIndexV2ListResult,
  ExternalIndexV2LoginCancelRequest,
  ExternalIndexV2LoginLogoutRequest,
  ExternalIndexV2LoginPollRequest,
  ExternalIndexV2LoginPollResult,
  ExternalIndexV2LoginStartRequest,
  ExternalIndexV2LoginStartResult,
  ExternalIndexV2LoginStatusRequest,
  ExternalIndexV2LoginStatusResult,
  ExternalIndexV2MergeRequest,
  ExternalIndexV2ModuleStatus,
  ExternalIndexV2MutationResult,
  ExternalIndexV2PrepareLaunchRequest,
  ExternalIndexV2ProbeWebPageRequest,
  ExternalIndexV2ProbeWebPageResult,
  ExternalIndexV2SearchRequest,
  ExternalIndexV2SearchResult,
  ExternalIndexV2SplitRequest,
  ExternalIndexV2UpdateEntryRequest,
  ExternalIndexV2UpdateEntryResult,
  ResourceControlPlaneDetail,
  ResourceControlPlaneDetailRequest,
  ResourceControlPlaneListRequest,
  ResourceControlPlanePage,
  ResourceControlPlaneTaskListRequest,
  ResourceControlPlaneTaskPage,
  ResourceIndexExecutionBindingLoadRequest,
  ResourceIndexExecutionBindingLoadResult,
  ResourceIndexExecutionBindingSaveRequest,
  ResourceIndexExecutionBindingSaveResult,
  ResourceIndexFactPatchRequest,
  ResourceIndexFactPatchResult,
  ResourceIndexFactRerunRequest,
  ResourceIndexPipelineCatalog,
  ResourceIndexPipelineCatalogRequest,
  ResourceIndexReadRequest,
  ResourceIndexReviewLoadRequest,
  ResourceIndexReviewLoadResult,
  ResourceIndexReviewRefillCancelRequest,
  ResourceIndexReviewRefillCancelResult,
  ResourceIndexReviewRefillRequest,
  ResourceIndexReviewRefillResult,
  ResourceIndexReviewSaveRequest,
  ResourceIndexReviewSaveResult,
  ResourceIndexSchemeLoadRequest,
  ResourceIndexSchemeLoadResult,
  ResourceIndexSchemeSaveRequest,
  ResourceIndexSchemeSaveResult,
  ResourceIndexView,
  ResourceManagerCatalogLoadRequest,
  ResourceManagerCatalogLoadResult,
  ResourceManagerCredentialAcquireRequest,
  ResourceManagerCredentialAcquireResult,
  ResourceManagerExternalLogicCollection,
  ResourceManagerExternalLogicItem,
  ResourceManagerExternalLogicLoadResult,
  ResourceManagerExternalLogicSnapshot,
  ResourceManagerForceUpdateRequest,
  ResourceManagerForceUpdateResult,
  ResourceManagerIndexActivityLoadRequest,
  ResourceManagerIndexActivityLoadResult,
  ResourceManagerIndexArtifactReadRequest,
  ResourceManagerIndexArtifactReadResult,
  ResourceManagerIndexBatchActivity,
  ResourceManagerIndexBatchProgress,
  ResourceManagerIndexClassificationConfirmationRequest,
  ResourceManagerIndexClassificationConfirmationResult,
  ResourceManagerIndexClassificationPipelineChoice,
  ResourceManagerIndexControlAction,
  ResourceManagerIndexControlDisposition,
  ResourceManagerIndexControlRequest,
  ResourceManagerIndexControlResult,
  ResourceManagerIndexControlSnapshot,
  ResourceManagerIndexControlState,
  ResourceManagerIndexFrozenRouteActivity,
  ResourceManagerIndexItemProgress,
  ResourceManagerIndexPendingClassificationConfirmation,
  ResourceManagerIndexRequest,
  ResourceManagerIndexResult,
  ResourceManagerIndexRouteSelectionKind,
  ResourceManagerIndexRunCheckpointActivity,
  ResourceManagerIndexRunProgress,
  ResourceManagerInvalidCredentialResolveRequest,
  ResourceManagerInvalidCredentialResolveResult,
  ResourceManagerItemIconChange as ResourceManagerItemIconChangeContract,
  ResourceManagerLocalDetailGetRequest,
  ResourceManagerLocalDetailResult,
  ResourceManagerLocalItemIconPreviewRequest as ResourceManagerLocalItemIconPreviewRequestContract,
  ResourceManagerLocalItemIconPreviewResult as ResourceManagerLocalItemIconPreviewResultContract,
  ResourceManagerLocalItemUserMetadataUpdateRequest,
  ResourceManagerLocalItemUserMetadataUpdateResult,
  ResourceManagerLogicDirectoryScope,
  ResourceManagerLogicFolder,
  ResourceManagerLogicFolderCatalogLoadRequest,
  ResourceManagerLogicFolderCatalogLoadResult,
  ResourceManagerLogicFolderCreateRequest,
  ResourceManagerLogicFolderDeleteRequest,
  ResourceManagerLogicFolderDeleteResult,
  ResourceManagerLogicFolderEntry,
  ResourceManagerLogicFolderMoveRequest,
  ResourceManagerLogicFolderRenameRequest,
  ResourceManagerLogicIndexTargetRequest,
  ResourceManagerLogicIndexTargetResult,
  ResourceManagerLogicItemSummary,
  ResourceManagerLogicLoadRequest,
  ResourceManagerLogicLoadResult,
  ResourceManagerLogicPackageMoveRequest,
  ResourceManagerLogicPackageMoveResult,
  ResourceManagerLogicPackageSummary,
  ResourceManagerLogicPackageTreeLoadRequest,
  ResourceManagerLogicPackageTreeLoadResult,
  ResourceManagerLogicRevealMode,
  ResourceManagerLogicRevealRequest,
  ResourceManagerLogicRevealResult,
  ResourceManagerLogicSourceGroup,
  ResourceManagerMutationExecuteRequest,
  ResourceManagerMutationExecutionResult,
  ResourceManagerMutationPlanPreview,
  ResourceManagerMutationPlanRequest,
  ResourceManagerObsoleteFieldCleanupRequest,
  ResourceManagerObsoleteFieldCleanupResult,
  ResourceManagerRefreshRequest,
  ResourceManagerRefreshResult,
  ResourceManagerRemoveMissingRequest,
  ResourceManagerRemoveMissingResult,
  ResourceManagerScanRequest,
  ResourceManagerScanResult,
  ResourceManagerStage1CandidateRejectRequest,
  ResourceManagerStage1CandidateRejectResult,
  ResourceManagerStage1PackageSelection,
  ResourceManagerStage1StructureContinuationFence,
  ResourceManagerStage1StructureLoadRequest,
  ResourceManagerStage1StructureLoadResult,
  ResourceManagerStage1StructureNode,
  ResourceManagerStage1StructureReplaceRequest,
  ResourceManagerStage1StructureReplaceResult,
  ResourceManagerStage2AdditionalPromptSaveRequest,
  ResourceManagerStage2AdditionalPromptSaveResult,
  ResourceManagerStage2DetailRequest,
  ResourceManagerStage2DetailResult,
  ResourceManagerStage2PackageControlResult,
  ResourceManagerStage2PackageRevisionRequest,
  ResourceManagerStage2PackageSelection,
  ResourceManagerStage2PromptSaveRequest,
  ResourceManagerStage2PromptSaveResult,
  ResourceManagerStage2RetryRequest,
  ResourceManagerStage2ReviewCellSaveRequest,
  ResourceManagerStage2ReviewCellSaveResult,
  ResourceManagerStage2ReviewLoadRequest,
  ResourceManagerStage2ReviewLoadResult,
  ResourceManagerStage2ReviewSheetApproveResult,
  ResourceManagerStage2ReviewSheetLoadResult,
  ResourceManagerStage2SessionRequest,
  ResourceManagerStage2SessionResult,
  ResourceManagerStage2SessionRevisionRequest,
  ResourceManagerStage2SettingsResult,
  ResourceManagerStage2StartRequest,
  ResourceManagerStage2StartResult,
  ResourceReviewBatchExecuteRequest,
  ResourceReviewBatchExecutionResult,
  ResourceReviewBatchPlan,
  ResourceReviewBatchPlanRequest,
  ResourceReviewDetail,
  ResourceReviewDraftPayload,
  ResourceReviewEventListFilter,
  ResourceReviewEventPage,
  ResourceReviewHeader,
  ResourceReviewListFilter,
  ResourceReviewPage,
  ResourceReviewQuarantineRequest,
  ResourceReviewQuarantineResult,
  ResourceStage3ClassificationDeleteRequest,
  ResourceStage3ClassificationDeleteResult,
  ResourceStage3ClassificationDesignStartRequest,
  ResourceStage3ClassificationDesignStatus,
  ResourceStage3KnowledgeBatchSelection,
  ResourceStage3KnowledgeBatchStartRequest,
  ResourceStage3KnowledgeBatchStartResult,
  ResourceStage3SliceClassificationBindRequest,
  ResourceStage3SliceClassificationBindResult,
  ResourceStage3SliceClassificationCanvas,
  ResourceStage3SliceClassificationCatalog,
  ResourceStage3SliceClassificationDefinition,
  ResourceStage3SlicePipelineNode,
  ResourceStage3SliceToolKind,
  XingshiKnowledgeMaterialEntryListRequest,
  XingshiKnowledgeMaterialEntryListResult,
  XingshiKnowledgeMaterialEntryRecord,
  XingshiKnowledgeMaterialSlicePageRequest,
  XingshiKnowledgeMaterialSlicePageResult,
  XingshiKnowledgeSearchMode,
  XingshiKnowledgeSearchRequest,
  XingshiKnowledgeSearchResult,
  XingshiKnowledgeSearchWeights,
} from "../../../../.tmp/yichen-contracts/index.js";

import { invokeDesktopCommand } from "./ipc-client.js";

export type {
  ResourceManagerExternalLogicCollection,
  ResourceManagerExternalLogicItem,
  ResourceManagerExternalLogicLoadResult,
  ResourceManagerExternalLogicSnapshot,
  ResourceManagerIndexActivityLoadRequest,
  ResourceManagerIndexActivityLoadResult,
  ResourceManagerIndexBatchActivity,
  ResourceManagerIndexBatchProgress,
  ResourceManagerIndexClassificationConfirmationRequest,
  ResourceManagerIndexClassificationConfirmationResult,
  ResourceManagerIndexClassificationPipelineChoice,
  ResourceManagerIndexControlAction,
  ResourceManagerIndexControlDisposition,
  ResourceManagerIndexControlRequest,
  ResourceManagerIndexControlResult,
  ResourceManagerIndexControlSnapshot,
  ResourceManagerIndexControlState,
  ResourceManagerIndexFrozenRouteActivity,
  ResourceManagerIndexItemProgress,
  ResourceManagerIndexPendingClassificationConfirmation,
  ResourceManagerIndexRouteSelectionKind,
  ResourceManagerIndexRunCheckpointActivity,
  ResourceManagerIndexRunProgress,
  ResourceManagerLogicDirectoryScope,
  ResourceManagerLogicFolder,
  ResourceManagerLogicFolderCatalogLoadRequest,
  ResourceManagerLogicFolderCatalogLoadResult,
  ResourceManagerLogicFolderCreateRequest,
  ResourceManagerLogicFolderDeleteRequest,
  ResourceManagerLogicFolderDeleteResult,
  ResourceManagerLogicFolderEntry,
  ResourceManagerLogicFolderMoveRequest,
  ResourceManagerLogicFolderRenameRequest,
  ResourceManagerLogicIndexTargetRequest,
  ResourceManagerLogicIndexTargetResult,
  ResourceManagerLogicItemSummary,
  ResourceManagerLogicLoadRequest,
  ResourceManagerLogicLoadResult,
  ResourceManagerLogicPackageMoveRequest,
  ResourceManagerLogicPackageMoveResult,
  ResourceManagerLogicPackageSummary,
  ResourceManagerLogicPackageTreeLoadRequest,
  ResourceManagerLogicPackageTreeLoadResult,
  ResourceManagerLogicRevealMode,
  ResourceManagerLogicRevealRequest,
  ResourceManagerLogicRevealResult,
  ResourceManagerLogicSourceGroup,
  ResourceManagerObsoleteFieldCleanupRequest,
  ResourceManagerObsoleteFieldCleanupResult,
  ResourceStage3ClassificationDeleteRequest,
  ResourceStage3ClassificationDeleteResult,
  ResourceStage3ClassificationDesignStartRequest,
  ResourceStage3ClassificationDesignStatus,
  ResourceStage3KnowledgeBatchSelection,
  ResourceStage3KnowledgeBatchStartRequest,
  ResourceStage3KnowledgeBatchStartResult,
  ResourceStage3SliceClassificationCanvas,
  ResourceStage3SliceClassificationCatalog,
  ResourceStage3SliceClassificationDefinition,
  ResourceStage3SlicePipelineNode,
  ResourceStage3SliceToolKind,
  XingshiKnowledgeMaterialEntryListRequest,
  XingshiKnowledgeMaterialEntryListResult,
  XingshiKnowledgeMaterialEntryRecord,
  XingshiKnowledgeSearchMode,
  XingshiKnowledgeSearchRequest,
  XingshiKnowledgeSearchResult,
  XingshiKnowledgeSearchWeights,
};

export type ResourceManagerLogicScope = ResourceManagerLogicDirectoryScope;
export type ResourceManagerLogicBreadcrumb = ResourceManagerLogicFolder;
export type ResourceManagerLogicFolderSummary = ResourceManagerLogicFolderEntry;
export type ResourceManagerLogicPackageTree =
  ResourceManagerLogicPackageTreeLoadResult;
export type ResourceManagerLogicSourceGroupSummary =
  ResourceManagerLogicSourceGroup;

/**
 * One package admitted to the ordinary Stage 1 flow. Item ids only narrow the
 * facts produced inside that package; they never create a second item-level
 * admission or select a different execution path.
 */
export type {
  ResourceManagerStage1CandidateRejectRequest,
  ResourceManagerStage1CandidateRejectResult,
  ResourceManagerStage1PackageSelection,
  ResourceManagerStage1StructureLoadRequest,
  ResourceManagerStage1StructureLoadResult,
  ResourceManagerStage1StructureNode,
  ResourceManagerStage1StructureReplaceRequest,
  ResourceManagerStage1StructureReplaceResult,
  ResourceManagerStage2PackageSelection,
};

// Keep a named alias for Stage 1 call sites; admission owns the generated
// `force` field and rejects it outside structure-only requests.
export type ResourceManagerStage1IndexRequest = ResourceManagerIndexRequest;
export type ResourceManagerStage1StructureContinuation =
  ResourceManagerStage1StructureContinuationFence;

const CREDENTIAL_ACQUIRE_COMMAND = "resource.manager_credential_acquire";
const SCAN_COMMAND = "resource.manager_scan";
const REFRESH_COMMAND = "resource.manager_refresh";
const REMOVE_MISSING_COMMAND = "resource.manager_remove_missing";
const INVALID_CREDENTIAL_RESOLVE_COMMAND =
  "resource.manager_invalid_credential_resolve";
const LOAD_COMMAND = "resource.manager_catalog_load";
const INDEX_COMMAND = "resource.manager_index";
const FORCE_UPDATE_COMMAND = "resource.manager_force_update";
const PIPELINE_CATALOG_COMMAND = "resource.manager_pipeline_catalog";
const INDEX_SCHEME_LOAD_COMMAND = "resource.manager_index_scheme_load";
const INDEX_SCHEME_SAVE_COMMAND = "resource.manager_index_scheme_save";
const INDEX_ACTIVITY_LOAD_COMMAND = "resource.manager_index_activity_load";
const INDEX_CONTROL_COMMAND = "resource.manager_index_control";
const INDEX_CLASSIFICATION_CONFIRM_COMMAND =
  "resource.manager_index_classification_confirm";
const INDEX_ARTIFACT_READ_COMMAND = "resource.manager_index_artifact_read";
const INDEX_READ_COMMAND = "resource.manager_index_read";
const INDEX_FACT_PATCH_COMMAND = "resource.manager_index_fact_patch";
const INDEX_FACT_RERUN_COMMAND = "resource.manager_index_fact_rerun";
const STAGE1_STRUCTURE_LOAD_COMMAND = "resource.manager_stage1_structure_load";
const STAGE1_STRUCTURE_REPLACE_COMMAND =
  "resource.manager_stage1_structure_replace";
const STAGE1_CANDIDATE_REJECT_COMMAND =
  "resource.manager_stage1_candidate_reject";
const INDEX_REVIEW_LOAD_COMMAND = "resource.manager_index_review_load";
const INDEX_REVIEW_DRAFT_SAVE_COMMAND =
  "resource.manager_index_review_draft_save";
const INDEX_REVIEW_REFILL_COMMAND = "resource.manager_index_review_refill";
const INDEX_REVIEW_REFILL_CANCEL_COMMAND =
  "resource.manager_index_review_refill_cancel";
const INDEX_REVIEW_SAVE_COMMAND = "resource.manager_index_review_save";
const EXECUTION_BINDING_LOAD_COMMAND =
  "resource.manager_execution_binding_load";
const EXECUTION_BINDING_SAVE_COMMAND =
  "resource.manager_execution_binding_save";
const LOGIC_LOAD_COMMAND = "resource.manager_logic_load";
const LOGIC_FOLDER_CATALOG_LOAD_COMMAND =
  "resource.manager_logic_folder_catalog_load";
const EXTERNAL_LOGIC_LOAD_COMMAND = "resource.manager_external_logic_load";
export const RESOURCE_MANAGER_EXTERNAL_INDEX_CHANGED_CHANNEL =
  "resource:external-index-changed";
const LOGIC_PACKAGE_TREE_LOAD_COMMAND =
  "resource.manager_logic_package_tree_load";
const LOGIC_FOLDER_CREATE_COMMAND = "resource.manager_logic_folder_create";
const LOGIC_FOLDER_RENAME_COMMAND = "resource.manager_logic_folder_rename";
const LOGIC_FOLDER_MOVE_COMMAND = "resource.manager_logic_folder_move";
const LOGIC_FOLDER_DELETE_COMMAND = "resource.manager_logic_folder_delete";
const LOGIC_PACKAGE_MOVE_COMMAND = "resource.manager_logic_package_move";
const LOGIC_REVEAL_COMMAND = "resource.manager_logic_reveal";
const LOGIC_INDEX_TARGET_COMMAND = "resource.manager_logic_index_target";
const LOCAL_ITEM_ICON_PREVIEW_COMMAND =
  "resource.manager_local_item_icon_preview";

export type ResourceManagerItemIconChange =
  ResourceManagerItemIconChangeContract;

/**
 * The generated request owns the full icon mutation contract. The UI always
 * sends `icon_source_path: null`; the backend resolves the picker reference.
 */
export type ResourceManagerLocalItemUserMetadataUpdateWithIconRequest =
  ResourceManagerLocalItemUserMetadataUpdateRequest;

export type ResourceManagerLocalItemIconPreviewRequest =
  ResourceManagerLocalItemIconPreviewRequestContract;
export type ResourceManagerLocalItemIconPreviewResult =
  ResourceManagerLocalItemIconPreviewResultContract;

export const RESOURCE_MANAGER_MUTATION_OPERATION_IDS = {
  plan: "resource.manager_mutation_plan",
  execute: "resource.manager_mutation_execute",
} as const;

export const RESOURCE_KNOWLEDGE_OPERATION_IDS = {
  entriesList: "resource.manager_knowledge_entries_list",
  slicePage: "resource.manager_knowledge_slice_page",
  search: "resource.manager_knowledge_search",
  knowledgeBatchStart: "resource.stage3.knowledge_batch.start",
  sliceClassificationList: "resource.stage3.classification.list",
  sliceClassificationDesignStart: "resource.stage3.classification.design_start",
  sliceClassificationDesignStatus:
    "resource.stage3.classification.design_status",
  sliceClassificationDelete: "resource.stage3.classification.delete",
  sliceClassificationCanvas: "resource.stage3.classification.canvas",
  sliceClassificationBindList:
    "resource.manager_stage3_slice_classification_list",
  sliceClassificationBindSet:
    "resource.manager_stage3_slice_classification_set",
} as const;

export const RESOURCE_MANAGER_REVIEW_OPERATION_IDS = {
  list: "resource.manager_review_list",
  detail: "resource.manager_review_detail",
  events: "resource.manager_review_events",
  batchPlan: "resource.manager_review_batch_plan",
  batchExecute: "resource.manager_review_batch_execute",
  claim: "resource.manager_review_claim",
  release: "resource.manager_review_release",
  draftSave: "resource.manager_review_draft_save",
  return: "resource.manager_review_return",
  reject: "resource.manager_review_reject",
  publish: "resource.manager_review_publish",
  reconcile: "resource.manager_review_reconcile",
  quarantine: "resource.manager_review_quarantine",
} as const;

export const RESOURCE_MANAGER_CONTROL_PLANE_OPERATION_IDS = {
  list: "resource.manager_control_plane_list",
  detail: "resource.manager_control_plane_detail",
  taskList: "resource.manager_control_plane_task_list",
} as const;

export const RESOURCE_MANAGER_STAGE2_OPERATION_IDS = {
  settingsLoad: "resource.manager_stage2_settings_load",
  additionalPromptSave: "resource.manager_stage2_additional_prompt_save",
  promptSave: "resource.manager_stage2_prompt_save",
  start: "resource.manager_stage2_start",
  tick: "resource.manager_stage2_tick",
  cancel: "resource.manager_stage2_cancel",
  pause: "resource.manager_stage2_pause",
  resume: "resource.manager_stage2_resume",
  packageCancel: "resource.manager_stage2_package_cancel",
  packagePause: "resource.manager_stage2_package_pause",
  packageResume: "resource.manager_stage2_package_resume",
  retry: "resource.manager_stage2_retry",
  reviewLoad: "resource.manager_stage2_review_load",
  reviewSheetLoad: "resource.manager_stage2_review_sheet_load",
  reviewCellSave: "resource.manager_stage2_review_cell_save",
  reviewSheetApprove: "resource.manager_stage2_review_sheet_approve",
  detail: "resource.manager_stage2_detail",
} as const;

export type ResourceManagerReviewDetailRequest = Readonly<{
  review_id: string;
}>;

export type ResourceManagerReviewClaimRequest = Readonly<{
  review_id: string;
  expected_revision: number;
  lease_duration_ms: number;
}>;

export type ResourceManagerReviewReleaseRequest = Readonly<{
  review_id: string;
  expected_revision: number;
}>;

export type ResourceManagerReviewDraftSaveRequest = Readonly<{
  review_id: string;
  candidate_sha256: string;
  expected_draft_revision: number;
  draft_revision: number;
  payload: ResourceReviewDraftPayload;
}>;

export type ResourceManagerReviewCloseRequest = Readonly<{
  review_id: string;
  expected_revision: number;
  expected_draft_revision: number;
  expected_decision_revision: number;
  expected_publication_revision: number;
  reason_code: string;
  note: string;
}>;

export type ResourceManagerReviewPublishRequest = Readonly<{
  review_id: string;
  expected_revision: number;
  expected_draft_revision: number;
  expected_decision_revision: number;
  expected_publication_revision: number;
}>;

export type ResourceManagerReviewReconcileRequest = Readonly<{
  review_id: string;
  expected_revision: number;
  expected_draft_revision: number;
  expected_decision_revision: number;
  expected_publication_revision: number;
}>;

export type ResourceManagerLogicTarget =
  | Readonly<{ kind: "package"; resource_id: number }>
  | Readonly<{ kind: "item"; resource_id: number; item_id: string }>;

export type ResourceManagerLogicDirectoryRef =
  | Readonly<{ kind: "root" }>
  | Readonly<{ kind: "all" }>
  | Readonly<{ kind: "unclassified" }>
  | Readonly<{ kind: "folder"; folder_id: number }>;

export function listenResourceManagerExternalIndexChanged(
  handler: () => void,
): Promise<() => void> {
  if (!isTauri()) return Promise.resolve(() => undefined);
  return listen<unknown>(
    RESOURCE_MANAGER_EXTERNAL_INDEX_CHANGED_CHANNEL,
    () => {
      handler();
    },
  );
}

export function listenResourceManagerCatalogChanged(
  handler: () => void,
): Promise<() => void> {
  if (!isTauri()) return Promise.resolve(() => undefined);
  return listen<unknown>("resource-manager-catalog-changed", handler);
}

function normalizeResourceManagerLogicLoadResult(
  result: ResourceManagerLogicLoadResult,
): ResourceManagerLogicLoadResult {
  return {
    ...result,
    current_folder: result.current_folder ?? null,
    packages: result.packages.map((resource) => ({
      ...resource,
      folder_id: resource.folder_id ?? null,
    })),
  };
}

export interface ResourceManagerRuntimePort {
  getLocalDetail(
    request: ResourceManagerLocalDetailGetRequest,
  ): Promise<ResourceManagerLocalDetailResult>;
  updateLocalItemUserMetadata(
    request: ResourceManagerLocalItemUserMetadataUpdateWithIconRequest,
  ): Promise<ResourceManagerLocalItemUserMetadataUpdateResult>;
  previewLocalItemIcon(
    request: ResourceManagerLocalItemIconPreviewRequest,
  ): Promise<ResourceManagerLocalItemIconPreviewResult>;
  externalV2GetDetail(
    request: ExternalIndexV2GetDetailRequest,
  ): Promise<ExternalIndexV2GetDetailResult>;
  listKnowledgeSlicePage(
    request: XingshiKnowledgeMaterialSlicePageRequest,
  ): Promise<XingshiKnowledgeMaterialSlicePageResult>;
  load(
    request: ResourceManagerCatalogLoadRequest,
  ): Promise<ResourceManagerCatalogLoadResult>;
  cleanupObsoleteFields(
    request: ResourceManagerObsoleteFieldCleanupRequest,
  ): Promise<ResourceManagerObsoleteFieldCleanupResult>;
  planResourceMutation(
    request: ResourceManagerMutationPlanRequest,
  ): Promise<ResourceManagerMutationPlanPreview>;
  executeResourceMutation(
    request: ResourceManagerMutationExecuteRequest,
  ): Promise<ResourceManagerMutationExecutionResult>;
  acquireCredential(
    request: ResourceManagerCredentialAcquireRequest,
  ): Promise<ResourceManagerCredentialAcquireResult>;
  scan(request: ResourceManagerScanRequest): Promise<ResourceManagerScanResult>;
  refresh(
    request: ResourceManagerRefreshRequest,
  ): Promise<ResourceManagerRefreshResult>;
  removeMissing(
    request: ResourceManagerRemoveMissingRequest,
  ): Promise<ResourceManagerRemoveMissingResult>;
  resolveInvalidCredential(
    request: ResourceManagerInvalidCredentialResolveRequest,
  ): Promise<ResourceManagerInvalidCredentialResolveResult>;
  index(
    request: ResourceManagerStage1IndexRequest,
  ): Promise<ResourceManagerIndexResult>;
  forceUpdate(
    request: ResourceManagerForceUpdateRequest,
  ): Promise<ResourceManagerForceUpdateResult>;
  pipelineCatalog(
    request: ResourceIndexPipelineCatalogRequest,
  ): Promise<ResourceIndexPipelineCatalog>;
  loadIndexScheme(
    request: ResourceIndexSchemeLoadRequest,
  ): Promise<ResourceIndexSchemeLoadResult>;
  saveIndexScheme(
    request: ResourceIndexSchemeSaveRequest,
  ): Promise<ResourceIndexSchemeSaveResult>;
  loadExecutionBinding(
    request: ResourceIndexExecutionBindingLoadRequest,
  ): Promise<ResourceIndexExecutionBindingLoadResult>;
  saveExecutionBinding(
    request: ResourceIndexExecutionBindingSaveRequest,
  ): Promise<ResourceIndexExecutionBindingSaveResult>;
  loadIndexActivity(
    request: ResourceManagerIndexActivityLoadRequest,
  ): Promise<ResourceManagerIndexActivityLoadResult>;
  controlIndex(
    request: ResourceManagerIndexControlRequest,
  ): Promise<ResourceManagerIndexControlResult>;
  confirmIndexClassification(
    request: ResourceManagerIndexClassificationConfirmationRequest,
  ): Promise<ResourceManagerIndexClassificationConfirmationResult>;
  readIndexArtifact(
    request: ResourceManagerIndexArtifactReadRequest,
  ): Promise<ResourceManagerIndexArtifactReadResult>;
  readIndex(request: ResourceIndexReadRequest): Promise<ResourceIndexView>;
  patchIndexFacts(
    request: ResourceIndexFactPatchRequest,
  ): Promise<ResourceIndexFactPatchResult>;
  rerunIndexFacts(
    request: ResourceIndexFactRerunRequest,
  ): Promise<ResourceManagerForceUpdateResult>;
  loadStage1Structure(
    request: ResourceManagerStage1StructureLoadRequest,
  ): Promise<ResourceManagerStage1StructureLoadResult>;
  replaceStage1Structure(
    request: ResourceManagerStage1StructureReplaceRequest,
  ): Promise<ResourceManagerStage1StructureReplaceResult>;
  rejectStage1Candidates(
    request: ResourceManagerStage1CandidateRejectRequest,
  ): Promise<ResourceManagerStage1CandidateRejectResult>;
  loadIndexReview(
    request: ResourceIndexReviewLoadRequest,
  ): Promise<ResourceIndexReviewLoadResult>;
  saveIndexReviewDraft(
    request: ResourceIndexReviewSaveRequest,
  ): Promise<ResourceIndexReviewLoadResult>;
  refillIndexReview(
    request: ResourceIndexReviewRefillRequest,
  ): Promise<ResourceIndexReviewRefillResult>;
  cancelIndexReviewRefill(
    request: ResourceIndexReviewRefillCancelRequest,
  ): Promise<ResourceIndexReviewRefillCancelResult>;
  saveIndexReview(
    request: ResourceIndexReviewSaveRequest,
  ): Promise<ResourceIndexReviewSaveResult>;
  loadLogic(
    request: ResourceManagerLogicLoadRequest,
  ): Promise<ResourceManagerLogicLoadResult>;
  loadLogicFolderCatalog(
    request?: ResourceManagerLogicFolderCatalogLoadRequest,
  ): Promise<ResourceManagerLogicFolderCatalogLoadResult>;
  loadExternalLogic(): Promise<ResourceManagerExternalLogicLoadResult>;
  loadLogicPackageTree(
    request: ResourceManagerLogicPackageTreeLoadRequest,
  ): Promise<ResourceManagerLogicPackageTree>;
  createLogicFolder(
    request: ResourceManagerLogicFolderCreateRequest,
  ): Promise<ResourceManagerLogicFolder>;
  renameLogicFolder(
    request: ResourceManagerLogicFolderRenameRequest,
  ): Promise<ResourceManagerLogicFolder>;
  moveLogicFolder(
    request: ResourceManagerLogicFolderMoveRequest,
  ): Promise<ResourceManagerLogicFolder>;
  deleteLogicFolder(
    request: ResourceManagerLogicFolderDeleteRequest,
  ): Promise<ResourceManagerLogicFolderDeleteResult>;
  moveLogicPackage(
    request: ResourceManagerLogicPackageMoveRequest,
  ): Promise<ResourceManagerLogicPackageMoveResult>;
  revealLogicTarget(
    request: ResourceManagerLogicRevealRequest,
  ): Promise<ResourceManagerLogicRevealResult>;
  resolveLogicIndexTarget(
    request: ResourceManagerLogicIndexTargetRequest,
  ): Promise<ResourceManagerLogicIndexTargetResult>;
  listControlPlane(
    request: ResourceControlPlaneListRequest,
  ): Promise<ResourceControlPlanePage>;
  loadControlPlaneDetail(
    request: ResourceControlPlaneDetailRequest,
  ): Promise<ResourceControlPlaneDetail | null>;
  listControlPlaneTasks(
    request: ResourceControlPlaneTaskListRequest,
  ): Promise<ResourceControlPlaneTaskPage>;
  loadStage2Settings(): Promise<ResourceManagerStage2SettingsResult>;
  saveStage2AdditionalPrompt(
    request: ResourceManagerStage2AdditionalPromptSaveRequest,
  ): Promise<ResourceManagerStage2AdditionalPromptSaveResult>;
  saveStage2Prompt(
    request: ResourceManagerStage2PromptSaveRequest,
  ): Promise<ResourceManagerStage2PromptSaveResult>;
  startStage2(
    request: ResourceManagerStage2StartRequest,
  ): Promise<ResourceManagerStage2StartResult>;
  tickStage2(
    request: ResourceManagerStage2SessionRequest,
  ): Promise<ResourceManagerStage2SessionResult>;
  cancelStage2(
    request: ResourceManagerStage2SessionRevisionRequest,
  ): Promise<ResourceManagerStage2SessionResult>;
  pauseStage2(
    request: ResourceManagerStage2SessionRevisionRequest,
  ): Promise<ResourceManagerStage2SessionResult>;
  resumeStage2(
    request: ResourceManagerStage2SessionRevisionRequest,
  ): Promise<ResourceManagerStage2SessionResult>;
  cancelStage2Package(
    request: ResourceManagerStage2PackageRevisionRequest,
  ): Promise<ResourceManagerStage2PackageControlResult>;
  pauseStage2Package(
    request: ResourceManagerStage2PackageRevisionRequest,
  ): Promise<ResourceManagerStage2PackageControlResult>;
  resumeStage2Package(
    request: ResourceManagerStage2PackageRevisionRequest,
  ): Promise<ResourceManagerStage2PackageControlResult>;
  retryStage2(
    request: ResourceManagerStage2RetryRequest,
  ): Promise<ResourceManagerStage2SessionResult>;
  loadStage2Review(
    request: ResourceManagerStage2ReviewLoadRequest,
  ): Promise<ResourceManagerStage2ReviewLoadResult>;
  loadStage2ReviewSheet(): Promise<ResourceManagerStage2ReviewSheetLoadResult>;
  saveStage2ReviewCell(
    request: ResourceManagerStage2ReviewCellSaveRequest,
  ): Promise<ResourceManagerStage2ReviewCellSaveResult>;
  approveStage2ReviewSheet(): Promise<ResourceManagerStage2ReviewSheetApproveResult>;
  loadStage2Detail(
    request: ResourceManagerStage2DetailRequest,
  ): Promise<ResourceManagerStage2DetailResult>;
  listKnowledgeEntries(
    request: XingshiKnowledgeMaterialEntryListRequest,
  ): Promise<XingshiKnowledgeMaterialEntryListResult>;
  searchKnowledge(
    request: XingshiKnowledgeSearchRequest,
  ): Promise<XingshiKnowledgeSearchResult>;
  startStage3KnowledgeBatch(
    request: ResourceStage3KnowledgeBatchStartRequest,
  ): Promise<ResourceStage3KnowledgeBatchStartResult>;
  loadStage3SliceClassificationCatalog(): Promise<ResourceStage3SliceClassificationCatalog>;
  listStage3SliceClassificationBindings(): Promise<ResourceStage3SliceClassificationBindResult>;
  setStage3SliceClassification(
    request: ResourceStage3SliceClassificationBindRequest,
  ): Promise<ResourceStage3SliceClassificationBindResult>;
  loadStage3SliceClassificationCanvas(
    classificationId: string,
  ): Promise<ResourceStage3SliceClassificationCanvas>;
  startStage3SliceClassificationDesign(
    request: ResourceStage3ClassificationDesignStartRequest,
  ): Promise<ResourceStage3ClassificationDesignStatus>;
  loadStage3SliceClassificationDesignStatus(
    requestId: string,
  ): Promise<ResourceStage3ClassificationDesignStatus>;
  deleteStage3SliceClassification(
    request: ResourceStage3ClassificationDeleteRequest,
  ): Promise<ResourceStage3ClassificationDeleteResult>;
  listResourceReviews(
    request: ResourceReviewListFilter,
  ): Promise<ResourceReviewPage>;
  loadResourceReviewDetail(
    request: ResourceManagerReviewDetailRequest,
  ): Promise<ResourceReviewDetail>;
  listResourceReviewEvents(
    request: ResourceReviewEventListFilter,
  ): Promise<ResourceReviewEventPage>;
  planResourceReviewBatch?(
    request: ResourceReviewBatchPlanRequest,
  ): Promise<ResourceReviewBatchPlan>;
  executeResourceReviewBatch?(
    request: ResourceReviewBatchExecuteRequest,
  ): Promise<ResourceReviewBatchExecutionResult>;
  claimResourceReview(
    request: ResourceManagerReviewClaimRequest,
  ): Promise<ResourceReviewHeader>;
  releaseResourceReview(
    request: ResourceManagerReviewReleaseRequest,
  ): Promise<ResourceReviewHeader>;
  saveResourceReviewDraft(
    request: ResourceManagerReviewDraftSaveRequest,
  ): Promise<ResourceReviewHeader>;
  returnResourceReview(
    request: ResourceManagerReviewCloseRequest,
  ): Promise<ResourceReviewDetail>;
  rejectResourceReview(
    request: ResourceManagerReviewCloseRequest,
  ): Promise<ResourceReviewDetail>;
  publishResourceReview(
    request: ResourceManagerReviewPublishRequest,
  ): Promise<ResourceReviewDetail>;
  reconcileResourceReview(
    request: ResourceManagerReviewReconcileRequest,
  ): Promise<ResourceReviewDetail>;
  quarantineResourceReview(
    request: ResourceReviewQuarantineRequest,
  ): Promise<ResourceReviewQuarantineResult>;
  externalIndexCatalog(): Promise<Record<string, unknown>>;
  externalIndexLoad(
    request: Readonly<{
      module_id?: string | null;
      limit?: number;
    }>,
  ): Promise<Record<string, unknown>>;
  externalIndexImport(
    request: Readonly<{
      module_id: string;
      resource_kind: string;
      remote_id: string;
      display_name: string;
      canonical_url?: string | null;
      account_ref?: string | null;
      source_fields?: Record<string, unknown>;
    }>,
  ): Promise<Record<string, unknown>>;
  moveExternalLogicPackage(
    request: Readonly<{
      module_id: string;
      external_resource_id: number;
      folder_id: number | null;
    }>,
  ): Promise<Record<string, unknown>>;
  externalV2Catalog(): Promise<ExternalIndexV2CatalogResult>;
  externalV2List(
    request: ExternalIndexV2ListRequest,
  ): Promise<ExternalIndexV2ListResult>;
  externalV2Rebuild?(
    request: Readonly<{ module_id: string }>,
  ): Promise<ExternalIndexV2ModuleStatus | null>;
  externalV2Import(
    request: ExternalIndexV2ImportRequest,
  ): Promise<ExternalIndexV2ImportResult>;
  externalV2Merge(
    request: ExternalIndexV2MergeRequest,
  ): Promise<ExternalIndexV2MutationResult>;
  externalV2Split(
    request: ExternalIndexV2SplitRequest,
  ): Promise<ExternalIndexV2MutationResult>;
  externalV2Delete(
    request: ExternalIndexV2DeleteRequest,
  ): Promise<Readonly<{ deleted_count: number }>>;
  externalV2CreateWebPage(
    request: ExternalIndexV2CreateWebPageRequest,
  ): Promise<ExternalIndexV2CreateWebPageResult>;
  externalV2ProbeWebPage(
    request: ExternalIndexV2ProbeWebPageRequest,
  ): Promise<ExternalIndexV2ProbeWebPageResult>;
  externalV2BrowserDetect(): Promise<ExternalIndexV2BrowserDetectResult>;
  externalV2BrowserImportBookmarks(
    request: ExternalIndexV2BrowserImportBookmarksRequest,
  ): Promise<ExternalIndexV2BrowserImportBookmarksResult>;
  externalV2BrowserCaptureActiveTab(
    request: ExternalIndexV2BrowserCaptureActiveTabRequest,
  ): Promise<ExternalIndexV2BrowserCaptureActiveTabResult>;
  externalV2Update(
    request: ExternalIndexV2UpdateEntryRequest,
  ): Promise<ExternalIndexV2UpdateEntryResult>;
  externalV2ImportSources(
    request: ExternalIndexV2ImportSourcesRequest,
  ): Promise<ExternalIndexV2ImportSourcesResult>;
  externalV2CoverCacheClean(
    request: ExternalIndexV2CoverCacheCleanRequest,
  ): Promise<ExternalIndexV2CoverCacheCleanResult>;
  externalV2Search(
    request: ExternalIndexV2SearchRequest,
  ): Promise<ExternalIndexV2SearchResult>;
  externalV2LoginStart(
    request: ExternalIndexV2LoginStartRequest,
  ): Promise<ExternalIndexV2LoginStartResult>;
  externalV2LoginPoll(
    request: ExternalIndexV2LoginPollRequest,
  ): Promise<ExternalIndexV2LoginPollResult>;
  externalV2LoginCancel(
    request: ExternalIndexV2LoginCancelRequest,
  ): Promise<Readonly<{ cancelled: boolean }>>;
  externalV2LoginStatus(
    request: ExternalIndexV2LoginStatusRequest,
  ): Promise<ExternalIndexV2LoginStatusResult>;
  externalV2LoginLogout(
    request: ExternalIndexV2LoginLogoutRequest,
  ): Promise<Readonly<{ logged_out: boolean }>>;
  externalV2PrepareLaunch(
    request: ExternalIndexV2PrepareLaunchRequest,
  ): Promise<ExternalIndexV2LaunchPreparation>;
  externalV2Launch(
    request: ExternalIndexV2PrepareLaunchRequest,
  ): Promise<Readonly<{ opened: boolean; window_label: string }>>;
  externalV2LaunchComponent(
    request: ExternalIndexV2PrepareLaunchRequest,
  ): Promise<
    Readonly<{
      instance_id: string;
      component_id: string;
      tool_id: string;
      provider_ref: string;
      provider_id: string;
      mime_type: string;
    }>
  >;
  externalV2ComponentPlay(
    request: Readonly<{
      operation?: "play" | "cancel";
      instance_id: string;
      component_id: string;
      tool_id: string;
      provider_ref: string;
      provider_id: string;
      title?: string | null;
      danmaku_cid?: number | null;
    }>,
  ): Promise<
    Readonly<{ queued: boolean; instance_id: string; cancelled?: boolean }>
  >;
  externalV2LocalUsePrepare(
    request:
      | Readonly<{
          operation: "prepare";
          resource_id: number;
          item_id: string | null;
        }>
      | Readonly<{
          operation: "dispatch";
          resource_id: number;
          item_id: string | null;
          instance_id: string;
        }>,
  ): Promise<
    Readonly<{
      pipeline: string;
      component_id?: string;
      tool_id?: string;
      instance_id?: string;
      created_instance?: boolean;
      queued?: boolean;
    }>
  >;
}

export const resourceManagerRuntime: ResourceManagerRuntimePort = {
  getLocalDetail(request) {
    return invokeDesktopCommand(
      "resource_manager_local_detail_get",
      "resource.manager_local_detail_get",
      request,
    );
  },
  updateLocalItemUserMetadata(request) {
    return invokeDesktopCommand(
      "resource_manager_local_item_user_metadata_update",
      "resource.manager_local_item_user_metadata_update",
      request,
    );
  },
  previewLocalItemIcon(request) {
    return invokeDesktopCommand(
      "resource_manager_local_item_icon_preview",
      LOCAL_ITEM_ICON_PREVIEW_COMMAND,
      request,
    );
  },
  externalV2GetDetail(request) {
    return invokeDesktopCommand(
      "resource_manager_external_v2_get_detail",
      "resource.manager_external_v2_get_detail",
      request,
    );
  },
  listKnowledgeSlicePage(request) {
    return invokeDesktopCommand(
      "resource_manager_knowledge_slice_page",
      RESOURCE_KNOWLEDGE_OPERATION_IDS.slicePage,
      request,
    );
  },
  load(request) {
    return invokeDesktopCommand(
      "resource_manager_catalog_load",
      LOAD_COMMAND,
      request,
    );
  },
  cleanupObsoleteFields(request) {
    return invokeDesktopCommand(
      "resource_manager_obsolete_fields_cleanup",
      "resource.manager_obsolete_fields_cleanup",
      request,
    );
  },
  planResourceMutation(request) {
    return invokeDesktopCommand(
      "resource_manager_mutation_plan",
      RESOURCE_MANAGER_MUTATION_OPERATION_IDS.plan,
      request,
    );
  },
  executeResourceMutation(request) {
    return invokeDesktopCommand(
      "resource_manager_mutation_execute",
      RESOURCE_MANAGER_MUTATION_OPERATION_IDS.execute,
      request,
    );
  },
  acquireCredential(request) {
    return invokeDesktopCommand(
      "resource_manager_credential_acquire",
      CREDENTIAL_ACQUIRE_COMMAND,
      request,
    );
  },
  scan(request) {
    return invokeDesktopCommand("resource_manager_scan", SCAN_COMMAND, request);
  },
  refresh(request) {
    return invokeDesktopCommand(
      "resource_manager_refresh",
      REFRESH_COMMAND,
      request,
    );
  },
  removeMissing(request) {
    return invokeDesktopCommand(
      "resource_manager_remove_missing",
      REMOVE_MISSING_COMMAND,
      request,
    );
  },
  resolveInvalidCredential(request) {
    return invokeDesktopCommand(
      "resource_manager_invalid_credential_resolve",
      INVALID_CREDENTIAL_RESOLVE_COMMAND,
      request,
    );
  },
  index(request) {
    return invokeDesktopCommand(
      "resource_manager_index",
      INDEX_COMMAND,
      request,
    );
  },
  forceUpdate(request) {
    return invokeDesktopCommand(
      "resource_manager_force_update",
      FORCE_UPDATE_COMMAND,
      request,
    );
  },
  pipelineCatalog(request) {
    return invokeDesktopCommand(
      "resource_manager_pipeline_catalog",
      PIPELINE_CATALOG_COMMAND,
      request,
    );
  },
  loadIndexScheme(request) {
    return invokeDesktopCommand(
      "resource_manager_index_scheme_load",
      INDEX_SCHEME_LOAD_COMMAND,
      request,
    );
  },
  saveIndexScheme(request) {
    return invokeDesktopCommand(
      "resource_manager_index_scheme_save",
      INDEX_SCHEME_SAVE_COMMAND,
      request,
    );
  },
  loadExecutionBinding(request) {
    return invokeDesktopCommand(
      "resource_manager_execution_binding_load",
      EXECUTION_BINDING_LOAD_COMMAND,
      request,
    );
  },
  saveExecutionBinding(request) {
    return invokeDesktopCommand(
      "resource_manager_execution_binding_save",
      EXECUTION_BINDING_SAVE_COMMAND,
      request,
    );
  },
  loadIndexActivity(request) {
    return invokeDesktopCommand(
      "resource_manager_index_activity_load",
      INDEX_ACTIVITY_LOAD_COMMAND,
      request,
    );
  },
  controlIndex(request) {
    return invokeDesktopCommand(
      "resource_manager_index_control",
      INDEX_CONTROL_COMMAND,
      request,
    );
  },
  confirmIndexClassification(request) {
    return invokeDesktopCommand(
      "resource_manager_index_classification_confirm",
      INDEX_CLASSIFICATION_CONFIRM_COMMAND,
      request,
    );
  },
  readIndexArtifact(request) {
    return invokeDesktopCommand(
      "resource_manager_index_artifact_read",
      INDEX_ARTIFACT_READ_COMMAND,
      request,
    );
  },
  readIndex(request) {
    return invokeDesktopCommand(
      "resource_manager_index_read",
      INDEX_READ_COMMAND,
      request,
    );
  },
  patchIndexFacts(request) {
    return invokeDesktopCommand(
      "resource_manager_index_fact_patch",
      INDEX_FACT_PATCH_COMMAND,
      request,
    );
  },
  rerunIndexFacts(request) {
    return invokeDesktopCommand(
      "resource_manager_index_fact_rerun",
      INDEX_FACT_RERUN_COMMAND,
      request,
    );
  },
  loadStage1Structure(request) {
    return invokeDesktopCommand(
      "resource_manager_stage1_structure_load",
      STAGE1_STRUCTURE_LOAD_COMMAND,
      request,
    );
  },
  replaceStage1Structure(request) {
    return invokeDesktopCommand(
      "resource_manager_stage1_structure_replace",
      STAGE1_STRUCTURE_REPLACE_COMMAND,
      request,
    );
  },
  rejectStage1Candidates(request) {
    return invokeDesktopCommand(
      "resource_manager_stage1_candidate_reject",
      STAGE1_CANDIDATE_REJECT_COMMAND,
      request,
    );
  },
  loadIndexReview(request) {
    return invokeDesktopCommand(
      "resource_manager_index_review_load",
      INDEX_REVIEW_LOAD_COMMAND,
      request,
    );
  },
  saveIndexReviewDraft(request) {
    return invokeDesktopCommand(
      "resource_manager_index_review_draft_save",
      INDEX_REVIEW_DRAFT_SAVE_COMMAND,
      request,
    );
  },
  refillIndexReview(request) {
    return invokeDesktopCommand(
      "resource_manager_index_review_refill",
      INDEX_REVIEW_REFILL_COMMAND,
      request,
    );
  },
  cancelIndexReviewRefill(request) {
    return invokeDesktopCommand(
      "resource_manager_index_review_refill_cancel",
      INDEX_REVIEW_REFILL_CANCEL_COMMAND,
      request,
    );
  },
  saveIndexReview(request) {
    return invokeDesktopCommand(
      "resource_manager_index_review_save",
      INDEX_REVIEW_SAVE_COMMAND,
      request,
    );
  },
  loadLogic(request) {
    return invokeDesktopCommand(
      "resource_manager_logic_load",
      LOGIC_LOAD_COMMAND,
      request,
    ).then((result) =>
      normalizeResourceManagerLogicLoadResult(
        result as ResourceManagerLogicLoadResult,
      ),
    );
  },
  loadLogicFolderCatalog(request = {}) {
    return invokeDesktopCommand(
      "resource_manager_logic_folder_catalog_load",
      LOGIC_FOLDER_CATALOG_LOAD_COMMAND,
      request,
    );
  },
  loadExternalLogic() {
    return invokeDesktopCommand(
      "resource_manager_external_logic_load",
      EXTERNAL_LOGIC_LOAD_COMMAND,
      {},
    );
  },
  loadLogicPackageTree(request) {
    return invokeDesktopCommand(
      "resource_manager_logic_package_tree_load",
      LOGIC_PACKAGE_TREE_LOAD_COMMAND,
      request,
    );
  },
  createLogicFolder(request) {
    return invokeDesktopCommand(
      "resource_manager_logic_folder_create",
      LOGIC_FOLDER_CREATE_COMMAND,
      request,
    );
  },
  renameLogicFolder(request) {
    return invokeDesktopCommand(
      "resource_manager_logic_folder_rename",
      LOGIC_FOLDER_RENAME_COMMAND,
      request,
    );
  },
  moveLogicFolder(request) {
    return invokeDesktopCommand(
      "resource_manager_logic_folder_move",
      LOGIC_FOLDER_MOVE_COMMAND,
      request,
    );
  },
  deleteLogicFolder(request) {
    return invokeDesktopCommand(
      "resource_manager_logic_folder_delete",
      LOGIC_FOLDER_DELETE_COMMAND,
      request,
    );
  },
  moveLogicPackage(request) {
    return invokeDesktopCommand(
      "resource_manager_logic_package_move",
      LOGIC_PACKAGE_MOVE_COMMAND,
      request,
    );
  },
  revealLogicTarget(request) {
    return invokeDesktopCommand(
      "resource_manager_logic_reveal",
      LOGIC_REVEAL_COMMAND,
      request,
    );
  },
  resolveLogicIndexTarget(request) {
    return invokeDesktopCommand(
      "resource_manager_logic_index_target",
      LOGIC_INDEX_TARGET_COMMAND,
      request,
    );
  },
  listControlPlane(request) {
    return invokeDesktopCommand(
      "resource_manager_control_plane_list",
      RESOURCE_MANAGER_CONTROL_PLANE_OPERATION_IDS.list,
      request,
    );
  },
  loadControlPlaneDetail(request) {
    return invokeDesktopCommand(
      "resource_manager_control_plane_detail",
      RESOURCE_MANAGER_CONTROL_PLANE_OPERATION_IDS.detail,
      request,
    );
  },
  listControlPlaneTasks(request) {
    return invokeDesktopCommand(
      "resource_manager_control_plane_task_list",
      RESOURCE_MANAGER_CONTROL_PLANE_OPERATION_IDS.taskList,
      request,
    );
  },
  loadStage2Settings() {
    return invokeDesktopCommand(
      "resource_manager_stage2_settings_load",
      RESOURCE_MANAGER_STAGE2_OPERATION_IDS.settingsLoad,
      {},
    );
  },
  saveStage2AdditionalPrompt(request) {
    return invokeDesktopCommand(
      "resource_manager_stage2_additional_prompt_save",
      RESOURCE_MANAGER_STAGE2_OPERATION_IDS.additionalPromptSave,
      request,
    );
  },
  saveStage2Prompt(request) {
    return invokeDesktopCommand(
      "resource_manager_stage2_prompt_save",
      RESOURCE_MANAGER_STAGE2_OPERATION_IDS.promptSave,
      request,
    );
  },
  startStage2(request) {
    return invokeDesktopCommand(
      "resource_manager_stage2_start",
      RESOURCE_MANAGER_STAGE2_OPERATION_IDS.start,
      request,
    );
  },
  tickStage2(request) {
    return invokeDesktopCommand(
      "resource_manager_stage2_tick",
      RESOURCE_MANAGER_STAGE2_OPERATION_IDS.tick,
      request,
    );
  },
  cancelStage2(request) {
    return invokeDesktopCommand(
      "resource_manager_stage2_cancel",
      RESOURCE_MANAGER_STAGE2_OPERATION_IDS.cancel,
      request,
    );
  },
  pauseStage2(request) {
    return invokeDesktopCommand(
      "resource_manager_stage2_pause",
      RESOURCE_MANAGER_STAGE2_OPERATION_IDS.pause,
      request,
    );
  },
  resumeStage2(request) {
    return invokeDesktopCommand(
      "resource_manager_stage2_resume",
      RESOURCE_MANAGER_STAGE2_OPERATION_IDS.resume,
      request,
    );
  },
  cancelStage2Package(request) {
    return invokeDesktopCommand(
      "resource_manager_stage2_package_cancel",
      RESOURCE_MANAGER_STAGE2_OPERATION_IDS.packageCancel,
      request,
    );
  },
  pauseStage2Package(request) {
    return invokeDesktopCommand(
      "resource_manager_stage2_package_pause",
      RESOURCE_MANAGER_STAGE2_OPERATION_IDS.packagePause,
      request,
    );
  },
  resumeStage2Package(request) {
    return invokeDesktopCommand(
      "resource_manager_stage2_package_resume",
      RESOURCE_MANAGER_STAGE2_OPERATION_IDS.packageResume,
      request,
    );
  },
  retryStage2(request) {
    return invokeDesktopCommand(
      "resource_manager_stage2_retry",
      RESOURCE_MANAGER_STAGE2_OPERATION_IDS.retry,
      request,
    );
  },
  loadStage2Review(request) {
    return invokeDesktopCommand(
      "resource_manager_stage2_review_load",
      RESOURCE_MANAGER_STAGE2_OPERATION_IDS.reviewLoad,
      request,
    );
  },
  loadStage2ReviewSheet() {
    return invokeDesktopCommand(
      "resource_manager_stage2_review_sheet_load",
      RESOURCE_MANAGER_STAGE2_OPERATION_IDS.reviewSheetLoad,
      {},
    );
  },
  saveStage2ReviewCell(request) {
    return invokeDesktopCommand(
      "resource_manager_stage2_review_cell_save",
      RESOURCE_MANAGER_STAGE2_OPERATION_IDS.reviewCellSave,
      request,
    );
  },
  approveStage2ReviewSheet() {
    return invokeDesktopCommand(
      "resource_manager_stage2_review_sheet_approve",
      RESOURCE_MANAGER_STAGE2_OPERATION_IDS.reviewSheetApprove,
      {},
    );
  },
  loadStage2Detail(request) {
    return invokeDesktopCommand(
      "resource_manager_stage2_detail",
      RESOURCE_MANAGER_STAGE2_OPERATION_IDS.detail,
      request,
    );
  },
  listKnowledgeEntries(request) {
    return invokeDesktopCommand(
      "resource_manager_knowledge_entries_list",
      RESOURCE_KNOWLEDGE_OPERATION_IDS.entriesList,
      request,
    );
  },
  searchKnowledge(request) {
    return invokeDesktopCommand(
      "resource_manager_knowledge_search",
      RESOURCE_KNOWLEDGE_OPERATION_IDS.search,
      request,
    );
  },
  startStage3KnowledgeBatch(request) {
    return invokeDesktopCommand(
      "resource_manager_stage3_knowledge_batch_start",
      RESOURCE_KNOWLEDGE_OPERATION_IDS.knowledgeBatchStart,
      request,
    );
  },
  loadStage3SliceClassificationCatalog() {
    return invokeDesktopCommand(
      "resource_manager_stage3_classification_list",
      RESOURCE_KNOWLEDGE_OPERATION_IDS.sliceClassificationList,
      {},
    );
  },
  listStage3SliceClassificationBindings() {
    return invokeDesktopCommand(
      "resource_manager_stage3_slice_classification_list",
      RESOURCE_KNOWLEDGE_OPERATION_IDS.sliceClassificationBindList,
      {},
    );
  },
  setStage3SliceClassification(request) {
    return invokeDesktopCommand(
      "resource_manager_stage3_slice_classification_set",
      RESOURCE_KNOWLEDGE_OPERATION_IDS.sliceClassificationBindSet,
      request,
    );
  },
  loadStage3SliceClassificationCanvas(classificationId) {
    return invokeDesktopCommand(
      "resource_manager_stage3_classification_canvas",
      RESOURCE_KNOWLEDGE_OPERATION_IDS.sliceClassificationCanvas,
      { classification_id: classificationId },
    );
  },
  startStage3SliceClassificationDesign(request) {
    return invokeDesktopCommand(
      "resource_manager_stage3_classification_design_start",
      RESOURCE_KNOWLEDGE_OPERATION_IDS.sliceClassificationDesignStart,
      request,
    );
  },
  loadStage3SliceClassificationDesignStatus(requestId) {
    return invokeDesktopCommand(
      "resource_manager_stage3_classification_design_status",
      RESOURCE_KNOWLEDGE_OPERATION_IDS.sliceClassificationDesignStatus,
      { request_id: requestId },
    );
  },
  deleteStage3SliceClassification(request) {
    return invokeDesktopCommand(
      "resource_manager_stage3_classification_delete",
      RESOURCE_KNOWLEDGE_OPERATION_IDS.sliceClassificationDelete,
      request,
    );
  },
  listResourceReviews(request) {
    return invokeDesktopCommand(
      "resource_manager_review_list",
      RESOURCE_MANAGER_REVIEW_OPERATION_IDS.list,
      request,
    );
  },
  loadResourceReviewDetail(request) {
    return invokeDesktopCommand(
      "resource_manager_review_detail",
      RESOURCE_MANAGER_REVIEW_OPERATION_IDS.detail,
      request,
    );
  },
  listResourceReviewEvents(request) {
    return invokeDesktopCommand(
      "resource_manager_review_events",
      RESOURCE_MANAGER_REVIEW_OPERATION_IDS.events,
      request,
    );
  },
  planResourceReviewBatch(request) {
    return invokeDesktopCommand(
      "resource_manager_review_batch_plan",
      RESOURCE_MANAGER_REVIEW_OPERATION_IDS.batchPlan,
      request,
    );
  },
  executeResourceReviewBatch(request) {
    return invokeDesktopCommand(
      "resource_manager_review_batch_execute",
      RESOURCE_MANAGER_REVIEW_OPERATION_IDS.batchExecute,
      request,
    );
  },
  claimResourceReview(request) {
    return invokeDesktopCommand(
      "resource_manager_review_claim",
      RESOURCE_MANAGER_REVIEW_OPERATION_IDS.claim,
      request,
    );
  },
  releaseResourceReview(request) {
    return invokeDesktopCommand(
      "resource_manager_review_release",
      RESOURCE_MANAGER_REVIEW_OPERATION_IDS.release,
      request,
    );
  },
  saveResourceReviewDraft(request) {
    return invokeDesktopCommand(
      "resource_manager_review_draft_save",
      RESOURCE_MANAGER_REVIEW_OPERATION_IDS.draftSave,
      request,
    );
  },
  returnResourceReview(request) {
    return invokeDesktopCommand(
      "resource_manager_review_return",
      RESOURCE_MANAGER_REVIEW_OPERATION_IDS.return,
      request,
    );
  },
  rejectResourceReview(request) {
    return invokeDesktopCommand(
      "resource_manager_review_reject",
      RESOURCE_MANAGER_REVIEW_OPERATION_IDS.reject,
      request,
    );
  },
  publishResourceReview(request) {
    return invokeDesktopCommand(
      "resource_manager_review_publish",
      RESOURCE_MANAGER_REVIEW_OPERATION_IDS.publish,
      request,
    );
  },
  reconcileResourceReview(request) {
    return invokeDesktopCommand(
      "resource_manager_review_reconcile",
      RESOURCE_MANAGER_REVIEW_OPERATION_IDS.reconcile,
      request,
    );
  },
  quarantineResourceReview(request) {
    return invokeDesktopCommand(
      "resource_manager_review_quarantine",
      RESOURCE_MANAGER_REVIEW_OPERATION_IDS.quarantine,
      request,
    );
  },
  externalIndexCatalog() {
    return invokeDesktopCommand(
      "resource_manager_external_index_catalog",
      "resource.manager_external_index_catalog",
      {},
    );
  },
  externalIndexLoad(request) {
    return invokeDesktopCommand(
      "resource_manager_external_index_load",
      "resource.manager_external_index_load",
      request,
    );
  },
  externalIndexImport(request) {
    return invokeDesktopCommand(
      "resource_manager_external_index_import",
      "resource.manager_external_index_import",
      request,
    );
  },
  moveExternalLogicPackage(request) {
    return invokeDesktopCommand(
      "resource_manager_external_logic_package_move",
      "resource.manager_external_logic_package_move",
      request,
    );
  },
  externalV2Catalog() {
    return invokeDesktopCommand(
      "resource_manager_external_v2_catalog",
      "resource.manager_external_v2_catalog",
      {},
    );
  },
  externalV2List(request) {
    return invokeDesktopCommand(
      "resource_manager_external_v2_list",
      "resource.manager_external_v2_list",
      request,
    );
  },
  externalV2Rebuild(request) {
    return invokeDesktopCommand(
      "resource_manager_external_v2_rebuild",
      "resource.manager_external_v2_rebuild",
      request,
    );
  },
  externalV2Import(request) {
    return invokeDesktopCommand(
      "resource_manager_external_v2_import",
      "resource.manager_external_v2_import",
      request,
    );
  },
  externalV2Merge(request) {
    return invokeDesktopCommand(
      "resource_manager_external_v2_merge",
      "resource.manager_external_v2_merge",
      request,
    );
  },
  externalV2Split(request) {
    return invokeDesktopCommand(
      "resource_manager_external_v2_split",
      "resource.manager_external_v2_split",
      request,
    );
  },
  externalV2Delete(request) {
    return invokeDesktopCommand(
      "resource_manager_external_v2_delete",
      "resource.manager_external_v2_delete",
      request,
    );
  },
  externalV2CreateWebPage(request) {
    return invokeDesktopCommand(
      "resource_manager_external_v2_create_web_page",
      "resource.manager_external_v2_create_web_page",
      request,
    );
  },
  externalV2ProbeWebPage(request) {
    return invokeDesktopCommand(
      "resource_manager_external_v2_probe_web_page",
      "resource.manager_external_v2_probe_web_page",
      request,
    );
  },
  externalV2BrowserDetect() {
    return invokeDesktopCommand(
      "resource_manager_external_v2_browser_detect",
      "resource.manager_external_v2_browser_detect",
      {},
    );
  },
  externalV2BrowserImportBookmarks(request) {
    return invokeDesktopCommand(
      "resource_manager_external_v2_browser_import_bookmarks",
      "resource.manager_external_v2_browser_import_bookmarks",
      request,
    );
  },
  externalV2BrowserCaptureActiveTab(request) {
    return invokeDesktopCommand(
      "resource_manager_external_v2_browser_capture_active_tab",
      "resource.manager_external_v2_browser_capture_active_tab",
      request,
    );
  },
  externalV2Update(request) {
    return invokeDesktopCommand(
      "resource_manager_external_v2_update",
      "resource.manager_external_v2_update",
      request,
    );
  },
  externalV2ImportSources(request) {
    return invokeDesktopCommand(
      "resource_manager_external_v2_import_sources",
      "resource.manager_external_v2_import_sources",
      request,
    );
  },
  externalV2CoverCacheClean(request) {
    return invokeDesktopCommand(
      "resource_manager_external_v2_cover_cache_clean",
      "resource.manager_external_v2_cover_cache_clean",
      request,
    );
  },
  externalV2Search(request) {
    return invokeDesktopCommand(
      "resource_manager_external_v2_search",
      "resource.manager_external_v2_search",
      request,
    );
  },
  externalV2LoginStart(request) {
    return invokeDesktopCommand(
      "resource_manager_external_v2_login_start",
      "resource.manager_external_v2_login_start",
      request,
    );
  },
  externalV2LoginPoll(request) {
    return invokeDesktopCommand(
      "resource_manager_external_v2_login_poll",
      "resource.manager_external_v2_login_poll",
      request,
    );
  },
  externalV2LoginCancel(request) {
    return invokeDesktopCommand(
      "resource_manager_external_v2_login_cancel",
      "resource.manager_external_v2_login_cancel",
      request,
    );
  },
  externalV2LoginStatus(request) {
    return invokeDesktopCommand(
      "resource_manager_external_v2_login_status",
      "resource.manager_external_v2_login_status",
      request,
    );
  },
  externalV2LoginLogout(request) {
    return invokeDesktopCommand(
      "resource_manager_external_v2_login_logout",
      "resource.manager_external_v2_login_logout",
      request,
    );
  },
  externalV2PrepareLaunch(request) {
    return invokeDesktopCommand(
      "resource_manager_external_v2_prepare_launch",
      "resource.manager_external_v2_prepare_launch",
      request,
    );
  },
  externalV2Launch(request) {
    return invokeDesktopCommand(
      "resource_manager_external_v2_launch",
      "resource.manager_external_v2_launch",
      request,
    );
  },
  externalV2LaunchComponent(request) {
    return invokeDesktopCommand(
      "resource_manager_external_v2_launch_component",
      "resource.manager_external_v2_launch_component",
      request,
    );
  },
  externalV2ComponentPlay(request) {
    return invokeDesktopCommand(
      "resource_manager_external_v2_component_play",
      "resource.manager_external_v2_component_play",
      request,
    );
  },
  externalV2LocalUsePrepare(request) {
    return invokeDesktopCommand(
      "resource_manager_local_use_prepare",
      "resource.manager_local_use_prepare",
      request,
    );
  },
};
